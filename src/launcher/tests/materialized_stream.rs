use super::*;
use std::fs::{File, FileTimes};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::SystemTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Schedule {
    CloseFirst,
    EnteredRead,
    EnteredError,
}

// A callback consumes its gate before waiting, so Store teardown can call the
// same owner while the blocking worker is still settling its result.
struct WorkerGate {
    hit: oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

impl WorkerGate {
    fn new() -> (Self, oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (hit, reached) = oneshot::channel();
        let (release, resume) = mpsc::channel();
        (Self { hit, resume }, reached, release)
    }

    fn wait(self) {
        self.hit.send(()).unwrap();
        self.resume.recv_timeout(DEADLINE).unwrap();
    }
}

#[test]
fn materialized_descriptor_orders_native_read_against_origin_close() {
    // All guest native reads use this blocking pool. Two workers let a sibling
    // finish while the initiating read is held in settlement.
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async {
        let (engine, _epochs) = cell::engine::runtime_engine().unwrap();
        let component = native_kernel_fixture_component(&engine);
        for order in [
            Schedule::CloseFirst,
            Schedule::EnteredRead,
            Schedule::EnteredError,
        ] {
            tokio::time::timeout(DEADLINE, run_case(&engine, component.clone(), order))
                .await
                .unwrap_or_else(|_| panic!("materialized read timed out: {order:?}"));
        }
    });
}

