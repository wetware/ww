use std::future::Future;
use std::time::Duration;

use tokio::sync::oneshot;
use ww_cache::{AdmissionKind, FilesystemOperation, FsWorkError, HostFsOwner, HostLimits};

const STAGE: FilesystemOperation = FilesystemOperation::FileStage;

async fn deadline<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("filesystem operation timed out")
}

fn assert_busy<T>(result: Result<T, FsWorkError>) {
    let Err(error) = result else {
        panic!("submitted a second producer");
    };
    assert!(error.to_string().contains("already has an active producer"));
}

#[tokio::test]
async fn cancelled_waiter_cannot_reuse_an_active_native_producer() {
    let (host_owner, host) = HostFsOwner::start(
        tokio::runtime::Handle::current(),
        HostLimits::new(1, 2, 1).unwrap(),
    )
    .unwrap();
    let (scope, root, finalizer, completion) = host.try_filesystem_scope().unwrap();
    let tx = host
        .try_foreground_transaction(host.try_logical_io().unwrap(), &[&scope])
        .unwrap();
    let first = tx.continuation();
    let (entered, seen) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    let (disposed, disposal) = oneshot::channel::<()>();
    let waiter = tokio::spawn(async move {
        first
            .run_blocking(STAGE, move || {
                entered.send(()).unwrap();
                wait.blocking_recv().unwrap();
                disposed
            })
            .await
    });
    deadline(seen).await.unwrap();
    assert_busy(deadline(tx.run_blocking(STAGE, || panic!("entered second closure"))).await);
    waiter.abort();
    assert!(matches!(deadline(waiter).await, Err(error) if error.is_cancelled()));
    assert_busy(deadline(tx.run_operation(STAGE, async { Ok::<_, ()>(()) })).await);
    assert_busy(deadline(tx.run_directory_build(&scope, || Ok::<_, ()>(()))).await);
    let (terminal, outcome) = oneshot::channel();
    tx.continuation().spawn_retained_terminal(
        STAGE,
        async { panic!("polled rejected owner") },
        move |result| {
            terminal.send(result).unwrap();
        },
    );
    assert_busy(deadline(outcome).await.unwrap());
    assert_eq!(
        host.try_foreground().unwrap_err().kind(),
        AdmissionKind::ForegroundProducer
    );
    drop(root);
    assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
    release.send(()).unwrap();
    assert!(deadline(disposal).await.is_err());

    let retained = tx.run_blocking(STAGE, || 7).await.unwrap();
    let next = tx
        .run_operation(STAGE, async { Ok::<_, ()>(9) })
        .await
        .unwrap();
    drop(tx);
    assert_eq!(next.into_inner(), Ok(9));
    assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
    assert_eq!(retained.into_inner(), 7);
    deadline(finalizer.run()).await.unwrap();
    deadline(host_owner.shutdown()).await.unwrap();
}

#[tokio::test]
async fn abandoned_blocking_stage_outlives_coordinator_and_cancelled_drain() {
    let (mut owner, host) = HostFsOwner::start(
        tokio::runtime::Handle::current(),
        HostLimits::new(1, 2, 1).unwrap(),
    )
    .unwrap();
    let (scope, root, finalizer, completion) = host.try_filesystem_scope().unwrap();
    let tx = host
        .try_cleanup_transaction(host.try_logical_io().unwrap(), &[&scope])
        .unwrap();
    let (release, wait) = oneshot::channel();
    let (disposed, disposal) = oneshot::channel::<()>();
    let result = tx
        .run_staged_operation(STAGE, move |stages| async move {
            let (entered, seen) = oneshot::channel();
            let mut stage = Box::pin(stages.run_blocking(STAGE, move || {
                entered.send(()).unwrap();
                wait.blocking_recv().unwrap();
                disposed
            }));
            assert!(futures::poll!(&mut stage).is_pending());
            seen.await.unwrap();
            drop(stage);
            Ok::<_, ()>(())
        })
        .await
        .unwrap();
    assert_eq!(result.into_inner(), Ok(()));
    drop(root);
    let mut drain = Box::pin(owner.drain());
    assert!(futures::poll!(&mut drain).is_pending());
    drop(drain);
    assert_busy(deadline(tx.run_blocking(STAGE, || ())).await);
    assert!(futures::poll!(Box::pin(owner.drain())).is_pending());
    release.send(()).unwrap();
    assert!(deadline(disposal).await.is_err());
    tx.run_blocking(STAGE, || ()).await.unwrap().dispose();
    drop(tx);
    deadline(owner.drain()).await.unwrap();
    deadline(finalizer.run()).await.unwrap();
    assert_eq!(completion.wait().await, Ok(()));
}
