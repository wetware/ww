use super::*;
use authority::{system_capnp, Epoch, EpochGuard, GraftBuilder, MembraneServer};
use bytes::Bytes;
use futures::{stream, StreamExt};
use std::cell::RefCell;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

const PROBE_WASM: &str =
    "target/stream-lifecycle-probe/wasm32-wasip3/release/stream_lifecycle_probe.wasm";
const PIPE_PRESSURE_BYTES: usize = 256 * 1024;

struct ProbeGraft {
    observed: RefCell<Option<oneshot::Sender<()>>>,
}

impl GraftBuilder for ProbeGraft {
    fn build(
        &self,
        _guard: &EpochGuard,
        mut builder: system_capnp::membrane::graft_results::Builder<'_>,
    ) -> Result<(), capnp::Error> {
        builder.set_peer_id(b"wagi-stream-probe");
        if let Some(observed) = self.observed.borrow_mut().take() {
            let _ = observed.send(());
        }
        Ok(())
    }
}

struct RealRoute {
    state: WagiState,
    pool: crate::services::ExecutorPool,
    _shutdown: watch::Sender<()>,
    _epoch: watch::Sender<Epoch>,
}

impl RealRoute {
    async fn install(wasm: Vec<u8>, observed: oneshot::Sender<()>) -> Self {
        let epoch = Epoch {
            seq: 1,
            head: Vec::new(),
            root: None,
        };
        let (epoch_tx, epoch_rx) = watch::channel(epoch);
        let guard = EpochGuard {
            issued_seq: 1,
            receiver: epoch_rx.clone(),
        };
        let (shutdown_tx, shutdown_rx) = watch::channel(());
        let pool = crate::services::ExecutorPool::new(
            1,
            shutdown_rx,
            crate::services::test_filesystem_resources(),
        );
        // Match production: compile during runtime.load, before the request deadline starts.
        let (compile_tx, compile_rx) = tokio::sync::mpsc::channel(1);
        let (compile_shutdown_tx, compile_shutdown_rx) = watch::channel(());
        let compiler = std::thread::spawn(move || {
            crate::services::Service::run(
                crate::services::CompilationService {
                    request_rx: compile_rx,
                },
                compile_shutdown_rx,
            )
        });
        let runtime = crate::launcher::create_runtime_client(
            false,
            guard.clone(),
            pool.runtime_engine(),
            Some(compile_tx),
            rpc::CachePolicy::Shared,
            crate::services::test_filesystem_resources(),
        );
        let membrane: system_capnp::membrane::Client = capnp_rpc::new_client(MembraneServer::new(
            epoch_rx,
            ProbeGraft {
                observed: RefCell::new(Some(observed)),
            },
        ));
        let mut load = runtime.load_request();
        load.get().set_wasm(&wasm);
        let executor = load
            .send()
            .promise
            .await
            .expect("load real WAGI probe")
            .get()
            .expect("load response")
            .get_executor()
            .expect("probe executor");
        compile_shutdown_tx.send_replace(());
        compiler
            .join()
            .expect("compilation service thread")
            .expect("stop compilation service");

        let registry = new_registry();
        let listener: system_capnp::http_listener::Client = capnp_rpc::new_client(
            rpc::http_listener::HttpListenerImpl::new(guard, registry.clone()),
        );
        let mut listen = listener.listen_request();
        listen.get().set_prefix("/probe");
        listen.get().set_executor(executor);
        listen.get().set_membrane(membrane);
        listen
            .send()
            .promise
            .await
            .expect("register real WAGI probe");

        Self {
            state: WagiState::new(registry, 1, MAX_REQUEST_BYTES, MAX_REQUEST_BYTES),
            pool,
            _shutdown: shutdown_tx,
            _epoch: epoch_tx,
        }
    }

    async fn shutdown(self) {
        self.pool.shutdown_and_join().await;
    }
}

fn probe_artifact() -> Option<Vec<u8>> {
    match std::fs::read(PROBE_WASM) {
        Ok(wasm) => Some(wasm),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping: {PROBE_WASM} not built (run `make stream-lifecycle-probe`)");
            None
        }
        Err(error) => panic!("read {PROBE_WASM}: {error}"),
    }
}

fn probe_request(body: Body, mode: &str, content_length: Option<usize>) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri("/probe")
        .header("x-wagi-probe", mode);
    if let Some(content_length) = content_length {
        request = request.header("content-length", content_length);
    }
    request.body(body).expect("probe request")
}

#[tokio::test(flavor = "current_thread")]
async fn unknown_length_body_reaches_real_cell_before_upload_eof() {
    let Some(wasm) = probe_artifact() else {
        return;
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let (observed_tx, observed_rx) = oneshot::channel();
            let route = RealRoute::install(wasm, observed_tx).await;
            let (eof_tx, eof_rx) = oneshot::channel();
            let body =
                stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(b"prefix")) })
                    .chain(stream::once(async move {
                        eof_rx.await.expect("release upload EOF");
                        Ok(Bytes::new())
                    }));
            let request = tokio::task::spawn_local(handle_request(
                State(route.state.clone()),
                probe_request(Body::from_stream(body), "prefix", None),
            ));

            tokio::time::timeout(Duration::from_secs(10), observed_rx)
                .await
                .expect("real Cell must consume the prefix before HTTP EOF")
                .expect("prefix observation sender");
            assert!(
                !request.is_finished(),
                "the client is still withholding EOF"
            );
            eof_tx.send(()).expect("release upload EOF");

            let response = tokio::time::timeout(Duration::from_secs(10), request)
                .await
                .expect("request completes after EOF")
                .expect("request task");
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 32)
                    .await
                    .expect("prefix response"),
                "prefix-ok"
            );
            route.shutdown().await;
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn real_output_first_cell_progresses_with_bounded_pipes() {
    let Some(wasm) = probe_artifact() else {
        return;
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let (observed_tx, observed_rx) = oneshot::channel();
            let route = RealRoute::install(wasm, observed_tx).await;
            let input = vec![b'I'; PIPE_PRESSURE_BYTES];
            let response = tokio::time::timeout(
                Duration::from_secs(10),
                handle_request(
                    State(route.state.clone()),
                    probe_request(Body::from(input), "output-first", Some(PIPE_PRESSURE_BYTES)),
                ),
            )
            .await;
            let response = match response {
                Ok(response) => response,
                Err(error) => panic!(
                    "bounded stdin and stdout must make concurrent progress: {error:?}; {}",
                    rpc::http_listener::bounded_pipe_diagnostic_snapshot(),
                ),
            };
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), PIPE_PRESSURE_BYTES)
                .await
                .expect("output-first response");
            assert_eq!(body.len(), PIPE_PRESSURE_BYTES);
            assert!(body.iter().all(|byte| *byte == b'O'));
            tokio::time::timeout(Duration::from_secs(1), observed_rx)
                .await
                .expect("real Cell must consume the complete request")
                .expect("input observation sender");
            route.shutdown().await;
        })
        .await;
}
