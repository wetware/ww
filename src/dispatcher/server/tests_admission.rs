use super::*;
use authority::{system_capnp, Epoch, EpochGuard};
use bytes::Bytes;
use capnp::capability::Promise;
use futures::{stream, StreamExt};
use rpc::{ByteStreamImpl, CleanupPublisher, ProcessImpl, StreamMode, TerminationHandle};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct ChildControl {
    complete_spawn: oneshot::Sender<()>,
    cleanup: CleanupPublisher,
    kill: watch::Receiver<bool>,
}

#[derive(Default)]
struct TestExecutor {
    spawns: Cell<usize>,
    first_child: RefCell<Option<oneshot::Sender<ChildControl>>>,
}

#[allow(refining_impl_trait)]
impl system_capnp::executor::Server for TestExecutor {
    fn executable_cid(
        self: Rc<Self>,
        _params: system_capnp::executor::ExecutableCidParams,
        mut results: system_capnp::executor::ExecutableCidResults,
    ) -> Promise<(), capnp::Error> {
        results.get().set_cid(
            &"bafkr4if3s6yv23hd3hgfvftj2g2uwdrqazv53p36p5lqyy7n77d5t5p54a"
                .parse::<cid::Cid>()
                .unwrap()
                .to_bytes(),
        );
        Promise::ok(())
    }

    fn spawn(
        self: Rc<Self>,
        _params: system_capnp::executor::SpawnParams,
        mut results: system_capnp::executor::SpawnResults,
    ) -> Promise<(), capnp::Error> {
        self.spawns.set(self.spawns.get() + 1);
        let (cleanup, observer) = rpc::cleanup_channel();
        let (kill_tx, kill) = watch::channel(false);
        let spawn_gate = if let Some(tx) = self.first_child.take() {
            let (complete_spawn, gate) = oneshot::channel();
            assert!(tx
                .send(ChildControl {
                    complete_spawn,
                    cleanup,
                    kill
                })
                .is_ok());
            Some(gate)
        } else {
            cleanup.cleaned(0);
            None
        };

        let (stdin, mut stdin_peer) = tokio::io::duplex(16);
        let (stdout, mut writer) = tokio::io::duplex(64);
        let stdin = capnp_rpc::new_client(ByteStreamImpl::new(stdin, StreamMode::WriteOnly));
        let stdout: system_capnp::byte_stream::Client =
            capnp_rpc::new_client(ByteStreamImpl::new(stdout, StreamMode::ReadOnly));
        results
            .get()
            .set_process(capnp_rpc::new_client(ProcessImpl::new(
                stdin,
                stdout.clone(),
                stdout,
                observer,
                TerminationHandle::new(kill_tx),
            )));
        tokio::task::spawn_local(async move {
            let mut output = b"Content-Type: text/plain\r\n\r\n".to_vec();
            stdin_peer.read_to_end(&mut output).await.unwrap();
            // The caller can cancel after spawn and close the output peer.
            let _ = writer.write_all(&output).await;
        });
        Promise::from_future(async move {
            if let Some(gate) = spawn_gate {
                gate.await.unwrap();
            }
            Ok(())
        })
    }
}

fn epoch(seq: u64) -> Epoch {
    Epoch {
        seq,
        head: Vec::new(),
        root: None,
    }
}

async fn install(
    registry: &RouteRegistry,
    executor: &Rc<TestExecutor>,
    epoch_rx: watch::Receiver<Epoch>,
) {
    let seq = epoch_rx.borrow().seq;
    let membrane = authority::membrane_client(epoch_rx.clone(), b"test-peer");
    let listener: system_capnp::http_listener::Client =
        capnp_rpc::new_client(rpc::http_listener::HttpListenerImpl::new(
            EpochGuard {
                issued_seq: seq,
                receiver: epoch_rx,
            },
            registry.clone(),
        ));
    let mut listen = listener.listen_request();
    listen.get().set_prefix("/test");
    listen.get().set_membrane(membrane);
    listen
        .get()
        .set_executor(rpc::wasm_executor_from_rc(executor.clone()));
    listen.send().promise.await.unwrap();
}

fn request(body: Body, length: Option<usize>) -> Request<Body> {
    let mut builder = Request::builder().method("POST").uri("/test");
    if let Some(length) = length {
        builder = builder.header("content-length", length);
    }
    builder.body(body).unwrap()
}

