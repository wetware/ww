//! WagiService: axum HTTP server on a dedicated OS thread.
//!
//! Implements the `Service` trait from `runtime.rs`. Accepts route
//! registrations from `HttpListenerImpl` via a shared registry, then
//! dispatches incoming HTTP requests to WASM cells using the CGI adapter
//! (`rpc::wagi`).
//!
//! Architecture: Cap'n Proto clients are `!Send`, so the axum handler
//! can't hold a `Executor` directly. Instead, each route registers
//! a `RequestSender` (an mpsc channel). The axum handler sends requests
//! through the channel, and a local task on the RPC event loop receives
//! them, spawns cells via `Executor`, and sends responses back.

use std::collections::HashMap;

use std::sync::Arc;

use axum::body::{Body, HttpBody};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use futures::StreamExt;
use tokio::sync::{oneshot, watch, Semaphore};

pub use rpc::dispatch::{
    new_registry, CgiRequest, CgiResponse, RegistrationId, RequestSender, RouteEntry, RouteRegistry,
};

/// The axum HTTP server running on its own OS thread.
///
/// ```text
/// Host supervisor
///  ├── Thread: SwarmService
///  ├── Thread: WagiService  ← this
///  └── Threads: ExecutorPool
/// ```
pub struct WagiService {
    /// Already-bound listener. The CLI binds before spawning the service so
    /// an unavailable serving port is a synchronous startup error.
    pub listener: std::net::TcpListener,
    pub registry: RouteRegistry,
}

impl crate::services::Service for WagiService {
    fn run(self, mut shutdown: watch::Receiver<()>) -> anyhow::Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let _span = tracing::info_span!("wagi-http").entered();

        rt.block_on(async move {
            let app = Router::new()
                .route("/{*path}", any(handle_request))
                .route("/", any(handle_request))
                .with_state(WagiState::new(
                    self.registry,
                    MAX_WORK,
                    TOTAL_BODY_BYTES,
                    MAX_REQUEST_BYTES,
                ));

            let listener = tokio::net::TcpListener::from_std(self.listener)?;
            let local_addr = listener.local_addr()?;
            crate::logging::BoundListener::Wagi(local_addr).log();

            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown.changed().await;
                    tracing::info!("WAGI HTTP server shutting down");
                })
                .await?;

            Ok(())
        })
    }
}

/// Maximum request body size (16 MiB).
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;

const MAX_WORK: usize = rpc::connection_budget::DEFAULT_MAX_INBOUND_CONNECTIONS;
const TOTAL_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone)]
struct WagiState {
    registry: RouteRegistry,
    work: rpc::ConnectionBudget,
    body_bytes: Arc<Semaphore>,
    per_request: usize,
}

impl WagiState {
    fn new(
        registry: RouteRegistry,
        max_work: usize,
        total_bytes: usize,
        per_request: usize,
    ) -> Self {
        Self {
            registry,
            work: rpc::ConnectionBudget::new(max_work).expect("positive WAGI work limit"),
            body_bytes: Arc::new(Semaphore::new(total_bytes)),
            per_request,
        }
    }
}

