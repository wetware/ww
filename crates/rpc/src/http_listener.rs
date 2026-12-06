//! HttpListener capability: WAGI/CGI cells served over HTTP.
//!
//! The `HttpListener` capability lets a guest register an HTTP endpoint.
//! For each incoming request matching the path prefix, the host spawns a
//! cell process (via the guest-provided `Executor`) with CGI env vars
//! as environment, request body piped to stdin, and CGI response read from stdout.
//! This is intentionally a stateless WAGI request adapter; long-lived service
//! identity belongs on vat RPC, and long-lived HTTP-facing sessions belong on
//! the stream/WebSocket path.
//!
//! Route registrations are stored in a shared `RouteRegistry` that the
//! `WagiService` (axum HTTP server) reads on every request. Because Cap'n
//! Proto clients are `!Send`, we use a channel-based dispatch: the axum
//! handler sends requests through an mpsc channel, and a local task on the
//! RPC event loop spawns cells and sends responses back.

use authority::EpochGuard;
use capnp::capability::Promise;
use capnp_rpc::pry;
use futures::{FutureExt, StreamExt};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::dispatch::{self, CgiRequest, CgiResponse, RegistrationId, RouteEntry, RouteRegistry};
use authority::system_capnp;

/// Maximum response size from a cell process (16 MiB).
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Best-effort cleanup bound for a kill RPC after the response decision is made.
const WAGI_KILL_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
#[repr(u8)]
enum BoundedPipeEvent {
    None = 0,
    HandlerEntry = 1,
    GuestStart = 2,
    StdinFirst = 3,
    StdinProgress = 4,
    StdinLast = 5,
    StdoutFirst = 6,
    StdoutProgress = 7,
    StdoutLast = 8,
    GuestExit = 9,
    HandlerReturn = 10,
}

impl BoundedPipeEvent {
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::HandlerEntry => "handler_entry",
            Self::GuestStart => "guest_start",
            Self::StdinFirst => "stdin_first_progress",
            Self::StdinProgress => "stdin_progress",
            Self::StdinLast => "stdin_last_progress",
            Self::StdoutFirst => "stdout_first_progress",
            Self::StdoutProgress => "stdout_progress",
            Self::StdoutLast => "stdout_last_progress",
            Self::GuestExit => "guest_exit",
            Self::HandlerReturn => "handler_return",
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::HandlerEntry,
            2 => Self::GuestStart,
            3 => Self::StdinFirst,
            4 => Self::StdinProgress,
            5 => Self::StdinLast,
            6 => Self::StdoutFirst,
            7 => Self::StdoutProgress,
            8 => Self::StdoutLast,
            9 => Self::GuestExit,
            10 => Self::HandlerReturn,
            _ => Self::None,
        }
    }
}

static BOUNDED_PIPE_EVENT: AtomicU8 = AtomicU8::new(BoundedPipeEvent::None as u8);
static BOUNDED_PIPE_ELAPSED_US: AtomicU64 = AtomicU64::new(0);
static BOUNDED_PIPE_STDIN_BYTES: AtomicUsize = AtomicUsize::new(0);
static BOUNDED_PIPE_STDOUT_BYTES: AtomicUsize = AtomicUsize::new(0);

fn bounded_pipe_diagnostic_record(
    started: tokio::time::Instant,
    event: BoundedPipeEvent,
    stdin_bytes: Option<usize>,
    stdout_bytes: Option<usize>,
) {
    if let Some(bytes) = stdin_bytes {
        BOUNDED_PIPE_STDIN_BYTES.store(bytes, Ordering::Relaxed);
    }
    if let Some(bytes) = stdout_bytes {
        BOUNDED_PIPE_STDOUT_BYTES.store(bytes, Ordering::Relaxed);
    }
    let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    BOUNDED_PIPE_ELAPSED_US.store(elapsed_us, Ordering::Relaxed);
    BOUNDED_PIPE_EVENT.store(event as u8, Ordering::Release);
    eprintln!(
        "bounded-pipes elapsed_us={elapsed_us} event={} stdin_bytes={} stdout_bytes={}",
        event.name(),
        BOUNDED_PIPE_STDIN_BYTES.load(Ordering::Relaxed),
        BOUNDED_PIPE_STDOUT_BYTES.load(Ordering::Relaxed),
    );
}

pub fn bounded_pipe_diagnostic_reset(started: tokio::time::Instant) {
    BOUNDED_PIPE_STDIN_BYTES.store(0, Ordering::Relaxed);
    BOUNDED_PIPE_STDOUT_BYTES.store(0, Ordering::Relaxed);
    bounded_pipe_diagnostic_record(started, BoundedPipeEvent::HandlerEntry, Some(0), Some(0));
}

pub fn bounded_pipe_diagnostic_handler_return(started: tokio::time::Instant) {
    bounded_pipe_diagnostic_record(started, BoundedPipeEvent::HandlerReturn, None, None);
}

pub fn bounded_pipe_diagnostic_snapshot() -> String {
    let event = BoundedPipeEvent::from_u8(BOUNDED_PIPE_EVENT.load(Ordering::Acquire));
    format!(
        "last_event={} elapsed_us={} stdin_bytes={} stdout_bytes={}",
        event.name(),
        BOUNDED_PIPE_ELAPSED_US.load(Ordering::Relaxed),
        BOUNDED_PIPE_STDIN_BYTES.load(Ordering::Relaxed),
        BOUNDED_PIPE_STDOUT_BYTES.load(Ordering::Relaxed),
    )
}

pub struct HttpListenerImpl {
    guard: EpochGuard,
    registry: RouteRegistry,
    registration_scope: Option<tokio::sync::watch::Receiver<()>>,
}

impl HttpListenerImpl {
    pub fn new(guard: EpochGuard, registry: RouteRegistry) -> Self {
        Self {
            guard,
            registry,
            registration_scope: None,
        }
    }

    /// Bind registrations to the trusted pid0 execution generation that
    /// issued this listener. Closing the scope drops each owned lease even if
    /// its epoch is still current, such as when replacement init registers a
    /// route and then fails. This is host execution state, not a child-visible
    /// channel.
    pub(crate) fn new_scoped(
        guard: EpochGuard,
        registry: RouteRegistry,
        registration_scope: tokio::sync::watch::Receiver<()>,
    ) -> Self {
        Self {
            guard,
            registry,
            registration_scope: Some(registration_scope),
        }
    }
}

/// Ownership guard for one exact route-table entry.
///
/// The dispatch task is the registration owner. Whether it ends because its
/// epoch became stale, its route sender was dropped/replaced, or the task was
/// cancelled, dropping this lease removes only the entry it installed.
struct RouteRegistration {
    registry: RouteRegistry,
    prefix: String,
    id: RegistrationId,
}

impl RouteRegistration {
    fn install(
        registry: RouteRegistry,
        prefix: String,
        sender: tokio::sync::mpsc::Sender<CgiRequest>,
        epoch_guard: EpochGuard,
        registration_scope: Option<tokio::sync::watch::Receiver<()>>,
    ) -> Result<Self, capnp::Error> {
        Self::install_with_target_state(
            registry,
            prefix,
            sender,
            epoch_guard,
            registration_scope,
            true,
        )
    }

    #[cfg(test)]
    fn install_pending(
        registry: RouteRegistry,
        prefix: String,
        sender: tokio::sync::mpsc::Sender<CgiRequest>,
        epoch_guard: EpochGuard,
        registration_scope: Option<tokio::sync::watch::Receiver<()>>,
    ) -> Result<Self, capnp::Error> {
        Self::install_with_target_state(
            registry,
            prefix,
            sender,
            epoch_guard,
            registration_scope,
            false,
        )
    }

    fn install_with_target_state(
        registry: RouteRegistry,
        prefix: String,
        sender: tokio::sync::mpsc::Sender<CgiRequest>,
        epoch_guard: EpochGuard,
        registration_scope: Option<tokio::sync::watch::Receiver<()>>,
        target_ready: bool,
    ) -> Result<Self, capnp::Error> {
        let id = RegistrationId::next();
        let target_ready = Arc::new(AtomicBool::new(target_ready));
        {
            let mut routes = registry
                .write()
                .map_err(|_| capnp::Error::failed("route registry lock poisoned".into()))?;
            routes.insert(
                prefix.clone(),
                RouteEntry::new(
                    id,
                    sender,
                    epoch_guard,
                    registration_scope,
                    target_ready.clone(),
                ),
            );
        }
        Ok(Self {
            registry,
            prefix,
            id,
        })
    }