fn unpolled_body() -> Body {
    Body::from_stream(stream::poll_fn(
        |_| -> std::task::Poll<Option<std::io::Result<Bytes>>> {
            panic!("refused request body was polled")
        },
    ))
}

async fn assert_success(state: WagiState) {
    let body = Body::from_stream(stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(b"da")),
        Ok(Bytes::from_static(b"ta")),
    ]));
    let response = handle_request(State(state), request(body, None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 4).await.unwrap(),
        "data"
    );
}

#[tokio::test]
async fn aggregate_body_admission_refuses_before_poll_or_spawn() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = new_registry();
            let state = WagiState::new(registry.clone(), 2, 4, 4);
            let (_epoch_tx, epoch_rx) = watch::channel(epoch(1));
            let executor = Rc::new(TestExecutor::default());
            install(&registry, &executor, epoch_rx).await;

            let (spawned_tx, spawned_rx) = oneshot::channel();
            executor.first_child.replace(Some(spawned_tx));
            let partial = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"abc"))])
                .chain(stream::pending());
            let upload = tokio::task::spawn_local(handle_request(
                State(state.clone()),
                request(Body::from_stream(partial), Some(4)),
            ));
            let child = spawned_rx.await.unwrap();
            child.complete_spawn.send(()).unwrap();

            for length in [Some(1), None] {
                let response =
                    handle_request(State(state.clone()), request(unpolled_body(), length)).await;
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            }
            assert_eq!(executor.spawns.get(), 1);
            upload.abort();
            assert!(upload.await.unwrap_err().is_cancelled());
            child.cleanup.cleaned(0);
            wait_for_slot(&state).await;
            assert_success(state).await;
            assert_eq!(executor.spawns.get(), 2);
        })
        .await;
}

async fn wait_for_slot(state: &WagiState) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while state.work.active() != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("Process.wait must release the work slot after cleanup");
}

async fn exercise_child_cleanup(expire_route: bool) {
    let registry = new_registry();
    let state = WagiState::new(registry.clone(), 1, 8, 4);
    let (epoch_tx, epoch_rx) = watch::channel(epoch(1));
    let executor = Rc::new(TestExecutor::default());
    let (spawned_tx, spawned_rx) = oneshot::channel();
    executor.first_child.replace(Some(spawned_tx));
    install(&registry, &executor, epoch_rx.clone()).await;
    let first = tokio::task::spawn_local(handle_request(
        State(state.clone()),
        request(Body::empty(), None),
    ));
    let mut child = spawned_rx.await.unwrap();
    if expire_route {
        child.complete_spawn.send(()).unwrap();
        epoch_tx.send_replace(epoch(2));
        let response = first.await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        install(&registry, &executor, epoch_rx).await;
    } else {
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let response = handle_request(State(state.clone()), request(unpolled_body(), None)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        child.complete_spawn.send(()).unwrap();
    }
    child
        .kill
        .wait_for(|requested| *requested)
        .await
        .expect("termination requested");
    let response = handle_request(State(state.clone()), request(unpolled_body(), None)).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(executor.spawns.get(), 1);

    child.cleanup.cleaned(0);
    // The local dispatch task must observe Process.wait before admission recovers.
    wait_for_slot(&state).await;
    assert_success(state).await;
    assert_eq!(executor.spawns.get(), 2);
}

#[tokio::test]
async fn disconnect_holds_work_slot_until_child_cleanup() {
    tokio::task::LocalSet::new()
        .run_until(tokio::time::timeout(
            Duration::from_secs(3),
            exercise_child_cleanup(false),
        ))
        .await
        .expect("cleanup must finish");
}

#[tokio::test]
async fn expired_route_holds_work_slot_until_child_cleanup() {
    tokio::task::LocalSet::new()
        .run_until(tokio::time::timeout(
            Duration::from_secs(3),
            exercise_child_cleanup(true),
        ))
        .await
        .expect("cleanup must finish");
}

#[tokio::test]
async fn route_expiry_before_dispatch_releases_incomplete_upload() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = new_registry();
            let state = WagiState::new(registry.clone(), 1, 4, 4);
            let (epoch_tx, epoch_rx) = watch::channel(epoch(1));
            let executor = Rc::new(TestExecutor::default());
            install(&registry, &executor, epoch_rx.clone()).await;
            let body = Body::from_stream(stream::pending::<std::io::Result<Bytes>>());
            let mut upload = Box::pin(handle_request(State(state.clone()), request(body, None)));
            assert!(futures::poll!(&mut upload).is_pending());

            epoch_tx.send_replace(epoch(2));
            let response = tokio::time::timeout(Duration::from_secs(3), upload)
                .await
                .expect("route expiry must release admission during body collection");
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(executor.spawns.get(), 0);

            install(&registry, &executor, epoch_rx).await;
            assert_success(state).await;
            assert_eq!(executor.spawns.get(), 1);
        })
        .await;
}

