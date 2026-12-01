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
async fn driver_runtime_loss_preserves_native_receipt_through_payload_disposal() {
    // shutdown_background cancels the driver task while the native closure stays gated.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (owner, host) =
        HostFsOwner::start(runtime.handle().clone(), HostLimits::new(1, 2, 1).unwrap()).unwrap();
    let (stop, stopped) = oneshot::channel();
    let driver_thread = std::thread::spawn(move || {
        let _ = runtime.block_on(stopped);
        runtime.shutdown_background();
    });
    let (scope, root, finalizer, _) = host.try_filesystem_scope().unwrap();
    let tx = host
        .try_foreground_transaction(host.try_logical_io().unwrap(), &[&scope])
        .unwrap();
    let (entered, seen) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    let (disposed, mut disposal) = oneshot::channel::<()>();
    scope
        .own_cleanup(FilesystemOperation::ProcessCleanup, move || {
            assert_eq!(
                disposal.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            );
            Ok(())
        })
        .unwrap();
    let waiter = tokio::spawn(async move {
        tx.run_blocking(STAGE, move || {
            entered.send(()).unwrap();
            wait.blocking_recv().unwrap();
            disposed
        })
        .await
    });
    deadline(seen).await.unwrap();
    drop(root);
    stop.send(()).unwrap();
    driver_thread.join().unwrap();
    assert!(deadline(waiter).await.unwrap().is_err());
    let mut cleanup = Box::pin(finalizer.run());
    assert!(futures::poll!(&mut cleanup).is_pending());
    assert_eq!(
        host.try_foreground().unwrap_err().kind(),
        AdmissionKind::ForegroundProducer
    );
    release.send(()).unwrap();
    deadline(cleanup).await.unwrap();
    assert!(host.try_foreground().is_ok());
    deadline(owner.shutdown()).await.unwrap();
}
