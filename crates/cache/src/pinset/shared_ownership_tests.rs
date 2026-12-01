use super::*;
use crate::{HostFsOwner, HostLimits};
use std::sync::atomic::{AtomicBool, AtomicUsize};

#[derive(Default)]
struct GatedPin {
    sizes: AtomicUsize,
    pins: AtomicUsize,
    unpins: AtomicUsize,
    size_started: Notify,
    release_size: Notify,
    pin_started: Notify,
    release_pin: Notify,
    fail_pin: AtomicBool,
    fail_unpin: AtomicBool,
}

#[async_trait::async_trait]
impl Pinner for GatedPin {
    async fn size(&self, _: &Cid) -> Result<u64> {
        self.sizes.fetch_add(1, Ordering::SeqCst);
        self.size_started.notify_one();
        self.release_size.notified().await;
        Ok(1)
    }

    async fn pin(&self, _: &Cid) -> Result<()> {
        self.pins.fetch_add(1, Ordering::SeqCst);
        self.pin_started.notify_one();
        self.release_pin.notified().await;
        if self.fail_pin.load(Ordering::SeqCst) {
            anyhow::bail!("injected pin failure");
        }
        Ok(())
    }

    async fn unpin(&self, _: &Cid) -> Result<()> {
        self.unpins.fetch_add(1, Ordering::SeqCst);
        if self.fail_unpin.load(Ordering::SeqCst) {
            anyhow::bail!("injected rollback failure");
        }
        Ok(())
    }

    async fn fetch(&self, _: &Cid) -> Result<Vec<u8>> {
        unreachable!()
    }
}

#[tokio::test]
async fn rollback_failure_after_submission_fails_the_participating_root() {
    let (pinner, cache, host, cid) = fixture().await;
    let (origin, owner, finalizer, completion) = cache.host.try_filesystem_scope().unwrap();
    let logical = cache.host.try_logical_io().unwrap();
    let mut ensure = Box::pin(cache.ensure_in(&origin, &logical, &cid));
    assert!(futures::poll!(&mut ensure).is_pending());
    pinner.size_started.notified().await;
    pinner.release_size.notify_one();
    pinner.pin_started.notified().await;
    pinner.fail_pin.store(true, Ordering::SeqCst);
    pinner.fail_unpin.store(true, Ordering::SeqCst);

    drop(owner);
    assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
    pinner.release_pin.notify_one();
    assert!(ensure.await.is_err());
    assert!(finalizer.run().await.is_err());
    assert!(completion.wait().await.is_err());

    pinner.fail_unpin.store(false, Ordering::SeqCst);
    drop(cache);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn poisoned_cache_rejects_a_cell_hit() {
    let (pinner, cache, host, cid) = fixture().await;
    let mut first = Box::pin(cache.ensure(&cid));
    assert!(futures::poll!(&mut first).is_pending());
    pinner.size_started.notified().await;
    pinner.release_size.notify_one();
    pinner.pin_started.notified().await;
    pinner.release_pin.notify_one();
    first.await.unwrap();

    let (origin, owner, finalizer, completion) = cache.host.try_filesystem_scope().unwrap();
    let logical = cache.host.try_logical_io().unwrap();
    cache.scope.record_cleanup_failure("injected cache poison");
    let error = cache.ensure_in(&origin, &logical, &cid).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<crate::AdmissionError>(),
        Some(error) if error.kind() == crate::AdmissionKind::CleanupPoisoned
    ));

    drop(owner);
    finalizer.run().await.unwrap();
    completion.wait().await.unwrap();
    drop(cache);
    host.shutdown().await.unwrap();
}

