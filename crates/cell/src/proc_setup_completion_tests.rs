use super::*;
use cache::{FilesystemOperation, FsTestStage};
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

const TIMEOUT: Duration = Duration::from_secs(30);

// The test owns the release sender. Unwinding the test also releases the worker.
fn gate() -> (
    impl FnOnce() + Send + Sync,
    oneshot::Receiver<()>,
    mpsc::Sender<()>,
) {
    let (entered, observed) = oneshot::channel();
    let (release, resume) = mpsc::channel();
    let resume = Mutex::new(resume);
    (
        move || {
            let _ = entered.send(());
            assert_ne!(
                resume.into_inner().unwrap().recv_timeout(TIMEOUT),
                Err(mpsc::RecvTimeoutError::Timeout),
                "test did not release setup gate"
            );
        },
        observed,
        release,
    )
}

// WasiCtx owns stdout. Its destructor witnesses disposal of the actual
// successful setup result after the build future has been dropped.
struct DisposalWitness<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for DisposalWitness<F> {
    fn drop(&mut self) {
        self.0.take().unwrap()();
    }
}

impl<F: FnOnce()> AsyncWrite for DisposalWitness<F> {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abandoned_process_setup_retains_result_and_drains_rollback_at_shutdown() {
    let (owner, host) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::new(1, 2, 1).unwrap(),
    )
    .unwrap();
    let resources = cache::CellResources::new(host, cache::CellLimits::new(1).unwrap());
    let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
    let (dispose, disposing, release_disposal) = gate();
    let (builder, _handles) = Builder::ordinary(
        Program::Bytes(wat::parse_str(P3_NOOP_COMMAND).unwrap()),
        tokio::io::empty(),
        DisposalWitness(Some(dispose)),
        tokio::io::sink(),
        FilesystemOwnership::try_new(resources.clone()).unwrap(),
    );
    let (entry, entered, release_entry) = gate();
    let entry = Mutex::new(Some(entry));
    let (cleanup, cleaning, release_cleanup) = gate();
    let cleanup = Mutex::new(Some(cleanup));
    let (cleaned, mut paths) = tokio::sync::mpsc::unbounded_channel();
    builder
        .filesystem_scope
        .set_test_hook(Arc::new(move |event| {
            match (event.operation, event.stage) {
                (FilesystemOperation::ProcessSetup, FsTestStage::Started) => {
                    entry.lock().unwrap().take().unwrap()()
                }
                (FilesystemOperation::ProcessCleanup, FsTestStage::CleanupStarted) => {
                    let path = event.path.unwrap();
                    assert!(path.is_dir());
                    cleaned.send(path).unwrap();
                    if let Some(wait) = cleanup.lock().unwrap().take() {
                        wait();
                    }
                }
                _ => {}
            }
        }));
    let completion = builder.filesystem_completion();
    let mut build = Box::pin(builder.with_runtime_engine(runtime).build());
    assert!(futures::poll!(&mut build).is_pending());
    tokio::time::timeout(TIMEOUT, entered)
        .await
        .unwrap()
        .unwrap();
    drop(build);
    assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
    assert_eq!(
        resources.try_logical_io().unwrap_err().kind(),
        cache::AdmissionKind::CellLogical
    );
    release_entry.send(()).unwrap();

    tokio::time::timeout(TIMEOUT, disposing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resources.try_logical_io().unwrap_err().kind(),
        cache::AdmissionKind::CellLogical
    );
    let mut shutdown = Box::pin(owner.shutdown());
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
    assert!(
        paths.try_recv().is_err(),
        "rollback began during result disposal"
    );
    release_disposal.send(()).unwrap();

    tokio::time::timeout(TIMEOUT, cleaning)
        .await
        .unwrap()
        .unwrap();
    assert!(futures::poll!(&mut shutdown).is_pending());
    assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
    release_cleanup.send(()).unwrap();
    tokio::time::timeout(TIMEOUT, completion.wait())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(TIMEOUT, shutdown)
        .await
        .unwrap()
        .unwrap();
    let image_or_scratch = paths.try_recv().unwrap();
    let other = paths.try_recv().unwrap();
    assert_ne!(image_or_scratch, other);
    assert!(!image_or_scratch.exists() && !other.exists());
    assert!(paths.try_recv().is_err());
}

