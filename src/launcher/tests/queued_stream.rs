use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn queued_p3_stream_cancels_before_native_entry() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let local = tokio::task::LocalSet::new();
    rt.block_on(local.run_until(async {
        let (engine, _epochs) = cell::engine::runtime_engine().unwrap();
        let artifact = std::env::var_os("WW_NATIVE_P3_FIXTURE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("target/native-p3-fixture/wasm32-wasip3/release/native_p3_fixture.wasm")
            });
        let program = std::fs::read(&artifact)
            .unwrap_or_else(|error| panic!("read {}: {error}", artifact.display()));
        let component =
            Arc::new(cell::engine::compile_component(&engine.engine(), &program).unwrap());
        for mode in [
            "before-read",
            "before-write",
            "before-append",
            "queued-write",
            "queued-append",
            "queued-read",
        ] {
            tokio::time::timeout(
                Duration::from_secs(30),
                run_case(mode, &engine, component.clone()),
            )
            .await
            .expect(mode);
        }
    }));
}

async fn run_case(
    mode: &'static str,
    engine: &cell::engine::RuntimeEngine,
    component: Arc<wasmtime::component::Component>,
) {
    let (mut owner, process, dropped, _, observer) = lifecycle_loss_fixture();
    if let Some(old_rpc) = owner.rpc_task.take() {
        old_rpc.shutdown();
    }
    drop(owner.stderr_task.take());
    let resources =
        cache::CellResources::new(test_filesystem_host(), cache::CellLimits::new(1).unwrap());
    let filesystem = cell::FilesystemOwnership::try_new(resources.clone()).unwrap();
    let completion = filesystem.completion();
    let (mut ready, stdout) = io::duplex(128);
    let (stdin, mut go) = io::duplex(128);
    let (probe_tx, mut probe_rx) = tokio::sync::mpsc::unbounded_channel();
    let hook = Arc::new(move |event: cache::FsTestEvent| {
        if event.operation == cache::FilesystemOperation::ProcessCleanup
            && event.stage == cache::FsTestStage::CleanupStarted
        {
            if let Some(path) = event.path {
                let probe = path.join("probe.txt");
                if let Ok(file) = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(probe)
                {
                    let meta = file.metadata().unwrap();
                    let accessed = meta
                        .accessed()
                        .unwrap()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs();
                    probe_tx.send((file, meta.len(), accessed)).unwrap();
                }
            }
        }
    });
    let (builder, mut handles) = Builder::ordinary(
        Program::Precompiled(component),
        stdin,
        stdout,
        io::sink(),
        filesystem,
    );
    let mut builder = builder
        .with_args(vec!["probe".into(), mode.into()])
        .with_runtime_engine(engine.clone())
        .with_filesystem_test_hook(hook);
    let finalizer = builder.take_filesystem_finalizer().unwrap();
    let finalizer = tokio::task::spawn_local(finalizer.run());
    owner.proc = Some(builder.build().await.unwrap());
    owner.filesystem_completion = completion.clone();
    let (reader, writer) = handles.take_host_split().unwrap();
    let (rpc, _) =
        graft::build_child_membrane_rpc(reader, writer, owner.membrane.as_ref().unwrap().clone());
    owner.rpc_task = Some(rpc);
    let task = tokio::task::spawn_local(owner.run());
    let mut marker = [0];
    ready.read_exact(&mut marker).await.unwrap();
    assert_eq!(&marker, b"R");
    if mode.starts_with("before-") {
        assert!(resources.try_logical_io().is_err());
    } else {
        assert!(resources.try_logical_io().is_ok());
    }
    let (gate_tx, gate_rx) = oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let gate = tokio::task::spawn_blocking(move || {
        gate_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(30));
    });
    gate_rx.await.unwrap();
    if !mode.starts_with("before-") {
        go.write_all(b"G").await.unwrap();
        while resources.try_logical_io().is_ok() {
            tokio::task::yield_now().await;
        }
    }
    process.kill_request().send().promise.await.unwrap();
    while dropped.get() == 0 {
        tokio::task::yield_now().await;
    }
    let (probe, initial_len, initial_atime) =
        tokio::time::timeout(Duration::from_secs(30), probe_rx.recv())
            .await
            .expect("root cleanup remained blocked by withdrawn native work")
            .unwrap();
    assert_eq!(observer.wait().await.unwrap(), 137);
    task.await.unwrap();
    finalizer.await.unwrap().unwrap();
    assert!(resources.try_logical_io().is_ok());
    let dequeue_barrier = tokio::task::spawn_blocking(|| {});
    match mode {
        "before-read" | "queued-read" => assert_eq!((initial_len, initial_atime), (8, 1_000_000)),
        _ => assert_eq!(initial_len, 0),
    }
    release_tx.send(()).unwrap();
    gate.await.unwrap();
    dequeue_barrier.await.unwrap();
    let post = probe.metadata().unwrap();
    let post_atime = post
        .accessed()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(post.len(), initial_len, "{mode} entered after root cleanup");
    if mode.ends_with("read") {
        assert_eq!(
            post_atime, initial_atime,
            "{mode} entered after root cleanup"
        );
    }
    eprintln!(
        "{mode} cleaned before dequeue; len={initial_len}, atime={initial_atime}; post-dequeue state unchanged"
    );
}
