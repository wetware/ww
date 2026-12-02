use super::kubo::{receive_request, run_kubo_test, start_directory_cell};
use super::*;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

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
    let (staging, _, cache_a) = native_filesystem_fixture(&filesystem).await;
    let cid = native_fixture_cid(if cold_root { 1 } else { 2 });
    let listing_path = staging.path().join(format!("{cid}.unixfs-block"));
    let (tree_root, tree_owner, tree_finalizer, _) = host.try_filesystem_scope().unwrap();
    let body_pending = Arc::new(tokio::sync::Notify::new());
    let tree = Arc::new(cell::vfs::CidTree::new(
        native_fixture_cid(1),
        ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()))
            .with_block_body_pending(Arc::clone(&body_pending)),
        staging.path().to_owned(),
        Arc::clone(&host),
        tree_root,
    ));

    if !cold_root {
        tree.pre_warm(&tree.root_cid()).await.unwrap();
    }
    let body = std::fs::read(&listing_path).unwrap();
    std::fs::remove_file(&listing_path).unwrap();

    // The block request future has been destroyed at this checkpoint, but its retained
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
    let listing_request = format!("block/get?arg={cid}");
    let mut a_socket = receive_request(&listener, &listing_request).await;
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend(body);
    // Withhold all headers on traversal, and only the final byte on descriptor open.
    let split = if cold_root { 0 } else { response.len() - 1 };
    a_socket.write_all(&response[..split]).await.unwrap();

    if !cold_root {
        body_pending.notified().await;
    }

    let fs_b = test_filesystem_ownership();
    let cache_b = native_fixture_cache(&fs_b).await;
    let b = start_directory_cell(engine, component, Arc::clone(&tree), fs_b, cache_b).await;
    let mut b_socket = receive_request(&listener, &listing_request).await;
    let warm_tree = Arc::clone(&tree);
    let mut prewarm = tokio::task::spawn_local(async move { warm_tree.pre_warm(&cid).await });
    let mut host_socket = receive_request(&listener, &listing_request).await;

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
    let _ = a_socket.write_all(&response[split..]).await;
    assert!(!listing_path.exists());
    assert!(!staging
        .path()
        .join(format!("dir-{}", native_fixture_cid(2)))
        .exists());

    let mut wait_b = Box::pin(b.process.wait_request().send().promise);
    assert!(futures::poll!(&mut wait_b).is_pending());
    assert!(futures::poll!(&mut prewarm).is_pending());
    b_socket.write_all(&response).await.unwrap();
    let child_request = format!("block/get?arg={}", native_fixture_cid(11));
    let mut file_socket = receive_request(&listener, &child_request).await;
    file_socket
        .write_all(
            b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 12\r\n\r\nnested child",
        )
        .await
        .unwrap();
    assert_eq!(wait_b.await.unwrap().get().unwrap().get_exit_code(), 0);
    assert_eq!(b.cleanup.state(), rpc::CleanupState::Cleaned(0));
    assert!(futures::poll!(&mut prewarm).is_pending());
    host_socket.write_all(&response).await.unwrap();
    prewarm.await.unwrap().unwrap();
    assert!(listing_path.is_file());
    drop(tree_owner);
    tree_finalizer.run().await.unwrap();
}

#[test]
fn native_p3_kill_cancels_cold_traversal_listing() {
    run_kubo_test("native-directory-listing", |engine, component| {
        exercise_listing_cancellation(engine, component, true)
    });
}

#[test]
fn native_p3_kill_cancels_directory_descriptor_listing() {
    run_kubo_test("native-directory-listing", |engine, component| {
        exercise_listing_cancellation(engine, component, false)
    });
}