/// Axum handler: match path prefix, send request through channel, await response.
async fn handle_request(State(state): State<WagiState>, request: Request<Body>) -> Response {
    let diagnostic_started = request
        .headers()
        .get("x-wagi-probe")
        .and_then(|value| value.to_str().ok())
        .filter(|value| *value == "output-first")
        .map(|_| tokio::time::Instant::now());
    if let Some(started) = diagnostic_started {
        rpc::http_listener::bounded_pipe_diagnostic_reset(started);
    }
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or("").to_string();
    let method = request.method().to_string();

    // Find the longest matching prefix in the registry.
    let sender = {
        let routes = match state.registry.read() {
            Ok(r) => r,
            Err(_) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "route lock poisoned")
            }
        };
        find_longest_prefix(&routes, &path)
    };

    let sender = match sender {
        Some(s) => s,
        None => return error_response(StatusCode::NOT_FOUND, &format!("no handler for {path}")),
    };

    let declared = request
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .map(|value| value.to_str().ok().and_then(|s| s.parse::<u64>().ok()));
    let limit = match declared {
        Some(Some(n)) if n <= state.per_request as u64 => n as usize,
        Some(Some(_)) => {
            return error_response(StatusCode::PAYLOAD_TOO_LARGE, "request body too large")
        }
        Some(None) => return error_response(StatusCode::BAD_REQUEST, "invalid Content-Length"),
        None if request.body().size_hint().exact() == Some(0) => 0,
        None => state.per_request,
    };
    let deadline = diagnostic_started.unwrap_or_else(tokio::time::Instant::now)
        + rpc::dispatch::WAGI_REQUEST_TIMEOUT;
    let Ok(work) = state.work.try_acquire() else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "WAGI work limit reached");
    };
    let Ok(body_reservation) = state.body_bytes.clone().try_acquire_many_owned(
        u32::try_from(limit).expect("WAGI request limit fits semaphore count"),
    ) else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "WAGI body budget exhausted",
        );
    };

    // Extract headers before consuming the body.
    let headers: Vec<(String, String)> = request
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();

    // Dispatch before reading the body. The RPC task applies backpressure by
    // polling this stream only as fast as the Cell's stdin accepts each chunk.
    let body = request
        .into_body()
        .into_data_stream()
        .map(|chunk| chunk.map_err(|_| ()))
        .boxed();
    let (response_tx, response_rx) = oneshot::channel();
    let cgi_req = CgiRequest {
        method,
        path,
        query,
        headers,
        work,
        body_reservation,
        body,
        deadline,
        response_tx,
    };

    tokio::select! {
        biased;
        _ = sender.closed() => {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "route handler closed")
        }
        _ = tokio::time::sleep_until(deadline) => return request_timeout_response(),
        result = sender.send(cgi_req) => {
            if result.is_err() {
                return error_response(StatusCode::SERVICE_UNAVAILABLE, "route handler closed");
            }
        }
    }

    let response = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => return request_timeout_response(),
        response = response_rx => response,
    };
    let response = match response {
        Ok(resp) => build_http_response(&resp),
        Err(_) if sender.is_closed() => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, "route handler closed")
        }
        Err(_) => error_response(StatusCode::BAD_GATEWAY, "cell handler dropped response"),
    };
    if let Some(started) = diagnostic_started {
        rpc::http_listener::bounded_pipe_diagnostic_handler_return(started);
    }
    response
}

fn request_timeout_response() -> Response {
    error_response(
        StatusCode::GATEWAY_TIMEOUT,
        &format!(
            "cell timed out after {}s",
            rpc::dispatch::WAGI_REQUEST_TIMEOUT.as_secs()
        ),
    )
}

/// Find the longest prefix match in the route table.
fn find_longest_prefix(routes: &HashMap<String, RouteEntry>, path: &str) -> Option<RequestSender> {
    let mut best: Option<(&str, &RouteEntry)> = None;
    for (prefix, entry) in routes {
        if entry.is_live() && path.starts_with(prefix.as_str()) {
            match best {
                Some((current_best, _)) if prefix.len() <= current_best.len() => {}
                _ => best = Some((prefix.as_str(), entry)),
            }
        }
    }
    best.map(|(_, entry)| entry.sender())
}

/// Build an axum Response from a CgiResponse.
fn build_http_response(cgi: &CgiResponse) -> Response {
    let mut builder = Response::builder().status(cgi.status);
    for (key, value) in &cgi.headers {
        builder = builder.header(key.as_str(), value.as_str());
    }
    builder
        .body(Body::from(cgi.body.clone()))
        .unwrap_or_else(|_| {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "response build error")
        })
}

/// Build an error response.
fn error_response(status: StatusCode, msg: &str) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain")
        .body(Body::from(msg.to_string()))
        .unwrap()
}

