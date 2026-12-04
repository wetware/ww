use super::kubo::{receive_request, run_kubo_test, start_directory_cell};
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy, PartialEq)]
enum Schedule {
    Withdraw,
    HostJoins,
    SiblingJoins,
    Submitted { success: bool },
}

async fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    stream
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
}

async fn shared_pin_case(
    engine: cell::engine::RuntimeEngine,
    component: Arc<wasmtime::component::Component>,
    schedule: Schedule,
) {
    // The sibling opens its image directory before joining the pin ensure.
    let backend_slots = if schedule == Schedule::SiblingJoins {
        3
    } else {
        2
    };
    let (_owner, host) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::new(32, backend_slots, 32).unwrap(),
    )
    .unwrap();
    let resources =
        cache::CellResources::new(Arc::clone(&host), cache::CellLimits::new(1).unwrap());
    let fs = cell::FilesystemOwnership::try_new(Arc::clone(&resources)).unwrap();
    let completion = fs.completion();
    let (_staging, tree, _unused) = native_filesystem_fixture(&fs).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    // Exercise the pin-owning backend, including rollback after a failed pin.
    let pinner = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
    let shared = Arc::new(
        cache::PinsetCache::new(Arc::new(pinner), 100_000, Arc::clone(&host))
            .await
            .unwrap(),
    );
    let a = start_directory_cell(
        engine.clone(),
        Arc::clone(&component),
        Arc::clone(&tree),
        fs,
        cache::CacheMode::Shared(Arc::clone(&shared)),
    )
    .await;
    let cid = native_fixture_cid(11);
    let ls = format!("ls?arg=%2Fipfs%2F{cid}");
    let size_body = format!(
        r#"{{"Objects":[{{"Links":[{{"Name":"size","Hash":"{cid}","Type":2,"Size":12}}]}}]}}"#
    );
    let pin = format!("pin/add?arg={cid}");
    let mut size_socket = receive_request(&listener, &ls).await;
    let mut host_waiter = Box::pin(shared.ensure(&cid));
    let sibling = match schedule {
        Schedule::HostJoins => {
            assert!(futures::poll!(&mut host_waiter).is_pending());
            None
        }
        Schedule::SiblingJoins => Some(
            start_directory_cell(
                engine,
                component,
                tree,
                cell::FilesystemOwnership::try_new(cache::CellResources::new(
                    Arc::clone(&host),
                    cache::CellLimits::default(),
                ))
                .unwrap(),
                cache::CacheMode::Shared(Arc::clone(&shared)),
            )
            .await,
        ),
        _ => None,
    };
    if sibling.is_some() || schedule == Schedule::HostJoins {
        while shared.test_ensure_consumers(&cid) != 2 {
            tokio::task::yield_now().await;
        }
    }

    let mut submitted = None;
    if matches!(schedule, Schedule::Submitted { .. }) {
        respond(&mut size_socket, "200 OK", &size_body).await;
        submitted = Some(receive_request(&listener, &pin).await);
    }
    a.process.kill_request().send().promise.await.unwrap();
    while a.bootstrap_drops.get() == 0
        || operation_snapshot(&completion).await.root_admission_open()
    {
        tokio::task::yield_now().await;
    }
    let mut wait = Box::pin(a.process.wait_request().send().promise);
    match schedule {
        Schedule::Withdraw => {
            // Terminal cleanup while the size reply is still withheld establishes
            // that withdrawal disposed the original HTTP request.
            assert_eq!(size_socket.read(&mut [0]).await.unwrap(), 0);
            assert_eq!(
                wait.as_mut().await.unwrap().get().unwrap().get_exit_code(),
                137
            );
            assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
            assert!(!shared.probably_cached(&cid));
            // The first request after a new ensure must be a fresh size lookup.
            assert!(futures::poll!(&mut host_waiter).is_pending());
            respond(
                &mut receive_request(&listener, &ls).await,
                "200 OK",
                &size_body,
            )
            .await;
            respond(&mut receive_request(&listener, &pin).await, "200 OK", "{}").await;
            host_waiter.await.unwrap();
        }
        Schedule::HostJoins | Schedule::SiblingJoins => {
            respond(&mut size_socket, "200 OK", &size_body).await;
            respond(&mut receive_request(&listener, &pin).await, "200 OK", "{}").await;
            if let Some(b) = sibling {
                drop(host_waiter);
                assert_eq!(
                    b.process
                        .wait_request()
                        .send()
                        .promise
                        .await
                        .unwrap()
                        .get()
                        .unwrap()
                        .get_exit_code(),
                    0
                );
            } else {
                host_waiter.await.unwrap();
            }
            assert_eq!(wait.await.unwrap().get().unwrap().get_exit_code(), 137);
        }
        Schedule::Submitted { success } => {
            drop(host_waiter);
            assert_eq!(
                host.try_foreground().unwrap_err().kind(),
                cache::AdmissionKind::ForegroundProducer
            );
            assert!(operation_snapshot(&completion).await.outstanding_work() > 0);
            assert_eq!(a.cleanup.state(), rpc::CleanupState::Running);
            assert!(futures::poll!(&mut wait).is_pending());
            respond(
                submitted.as_mut().unwrap(),
                if success { "200 OK" } else { "500 Error" },
                "{}",
            )
            .await;
            if !success {
                let mut rollback = receive_request(&listener, &format!("pin/rm?arg={cid}")).await;
                respond(&mut rollback, "200 OK", "{}").await;
            }
            assert_eq!(wait.await.unwrap().get().unwrap().get_exit_code(), 137);
            assert_eq!(shared.probably_cached(&cid), success);
        }
    }
    assert_eq!(a.cleanup.state(), rpc::CleanupState::Cleaned(137));
    assert!(resources.try_logical_io().is_ok());
    assert!(host.try_foreground().is_ok());
    let cache_completion = shared.completion();
    drop(shared);
    if schedule != (Schedule::Submitted { success: false }) {
        let mut cleanup = receive_request(&listener, &format!("pin/rm?arg={cid}")).await;
        respond(&mut cleanup, "200 OK", "{}").await;
    }
    cache_completion.wait().await.unwrap();
    // Each accepted socket above carries one HTTP request (Connection: close).
    // All participating processes and Host waiters have now reached terminal.
    assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
}

#[test]
fn native_p3_shared_pin_ownership() {
    run_kubo_test("shared pin", |engine, component| async move {
        for schedule in [
            Schedule::Withdraw,
            Schedule::HostJoins,
            Schedule::SiblingJoins,
            Schedule::Submitted { success: true },
            Schedule::Submitted { success: false },
        ] {
            shared_pin_case(engine.clone(), Arc::clone(&component), schedule).await;
        }
    });
}