    fn remove_if_owned(&self) -> bool {
        let Ok(mut routes) = self.registry.write() else {
            tracing::error!(
                event_code = crate::observability::EventCode::RpcCleanupFailed as u16,
                prefix = %self.prefix,
                registration_id = self.id.as_u64(),
                "route registry lock poisoned during registration cleanup"
            );
            return false;
        };

        let owns_current_entry = routes
            .get(&self.prefix)
            .is_some_and(|entry| entry.registration_id() == self.id);
        if owns_current_entry {
            routes.remove(&self.prefix);
            tracing::trace!(
                event_code = crate::observability::EventCode::HttpRouteUnregistered as u16,
                registration_id = self.id.as_u64(),
                "unregistered HTTP route"
            );
            true
        } else {
            false
        }
    }
}

impl Drop for RouteRegistration {
    fn drop(&mut self) {
        self.remove_if_owned();
    }
}

#[allow(refining_impl_trait)]
impl system_capnp::http_listener::Server for HttpListenerImpl {
    fn listen(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::http_listener::ListenParams,
        _results: system_capnp::http_listener::ListenResults,
    ) -> Promise<(), capnp::Error> {
        pry!(self.guard.check());

        let reader = pry!(params.get());
        let executor = pry!(reader.get_executor());
        let prefix = pry!(pry!(reader.get_prefix()).to_str());

        // Normalize prefix: ensure it starts with /
        let prefix = if prefix.starts_with('/') {
            prefix.to_string()
        } else {
            format!("/{prefix}")
        };

        if !reader.has_membrane() {
            return Promise::err(capnp::Error::failed(
                "HTTP listener: membrane is required".into(),
            ));
        }
        let membrane = pry!(reader.get_membrane());

        let guard = self.guard.clone();
        let registry = self.registry.clone();
        let registration_scope = self.registration_scope.clone();
        Promise::from_future(async move {
            // PID0 must not return success from initialize until the target component is
            // valid. A failed preflight is an initialization failure, not a
            // transient unavailable route.
            let cid_response = executor.bytecode_cid_request().send().promise.await?;
            let bytecode_cid =
                read_preflight_bytecode_cid(&cid_response).map_err(capnp::Error::failed)?;
            guard.check()?;

            let (tx, rx) = mpsc::channel::<CgiRequest>(64);
            let registration = RouteRegistration::install(
                registry,
                prefix.clone(),
                tx,
                guard.clone(),
                registration_scope.clone(),
            )?;
            tracing::trace!(
                event_code = crate::observability::EventCode::HttpRouteRegistered as u16,
                registration_id = registration.id.as_u64(),
                issued_epoch = guard.issued_seq,
                "registered HTTP route"
            );

            let epoch_rx = guard.receiver.clone();
            let issued_seq = guard.issued_seq;
            // The local task owns the registration lease. Its Drop path performs
            // compare-and-remove cleanup on epoch expiry, issuing-session loss,
            // and cancellation alike.
            tokio::task::spawn_local(dispatch_loop(
                registration,
                DispatchLoop {
                    issued_seq,
                    epoch_rx,
                    registration_scope,
                    executor,
                    membrane,
                    bytecode_cid,
                },
                rx,
            ));

            Ok(())
        })
    }
}

/// Receive HTTP requests from the channel, spawn cells, send responses back.
struct DispatchLoop {
    issued_seq: u64,
    epoch_rx: tokio::sync::watch::Receiver<authority::Epoch>,
    registration_scope: Option<tokio::sync::watch::Receiver<()>>,
    executor: system_capnp::executor::Client,
    membrane: system_capnp::membrane::Client,
    bytecode_cid: String,
}

async fn dispatch_loop(
    _registration: RouteRegistration,
    mut dispatch: DispatchLoop,
    mut rx: mpsc::Receiver<CgiRequest>,
) {
    if dispatch.epoch_rx.borrow().seq != dispatch.issued_seq {
        return;
    }

    loop {
        let req = tokio::select! {
            biased;
            _ = wait_for_registration_expiry(
                &mut dispatch.epoch_rx,
                dispatch.issued_seq,
                &mut dispatch.registration_scope,
            ) => break,
            req = rx.recv() => match req {
                Some(req) => req,
                None => break,
            },
        };
        if dispatch.epoch_rx.borrow().seq != dispatch.issued_seq {
            break;
        }
        let executor = dispatch.executor.clone();
        let membrane = dispatch.membrane.clone();
        let bytecode_cid = dispatch.bytecode_cid.clone();
        let mut epoch_rx = dispatch.epoch_rx.clone();
        let issued_seq = dispatch.issued_seq;
        let mut registration_scope = dispatch.registration_scope.clone();
        tokio::task::spawn_local(async move {
            let expiry =
                wait_for_registration_expiry(&mut epoch_rx, issued_seq, &mut registration_scope);
            handle_one_request(&executor, &membrane, req, bytecode_cid, expiry).await;
        });
    }
}

fn read_preflight_bytecode_cid(
    response: &capnp::capability::Response<system_capnp::executor::bytecode_cid_results::Owned>,
) -> Result<String, String> {
    let results = response
        .get()
        .map_err(|error| format!("failed to read bytecode CID response: {error}"))?;
    let reader = results
        .get_cid()
        .map_err(|error| format!("failed to read bytecode CID: {error}"))?;
    let value = reader
        .to_str()
        .map_err(|error| format!("failed to decode bytecode CID: {error}"))?;
    let cid = value
        .parse::<cid::Cid>()
        .map_err(|error| format!("failed to parse bytecode CID: {error}"))?;
    Ok(cid.to_string())
}

async fn wait_for_registration_expiry(
    epoch_rx: &mut tokio::sync::watch::Receiver<authority::Epoch>,
    issued_seq: u64,
    registration_scope: &mut Option<tokio::sync::watch::Receiver<()>>,
) {
    loop {
        if epoch_rx.borrow().seq != issued_seq {
            return;
        }
        if let Some(scope) = registration_scope {
            tokio::select! {
                changed = epoch_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                changed = scope.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
        } else if epoch_rx.changed().await.is_err() {
            return;
        }
    }
}

/// The RPC task owns admission after dispatch. Losing the HTTP receiver cannot
/// cancel a spawn already in progress or release its work slot during cleanup.
async fn handle_one_request(
    executor: &system_capnp::executor::Client,
    membrane: &system_capnp::membrane::Client,
    req: CgiRequest,
    bytecode_cid: String,
    expiry: impl std::future::Future<Output = ()>,
) {
    tokio::pin!(expiry);
    let diagnostic_started = req
        .headers
        .iter()
        .any(|(name, value)| name.eq_ignore_ascii_case("x-wagi-probe") && value == "output-first")
        .then(|| req.deadline - dispatch::WAGI_REQUEST_TIMEOUT);
    if req.response_tx.is_closed() {
        return;
    }
    if expiry.as_mut().now_or_never().is_some() {
        send_response(
            req.response_tx,
            error_response(503, "route expired".into()),
            bytecode_cid,
        );
        return;
    }

    if tokio::time::Instant::now() >= req.deadline {
        send_response(req.response_tx, request_timeout_response(), bytecode_cid);
        return;
    }

    let (server_name, server_port) = dispatch::extract_server_info(&req.headers);
    let env = crate::wagi::build_cgi_env(
        &req.method,
        &req.path,
        &req.query,
        &req.headers,
        &server_name,
        server_port,
    );
    let CgiRequest {
        body,
        body_reservation,
        work,
        deadline,
        mut response_tx,
        ..
    } = req;

    // Complete the handoff even if the client leaves during instantiation.
    // Once we have the Process we can request termination and observe cleanup.
    let spawn = spawn_process(executor, membrane, env);
    tokio::pin!(spawn);
    let process = tokio::select! {
        biased;
        () = response_tx.closed() => {
            drop(response_tx);
            drop(body);
            drop(body_reservation);
            finish_late_spawn(spawn, work).await;
            return;
        }
        () = &mut expiry => {
            send_response(response_tx, error_response(503, "route expired".into()), bytecode_cid);
            drop(body);
            drop(body_reservation);
            finish_late_spawn(spawn, work).await;
            return;
        }
        () = tokio::time::sleep_until(deadline) => {
            send_response(response_tx, request_timeout_response(), bytecode_cid);
            drop(body);
            drop(body_reservation);
            finish_late_spawn(spawn, work).await;
            return;
        }
        result = &mut spawn => match result {
            Ok(process) => process,
            Err(error) => {
                send_response(
                    response_tx,
                    error_response(502, format!("cell error: {error}")),
                    bytecode_cid,
                );
                return;
            }
        },
    };
    if let Some(started) = diagnostic_started {
        bounded_pipe_diagnostic_record(started, BoundedPipeEvent::GuestStart, None, None);
    }
    let response = tokio::select! {
        biased;
        () = response_tx.closed() => None,
        () = &mut expiry => Some(error_response(503, "route expired".into())),
        () = tokio::time::sleep_until(deadline) => Some(request_timeout_response()),
        result = run_spawned_process(&process, body, body_reservation, diagnostic_started) => match result {
            Ok(stdout) => {
                // run_spawned_process observed cleanup through Process.wait.
                send_response(response_tx, parse_response(&stdout), bytecode_cid);
                return;
            }
            Err(WagiProcessError::BodyTooLarge) => {
                Some(error_response(413, "request body too large".into()))
            }
            Err(WagiProcessError::InvalidBody) => {
                Some(error_response(400, "invalid request body".into()))
            }
            Err(WagiProcessError::Cell(error)) => {
                Some(error_response(502, format!("cell error: {error}")))
            }
        },
    };
    if let Some(response) = response {
        send_response(response_tx, response, bytecode_cid);
    }
    terminate_and_reap(&process, work).await;
}

fn request_timeout_response() -> CgiResponse {
    error_response(
        504,
        format!(
            "cell timed out after {}s",
            dispatch::WAGI_REQUEST_TIMEOUT.as_secs()
        ),
    )
}

async fn finish_late_spawn(
    spawn: impl std::future::Future<Output = Result<system_capnp::process::Client, capnp::Error>>,
    work: crate::ConnectionPermit,
) {
    // Dropping a pending spawn cannot prove that the Executor did not create a
    // child. Keep the work slot charged until the result supplies an owner.
    if let Ok(process) = spawn.await {
        terminate_and_reap(&process, work).await;
    }
}

async fn terminate_and_reap(
    process: &system_capnp::process::Client,
    work: crate::ConnectionPermit,
) {
    kill_process_best_effort(process).await;
    // kill acknowledges a termination request. Only wait observes the
    // child's joined workers and completed filesystem and outbound effects.
    // A pending wait must keep the work slot charged; a timeout would not
    // establish cleanup.
    if let Err(error) = process.wait_request().send().promise.await {
        tracing::warn!(
            event_code = crate::observability::EventCode::RpcCleanupFailed as u16,
            error = &error as &dyn std::error::Error,
            "WAGI cleanup unconfirmed; retiring work slot"
        );
        work.forget();
    }
}

fn parse_response(stdout: &[u8]) -> CgiResponse {
    match crate::wagi::parse_cgi_response(stdout) {
        Ok(cgi) => CgiResponse {
            status: cgi.status_code,
            headers: cgi.headers,
            body: cgi.body,
        },
        Err(error) => error_response(502, format!("CGI parse error: {error}")),
    }
}

fn send_response(
    tx: tokio::sync::oneshot::Sender<CgiResponse>,
    mut response: CgiResponse,
    bytecode_cid: String,
) {
    const CELL_HEADER: &str = "X-Wetware-Cell";
    response
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case(CELL_HEADER));
    response
        .headers
        .push((CELL_HEADER.to_owned(), bytecode_cid));
    let _ = tx.send(response);
}