#[tokio::test]
async fn oversized_declared_length_returns_413_before_poll_or_spawn() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = new_registry();
            let state = WagiState::new(registry.clone(), 1, 4, 4);
            let (_epoch_tx, epoch_rx) = watch::channel(epoch(1));
            let executor = Rc::new(TestExecutor::default());
            install(&registry, &executor, epoch_rx).await;

            let response = handle_request(State(state), request(unpolled_body(), Some(5))).await;
            assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
            assert_eq!(executor.spawns.get(), 0);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn full_dispatch_channel_times_out_and_releases_admission() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = new_registry();
            let state = WagiState::new(registry.clone(), 1, 4, 4);
            let (_epoch_tx, epoch_rx) = watch::channel(epoch(1));
            let executor = Rc::new(TestExecutor::default());
            install(&registry, &executor, epoch_rx).await;
            let sender = registry.read().unwrap()["/test"].sender();
            let reserved = sender.reserve_many(sender.max_capacity()).await.unwrap();

            let mut request = Box::pin(handle_request(
                State(state.clone()),
                request(unpolled_body(), None),
            ));
            assert!(futures::poll!(&mut request).is_pending());
            assert_eq!(state.work.active(), 1);
            assert_eq!(state.body_bytes.available_permits(), 0);
            let response = tokio::time::timeout(
                rpc::dispatch::WAGI_REQUEST_TIMEOUT + Duration::from_secs(1),
                request,
            )
            .await
            .expect("queued admission must honor the deadline");
            assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
            assert_eq!(executor.spawns.get(), 0);
            assert_eq!(state.work.active(), 0);
            assert_eq!(state.body_bytes.available_permits(), 4);
            drop(reserved);
            assert_success(state).await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn incomplete_upload_times_out_and_holds_work_until_cleanup() {
    check_upload_cleanup(
        Body::from_stream(stream::pending::<std::io::Result<Bytes>>()),
        StatusCode::GATEWAY_TIMEOUT,
    )
    .await;
}

#[tokio::test]
async fn chunk_crossing_request_limit_terminates_child() {
    let chunks = stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(b"abc")),
        Ok(Bytes::from_static(b"de")),
    ]);
    check_upload_cleanup(Body::from_stream(chunks), StatusCode::PAYLOAD_TOO_LARGE).await;
}

#[tokio::test]
async fn body_read_error_terminates_child() {
    let chunks = stream::iter([
        Ok(Bytes::from_static(b"abc")),
        Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
    ]);
    check_upload_cleanup(Body::from_stream(chunks), StatusCode::BAD_REQUEST).await;
}

async fn check_upload_cleanup(body: Body, expected_status: StatusCode) {
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = new_registry();
            let state = WagiState::new(registry.clone(), 1, 4, 4);
            let (_epoch_tx, epoch_rx) = watch::channel(epoch(1));
            let executor = Rc::new(TestExecutor::default());
            let (spawned_tx, spawned_rx) = oneshot::channel();
            executor.first_child.replace(Some(spawned_tx));
            install(&registry, &executor, epoch_rx).await;

            let upload =
                tokio::task::spawn_local(handle_request(State(state.clone()), request(body, None)));
            let mut child = spawned_rx.await.unwrap();
            child.complete_spawn.send(()).unwrap();
            let response = tokio::time::timeout(
                rpc::dispatch::WAGI_REQUEST_TIMEOUT + Duration::from_secs(1),
                upload,
            )
            .await
            .expect("upload must finish by the request deadline")
            .unwrap();
            assert_eq!(response.status(), expected_status);
            tokio::time::timeout(
                Duration::from_secs(1),
                child.kill.wait_for(|requested| *requested),
            )
            .await
            .expect("child must receive a termination request")
            .unwrap();
            let response =
                handle_request(State(state.clone()), request(unpolled_body(), None)).await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(executor.spawns.get(), 1);

            child.cleanup.cleaned(0);
            wait_for_slot(&state).await;
            assert_success(state).await;
            assert_eq!(executor.spawns.get(), 2);
        })
        .await;
}