pub use rpc::dispatch::extract_server_info;

#[cfg(test)]
mod tests {
    use super::*;
    use authority::{system_capnp, Epoch, EpochGuard};
    use capnp::capability::Promise;

    struct DispatchTestExecutor;

    #[allow(refining_impl_trait)]
    impl system_capnp::executor::Server for DispatchTestExecutor {
        fn spawn(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::executor::SpawnParams,
            _results: system_capnp::executor::SpawnResults,
        ) -> Promise<(), capnp::Error> {
            Promise::err(capnp::Error::failed(
                "dispatch test executor does not spawn".into(),
            ))
        }

        fn bytecode_cid(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::executor::BytecodeCidParams,
            mut results: system_capnp::executor::BytecodeCidResults,
        ) -> Promise<(), capnp::Error> {
            results
                .get()
                .set_cid("bafkr4if3s6yv23hd3hgfvftj2g2uwdrqazv53p36p5lqyy7n77d5t5p54a");
            Promise::ok(())
        }
    }

    #[test]
    fn find_longest_prefix_empty_returns_none() {
        let routes = HashMap::new();
        assert!(find_longest_prefix(&routes, "/api/v1/prices").is_none());
    }

    #[test]
    fn extract_server_info_parses_host_header() {
        let headers = vec![("Host".to_string(), "example.com:8080".to_string())];
        let (name, port) = extract_server_info(&headers);
        assert_eq!(name, "example.com");
        assert_eq!(port, 8080);
    }

    #[test]
    fn extract_server_info_default_port() {
        let headers = vec![("host".to_string(), "example.com".to_string())];
        let (name, port) = extract_server_info(&headers);
        assert_eq!(name, "example.com");
        assert_eq!(port, 80);
    }

    #[test]
    fn extract_server_info_no_host() {
        let headers: Vec<(String, String)> = vec![];
        let (name, port) = extract_server_info(&headers);
        assert_eq!(name, "localhost");
        assert_eq!(port, 80);
    }

    #[test]
    fn new_registry_is_empty() {
        let reg = new_registry();
        assert!(reg.read().unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stale_route_stops_dispatch_before_async_cleanup() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (epoch_tx, epoch_rx) = tokio::sync::watch::channel(Epoch {
                    seq: 1,
                    head: Vec::new(),
                    root: None,
                });
                let registry = new_registry();
                let membrane = authority::membrane_client(epoch_rx.clone(), b"test-peer");
                let listener: system_capnp::http_listener::Client =
                    capnp_rpc::new_client(rpc::http_listener::HttpListenerImpl::new(
                        EpochGuard {
                            issued_seq: 1,
                            receiver: epoch_rx,
                        },
                        registry.clone(),
                    ));
                let mut listen = listener.listen_request();
                listen
                    .get()
                    .set_executor(capnp_rpc::new_client(DispatchTestExecutor));
                listen.get().set_prefix("/status");
                listen.get().set_membrane(membrane);
                listen
                    .send()
                    .promise
                    .await
                    .expect("install dispatch test route");

                epoch_tx.send_replace(Epoch {
                    seq: 2,
                    head: Vec::new(),
                    root: None,
                });
                assert_eq!(
                    registry.read().expect("registry lock").len(),
                    1,
                    "the assertion must run before the cleanup task removes the entry"
                );

                let request = Request::builder()
                    .uri("/status")
                    .body(Body::empty())
                    .expect("dispatch request");
                let response =
                    handle_request(State(WagiState::new(registry.clone(), 1, 4, 4)), request).await;
                assert_eq!(
                    response.status(),
                    StatusCode::NOT_FOUND,
                    "dispatch must ignore a stale entry without waiting for cleanup"
                );
                assert_eq!(
                    registry.read().expect("registry lock").len(),
                    1,
                    "the stale entry should still be present, proving liveness rejected it first"
                );
            })
            .await;
    }
}

#[cfg(test)]
mod tests_admission;
#[cfg(test)]
mod tests_streaming;