fn error_response(status: u16, message: String) -> CgiResponse {
    CgiResponse {
        status,
        headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
        body: message.into_bytes(),
    }
}

async fn spawn_process(
    executor: &system_capnp::executor::Client,
    membrane: &system_capnp::membrane::Client,
    env: Vec<String>,
) -> Result<system_capnp::process::Client, capnp::Error> {
    let mut spawn_req = executor.spawn_request();
    {
        let mut builder = spawn_req.get();
        let mut env_list = builder.reborrow().init_env(env.len() as u32);
        for (i, e) in env.iter().enumerate() {
            env_list.set(i as u32, e);
        }
    }
    spawn_req.get().set_membrane(membrane.clone());
    let spawn_resp = spawn_req.send().promise.await?;
    spawn_resp.get()?.get_process()
}

async fn kill_process_best_effort(process: &system_capnp::process::Client) {
    match tokio::time::timeout(WAGI_KILL_TIMEOUT, process.kill_request().send().promise).await {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => tracing::warn!(
            event_code = crate::observability::EventCode::RpcCleanupFailed as u16,
            error = &err as &dyn std::error::Error,
            "process.kill failed during WAGI cleanup"
        ),
        Err(_) => tracing::warn!(
            event_code = crate::observability::EventCode::RpcCleanupTimedOut as u16,
            timeout_ms = WAGI_KILL_TIMEOUT.as_millis(),
            "process.kill timed out during WAGI cleanup"
        ),
    }
}

async fn run_spawned_process(
    process: &system_capnp::process::Client,
    body: dispatch::CgiBody,
    body_reservation: tokio::sync::OwnedSemaphorePermit,
    diagnostic_started: Option<tokio::time::Instant>,
) -> Result<Vec<u8>, WagiProcessError> {
    let stdin_resp = process.stdin_request().send().promise.await?;
    let stdin = stdin_resp.get()?.get_stream()?;
    let stdout_resp = process.stdout_request().send().promise.await?;
    let stdout = stdout_resp.get()?.get_stream()?;

    // Drive both bounded Cell pipes together. A guest can write stdout before
    // it has consumed all stdin without creating a circular wait in the Host.
    let upload = write_request_body(stdin, body, body_reservation, diagnostic_started);
    let download = read_response_body(stdout, diagnostic_started);
    let ((), response) = tokio::try_join!(upload, download)?;

    // Collect exit code for observability.
    let wait_resp = process.wait_request().send().promise.await?;
    let exit_code = wait_resp.get()?.get_exit_code();
    if let Some(started) = diagnostic_started {
        bounded_pipe_diagnostic_record(started, BoundedPipeEvent::GuestExit, None, None);
    }
    if exit_code != 0 {
        tracing::warn!(
            event_code = crate::observability::EventCode::CellFailed as u16,
            exit_code,
            "WAGI cell exited with non-zero code"
        );
    }

    Ok(response)
}

#[derive(Debug)]
enum WagiProcessError {
    BodyTooLarge,
    InvalidBody,
    Cell(capnp::Error),
}

impl From<capnp::Error> for WagiProcessError {
    fn from(error: capnp::Error) -> Self {
        Self::Cell(error)
    }
}

async fn write_request_body(
    stdin: system_capnp::byte_stream::Client,
    mut body: dispatch::CgiBody,
    body_reservation: tokio::sync::OwnedSemaphorePermit,
    diagnostic_started: Option<tokio::time::Instant>,
) -> Result<(), WagiProcessError> {
    let limit = body_reservation.num_permits();
    let mut received = 0usize;
    let mut written = 0usize;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|()| WagiProcessError::InvalidBody)?;
        if chunk.len() > limit - received {
            return Err(WagiProcessError::BodyTooLarge);
        }
        received += chunk.len();
        for part in chunk.chunks(64 * 1024) {
            let mut write_req = stdin.write_request();
            write_req.get().set_data(part);
            write_req.send().promise.await?;
            let first = written == 0;
            written += part.len();
            if let Some(started) = diagnostic_started {
                bounded_pipe_diagnostic_record(
                    started,
                    if first {
                        BoundedPipeEvent::StdinFirst
                    } else {
                        BoundedPipeEvent::StdinProgress
                    },
                    Some(written),
                    None,
                );
            }
        }
    }
    drop(body);
    drop(body_reservation);
    stdin.close_request().send().promise.await?;
    if let Some(started) = diagnostic_started {
        bounded_pipe_diagnostic_record(started, BoundedPipeEvent::StdinLast, Some(written), None);
    }
    Ok(())
}