async fn run_case(
    engine: &cell::engine::RuntimeEngine,
    component: Arc<wasmtime::component::Component>,
    order: Schedule,
) {
    let (host_owner, host) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::new(16, 3, 10).unwrap(),
    )
    .unwrap();
    let resources = cache::CellResources::new(host.clone(), cache::CellLimits::new(1).unwrap());
    let fs = cell::FilesystemOwnership::try_new(resources.clone()).unwrap();
    let origin = fs.test_scope().clone();
    let completion = fs.completion();
    let cid = NATIVE_FIXTURE_CID.parse().unwrap();
    let shared = Arc::new(
        cache::PinsetCache::new(
            Arc::new(NativeFixturePinner {
                contents: HashMap::from([
                    (cid, b"lazy image bytes".to_vec()),
                    (native_fixture_cid(11), b"nested child".to_vec()),
                ]),
                fetch_gate: None,
            }),
            16,
            host.clone(),
        )
        .await
        .unwrap(),
    );

    let (_staging, tree) = native_fixture_tree(&fs);
    let (_epoch, rx) = tokio::sync::watch::channel(authority::Epoch {
        seq: 1,
        head: vec![],
        root: None,
    });
    let readiness = Arc::new(authority::KernelReadyGate::new(rx));
    readiness.bind_generation(1);
    let (mut ready, stdout) = io::duplex(128);
    let (stdin, mut go) = io::duplex(128);
    let (builder, mut handles) = Builder::kernel(
        Program::Precompiled(component.clone()),
        stdin,
        stdout,
        io::sink(),
        tree,
        readiness,
        fs,
    );
    let mode = if order == Schedule::EnteredError {
        "materialized-read-error"
    } else {
        "materialized-read"
    };
    let mut builder = builder
        .with_args(vec!["fixture".into(), mode.into()])
        .with_runtime_engine(engine.clone())
        .with_cache(cache::CacheMode::Shared(shared.clone()));
    let finalizer = builder.take_filesystem_finalizer().unwrap();
    let (mut owner, process, dropped, _, observer) = lifecycle_loss_fixture();
    owner.rpc_task.take().unwrap().shutdown();
    owner.filesystem_completion = completion.clone();
    owner.proc = Some(builder.build().await.unwrap());
    let (reader, writer) = handles.take_host_split().unwrap();
    let (rpc, _) =
        graft::build_child_membrane_rpc(reader, writer, owner.membrane.as_ref().unwrap().clone());
    owner.rpc_task = Some(rpc);
    let lifecycle = tokio::task::spawn_local(owner.run());
    assert_eq!(ready.read_u8().await.unwrap(), b'R');
    let (generation, retirement) = shared.test_generation(&cid).unwrap();
    let file = File::open(generation.join("content/root")).unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    file.set_times(FileTimes::new().set_accessed(old)).unwrap();

    let entered = Arc::new(AtomicUsize::new(0));
    let entry_count = entered.clone();
    let denied = Arc::new(AtomicUsize::new(0));
    let denied_count = denied.clone();
    let (settle_gate, reached_settle, resume_settle) = WorkerGate::new();
    let (failure_gate, reached_failure, resume_failure) = WorkerGate::new();
    let settle_gate = Mutex::new(Some(settle_gate));
    let failure_gate = Mutex::new(Some(failure_gate));
    let finalizer = Arc::new(Mutex::new(Some(finalizer)));
    let close_on_entry = Arc::downgrade(&finalizer);
    origin.set_test_hook(Arc::new(move |event| {
        if event.operation != cache::FilesystemOperation::DescriptorOpen {
            return;
        }
        match event.stage {
            cache::FsTestStage::NativeEntryDenied => {
                denied_count.fetch_add(1, Ordering::SeqCst);
            }
            cache::FsTestStage::NativeEntered => {
                entry_count.fetch_add(1, Ordering::SeqCst);
                // Admission won the lifecycle lock. Close before the worker
                // calls read_at, without blocking under Wasmtime's state lock.
                drop(close_on_entry.upgrade().unwrap().lock().unwrap().take());
            }
            cache::FsTestStage::StreamOwnerCheck if entry_count.load(Ordering::SeqCst) != 0 => {
                let gate = settle_gate.lock().unwrap().take();
                if let Some(gate) = gate {
                    gate.wait();
                }
            }
            cache::FsTestStage::AbandonedErrorRecorded => {
                let gate = failure_gate.lock().unwrap().take().unwrap();
                gate.wait();
            }
            _ => {}
        }
    }));

    let mut blockers = Vec::new();
    if order == Schedule::CloseFirst {
        for _ in 0..2 {
            let (gate, hit, resume) = WorkerGate::new();
            let worker = tokio::task::spawn_blocking(|| gate.wait());
            hit.await.unwrap();
            blockers.push((worker, resume));
        }
    }
    go.write_all(b"G").await.unwrap();
    if order == Schedule::CloseFirst {
        while resources.try_logical_io().is_ok() {
            tokio::task::yield_now().await;
        }
        // Keep the Store and stream alive. Its destructor cannot withdraw this
        // read; the dequeuing native worker must check the materialized owner.
        drop(finalizer.lock().unwrap().take());
        assert_eq!(dropped.get(), 0);
        for (worker, resume) in blockers {
            resume.send(()).unwrap();
            worker.await.unwrap();
        }
        assert_eq!(observer.wait().await.unwrap(), 1);
        assert_eq!(denied.load(Ordering::SeqCst), 1);
        assert_eq!(entered.load(Ordering::SeqCst), 0);
        assert_eq!(file.metadata().unwrap().accessed().unwrap(), old);
        assert!(resources.try_logical_io().is_ok());
    } else {
        reached_settle.await.unwrap();
        assert_eq!(entered.load(Ordering::SeqCst), 1);
        assert!(origin.cancellation().is_cancelled());
        process.kill_request().send().promise.await.unwrap();
        while dropped.get() == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(observer.state(), rpc::CleanupState::Running);
        assert_eq!(
            resources.try_logical_io().unwrap_err().kind(),
            cache::AdmissionKind::CellLogical
        );
        let spare = host.try_foreground().unwrap();
        assert_eq!(
            host.try_foreground().unwrap_err().kind(),
            cache::AdmissionKind::ForegroundProducer
        );
        drop(spare);
        if order == Schedule::EnteredRead {
            assert_ne!(file.metadata().unwrap().accessed().unwrap(), old);
        }
    }

    // Reading another CID through this cache evicts the original from the
    // 16-byte ARC. The independent Cell validates its own materialized bytes.
    let sibling_fs = cell::FilesystemOwnership::try_new(cache::CellResources::new(
        host.clone(),
        cache::CellLimits::default(),
    ))
    .unwrap();
    let (_sibling_staging, sibling_tree) = native_fixture_tree(&sibling_fs);
    let sibling = super::kubo::start_directory_cell(
        engine.clone(),
        component,
        sibling_tree,
        sibling_fs,
        cache::CacheMode::Shared(shared.clone()),
    )
    .await;
    assert_eq!(sibling.cleanup.wait().await.unwrap(), 0);

    if order != Schedule::CloseFirst {
        assert!(generation.exists());
        assert!(futures::poll!(Box::pin(retirement.wait())).is_pending());
        assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
        resume_settle.send(()).unwrap();
    }
    if order == Schedule::EnteredError {
        reached_failure.await.unwrap();
        let snapshot = operation_snapshot(&completion).await;
        assert!(snapshot.failure_recorded());
        assert!(snapshot.outstanding_work() > 0);
        assert!(resources.try_logical_io().is_err());
        assert!(generation.exists());
        assert!(futures::poll!(Box::pin(completion.wait())).is_pending());
        resume_failure.send(()).unwrap();
        let error = completion.wait().await.unwrap_err();
        assert!(error
            .to_string()
            .contains("native filesystem stream failed"));
        assert!(observer.wait().await.is_err());
    } else {
        completion.wait().await.unwrap();
        if order == Schedule::EnteredRead {
            assert_eq!(observer.wait().await.unwrap(), 137);
        }
    }
    lifecycle.await.unwrap();
    retirement.wait().await.unwrap();
    assert!(!generation.exists());
    assert!(resources.try_logical_io().is_ok());
    drop(finalizer);
    drop(shared);
    host_owner.shutdown().await.unwrap();
}
