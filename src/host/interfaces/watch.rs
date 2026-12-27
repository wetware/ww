//! Drive one epoch's generation manager. Never queue notifications in user space.
use super::{Assignment, Change, Generation, Interface, InterfaceManager, Observer, Reconciled};
use std::os::fd::OwnedFd;
use std::{future::Future, io, net::Ipv4Addr, num::NonZeroU32, sync::Arc, time::Duration};
use tokio::io::unix::AsyncFd;
use tokio::time::{sleep_until, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
use darwin as platform;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

// Provisional. Only the snapshot expires. A healthy generation has no deadline.
const RECHECK: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_millis(100);
const BATCH: usize = 64;

fn register(fd: OwnedFd) -> io::Result<AsyncFd<OwnedFd>> {
    // SAFETY: AsyncFd owns this descriptor exclusively. We only borrow it for
    // socket operations and never replace it or close its raw descriptor.
    unsafe { AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE) }
        .map_err(Into::into)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "incomplete interface observation",
    )
}

impl InterfaceManager {
    /// Subscribe before enumeration and run until cancelled, retired or failed.
    /// The caller drives this future on the owner's LocalSet through shutdown.
    /// Fatal observer errors retire the subscription and propagate after cleanup.
    pub async fn watch<F: Future<Output = ()> + 'static>(
        mut self,
        shutdown: CancellationToken,
        mut start: impl FnMut(Arc<Generation>) -> F,
    ) -> io::Result<()> {
        let stop = self.stop.clone();
        let result = tokio::select! {
            biased;
            _ = shutdown.cancelled() => Ok(()),
            _ = stop.cancelled() => Ok(()),
            result = monitor(&mut self, &mut start) => result,
        };
        let joined = self.shutdown().await.map_err(io::Error::other);
        result.and(joined)
    }
}

async fn monitor<F: Future<Output = ()> + 'static>(
    manager: &mut InterfaceManager,
    start: &mut impl FnMut(Arc<Generation>) -> F,
) -> io::Result<()> {
    let mut source = platform::Source::open()?;
    let observer = manager.subscribed();
    let mut due = Instant::now();
    loop {
        tokio::select! {
            ready = source.fd.readable() => {
                // Drain to WouldBlock below, including when a batch fills.
                ready?.clear_ready();
                if drain(&mut source, manager, &observer).await? {
                    due = due.min(Instant::now() + RETRY);
                }
            }
            (_, result) = manager.next_exit() => {
                result.map_err(io::Error::other)?;
                // Avoid a tight restart loop on repeated owner failure.
                due = due.min(Instant::now() + RETRY);
            }
            _ = sleep_until(due) => {
                due = Instant::now() + RETRY;
                let Some(scan) = manager.begin_scan(&observer) else { return Ok(()) };
                let snapshot = tokio::time::timeout(RECHECK, platform::snapshot(manager.max_assignments.get()));
                tokio::pin!(snapshot);
                let result = loop {
                    tokio::select! {
                        ready = source.fd.readable() => {
                            ready?.clear_ready();
                            if drain(&mut source, manager, &observer).await? {
                                break None;
                            }
                        }
                        result = &mut snapshot => break Some(result),
                    }
                };
                let Some(result) = result else { continue };
                // A notification may be queued even when the dump won select.
                if drain(&mut source, manager, &observer).await? { continue; }
                let snapshot = match result {
                    Ok(Ok(snapshot)) => snapshot,
                    // A concurrent edit can interrupt a dump without losing
                    // any notifications on the separate event descriptor.
                    Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => continue,
                    err => {
                        tracing::warn!(?err, "incomplete interface scan");
                        manager.observe(&observer, Change::Lost);
                        due = Instant::now() + RECHECK;
                        continue;
                    }
                };
                let result = manager.reconcile(scan, &snapshot.rows, &mut *start);
                if matches!(result, Reconciled::Current | Reconciled::AtCapacity) {
                    source.commit(snapshot);
                    due = Instant::now() + RECHECK;
                }
            }
        }
    }
}

async fn drain(
    source: &mut platform::Source,
    manager: &mut InterfaceManager,
    observer: &Observer,
) -> io::Result<bool> {
    let mut changed = false;
    let mut emit = |event| {
        manager.observe(observer, event);
        changed = true;
    };
    loop {
        for _ in 0..BATCH {
            match source.read(&mut emit) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    source.audit(&mut emit)?;
                    return Ok(changed);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e)
                    if e.raw_os_error() == Some(libc::ENOBUFS)
                        || e.kind() == io::ErrorKind::InvalidData =>
                {
                    emit(Change::Lost)
                }
                Err(e) => return Err(e),
            }
        }
        tokio::task::yield_now().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use authority::{Epoch, EpochGuard};
    use tokio::task::LocalSet;

    pub(super) fn manager() -> InterfaceManager {
        InterfaceManager::new(
            EpochGuard::fixed(Epoch::zero()),
            256.try_into().unwrap(),
            8.try_into().unwrap(),
        )
    }

    #[tokio::test]
    async fn live_subscription_enumerates_loopback_and_stops_without_an_event() {
        LocalSet::new()
            .run_until(async {
                let mut s = platform::Source::open().unwrap();
                let snap = platform::snapshot(256).await.unwrap();
                assert!(snap
                    .rows
                    .iter()
                    .any(|r| r.interface.local.is_loopback() && !r.eligible));
                let mut m = manager();
                let observer = m.subscribed();
                drain(&mut s, &mut m, &observer).await.unwrap();
                drop(s);
                let stop = CancellationToken::new();
                let mut run = std::pin::pin!(m.watch(stop.clone(), |g| async move {
                    g.cancelled().await;
                }));
                assert!(futures::poll!(&mut run).is_pending());
                stop.cancel();
                tokio::time::timeout(Duration::from_secs(3), run)
                    .await
                    .unwrap()
                    .unwrap();
            })
            .await;
    }
}
