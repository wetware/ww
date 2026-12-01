use super::kubo::{receive_request, run_kubo_test, start_directory_cell};
use super::*;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

async fn send_response(stream: &mut TcpStream, body: &[u8], length: usize) {
    let header =
        format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n");
    stream.write_all(header.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
}

#[test]
fn native_p3_kill_cancels_only_its_file_download() {
    run_kubo_test("native-file-download", |engine, component| async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = test_filesystem_host();
        let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let shared = Arc::new(
            cache::PinsetCache::new(
                Arc::new(crate::deployment::RetainedPinner::new(client)),
                1024,
                Arc::clone(&host),
            )
            .await
            .unwrap(),
        );

        let resources =
            cache::CellResources::new(Arc::clone(&host), cache::CellLimits::new(1).unwrap());
        let fs_a = cell::FilesystemOwnership::try_new(Arc::clone(&resources)).unwrap();
        let completion_a = fs_a.completion();
        let (_staging, tree) = native_fixture_tree(&fs_a);
        let a = start_directory_cell(
            engine.clone(),
            Arc::clone(&component),
            Arc::clone(&tree),
            fs_a,
            cache::CacheMode::Shared(Arc::clone(&shared)),
        )
        .await;

        let cid = native_fixture_cid(11);
        let bytes = b"nested child";
        let size_reply = br#"{"Objects":[{"Links":[]}]}"#;
        let mut size = receive_request(&listener, &format!("ls?arg=%2Fipfs%2F{cid}")).await;
        send_response(&mut size, size_reply, size_reply.len()).await;
        let mut pin = receive_request(&listener, &format!("pin/add?arg={cid}")).await;
        send_response(&mut pin, b"", 0).await;

        let cat = format!("cat?arg=/ipfs/{cid}");
        let mut a_socket = receive_request(&listener, &cat).await;
        let (generation, _) = shared.test_generation(&cid).unwrap();
        let mut parts = std::fs::read_dir(generation.join("parts")).unwrap();
        let a_part = parts.next().unwrap().unwrap().path();
        assert!(parts.next().is_none());
        let prefix = &bytes[..6];
        send_response(&mut a_socket, prefix, bytes.len()).await;
        // Observe actual staged bytes before closing A. The peer holds the rest
        // of the body until all three consumers have reached terminal results.
        while tokio::fs::read(&a_part).await.unwrap() != prefix {
            tokio::task::yield_now().await;
        }

        let b = start_directory_cell(
            engine,
            component,
            tree,
            test_filesystem_ownership(),
            cache::CacheMode::Shared(Arc::clone(&shared)),
        )
        .await;
        let mut b_socket = receive_request(&listener, &cat).await;

        let host_staged = shared.staged_content(&cid).await.unwrap();
        let destination = host_staged.content_path("");
        let mut host_file = Box::pin(shared.materialize_staged(&host_staged, None));
        let host_request = receive_request(&listener, &cat);
        let mut host_socket = tokio::select! {
            socket = host_request => socket,
            result = &mut host_file => panic!("Host materialization finished before response: {result:?}"),
        };

        a.process.kill_request().send().promise.await.unwrap();
        let exit = a.process.wait_request().send().promise.await.unwrap();
        assert_eq!(exit.get().unwrap().get_exit_code(), 137);
        assert!(a.bootstrap_drops.get() > 0);
        assert_eq!(a.cleanup.state(), rpc::CleanupState::Cleaned(137));
        completion_a.wait().await.unwrap();
        assert!(resources.try_logical_io().is_ok());
        assert!(!a_part.exists());
        assert!(!destination.exists());

        let mut wait_b = Box::pin(b.process.wait_request().send().promise);
        assert!(futures::poll!(&mut wait_b).is_pending());
        assert!(futures::poll!(&mut host_file).is_pending());
        send_response(&mut b_socket, bytes, bytes.len()).await;
        assert_eq!(wait_b.await.unwrap().get().unwrap().get_exit_code(), 0);
        assert_eq!(b.cleanup.state(), rpc::CleanupState::Cleaned(0));
        assert!(futures::poll!(&mut host_file).is_pending());
        send_response(&mut host_socket, bytes, bytes.len()).await;
        assert_eq!(host_file.await.unwrap(), destination);
        assert_eq!(tokio::fs::read(destination).await.unwrap(), bytes);
        assert_eq!(
            std::fs::read_dir(generation.join("parts")).unwrap().count(),
            0
        );
        drop(a_socket);
    });
}