#[tokio::test]
async fn process_setup_routes_native_preopen_failure_to_receiver_or_root() {
    use futures::task::{waker, ArcWake};

    enum Receiver {
        DroppedAtEntry,
        DroppedAfterSend,
        ConsumedAfterClose,
        ConsumedWhileOpen,
    }
    // Builder's first pending poll awaits the driver's oneshot. Capture its
    // wake to distinguish a buffered error from an already-closed receiver.
    struct Delivery(tokio::sync::Notify);
    impl ArcWake for Delivery {
        fn wake_by_ref(this: &Arc<Self>) {
            this.0.notify_one();
        }
    }

    let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
    let preopen_error = "failed to preopen CidTree staging dir";
    for receiver in [
        Receiver::DroppedAtEntry,
        Receiver::DroppedAfterSend,
        Receiver::ConsumedAfterClose,
        Receiver::ConsumedWhileOpen,
    ] {
        let (mut builder, staging, _gate) =
            kernel_test_builder(Program::Bytes(wat::parse_str(P3_NOOP_COMMAND).unwrap()));
        let finalizer = if matches!(receiver, Receiver::ConsumedAfterClose) {
            Some(builder.take_filesystem_finalizer().unwrap())
        } else {
            None
        };
        let (entry, entered, release) = gate();
        let entry = Mutex::new(Some(entry));
        builder
            .filesystem_scope
            .set_test_hook(Arc::new(move |event| {
                if event.operation == FilesystemOperation::ProcessSetup
                    && event.stage == FsTestStage::Started
                {
                    entry.lock().unwrap().take().unwrap()();
                }
            }));
        let completion = builder.filesystem_completion();
        let mut build = Box::pin(builder.with_runtime_engine(runtime.clone()).build());
        let delivery = Arc::new(Delivery(tokio::sync::Notify::new()));
        let waker = waker(delivery.clone());
        assert!(build
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        tokio::time::timeout(TIMEOUT, entered)
            .await
            .unwrap()
            .unwrap();
        staging.close().unwrap();
        drop(finalizer);
        match receiver {
            Receiver::DroppedAtEntry => {
                drop(build);
                assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
                release.send(()).unwrap();
            }
            Receiver::DroppedAfterSend => {
                release.send(()).unwrap();
                tokio::time::timeout(TIMEOUT, delivery.0.notified())
                    .await
                    .unwrap();
                drop(build);
            }
            Receiver::ConsumedWhileOpen | Receiver::ConsumedAfterClose => {
                release.send(()).unwrap();
                let error = tokio::time::timeout(TIMEOUT, build)
                    .await
                    .unwrap()
                    .err()
                    .unwrap();
                assert!(error.to_string().contains(preopen_error), "{error}");
            }
        }
        let terminal = tokio::time::timeout(TIMEOUT, completion.wait())
            .await
            .unwrap();
        if matches!(receiver, Receiver::ConsumedWhileOpen) {
            terminal.unwrap();
        } else {
            let error = terminal.unwrap_err();
            assert!(error.to_string().contains(preopen_error), "{error}");
        }
    }
}

#[test]
fn process_setup_refuses_closed_root_at_native_dequeue() {
    async fn receipt_count(completion: &cache::FsCompletion) -> usize {
        tokio::time::timeout(TIMEOUT, async {
            loop {
                match completion.try_snapshot() {
                    Ok(snapshot) => break snapshot.outstanding_work(),
                    Err(cache::FsSnapshotError::Busy) => tokio::task::yield_now().await,
                    Err(error) => panic!("setup root snapshot failed: {error}"),
                }
            }
        })
        .await
        .unwrap()
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();

    runtime.block_on(async {
        let make = |resources| {
            let (engine, _publication) = crate::engine::runtime_engine().unwrap();
            Builder::ordinary(
                Program::Bytes(wat::parse_str(P3_NOOP_COMMAND).unwrap()),
                tokio::io::empty(),
                tokio::io::sink(),
                tokio::io::sink(),
                FilesystemOwnership::try_new(resources).unwrap(),
            )
            .0
            .with_runtime_engine(engine)
        };
        for close_at in [
            FsTestStage::BlockingSubmitted,
            FsTestStage::BeforeNativeEntry,
        ] {
            let (host_owner, host) = cache::HostFsOwner::start(
                tokio::runtime::Handle::current(),
                cache::HostLimits::new(2, 3, 2).unwrap(),
            )
            .unwrap();
            let (release, held) = mpsc::channel();
            let held = Arc::new(Mutex::new(held));
            let gate = Arc::new(tokio::sync::Notify::new());
            let reached = gate.clone();
            // For the first schedule, occupy the only native thread until
            // the driver confirms Tokio accepted the setup closure.
            let blocker = if close_at == FsTestStage::BlockingSubmitted {
                let held = held.clone();
                let (started, occupied) = oneshot::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    started.send(()).unwrap();
                    held.lock().unwrap().recv_timeout(TIMEOUT).unwrap()
                });
                occupied.await.unwrap();
                Some(blocker)
            } else {
                None
            };
            let resources =
                cache::CellResources::new(host.clone(), cache::CellLimits::new(1).unwrap());
            let builder = make(resources.clone());
            let scope = builder.filesystem_scope.clone();
            let done = builder.filesystem_completion();
            let entries = Arc::new(AtomicUsize::new(0));
            let observed_entries = entries.clone();
            let cleanup = Arc::new(Mutex::new(Vec::new()));
            let observed_paths = cleanup.clone();
            scope.set_test_hook(Arc::new(move |event| {
                if event.operation == FilesystemOperation::ProcessSetup {
                    if event.stage == close_at {
                        reached.notify_one();
                        if close_at == FsTestStage::BeforeNativeEntry {
                            held.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                        }
                    }
                    if event.stage == FsTestStage::Started {
                        observed_entries.fetch_add(1, Ordering::SeqCst);
                    }
                } else if event.operation == FilesystemOperation::ProcessCleanup
                    && event.stage == FsTestStage::CleanupStarted
                {
                    let path = event.path.unwrap();
                    assert!(path.is_dir());
                    observed_paths.lock().unwrap().push(path);
                }
            }));
            let mut build = Box::pin(builder.build());
            assert!(futures::poll!(&mut build).is_pending());
            tokio::time::timeout(TIMEOUT, gate.notified())
                .await
                .unwrap();
            drop(build);
            assert!(scope.cancellation().is_cancelled());
            assert_eq!(receipt_count(&done).await, 1);
            assert!(futures::poll!(Box::pin(done.wait())).is_pending());
            assert_eq!(
                resources.try_logical_io().unwrap_err().kind(),
                cache::AdmissionKind::CellLogical
            );
            // The sibling on the same Host submits under its own root
            // while the first closure still holds its receipt.
            let sibling = make(cache::CellResources::new(
                host.clone(),
                cache::CellLimits::new(1).unwrap(),
            ));
            let sibling_done = sibling.filesystem_completion();
            let mut sibling_build = Box::pin(sibling.build());
            assert!(futures::poll!(&mut sibling_build).is_pending());
            release.send(()).unwrap();
            if let Some(blocker) = blocker {
                blocker.await.unwrap();
            }
            tokio::time::timeout(TIMEOUT, done.wait())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(receipt_count(&done).await, 0);
            assert_eq!(entries.load(Ordering::SeqCst), 0);
            assert!(cleanup.lock().unwrap().is_empty());
            let returned = resources.try_logical_io().unwrap();
            assert_eq!(
                resources.try_logical_io().unwrap_err().kind(),
                cache::AdmissionKind::CellLogical
            );
            drop(returned);
            let sibling_proc = tokio::time::timeout(TIMEOUT, sibling_build)
                .await
                .unwrap()
                .unwrap();
            sibling_proc.run().await.unwrap();
            sibling_done.wait().await.unwrap();
            host_owner.shutdown().await.unwrap();
        }
    });
}
