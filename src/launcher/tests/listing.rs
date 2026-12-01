use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct ListingCell {
    process: system_capnp::process::Client,
    bootstrap_drops: Rc<Cell<u32>>,
    cleanup: rpc::CleanupObserver,
}

async fn start_directory_cell(
    engine: cell::engine::RuntimeEngine,
    component: Arc<wasmtime::component::Component>,
    tree: Arc<cell::vfs::CidTree>,
    filesystem: cell::FilesystemOwnership,
    cache: cache::CacheMode,
) -> ListingCell {
    let (mut lifecycle, process, bootstrap_drops, _, cleanup) = lifecycle_loss_fixture();
    lifecycle.rpc_task.take().unwrap().shutdown();
    let (_epoch, rx) = tokio::sync::watch::channel(authority::Epoch {
        seq: 1,
        head: Vec::new(),
        root: None,
    });
    let readiness = Arc::new(authority::KernelReadyGate::new(rx));
    readiness.bind_generation(1);
    let (builder, mut handles) = Builder::kernel(
        Program::Precompiled(component),
        io::empty(),
        io::sink(),
        io::sink(),
        tree,
        readiness,
        filesystem,
    );
    let mut builder = builder
        .with_runtime_engine(engine)
        .with_args(vec!["native-p3-fixture".into(), "directory".into()])
        .with_cache(cache);
    lifecycle.filesystem_completion = builder.filesystem_completion();
    let finalizer = builder.take_filesystem_finalizer().unwrap();
    tokio::task::spawn_local(rpc::local_tasks::track(finalizer.run()));
    lifecycle.proc = Some(builder.build().await.unwrap());
    let (reader, writer) = handles.take_host_split().unwrap();
    let (rpc, _) = graft::build_child_membrane_rpc(
        reader,
        writer,
        lifecycle.membrane.as_ref().unwrap().clone(),
    );
    lifecycle.rpc_task = Some(rpc);
    tokio::task::spawn_local(lifecycle.run());
    ListingCell {
        process,
        bootstrap_drops,
        cleanup,
    }
}

async fn receive_listing(listener: &TcpListener, cid: cid::Cid) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    while !request.windows(4).any(|s| s == b"\r\n\r\n") {
        assert!(stream.read_buf(&mut request).await.unwrap() > 0);
    }
    let request = String::from_utf8(request).unwrap();
    assert_eq!(
        request.lines().next().unwrap(),
        format!("POST /api/v0/ls?arg=%2Fipfs%2F{cid} HTTP/1.1")
    );
    stream
}