async fn read_response_body(
    stdout: system_capnp::byte_stream::Client,
    diagnostic_started: Option<tokio::time::Instant>,
) -> Result<Vec<u8>, WagiProcessError> {
    let mut response = Vec::new();
    loop {
        let mut read_req = stdout.read_request();
        read_req.get().set_max_bytes(64 * 1024);
        let read_resp = read_req.send().promise.await?;
        let chunk = read_resp.get()?.get_data()?;
        if chunk.is_empty() {
            if let Some(started) = diagnostic_started {
                bounded_pipe_diagnostic_record(
                    started,
                    BoundedPipeEvent::StdoutLast,
                    None,
                    Some(response.len()),
                );
            }
            break;
        }
        let first = response.is_empty();
        response.extend_from_slice(chunk);
        if let Some(started) = diagnostic_started {
            bounded_pipe_diagnostic_record(
                started,
                if first {
                    BoundedPipeEvent::StdoutFirst
                } else {
                    BoundedPipeEvent::StdoutProgress
                },
                None,
                Some(response.len()),
            );
        }
        if response.len() > MAX_RESPONSE_BYTES {
            return Err(capnp::Error::failed(format!(
                "cell response exceeded {MAX_RESPONSE_BYTES} bytes"
            ))
            .into());
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::new_registry;
    use crate::{ByteStreamImpl, ProcessImpl, StreamMode};
    use authority::{GraftBuilder, MembraneServer};
    use capnp::private::capability::ResponseHook;
    use futures::{stream, StreamExt};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use tokio::io::{self, AsyncWriteExt};
    use tokio::sync::{oneshot, watch};

    const TEST_BYTECODE_CID: &str = "bafkr4if3s6yv23hd3hgfvftj2g2uwdrqazv53p36p5lqyy7n77d5t5p54a";

    #[test]
    fn response_replaces_guest_cell_headers_and_preserves_cookies() {
        let cgi = parse_response(
            b"X-Wetware-Cell: first\r\n\
              Set-Cookie: a=1\r\n\
              x-WETWARE-cell: second\r\n\
              Set-Cookie: b=2\r\n\
              content-type: text/html\r\n\r\nbody",
        );
        let (tx, mut rx) = oneshot::channel();
        send_response(tx, cgi, TEST_BYTECODE_CID.into());
        assert_eq!(
            rx.try_recv().unwrap().headers,
            [
                ("Set-Cookie".into(), "a=1".into()),
                ("Set-Cookie".into(), "b=2".into()),
                ("content-type".into(), "text/html".into()),
                ("X-Wetware-Cell".into(), TEST_BYTECODE_CID.into()),
            ]
        );
    }

    /// Build an EpochGuard at seq=1 paired with its sender.
    fn test_epoch_guard() -> (
        tokio::sync::watch::Sender<authority::Epoch>,
        authority::EpochGuard,
    ) {
        let epoch = authority::Epoch {
            seq: 1,
            head: vec![],
            root: None,
        };
        let (tx, rx) = tokio::sync::watch::channel(epoch);
        let guard = authority::EpochGuard {
            issued_seq: 1,
            receiver: rx,
        };
        (tx, guard)
    }

    fn minimal_membrane() -> system_capnp::membrane::Client {
        let epoch = authority::Epoch {
            seq: 1,
            head: Vec::new(),
            root: None,
        };
        let (_tx, rx) = watch::channel(epoch);
        authority::membrane_client(rx, b"test-peer")
    }

    struct ExtrasBuilder {
        capability: capnp::capability::Client,
    }

    impl GraftBuilder for ExtrasBuilder {
        fn build(
            &self,
            _guard: &EpochGuard,
            mut builder: system_capnp::membrane::graft_results::Builder<'_>,
        ) -> Result<(), capnp::Error> {
            builder.set_peer_id(b"test-peer");
            let mut extra = builder.reborrow().init_extras(1).get(0);
            extra.set_name("application-extra");
            extra
                .init_cap()
                .set_as_capability(self.capability.clone().hook);
            Ok(())
        }
    }

    fn extras_membrane() -> system_capnp::membrane::Client {
        let epoch = authority::Epoch {
            seq: 1,
            head: Vec::new(),
            root: None,
        };
        let (_tx, rx) = watch::channel(epoch);
        capnp_rpc::new_client(MembraneServer::new(
            rx,
            ExtrasBuilder {
                capability: stub_executor().client,
            },
        ))
    }

    struct StatefulBuilder {
        grafts: Rc<Cell<u32>>,
    }

    impl GraftBuilder for StatefulBuilder {
        fn build(
            &self,
            _guard: &EpochGuard,
            mut builder: system_capnp::membrane::graft_results::Builder<'_>,
        ) -> Result<(), capnp::Error> {
            let graft = self.grafts.get() + 1;
            self.grafts.set(graft);
            builder.set_peer_id(&graft.to_be_bytes());
            Ok(())
        }
    }

    fn stateful_membrane(grafts: Rc<Cell<u32>>) -> system_capnp::membrane::Client {
        let epoch = authority::Epoch {
            seq: 1,
            head: Vec::new(),
            root: None,
        };
        let (_tx, rx) = watch::channel(epoch);
        capnp_rpc::new_client(MembraneServer::new(rx, StatefulBuilder { grafts }))
    }

    fn guard_for(
        tx: &tokio::sync::watch::Sender<authority::Epoch>,
        issued_seq: u64,
    ) -> authority::EpochGuard {
        authority::EpochGuard {
            issued_seq,
            receiver: tx.subscribe(),
        }
    }

    fn advance_epoch(tx: &tokio::sync::watch::Sender<authority::Epoch>, seq: u64) {
        tx.send_replace(authority::Epoch {
            seq,
            head: vec![],
            root: None,
        });
    }

    async fn register_test_route(
        registry: &RouteRegistry,
        guard: authority::EpochGuard,
        prefix: &str,
    ) -> RegistrationId {
        let listener: system_capnp::http_listener::Client =
            capnp_rpc::new_client(HttpListenerImpl::new(guard, registry.clone()));
        let mut req = listener.listen_request();
        req.get().set_executor(stub_executor());
        req.get().set_prefix(prefix);
        req.get().set_membrane(minimal_membrane());
        req.send()
            .promise
            .await
            .expect("test route registration should succeed");
        registry
            .read()
            .expect("registry lock")
            .get(prefix)
            .expect("registered route")
            .registration_id()
    }

    async fn wait_for_route_count(registry: &RouteRegistry, expected: usize) {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if registry.read().expect("registry lock").len() == expected {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "route count did not reach {expected}; current count is {}",
                registry.read().expect("registry lock").len()
            )
        });
    }

    async fn wait_for_live_route_count(registry: &RouteRegistry, expected: usize) {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if dispatch::live_route_count(registry) == Ok(expected) {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "live route count did not reach {expected}; current count is {:?}",
                dispatch::live_route_count(registry)
            )
        });
    }

    /// Stub Executor that errors on spawn. Route-registration tests do not spawn.
    struct StubExecutor;

    #[allow(refining_impl_trait)]
    impl system_capnp::executor::Server for StubExecutor {
        fn spawn(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::executor::SpawnParams,
            _results: system_capnp::executor::SpawnResults,
        ) -> Promise<(), capnp::Error> {
            Promise::err(capnp::Error::failed("stub executor".into()))
        }

        fn bytecode_cid(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::executor::BytecodeCidParams,
            mut results: system_capnp::executor::BytecodeCidResults,
        ) -> Promise<(), capnp::Error> {
            results.get().set_cid(TEST_BYTECODE_CID);
            Promise::ok(())
        }
    }

    fn stub_executor() -> system_capnp::executor::Client {
        capnp_rpc::new_client(StubExecutor)
    }

    struct RecordingExecutor {
        observed_membranes: Rc<RefCell<Vec<system_capnp::membrane::Client>>>,
    }

    #[allow(refining_impl_trait)]
    impl system_capnp::executor::Server for RecordingExecutor {
        fn spawn(
            self: capnp::capability::Rc<Self>,
            params: system_capnp::executor::SpawnParams,
            mut results: system_capnp::executor::SpawnResults,
        ) -> Promise<(), capnp::Error> {
            let params = pry!(params.get());
            let membrane = pry!(params.get_membrane());
            self.observed_membranes.borrow_mut().push(membrane);

            let (stdout_stream, mut stdout_writer) = io::duplex(1024);
            tokio::task::spawn_local(async move {
                stdout_writer
                    .write_all(b"Content-Type: application/json\r\n\r\n{}")
                    .await
                    .expect("write CGI fixture");
                stdout_writer.shutdown().await.expect("close CGI fixture");
            });
            let (kill_tx, _kill_rx) = watch::channel(false);
            results
                .get()
                .set_process(process_with_stdout(stdout_stream, kill_tx));
            Promise::ok(())
        }

        fn with_limits(
            self: capnp::capability::Rc<Self>,
            params: system_capnp::executor::WithLimitsParams,
            mut results: system_capnp::executor::WithLimitsResults,
        ) -> Promise<(), capnp::Error> {
            // This fixture supports only the all-inherit derivations used below.
            let params = pry!(params.get());
            if params.has_lifetime() || params.has_per_epoch() {
                return Promise::err(capnp::Error::unimplemented("test limits".into()));
            }
            results
                .get()
                .set_executor(capnp_rpc::new_client_from_rc(self));
            Promise::ok(())
        }

        fn bytecode_cid(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::executor::BytecodeCidParams,
            mut results: system_capnp::executor::BytecodeCidResults,
        ) -> Promise<(), capnp::Error> {
            results.get().set_cid(TEST_BYTECODE_CID);
            Promise::ok(())
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum CidPreflightOutcome {
        RpcFailure,
        UnreadableField,
        InvalidUtf8,
        InvalidCid,
    }

    struct UnreadableCidFieldProcess;
    impl system_capnp::process::Server for UnreadableCidFieldProcess {}

    struct GatedCidExecutor {
        outcome: CidPreflightOutcome,
        gate: RefCell<Option<oneshot::Receiver<()>>>,
    }

    #[allow(refining_impl_trait)]
    impl system_capnp::executor::Server for GatedCidExecutor {
        fn bytecode_cid(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::executor::BytecodeCidParams,
            mut results: system_capnp::executor::BytecodeCidResults,
        ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
            let gate = self.gate.borrow_mut().take().expect("single CID request");
            let outcome = self.outcome;
            async move {
                gate.await
                    .map_err(|_| capnp::Error::failed("CID test gate dropped".into()))?;
                match outcome {
                    CidPreflightOutcome::RpcFailure => {
                        Err(capnp::Error::failed("CID preflight failed".into()))
                    }
                    CidPreflightOutcome::UnreadableField => {
                        // Keep the result root readable while placing a capability
                        // pointer where the CID text pointer belongs.
                        let root = results.hook.get()?;
                        let mut malformed =
                            root.get_as::<system_capnp::executor::spawn_results::Builder<'_>>()?;
                        malformed.set_process(capnp_rpc::new_client(UnreadableCidFieldProcess));
                        Ok(())
                    }
                    CidPreflightOutcome::InvalidUtf8 => {
                        results.get().set_cid(capnp::text::Reader(&[0xff]));
                        Ok(())
                    }
                    CidPreflightOutcome::InvalidCid => {
                        results.get().set_cid("not-a-cid");
                        Ok(())
                    }
                }
            }
        }
    }

    struct UnreadableCidResponse;

    impl ResponseHook for UnreadableCidResponse {
        fn get(&self) -> capnp::Result<capnp::any_pointer::Reader<'_>> {
            Err(capnp::Error::failed("unreadable CID response".into()))
        }
    }

    async fn assert_failed_cid_preflight_rejects_listen(outcome: CidPreflightOutcome) {
        let (_epoch_tx, guard) = test_epoch_guard();
        let registry = new_registry();
        let listener: system_capnp::http_listener::Client =
            capnp_rpc::new_client(HttpListenerImpl::new(guard, registry.clone()));
        let (gate_tx, gate_rx) = oneshot::channel();
        let executor: system_capnp::executor::Client = capnp_rpc::new_client(GatedCidExecutor {
            outcome,
            gate: RefCell::new(Some(gate_rx)),
        });
        let mut request = listener.listen_request();
        request.get().set_executor(executor);
        request.get().set_prefix("/preflight");
        request.get().set_membrane(minimal_membrane());
        gate_tx.send(()).expect("release CID preflight");
        let error = match request.send().promise.await {
            Ok(_) => panic!("failed CID preflight must reject listen"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("CID") || error.to_string().contains("cid"));
        wait_for_route_count(&registry, 0).await;
        assert_eq!(dispatch::live_route_count(&registry), Ok(0));
        assert!(
            registry.read().expect("registry lock").is_empty(),
            "failed {outcome:?} preflight must not install a route"
        );
    }

    #[tokio::test]
    async fn failed_cid_preflights_never_become_live_and_release_their_routes() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                for outcome in [
                    CidPreflightOutcome::RpcFailure,
                    CidPreflightOutcome::InvalidUtf8,
                    CidPreflightOutcome::InvalidCid,
                ] {
                    assert_failed_cid_preflight_rejects_listen(outcome).await;
                }
            })
            .await;
    }

    #[tokio::test]
    async fn unreadable_cid_field_never_becomes_live_and_releases_its_route() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(assert_failed_cid_preflight_rejects_listen(
                CidPreflightOutcome::UnreadableField,
            ))
            .await;
    }

    #[test]
    fn unreadable_cid_response_fails_without_marking_the_route_live() {
        let registry = new_registry();
        let (_epoch_tx, guard) = test_epoch_guard();
        let (tx, _rx) = mpsc::channel(1);
        let registration = RouteRegistration::install_pending(
            registry.clone(),
            "/unreadable".into(),
            tx,
            guard,
            None,
        )
        .expect("install pending route");
        let pending = registry
            .read()
            .expect("registry lock")
            .get("/unreadable")
            .cloned()
            .expect("pending route");
        let response = capnp::capability::Response::<
            system_capnp::executor::bytecode_cid_results::Owned,
        >::new(Box::new(UnreadableCidResponse));

        let error = read_preflight_bytecode_cid(&response).expect_err("response read must fail");
        assert!(
            error.contains("failed to read bytecode CID response"),
            "{error}"
        );
        assert!(!pending.is_live());
        drop(registration);
        assert!(registry.read().expect("registry lock").is_empty());
        assert!(!pending.is_live());
    }

    struct ProcessExecutor {
        process: system_capnp::process::Client,
    }

    #[allow(refining_impl_trait)]
    impl system_capnp::executor::Server for ProcessExecutor {
        fn spawn(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::executor::SpawnParams,
            mut results: system_capnp::executor::SpawnResults,
        ) -> Promise<(), capnp::Error> {
            results.get().set_process(self.process.clone());
            Promise::ok(())
        }
    }

    fn executor_for_process(
        process: system_capnp::process::Client,
    ) -> system_capnp::executor::Client {
        capnp_rpc::new_client(ProcessExecutor { process })
    }

    fn test_request() -> CgiRequest {
        let (response_tx, _response_rx) = oneshot::channel();
        CgiRequest {
            method: "GET".to_string(),
            path: "/status".to_string(),
            query: String::new(),
            headers: vec![("host".to_string(), "localhost:2080".to_string())],
            body: stream::empty().boxed(),
            deadline: tokio::time::Instant::now() + dispatch::WAGI_REQUEST_TIMEOUT,
            work: crate::ConnectionBudget::default().try_acquire().unwrap(),
            body_reservation: Arc::new(tokio::sync::Semaphore::new(0))
                .try_acquire_many_owned(0)
                .unwrap(),
            response_tx,
        }
    }

    fn process_with_stdout(
        stdout_stream: io::DuplexStream,
        kill_tx: watch::Sender<bool>,
    ) -> system_capnp::process::Client {
        let (stdin_stream, _stdin_peer) = io::duplex(64 * 1024);
        let (stderr_stream, _stderr_peer) = io::duplex(1);
        let stdin = capnp_rpc::new_client(ByteStreamImpl::new(stdin_stream, StreamMode::WriteOnly));
        let stdout =
            capnp_rpc::new_client(ByteStreamImpl::new(stdout_stream, StreamMode::ReadOnly));
        let stderr =
            capnp_rpc::new_client(ByteStreamImpl::new(stderr_stream, StreamMode::ReadOnly));
        let (cleanup, observer) = crate::cleanup_channel();
        cleanup.cleaned(0);
        capnp_rpc::new_client(ProcessImpl::new(
            stdin,
            stdout,
            stderr,
            observer,
            crate::TerminationHandle::new(kill_tx),
        ))
    }

    struct HangingKillProcess {
        stdin: system_capnp::byte_stream::Client,
        stdout: system_capnp::byte_stream::Client,
        stderr: system_capnp::byte_stream::Client,
    }

    #[allow(refining_impl_trait)]
    impl system_capnp::process::Server for HangingKillProcess {
        fn stdin(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::process::StdinParams,
            mut results: system_capnp::process::StdinResults,
        ) -> Promise<(), capnp::Error> {
            results.get().set_stream(self.stdin.clone());
            Promise::ok(())
        }

        fn stdout(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::process::StdoutParams,
            mut results: system_capnp::process::StdoutResults,
        ) -> Promise<(), capnp::Error> {
            results.get().set_stream(self.stdout.clone());
            Promise::ok(())
        }

        fn stderr(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::process::StderrParams,
            mut results: system_capnp::process::StderrResults,
        ) -> Promise<(), capnp::Error> {
            results.get().set_stream(self.stderr.clone());
            Promise::ok(())
        }

        fn wait(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::process::WaitParams,
            _results: system_capnp::process::WaitResults,
        ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
            std::future::pending()
        }

        fn bootstrap(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::process::BootstrapParams,
            _results: system_capnp::process::BootstrapResults,
        ) -> Promise<(), capnp::Error> {
            Promise::err(capnp::Error::failed("no bootstrap".into()))
        }

        fn kill(
            self: capnp::capability::Rc<Self>,
            _params: system_capnp::process::KillParams,
            _results: system_capnp::process::KillResults,
        ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
            std::future::pending()
        }
    }

    fn hanging_kill_process(stdout_stream: io::DuplexStream) -> system_capnp::process::Client {
        let (stdin_stream, _stdin_peer) = io::duplex(64 * 1024);
        let (stderr_stream, _stderr_peer) = io::duplex(1);
        let stdin = capnp_rpc::new_client(ByteStreamImpl::new(stdin_stream, StreamMode::WriteOnly));
        let stdout =
            capnp_rpc::new_client(ByteStreamImpl::new(stdout_stream, StreamMode::ReadOnly));
        let stderr =
            capnp_rpc::new_client(ByteStreamImpl::new(stderr_stream, StreamMode::ReadOnly));
        capnp_rpc::new_client(HangingKillProcess {
            stdin,
            stdout,
            stderr,
        })
    }

    async fn response_for_process(
        process: system_capnp::process::Client,
        timeout: Duration,
    ) -> CgiResponse {
        let executor = executor_for_process(process);
        let (response_tx, response_rx) = oneshot::channel();
        let req = CgiRequest {
            response_tx,
            deadline: tokio::time::Instant::now() + timeout,
            ..test_request()
        };
        tokio::task::spawn_local(async move {
            handle_one_request(
                &executor,
                &minimal_membrane(),
                req,
                TEST_BYTECODE_CID.into(),
                std::future::pending(),
            )
            .await;
        });
        response_rx.await.unwrap()
    }

    #[tokio::test]
    async fn unconfirmed_wagi_cleanup_retires_only_the_work_slot() {
        struct UnobservableProcess;
        impl system_capnp::process::Server for UnobservableProcess {}

        tokio::task::LocalSet::new()
            .run_until(async {
                let process = capnp_rpc::new_client(UnobservableProcess);
                let budget = crate::ConnectionBudget::new(1).unwrap();
                let bytes = Arc::new(tokio::sync::Semaphore::new(1));
                let (response_tx, response_rx) = oneshot::channel();
                let req = CgiRequest {
                    work: budget.try_acquire().unwrap(),
                    body: stream::iter([Ok(bytes::Bytes::from_static(&[42]))]).boxed(),
                    body_reservation: bytes.clone().try_acquire_owned().unwrap(),
                    response_tx,
                    ..test_request()
                };
                handle_one_request(
                    &executor_for_process(process),
                    &minimal_membrane(),
                    req,
                    TEST_BYTECODE_CID.into(),
                    std::future::pending(),
                )
                .await;
                assert_eq!(response_rx.await.unwrap().status, 502);
                assert!(budget.try_acquire().is_err());
                assert_eq!(bytes.available_permits(), 1);
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_during_spawn_keeps_ownership_of_late_child() {
        struct DelayedExecutor {
            process: system_capnp::process::Client,
            gate: RefCell<Option<oneshot::Receiver<()>>>,
        }

        impl system_capnp::executor::Server for DelayedExecutor {
            async fn spawn(
                self: Rc<Self>,
                _params: system_capnp::executor::SpawnParams,
                mut results: system_capnp::executor::SpawnResults,
            ) -> capnp::Result<()> {
                let gate = self.gate.take().unwrap();
                gate.await.unwrap();
                results.get().set_process(self.process.clone());
                Ok(())
            }
        }

        tokio::task::LocalSet::new()
            .run_until(async {
                let (stdout, _writer) = io::duplex(16);
                let (kill_tx, kill_rx) = watch::channel(false);
                let process = process_with_stdout(stdout, kill_tx);
                // Keep a separate owner so dropping the RPC task cannot signal kill.
                let _retained = process.clone();
                let (release, gate) = oneshot::channel();
                let executor = capnp_rpc::new_client(DelayedExecutor {
                    process,
                    gate: RefCell::new(Some(gate)),
                });
                let budget = crate::ConnectionBudget::new(1).unwrap();
                let (response_tx, response_rx) = oneshot::channel();
                let req = CgiRequest {
                    response_tx,
                    work: budget.try_acquire().unwrap(),
                    ..test_request()
                };
                let task = tokio::task::spawn_local(async move {
                    handle_one_request(
                        &executor,
                        &minimal_membrane(),
                        req,
                        TEST_BYTECODE_CID.into(),
                        std::future::pending(),
                    )
                    .await;
                });
                let response = tokio::time::timeout(
                    dispatch::WAGI_REQUEST_TIMEOUT + Duration::from_secs(1),
                    response_rx,
                )
                .await
                .expect("the deadline must cover pending spawn")
                .unwrap();
                assert_eq!(response.status, 504);
                assert!(budget.try_acquire().is_err());
                release.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(1), task)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(*kill_rx.borrow());
                assert!(budget.try_acquire().is_ok());
            })
            .await;
    }

    #[tokio::test]
    async fn wagi_request_completes_before_timeout() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (stdout_stream, mut stdout_writer) = io::duplex(64 * 1024);
                let (kill_tx, kill_rx) = watch::channel(false);
                let process = process_with_stdout(stdout_stream, kill_tx);
                let retained_owner = process.clone();
                tokio::task::spawn_local(async move {
                    stdout_writer
                        .write_all(b"Status: 201 Created\r\nContent-Type: text/plain\r\n\r\nok")
                        .await
                        .expect("write CGI response");
                    stdout_writer.shutdown().await.expect("close stdout");
                });

                let response = response_for_process(process, Duration::from_secs(1)).await;

                assert_eq!(response.status, 201);
                assert_eq!(response.body, b"ok");
                assert!(!*kill_rx.borrow(), "normal request should not be killed");
                drop(retained_owner);
                assert!(
                    *kill_rx.borrow(),
                    "final owner release requests termination"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn wagi_request_timeout_kills_process_and_returns_504() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (stdout_stream, _stdout_writer) = io::duplex(64 * 1024);
                let (kill_tx, mut kill_rx) = watch::channel(false);
                let process = process_with_stdout(stdout_stream, kill_tx);

                let response = response_for_process(process, Duration::from_millis(20)).await;

                assert_eq!(response.status, 504);
                assert!(
                    String::from_utf8_lossy(&response.body).contains("timed out"),
                    "timeout response body should explain the failure"
                );
                assert!(
                    tokio::time::timeout(Duration::from_secs(1), kill_rx.changed())
                        .await
                        .expect("kill signal should arrive")
                        .is_ok(),
                    "kill watch should stay open"
                );
                assert!(
                    *kill_rx.borrow(),
                    "timeout path should call process.kill() best-effort"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn wagi_timeout_returns_504_even_when_kill_rpc_hangs() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (stdout_stream, _stdout_writer) = io::duplex(64 * 1024);
                let process = hanging_kill_process(stdout_stream);

                let response = tokio::time::timeout(
                    Duration::from_millis(250),
                    response_for_process(process, Duration::from_millis(20)),
                )
                .await
                .expect("hung kill RPC should not delay timeout response");

                assert_eq!(response.status, 504);
            })
            .await;
    }

    #[tokio::test]
    async fn oversized_wagi_response_still_kills_and_returns_502() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (stdout_stream, mut stdout_writer) = io::duplex(64 * 1024);
                let (kill_tx, mut kill_rx) = watch::channel(false);
                let process = process_with_stdout(stdout_stream, kill_tx);
                tokio::task::spawn_local(async move {
                    let oversized = vec![b'x'; MAX_RESPONSE_BYTES + 1];
                    stdout_writer
                        .write_all(&oversized)
                        .await
                        .expect("write oversized response");
                    stdout_writer.shutdown().await.expect("close stdout");
                });

                let response = response_for_process(process, Duration::from_secs(5)).await;

                assert_eq!(response.status, 502);
                assert!(
                    String::from_utf8_lossy(&response.body).contains("exceeded"),
                    "oversized response should keep existing error mapping"
                );
                assert!(
                    tokio::time::timeout(Duration::from_secs(1), kill_rx.changed())
                        .await
                        .expect("kill signal should arrive")
                        .is_ok(),
                    "kill watch should stay open"
                );
                assert!(
                    *kill_rx.borrow(),
                    "oversized response path should still kill the process"
                );
            })
            .await;
    }

    /// `HttpListener.listen` accepts a Membrane with no delegated authority.
    #[tokio::test]
    async fn test_http_listener_listen_with_minimal_membrane_registers_route() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_tx, guard) = test_epoch_guard();
                let registry = new_registry();
                let listener_impl = HttpListenerImpl::new(guard, registry.clone());
                let listener: system_capnp::http_listener::Client =
                    capnp_rpc::new_client(listener_impl);

                let mut req = listener.listen_request();
                req.get().set_executor(stub_executor());
                req.get().set_prefix("/status");
                req.get().set_membrane(minimal_membrane());

                req.send()
                    .promise
                    .await
                    .expect("listen with a minimal Membrane should succeed");

                let routes = registry.read().expect("registry not poisoned");
                assert!(
                    routes.contains_key("/status"),
                    "route /status should be registered"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn test_http_listener_listen_without_membrane_fails_closed() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_tx, guard) = test_epoch_guard();
                let registry = new_registry();
                let listener: system_capnp::http_listener::Client =
                    capnp_rpc::new_client(HttpListenerImpl::new(guard, registry.clone()));

                let mut request = listener.listen_request();
                request.get().set_executor(stub_executor());
                request.get().set_prefix("/missing-membrane");

                assert!(request.send().promise.await.is_err());
                assert!(registry.read().expect("registry lock").is_empty());
            })
            .await;
    }

    /// `HttpListener.listen` accepts a Membrane with a dynamic application extra.
    #[tokio::test]
    async fn test_http_listener_listen_with_extras_membrane_registers_route() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_tx, guard) = test_epoch_guard();
                let registry = new_registry();
                let listener_impl = HttpListenerImpl::new(guard, registry.clone());
                let listener: system_capnp::http_listener::Client =
                    capnp_rpc::new_client(listener_impl);

                let mut req = listener.listen_request();
                req.get().set_executor(stub_executor());
                req.get().set_prefix("/status");
                req.get().set_membrane(extras_membrane());

                req.send()
                    .promise
                    .await
                    .expect("listen with dynamic extras should succeed");

                let routes = registry.read().expect("registry not poisoned");
                assert!(
                    routes.contains_key("/status"),
                    "route /status should be registered"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn registration_membrane_is_reused_for_every_request_child() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_tx, guard) = test_epoch_guard();
                let registry = new_registry();
                let listener: system_capnp::http_listener::Client =
                    capnp_rpc::new_client(HttpListenerImpl::new(guard, registry.clone()));
                let observed_membranes = Rc::new(RefCell::new(Vec::new()));
                let executor: system_capnp::executor::Client =
                    capnp_rpc::new_client(RecordingExecutor {
                        observed_membranes: observed_membranes.clone(),
                    });

                let grafts = Rc::new(Cell::new(0));
                let mut listen = listener.listen_request();
                listen.get().set_executor(executor);
                listen.get().set_prefix("/fixed");
                listen.get().set_membrane(stateful_membrane(grafts.clone()));
                listen
                    .send()
                    .promise
                    .await
                    .expect("register fixed Membrane");
                assert_eq!(
                    grafts.get(),
                    0,
                    "HTTP registration must not inspect the supplied Membrane"
                );

                let route = registry
                    .read()
                    .expect("registry lock")
                    .get("/fixed")
                    .map(|entry| entry.sender())
                    .expect("fixed route");
                for _ in 0..2 {
                    let (response_tx, response_rx) = oneshot::channel();
                    route
                        .send(CgiRequest {
                            method: "GET".into(),
                            path: "/fixed".into(),
                            query: String::new(),
                            headers: Vec::new(),
                            response_tx,
                            ..test_request()
                        })
                        .await
                        .expect("dispatch fixed-template request");
                    let response = response_rx.await.expect("CGI response");
                    assert_eq!(response.status, 200);
                    assert!(response.headers.iter().any(|(name, value)| {
                        name == "X-Wetware-Cell" && value == TEST_BYTECODE_CID
                    }));
                }

                let observed = observed_membranes.take();
                assert_eq!(observed.len(), 2);
                assert_eq!(
                    grafts.get(),
                    0,
                    "HTTP child spawning must forward without grafting"
                );
                for (index, membrane) in observed.into_iter().enumerate() {
                    let response = membrane
                        .graft_request()
                        .send()
                        .promise
                        .await
                        .expect("delegated Membrane graft");
                    let graft = response.get().expect("graft results");
                    assert_eq!(
                        graft.get_peer_id().expect("stateful peerId"),
                        &((index + 1) as u32).to_be_bytes()
                    );
                }
                assert_eq!(
                    grafts.get(),
                    2,
                    "each HTTP child must reach the supplied Membrane server"
                );
            })
            .await;
    }

    struct ListenerGrant {
        executor: system_capnp::executor::Client,
        listener: system_capnp::http_listener::Client,
    }

    impl system_capnp::membrane::Server for ListenerGrant {
        async fn graft(
            self: Rc<Self>,
            _: system_capnp::membrane::GraftParams,
            mut results: system_capnp::membrane::GraftResults,
        ) -> capnp::Result<()> {
            let mut grant = results.get();
            grant
                .reborrow()
                .init_network()
                .init_http()
                .set_listener(self.listener.clone());
            let mut extra = grant.init_extras(1).get(0);
            extra.set_name("handler");
            extra
                .init_cap()
                .set_as_capability(self.executor.client.clone().hook);
            Ok(())
        }
    }

    #[tokio::test]
    async fn listener_keeps_executor_policy_on_same_lineage_handoff() -> capnp::Result<()> {
        use authority::{auth_capnp, KeyMethodAuthorization, TerminalServer};
        use capnp::capability::FromClientHook;
        use capnp::traits::HasTypeId;
        use membrane::MethodKey;
        use system_capnp::{executor, http_listener};

        tokio::task::LocalSet::new()
            .run_until(async {
                for allow_spawn in [false, true] {
                    let (_epoch, guard) = test_epoch_guard();
                    let registry = new_registry();
                    let calls = Rc::new(RefCell::new(Vec::new()));
                    let session: system_capnp::membrane::Client =
                        capnp_rpc::new_client(ListenerGrant {
                            listener: capnp_rpc::new_client(HttpListenerImpl::new(
                                guard.clone(),
                                registry.clone(),
                            )),
                            executor: capnp_rpc::new_client(RecordingExecutor {
                                observed_membranes: calls.clone(),
                            }),
                        });
                    let (key, signer) = crate::graft::terminal_test_signer(guard.clone());
                    let mut methods = std::collections::HashSet::from([
                        MethodKey::new(system_capnp::membrane::Client::TYPE_ID, 0),
                        MethodKey::new(http_listener::Client::TYPE_ID, 0),
                        MethodKey::new(executor::Client::TYPE_ID, 1),
                        MethodKey::new(executor::Client::TYPE_ID, 2),
                    ]);
                    if allow_spawn {
                        methods.insert(MethodKey::new(executor::Client::TYPE_ID, 0));
                    }
                    let authority = KeyMethodAuthorization::new(
                        guard.receiver.clone(),
                        [(key, "handler".into(), methods)],
                    );
                    let terminal: auth_capnp::terminal::Client<auth_capnp::opaque_session::Owned> =
                        capnp_rpc::new_client(TerminalServer::with_policy(
                            Box::new(authority.clone()),
                            session.cast_to(),
                            auth::SigningDomain::terminal_membrane(),
                            guard.receiver,
                        ));
                    let mut login = terminal.login_request();
                    login.get().set_signer(signer);
                    let login = login.send().promise.await?;
                    let session: system_capnp::membrane::Client =
                        login.get()?.get_session()?.cast_to();
                    let grant = session.graft_request().send().promise.await?;
                    let grant = grant.get()?;
                    let executor: executor::Client =
                        authority::get_extra(&grant.get_extras()?, "handler")?;
                    let listener = grant.get_network()?.get_http().get_listener()?;
                    let derived = executor.with_limits_request().send();
                    let promised = derived.pipeline.get_executor();
                    let nested = promised.with_limits_request().send();
                    let early_denied = (!allow_spawn)
                        .then(|| nested.pipeline.get_executor().spawn_request().send());
                    let resolved = derived.promise.await?.get()?.get_executor()?;
                    let descendant = nested.promise.await?.get()?.get_executor()?;
                    if let Some(early) = early_denied {
                        let denied = early.promise.await.err().expect("pipelined spawn denied");
                        assert_eq!(
                            membrane::denied_method_key(&denied),
                            Some((executor::Client::TYPE_ID, 0))
                        );
                        for client in [&executor, &promised, &resolved, &descendant] {
                            let error = client
                                .spawn_request()
                                .send()
                                .promise
                                .await
                                .err()
                                .expect("derive-only view");
                            assert_eq!(
                                membrane::denied_method_key(&error),
                                Some((executor::Client::TYPE_ID, 0))
                            );
                        }
                    }
                    let mut listen = listener.listen_request();
                    listen.get().set_executor(descendant.clone());
                    listen.get().set_prefix("/guarded");
                    listen.get().set_membrane(minimal_membrane());
                    listen.send().promise.await?;

                    let sender = registry.read().unwrap()["/guarded"].sender();
                    // Dispatch through the installed route both before and after revocation.
                    for revoked in [false, true] {
                        if revoked {
                            assert!(authority.revoke(&key));
                        }
                        let (response_tx, response) = oneshot::channel();
                        sender
                            .send(CgiRequest {
                                method: "GET".into(),
                                path: "/guarded".into(),
                                query: String::new(),
                                headers: Vec::new(),
                                response_tx,
                                ..test_request()
                            })
                            .await
                            .unwrap();
                        let response = response.await.unwrap();
                        // No Process methods are authorized. An admitted spawn reaches the
                        // backend exactly once and the listener then encounters that denial.
                        assert_eq!(response.status, 502);
                        let message = String::from_utf8(response.body).unwrap();
                        let expected = if revoked {
                            membrane::REVOKED_MARKER
                        } else {
                            membrane::DENIED_MARKER
                        };
                        assert!(message.contains(expected), "{message}");
                        assert_eq!(calls.borrow().len(), usize::from(allow_spawn));
                    }
                    for client in [&executor, &promised, &resolved, &descendant] {
                        let error = client
                            .with_limits_request()
                            .send()
                            .promise
                            .await
                            .err()
                            .expect("revoked Executor");
                        assert_eq!(
                            membrane::call_failure_code(&error),
                            Some(membrane::CallFailureCode::TargetRevoked)
                        );
                    }
                }
                Ok(())
            })
            .await
    }

    /// `HttpListener.listen` must fail when its `EpochGuard` is stale —
    /// matching the VatListener guard semantics.
    #[tokio::test]
    async fn test_http_listener_listen_errors_on_stale_epoch() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (tx, guard) = test_epoch_guard();
                let registry = new_registry();
                let listener_impl = HttpListenerImpl::new(guard, registry.clone());
                let listener: system_capnp::http_listener::Client =
                    capnp_rpc::new_client(listener_impl);

                // Advance the epoch past the issued seq.
                tx.send(authority::Epoch {
                    seq: 2,
                    head: vec![],
                    root: None,
                })
                .expect("epoch broadcast");

                let mut req = listener.listen_request();
                req.get().set_executor(stub_executor());
                req.get().set_prefix("/status");
                req.get().set_membrane(minimal_membrane());

                let result = req.send().promise.await;
                assert!(
                    result.is_err(),
                    "listen should fail after the epoch advances past issued seq"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn old_registration_expires_after_epoch_advance() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (tx, guard) = test_epoch_guard();
                let registry = new_registry();
                register_test_route(&registry, guard, "/status").await;
                assert_eq!(registry.read().expect("registry lock").len(), 1);
                let stale_sender = registry
                    .read()
                    .expect("registry lock")
                    .get("/status")
                    .expect("old route")
                    .sender();

                advance_epoch(&tx, 2);
                wait_for_route_count(&registry, 0).await;
                assert!(
                    !registry
                        .read()
                        .expect("registry lock")
                        .contains_key("/status"),
                    "the stale registration must become unreachable"
                );
                assert!(
                    stale_sender.send(test_request()).await.is_err(),
                    "a sender cloned before expiry must no longer reach a handler"
                );
            })
            .await;
    }

    #[test]
    fn fresh_replacement_at_same_path_survives_old_cleanup() {
        let registry = new_registry();
        let (epoch_tx, old_guard) = test_epoch_guard();
        let (old_tx, _old_rx) = mpsc::channel(1);
        let old =
            RouteRegistration::install(registry.clone(), "/status".into(), old_tx, old_guard, None)
                .unwrap();
        let old_id = old.id;

        advance_epoch(&epoch_tx, 2);
        let (fresh_tx, _fresh_rx) = mpsc::channel(1);
        let fresh = RouteRegistration::install(
            registry.clone(),
            "/status".into(),
            fresh_tx,
            guard_for(&epoch_tx, 2),
            None,
        )
        .unwrap();
        let fresh_id = fresh.id;
        assert_ne!(old_id, fresh_id);

        drop(old);

        let routes = registry.read().expect("registry lock");
        assert_eq!(routes.len(), 1);
        assert_eq!(
            routes.get("/status").map(RouteEntry::registration_id),
            Some(fresh_id),
            "late cleanup from the old epoch must not remove its replacement"
        );
        drop(routes);
        drop(fresh);
    }

    #[test]
    fn old_and_fresh_cleanup_can_race_without_removing_the_wrong_entry() {
        use std::sync::{Arc, Barrier};

        let registry = new_registry();
        let (epoch_tx, old_guard) = test_epoch_guard();
        let (old_tx, _old_rx) = mpsc::channel(1);
        let old =
            RouteRegistration::install(registry.clone(), "/status".into(), old_tx, old_guard, None)
                .unwrap();
        advance_epoch(&epoch_tx, 2);
        let (fresh_tx, _fresh_rx) = mpsc::channel(1);
        let fresh = RouteRegistration::install(
            registry.clone(),
            "/status".into(),
            fresh_tx,
            guard_for(&epoch_tx, 2),
            None,
        )
        .unwrap();

        let barrier = Arc::new(Barrier::new(3));
        let (old_removed, fresh_removed) = std::thread::scope(|scope| {
            let old_barrier = barrier.clone();
            let old_cleanup = scope.spawn(move || {
                old_barrier.wait();
                old.remove_if_owned()
            });
            let fresh_barrier = barrier.clone();
            let fresh_cleanup = scope.spawn(move || {
                fresh_barrier.wait();
                fresh.remove_if_owned()
            });
            barrier.wait();
            (
                old_cleanup.join().expect("old cleanup thread"),
                fresh_cleanup.join().expect("fresh cleanup thread"),
            )
        });

        assert!(
            !old_removed,
            "the old cleanup must lose compare-and-remove after replacement"
        );
        assert!(
            fresh_removed,
            "the current registration must remove its own entry"
        );
        assert!(registry.read().expect("registry lock").is_empty());
    }

    #[tokio::test]
    async fn restart_leaves_exactly_one_live_replacement_route() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (tx, old_guard) = test_epoch_guard();
                let registry = new_registry();
                let old_id = register_test_route(&registry, old_guard, "/status").await;

                advance_epoch(&tx, 2);
                let fresh_id = register_test_route(&registry, guard_for(&tx, 2), "/status").await;
                assert_ne!(old_id, fresh_id);

                // Give the old registration's stale cleanup a chance to run
                // after the replacement has become live.
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;

                let routes = registry.read().expect("registry lock");
                assert_eq!(routes.len(), 1);
                assert_eq!(
                    routes.get("/status").map(RouteEntry::registration_id),
                    Some(fresh_id)
                );
            })
            .await;
    }

    #[tokio::test]
    async fn failed_replacement_init_leaves_no_stale_live_route() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (tx, old_guard) = test_epoch_guard();
                let registry = new_registry();
                register_test_route(&registry, old_guard, "/status").await;

                // A failed replacement init never calls listen. Expiry of the
                // old registration must therefore leave no route that a
                // readiness check could mistake for the replacement.
                advance_epoch(&tx, 2);
                wait_for_route_count(&registry, 0).await;
                assert!(registry.read().expect("registry lock").is_empty());
            })
            .await;
    }

    #[tokio::test]
    async fn failed_session_after_registration_invalidates_and_removes_replacement_route() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_epoch_tx, guard) = test_epoch_guard();
                let registry = new_registry();
                let (session_tx, session_rx) = watch::channel(());
                let listener: system_capnp::http_listener::Client = capnp_rpc::new_client(
                    HttpListenerImpl::new_scoped(guard, registry.clone(), session_rx),
                );
                let mut request = listener.listen_request();
                request.get().set_executor(stub_executor());
                request.get().set_prefix("/status");
                request.get().set_membrane(minimal_membrane());
                request
                    .send()
                    .promise
                    .await
                    .expect("replacement registers before later init failure");

                wait_for_live_route_count(&registry, 1).await;
                assert_eq!(dispatch::live_route_count(&registry), Ok(1));
                drop(session_tx);
                assert_eq!(
                    dispatch::live_route_count(&registry),
                    Ok(0),
                    "session failure must stop readiness before async lease cleanup"
                );
                wait_for_route_count(&registry, 0).await;
                assert!(
                    registry.read().expect("registry lock").is_empty(),
                    "the failed replacement session must release its owned route"
                );
            })
            .await;
    }

    #[test]
    fn dropping_registration_removes_only_that_registration() {
        let registry = new_registry();
        let (_epoch_tx, guard) = test_epoch_guard();
        let (status_tx, _status_rx) = mpsc::channel(1);
        let status = RouteRegistration::install(
            registry.clone(),
            "/status".into(),
            status_tx,
            guard.clone(),
            None,
        )
        .unwrap();
        let (other_tx, _other_rx) = mpsc::channel(1);
        let other =
            RouteRegistration::install(registry.clone(), "/other".into(), other_tx, guard, None)
                .unwrap();
        let other_id = other.id;

        drop(status);

        let routes = registry.read().expect("registry lock");
        assert!(!routes.contains_key("/status"));
        assert_eq!(routes.len(), 1);
        assert_eq!(
            routes.get("/other").map(RouteEntry::registration_id),
            Some(other_id)
        );
        drop(routes);
        drop(other);
    }

    #[tokio::test]
    async fn repeated_epoch_changes_do_not_accumulate_routes_or_tasks() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (tx, initial_guard) = test_epoch_guard();
                let registry = new_registry();
                let mut weak_senders = Vec::new();

                for seq in 1..=7 {
                    let guard = if seq == 1 {
                        initial_guard.clone()
                    } else {
                        guard_for(&tx, seq)
                    };
                    register_test_route(&registry, guard, "/status").await;
                    weak_senders.push(
                        registry
                            .read()
                            .expect("registry lock")
                            .get("/status")
                            .expect("live route")
                            .sender()
                            .downgrade(),
                    );

                    advance_epoch(&tx, seq + 1);
                    wait_for_route_count(&registry, 0).await;
                }

                tokio::task::yield_now().await;
                assert!(registry.read().expect("registry lock").is_empty());
                assert!(
                    weak_senders.iter().all(|sender| sender.upgrade().is_none()),
                    "every expired registration task must release its request channel"
                );
            })
            .await;
    }
}