async fn fixture() -> (Arc<GatedPin>, PinsetCache, HostFsOwner, Cid) {
    let (owner, resources) = HostFsOwner::start(
        tokio::runtime::Handle::current(),
        HostLimits::new(8, 2, 8).unwrap(),
    )
    .unwrap();
    let pinner = Arc::new(GatedPin::default());
    let cache = PinsetCache::new(pinner.clone(), 32, resources)
        .await
        .unwrap();
    let cid = Cid::new_v1(0x55, cid::multihash::Multihash::wrap(0, &[1]).unwrap());
    (pinner, cache, owner, cid)
}

#[tokio::test]
async fn drop_before_join_starts_a_new_flight_and_old_completion_cannot_settle_it() {
    let (pinner, cache, host, cid) = fixture().await;
    let mut first = Box::pin(cache.ensure(&cid));
    assert!(futures::poll!(&mut first).is_pending());
    pinner.size_started.notified().await;
    let old = cache.state.lock().unwrap().inflight[&cid].clone();
    drop(first);
    // Poll the replacement before the retained owner has a turn to notice withdrawal.
    let mut second = Box::pin(cache.ensure(&cid));
    assert!(futures::poll!(&mut second).is_pending());
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = &mut second => panic!("replacement settled before size: {result:?}"),
            () = pinner.size_started.notified() => {}
        }
    })
    .await
    .expect("replacement must start with the first size reply still withheld");
    let new = cache.state.lock().unwrap().inflight[&cid].clone();
    assert!(!Arc::ptr_eq(&old, &new));
    finish_ensure(&cache.state, cid, &old);
    assert!(Arc::ptr_eq(
        &cache.state.lock().unwrap().inflight[&cid],
        &new
    ));
    assert!(!new.done.load(Ordering::Acquire));
    assert!(futures::poll!(&mut second).is_pending());
    assert_eq!(pinner.pins.load(Ordering::SeqCst), 0);
    pinner.release_size.notify_one();
    pinner.release_pin.notify_one();
    second.await.unwrap();
    assert_eq!(pinner.pins.load(Ordering::SeqCst), 1);
    drop(cache);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn join_before_drop_preserves_the_original_size_read() {
    let (pinner, cache, host, cid) = fixture().await;
    let mut first = Box::pin(cache.ensure(&cid));
    assert!(futures::poll!(&mut first).is_pending());
    pinner.size_started.notified().await;
    let mut second = Box::pin(cache.ensure(&cid));
    assert!(futures::poll!(&mut second).is_pending());
    drop(first);
    pinner.release_size.notify_one();
    pinner.release_pin.notify_one();
    tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pinner.sizes.load(Ordering::SeqCst), 1);
    assert_eq!(pinner.pins.load(Ordering::SeqCst), 1);
    drop(cache);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn host_shutdown_withdraws_before_pin_and_drains_a_submitted_pin() {
    for submitted in [false, true] {
        let (pinner, cache, host, cid) = fixture().await;
        let mut waiter = Box::pin(cache.ensure(&cid));
        assert!(futures::poll!(&mut waiter).is_pending());
        pinner.size_started.notified().await;
        if submitted {
            pinner.release_size.notify_one();
            pinner.pin_started.notified().await;
        }
        let mut shutdown = Box::pin(host.shutdown());
        assert!(futures::poll!(&mut shutdown).is_pending());
        if submitted {
            drop(waiter);
            let completion = cache.completion();
            drop(cache);
            assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
            assert!(futures::poll!(&mut shutdown).is_pending());
            assert_eq!(pinner.unpins.load(Ordering::SeqCst), 0);
            pinner.release_pin.notify_one();
        } else {
            assert!(tokio::time::timeout(Duration::from_secs(5), waiter)
                .await
                .expect("Host shutdown must cancel the pending size read")
                .is_err());
            drop(cache);
        }
        tokio::time::timeout(Duration::from_secs(5), shutdown)
            .await
            .expect("Host drain must finish")
            .unwrap();
        assert_eq!(pinner.pins.load(Ordering::SeqCst), usize::from(submitted));
        assert_eq!(pinner.unpins.load(Ordering::SeqCst), usize::from(submitted));
    }
}