async fn exercise_listing_cancellation(
    engine: cell::engine::RuntimeEngine,
    component: Arc<wasmtime::component::Component>,
    cold_root: bool,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = test_filesystem_host();
    let resources =
        cache::CellResources::new(Arc::clone(&host), cache::CellLimits::new(1).unwrap());
    let filesystem = cell::FilesystemOwnership::try_new(Arc::clone(&resources)).unwrap();
    let completion = filesystem.completion();
    let (staging, _, cache_a) = native_filesystem_fixture(&filesystem, None).await;
    let cid = native_fixture_cid(if cold_root { 1 } else { 2 });
    let listing_path = staging.path().join(format!("{cid}.dirlist.json"));
    std::fs::remove_file(&listing_path).unwrap();
    let (tree_root, tree_owner, tree_finalizer, _) = host.try_filesystem_scope().unwrap();
    let body_pending = Arc::new(tokio::sync::Notify::new());
    let tree = Arc::new(cell::vfs::CidTree::new(
        native_fixture_cid(1),
        ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()))
            .with_listing_body_pending(Arc::clone(&body_pending)),
        staging.path().to_owned(),
        Arc::clone(&host),
        tree_root,
    ));

    // The local ls future has been destroyed at this checkpoint, but its retained
    // producer has not yet returned. Hold the producer to observe receipt order.
    let (disposed_tx, disposed_rx) = oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(Some((disposed_tx, release_rx)));
    filesystem
        .test_scope()
        .set_test_hook(Arc::new(move |event| {
            if event.operation == cache::FilesystemOperation::ListingRead
                && event.stage == cache::FsTestStage::Completed
            {
                let (disposed, release) = gate.lock().unwrap().take().unwrap();
                disposed.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        }));
    let a = start_directory_cell(
        engine.clone(),
        Arc::clone(&component),
        Arc::clone(&tree),
        filesystem,
        cache_a,
    )
    .await;
    let mut a_socket = receive_listing(&listener, cid).await;
    let (name, target, kind, size) = if cold_root {
        ("nested", native_fixture_cid(2), 1, 0)
    } else {
        ("child", native_fixture_cid(11), 2, 12)
    };
    let body = format!(
        r#"{{"Objects":[{{"Links":[{{"Name":"{name}","Hash":"{target}","Type":{kind},"Size":{size}}}]}}]}}"#
    );
    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len());
    // Withhold all headers on traversal, and only the final byte on descriptor open.
    let split = if cold_root { 0 } else { response.len() - 1 };
    a_socket
        .write_all(&response.as_bytes()[..split])
        .await
        .unwrap();

    if !cold_root {
        body_pending.notified().await;
    }

    let fs_b = test_filesystem_ownership();
    let cache_b = native_fixture_cache(&fs_b, None).await;
    let b = start_directory_cell(engine, component, Arc::clone(&tree), fs_b, cache_b).await;
    let mut b_socket = receive_listing(&listener, cid).await;
    let warm_tree = Arc::clone(&tree);
    let mut prewarm = tokio::task::spawn_local(async move { warm_tree.pre_warm(&cid).await });
    let mut host_socket = receive_listing(&listener, cid).await;

    a.process.kill_request().send().promise.await.unwrap();
    disposed_rx.await.unwrap();
    while a.bootstrap_drops.get() == 0 {
        tokio::task::yield_now().await;
    }
    let held = operation_snapshot(&completion).await;
    assert!(!held.root_admission_open());
    assert!(held.outstanding_work() > 0);
    assert_eq!(held.cleanup(), cache::FsCleanupState::Pending);
    assert_eq!(a.cleanup.state(), rpc::CleanupState::Running);
    assert_eq!(
        resources.try_logical_io().unwrap_err().kind(),
        cache::AdmissionKind::CellLogical
    );
    let mut wait_a = Box::pin(a.process.wait_request().send().promise);
    assert!(futures::poll!(&mut wait_a).is_pending());
    release_tx.send(()).unwrap();
    assert_eq!(wait_a.await.unwrap().get().unwrap().get_exit_code(), 137);
    assert_eq!(a.cleanup.state(), rpc::CleanupState::Cleaned(137));
    assert!(resources.try_logical_io().is_ok());
    // A late peer write can succeed in the kernel or report a closed socket.
    let _ = a_socket.write_all(&response.as_bytes()[split..]).await;
    assert!(!listing_path.exists());
    assert!(!staging
        .path()
        .join(format!("dir-{}", native_fixture_cid(2)))
        .exists());

    let mut wait_b = Box::pin(b.process.wait_request().send().promise);
    assert!(futures::poll!(&mut wait_b).is_pending());
    assert!(futures::poll!(&mut prewarm).is_pending());
    b_socket.write_all(response.as_bytes()).await.unwrap();
    assert_eq!(wait_b.await.unwrap().get().unwrap().get_exit_code(), 0);
    assert_eq!(b.cleanup.state(), rpc::CleanupState::Cleaned(0));
    assert!(futures::poll!(&mut prewarm).is_pending());
    host_socket.write_all(response.as_bytes()).await.unwrap();
    prewarm.await.unwrap().unwrap();
    assert!(listing_path.is_file());
    drop(tree_owner);
    tree_finalizer.run().await.unwrap();
}

fn run_listing_cancellation(cold_root: bool) {
    let (_shutdown, rx) = tokio::sync::watch::channel(());
    let pool = crate::services::ExecutorPool::new(1, rx, test_filesystem_host());
    let engine = pool.runtime_engine();
    let component = native_kernel_fixture_component(&engine);
    let (result, rx) = oneshot::channel();
    assert!(pool
        .spawn(crate::services::SpawnRequest {
            name: "native-directory-listing".into(),
            result_tx: Some(result),
            factory: Box::new(move |_| Box::pin(async move {
                tokio::time::timeout(
                    Duration::from_secs(30),
                    exercise_listing_cancellation(engine, component, cold_root),
                )
                .await
                .expect("listing cancellation deadline");
            })),
        })
        .is_ok());
    assert_eq!(rx.blocking_recv().unwrap().unwrap(), 0);
}

#[test]
fn native_p3_kill_cancels_cold_traversal_listing() {
    run_listing_cancellation(true);
}

#[test]
fn native_p3_kill_cancels_directory_descriptor_listing() {
    run_listing_cancellation(false);
}
