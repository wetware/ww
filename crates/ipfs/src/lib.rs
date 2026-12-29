//! IPFS client API for interacting with IPFS nodes.
//!
//! Provides a thin HTTP wrapper around Kubo's `/api/v0/*` endpoints. This is
//! an internal helper — guests do not receive an IPFS capability. Content
//! is served to guests through the WASI virtual filesystem (`CidTree`).

use std::{
    future::Future,
    io,
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use cache::{FsCancellation, PathWriteNotOwned, PathWriteScope, PathWriteSourcePanic};
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub mod car;
pub mod cid_identity;
mod composed;
pub mod ipns;
pub mod map;
pub mod routing;
pub mod snapshot;
pub mod transfer;

use transfer::BoundedResponse;

const BUFFERED_FILE_BYTES: usize = 64 * 1024 * 1024;
const STREAM_FILE_BYTES: usize = 1024 * 1024 * 1024;
const LISTING_BYTES: usize = 4 * 1024 * 1024;

pub use composed::{parse_kubo_dag_import_response, KuboResponseLimit};

// A failed TCP connection must not hold an IPFS operation indefinitely.
const KUBO_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
// `/api/v0/id` is the readiness probe: it should be small and local. Bound
// that probe separately from content and DHT operations, which may legitimately
// transfer or resolve for much longer than a readiness interval.
const KUBO_INFO_TIMEOUT: Duration = Duration::from_secs(30);

type AcceptRecord =
    Arc<dyn Fn(libp2p_identity::PeerId, &ipns::SignedRecord) -> Result<()> + Send + Sync>;

type RetryObserver = Arc<dyn Fn(&str, u64) + Send + Sync>;

/// HTTP client for talking to a Kubo node's `/api/v0/*` endpoints.
#[derive(Clone)]
pub struct HttpClient {
    pub(crate) http_client: reqwest::Client,
    pub(crate) base_url: String,
    #[cfg(feature = "test-support")]
    block_body_pending: Option<Arc<tokio::sync::Notify>>,
    #[cfg(test)]
    cat_error_response: Option<Arc<tokio::sync::Notify>>,
}

enum PumpFailure {
    Source(anyhow::Error),
    Sink(anyhow::Error),
    Panic(PathWriteSourcePanic),
}

impl PumpFailure {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Source(error) | Self::Sink(error) => error,
            Self::Panic(error) => error.into(),
        }
    }
}

#[async_trait]
trait LocalFilePump: Send {
    async fn pump(self, file: &mut tokio::fs::File) -> std::result::Result<u64, PumpFailure>;
}

struct HttpFilePump<'a> {
    client: &'a HttpClient,
    path: &'a str,
    cancellation: Option<&'a FsCancellation>,
}

fn file_transfer_closed() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "file transfer root closed")
}

// Only use this for reads. Dropping a local file operation can discard the
// evidence required to determine whether it created a path or submitted I/O.
async fn read_while_open<T, E: Into<anyhow::Error>>(
    cancellation: Option<&FsCancellation>,
    read: impl Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    if let Some(cancellation) = cancellation {
        tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(file_transfer_closed().into()),
            result = read => result.map_err(Into::into),
        }
    } else {
        read.await.map_err(Into::into)
    }
}

async fn write_file_chunk(
    file: &mut tokio::fs::File,
    mut chunk: &[u8],
    cancellation: Option<&FsCancellation>,
) -> io::Result<()> {
    // Limit the bytes one acceptance can authorize, including when Tokio is
    // still waiting for the preceding write on this file.
    const MAX_WRITE_BYTES: usize = 64 * 1024;
    let Some(cancellation) = cancellation else {
        return file.write_all(chunk).await;
    };
    while !chunk.is_empty() {
        if !cancellation.try_accept_commit() {
            return Err(file_transfer_closed());
        }
        let count = file
            .write(&chunk[..chunk.len().min(MAX_WRITE_BYTES)])
            .await?;
        if count == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        chunk = &chunk[count..];
    }
    Ok(())
}

#[async_trait]
impl LocalFilePump for HttpFilePump<'_> {
    async fn pump(self, file: &mut tokio::fs::File) -> std::result::Result<u64, PumpFailure> {
        let mut response = read_while_open(
            self.cancellation,
            self.client.cat_response(self.path, STREAM_FILE_BYTES),
        )
        .await
        .with_context(|| format!("Failed to start streaming IPFS content from {}", self.path))
        .map_err(PumpFailure::Source)?;
        let mut total = 0u64;
        loop {
            let chunk = read_while_open(self.cancellation, response.next_chunk())
                .await
                .with_context(|| format!("Failed to read streaming chunk from {}", self.path))
                .map_err(PumpFailure::Source)?;
            let Some(chunk) = chunk else {
                return Ok(total);
            };
            write_file_chunk(file, &chunk, self.cancellation)
                .await
                .with_context(|| format!("Failed writing streaming chunk from {}", self.path))
                .map_err(PumpFailure::Sink)?;
            total += chunk.len() as u64;
        }
    }
}

struct CatchUnwind<F> {
    future: Pin<Box<F>>,
}

impl<F> CatchUnwind<F> {
    fn new(future: F) -> Self {
        Self {
            future: Box::pin(future),
        }
    }
}

impl<F: Future> Future for CatchUnwind<F> {
    type Output = std::thread::Result<F::Output>;

    fn poll(mut self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<Self::Output> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.future.as_mut().poll(context)
        })) {
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

#[async_trait]
trait FileTerminal: Send {
    fn try_into_std(
        &mut self,
        file: tokio::fs::File,
    ) -> std::result::Result<std::fs::File, tokio::fs::File>;

    async fn flush(&mut self, file: &mut tokio::fs::File) -> io::Result<()>;
}

struct TokioFileTerminal;

#[async_trait]
impl FileTerminal for TokioFileTerminal {
    fn try_into_std(
        &mut self,
        file: tokio::fs::File,
    ) -> std::result::Result<std::fs::File, tokio::fs::File> {
        file.try_into_std()
    }

    async fn flush(&mut self, file: &mut tokio::fs::File) -> io::Result<()> {
        file.flush().await
    }
}

async fn wait_for_file_ownership<T: FileTerminal>(mut file: tokio::fs::File, terminal: &mut T) {
    let mut backoff = Duration::from_millis(1);
    loop {
        match terminal.try_into_std(file) {
            Ok(_) => return,
            Err(returned) => file = returned,
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_millis(32));
    }
}

async fn settle_failed_local_write<T: FileTerminal>(file: tokio::fs::File, terminal: &mut T) {
    let mut file = match terminal.try_into_std(file) {
        Ok(_) => return,
        Err(file) => file,
    };

    if CatchUnwind::new(terminal.flush(&mut file)).await.is_err() {
        wait_for_file_ownership(file, terminal).await;
    }
}

async fn finish_local_file_write<P, T>(
    mut file: tokio::fs::File,
    pump: P,
    terminal: &mut T,
) -> Result<()>
where
    P: LocalFilePump,
    T: FileTerminal,
{
    let pump_result = match CatchUnwind::new(pump.pump(&mut file)).await {
        Ok(result) => result,
        Err(payload) => Err(PumpFailure::Panic(PathWriteSourcePanic::new(
            payload.as_ref(),
        ))),
    };

    match pump_result {
        Ok(_) => match CatchUnwind::new(terminal.flush(&mut file)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(PumpFailure::Sink(error.into()).into_error()),
            Err(payload) => {
                wait_for_file_ownership(file, terminal).await;
                Err(anyhow::anyhow!(
                    "terminal path flush panicked: {}",
                    PathWriteSourcePanic::new(payload.as_ref())
                ))
            }
        },
        Err(primary) => {
            settle_failed_local_write(file, terminal).await;
            Err(primary.into_error())
        }
    }
}

async fn open_exclusive_write_only(
    dst: &Path,
    write: Option<&PathWriteScope>,
) -> Result<tokio::fs::File> {
    if let Some(parent) = dst.parent() {
        if let Some(write) = write {
            write.try_accept_create()?;
        }
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| PathWriteNotOwned::new(anyhow::Error::from(error)))?;
    }
    if let Some(write) = write {
        write.try_accept_create()?;
    }
    let file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(dst)
        .await
        .map_err(|error| PathWriteNotOwned::new(anyhow::Error::from(error)))?;
    if let Some(write) = write {
        write.created();
    }
    Ok(file)
}

/// A non-success response from Kubo's HTTP API.
///
/// Keeping the status in the error chain lets boot retry policy distinguish a
/// transient Kubo/server failure from a bad caller request without parsing
/// diagnostic prose.
#[derive(Debug)]
pub struct KuboApiError {
    operation: String,
    status: reqwest::StatusCode,
    message: String,
}

impl KuboApiError {
    /// Kubo uses 500 for ordinary caller/content errors, so only rate limiting
    /// and gateway failures are safe to retry without inspecting unstable
    /// diagnostic prose.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.status,
            reqwest::StatusCode::TOO_MANY_REQUESTS
                | reqwest::StatusCode::BAD_GATEWAY
                | reqwest::StatusCode::SERVICE_UNAVAILABLE
                | reqwest::StatusCode::GATEWAY_TIMEOUT
        )
    }

    /// Whether Kubo returned a server-side HTTP failure.
    ///
    /// Epoch preparation uses this typed status predicate. It must not inspect
    /// Kubo's diagnostic message because that text is not a stable API.
    pub fn is_server_error(&self) -> bool {
        self.status.is_server_error()
    }
}

impl std::fmt::Display for KuboApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            write!(formatter, "{} failed with {}", self.operation, self.status)
        } else {
            write!(
                formatter,
                "{} failed with {}: {}",
                self.operation, self.status, self.message
            )
        }
    }
}

impl std::error::Error for KuboApiError {}

/// A Kubo operation exceeded a progress or total transfer deadline.
#[derive(Debug)]
pub struct KuboOperationTimeout {
    operation: String,
    idle: Option<Duration>,
}

impl KuboOperationTimeout {
    pub fn new(operation: impl Into<String>, timeout: Duration) -> Self {
        Self {
            operation: operation.into(),
            idle: Some(timeout),
        }
    }

    pub fn total(operation: &str) -> Self {
        Self {
            operation: operation.into(),
            idle: None,
        }
    }
}

impl std::fmt::Display for KuboOperationTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.idle {
            Some(idle) => write!(
                formatter,
                "{} made no progress within {}s",
                self.operation,
                idle.as_secs_f64()
            ),
            None => write!(
                formatter,
                "{} exceeded total transfer deadline",
                self.operation
            ),
        }
    }
}

impl std::error::Error for KuboOperationTimeout {}

/// The finite retry budget for a Kubo boot operation elapsed while Kubo
/// remained unavailable.
#[derive(Debug)]
pub struct KuboRetryBudgetExhausted {
    operation: String,
    elapsed: Duration,
}

impl KuboRetryBudgetExhausted {
    fn new(operation: impl Into<String>, elapsed: Duration) -> Self {
        Self {
            operation: operation.into(),
            elapsed,
        }
    }
}

impl std::fmt::Display for KuboRetryBudgetExhausted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Kubo boot operation {} did not complete after {}s",
            self.operation,
            self.elapsed.as_secs()
        )
    }
}

impl std::error::Error for KuboRetryBudgetExhausted {}

/// Whether an IPFS error is safe to retry during critical boot resolution.
/// Transport failures, 429, and gateway failures retry; local filesystem and
/// ordinary Kubo API errors fail immediately.
pub fn is_retryable_kubo_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|error| error.is_connect() || error.is_timeout() || error.is_request())
            || cause
                .downcast_ref::<KuboApiError>()
                .is_some_and(KuboApiError::is_retryable)
            || cause
                .downcast_ref::<routing::RoutingError>()
                .is_some_and(|error| error.kind() == routing::RoutingErrorKind::Temporary)
            || cause.is::<KuboOperationTimeout>()
    })
}

/// Whether a failed boot operation represents Kubo unavailability rather than
/// a caller or protocol fault. Callers may use an already-validated offline
/// fallback only for this class of failure.
pub fn is_kubo_unavailable_error(error: &anyhow::Error) -> bool {
    is_retryable_kubo_error(error)
        || error.chain().any(|cause| {
            cause.is::<KuboOperationTimeout>() || cause.is::<KuboRetryBudgetExhausted>()
        })
}

/// Retry policy used only while the host is resolving its initial boot image.
/// The ordinary [`HttpClient`] enforces per-transfer limits independently of
/// the boot retry policy.
#[derive(Clone)]
pub struct BootClient {
    client: HttpClient,
    ipns_routing: Option<(routing::RoutingClient, AcceptRecord)>,
    retry_deadline: Option<Duration>,
    operation_timeout: Option<Duration>,
    retry_observer: Option<RetryObserver>,
    retry_transient: bool,
}

impl BootClient {
    /// `retry_max_secs=0` retries transient failures indefinitely. Likewise,
    /// `operation_timeout_secs=0` disables the per-request no-progress
    /// watchdog rather than silently selecting an aggressive timeout.
    pub fn new(client: HttpClient, retry_max_secs: u64, operation_timeout_secs: u64) -> Self {
        Self {
            client,
            ipns_routing: None,
            retry_deadline: (retry_max_secs > 0).then(|| Duration::from_secs(retry_max_secs)),
            operation_timeout: (operation_timeout_secs > 0)
                .then(|| Duration::from_secs(operation_timeout_secs)),
            retry_observer: None,
            retry_transient: true,
        }
    }

    /// Create a bounded client that returns the original typed error after one
    /// attempt. Deployment owns retries and classifies that error.
    pub fn one_attempt(client: HttpClient, operation_timeout: Duration) -> Self {
        Self {
            client,
            ipns_routing: None,
            retry_deadline: None,
            operation_timeout: Some(operation_timeout),
            retry_observer: None,
            retry_transient: false,
        }
    }

    pub fn client(&self) -> &HttpClient {
        &self.client
    }

    pub fn operation_timeout(&self) -> Option<Duration> {
        self.operation_timeout
    }

    /// Maximum cumulative retry duration for one boot operation, if finite.
    pub fn retry_max_duration(&self) -> Option<Duration> {
        self.retry_deadline
    }

    /// Bound one request by the stricter of its watchdog and finite retry
    /// budget. The caller can retry a larger composition operation.
    fn bounded_timeout(&self) -> Option<Duration> {
        match (self.operation_timeout, self.retry_deadline) {
            (Some(watchdog), Some(budget)) => Some(watchdog.min(budget)),
            (Some(watchdog), None) => Some(watchdog),
            (None, Some(budget)) => Some(budget),
            (None, None) => None,
        }
    }

    /// Attach boot-status reporting without coupling this crate to the host's
    /// metrics implementation.
    pub fn with_retry_observer(mut self, observer: RetryObserver) -> Self {
        self.retry_observer = Some(observer);
        self
    }

    /// Record a retry of a composite boot operation in the configured observer.
    pub fn report_retry(&self, operation_name: &str, attempt: u64) {
        if let Some(observer) = &self.retry_observer {
            observer(operation_name, attempt);
        }
    }

    async fn retry<T, F, Fut>(&self, operation_name: &str, mut operation: F) -> Result<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let started = Instant::now();
        let deadline = self.retry_deadline.map(|duration| started + duration);
        let mut backoff = Duration::from_millis(500);
        let backoff_cap = Duration::from_secs(15);
        let mut attempt = 0u64;

        loop {
            attempt += 1;
            let remaining =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|remaining| remaining.is_zero()) {
                return Err(
                    KuboRetryBudgetExhausted::new(operation_name, started.elapsed()).into(),
                );
            }

            let attempt_timeout = match (self.bounded_timeout(), remaining) {
                (Some(timeout), Some(remaining)) => Some(timeout.min(remaining)),
                (Some(timeout), None) => Some(timeout),
                (None, Some(remaining)) => Some(remaining),
                (None, None) => None,
            };
            let retry_reason = match attempt_timeout {
                Some(timeout) => match tokio::time::timeout(timeout, operation()).await {
                    Ok(Ok(value)) => return Ok(value),
                    Ok(Err(error)) if !self.retry_transient => return Err(error),
                    Ok(Err(error)) if is_retryable_kubo_error(&error) => {
                        format!("transient Kubo failure: {error:#}")
                    }
                    Ok(Err(error)) => return Err(error),
                    Err(_) if !self.retry_transient => {
                        return Err(KuboOperationTimeout::new(operation_name, timeout).into())
                    }
                    Err(_) => format!("made no progress within {}s", timeout.as_secs_f64()),
                },
                None => match operation().await {
                    Ok(value) => return Ok(value),
                    Err(error) if !self.retry_transient => return Err(error),
                    Err(error) if is_retryable_kubo_error(&error) => {
                        format!("transient Kubo failure: {error:#}")
                    }
                    Err(error) => return Err(error),
                },
            };

            tracing::warn!(
                operation = operation_name,
                attempt,
                reason = %retry_reason,
                "Kubo boot operation will retry"
            );
            self.report_retry(operation_name, attempt);

            if let Some(remaining) =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()))
            {
                if remaining.is_zero() {
                    return Err(
                        KuboRetryBudgetExhausted::new(operation_name, started.elapsed()).into(),
                    );
                }
                tokio::time::sleep(backoff.min(remaining)).await;
            } else {
                tokio::time::sleep(backoff).await;
            }
            backoff = (backoff * 2).min(backoff_cap);
        }
    }

    /// Run one bounded pin attempt and return its typed failure to the caller.
    /// The caller decides whether the pin gates readiness or is best-effort.
    pub async fn pin_add_once(&self, cid: &str) -> Result<()> {
        match self.bounded_timeout() {
            Some(timeout) => tokio::time::timeout(timeout, self.client.pin_add(cid))
                .await
                .map_err(|_| KuboOperationTimeout::new("IPFS pin add", timeout))?,
            None => self.client.pin_add(cid).await,
        }
    }

    pub fn with_ipns_routing(
        mut self,
        routing: routing::RoutingClient,
        accept: impl Fn(libp2p_identity::PeerId, &ipns::SignedRecord) -> Result<()>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.ipns_routing = Some((routing, Arc::new(accept)));
        self
    }

    /// Validate the signed value before committing its sequence. Expose the
    /// selected path only after the commit succeeds.
    pub async fn select_ipns<T>(
        &self,
        name: &str,
        select: impl FnOnce(&ipns::SignedRecord) -> Result<T>,
    ) -> Result<T> {
        let key = ipns::parse_boot_name(name)
            .context("privileged IPNS sources require a key name (DNSLink is unsupported)")?;
        let (routing, accept) = self
            .ipns_routing
            .as_ref()
            .context("missing IPNS routing endpoint")?;
        let fetched = self
            .retry("signed IPNS record retrieval", || async {
                Ok(routing.get(key).await?)
            })
            .await?;
        let routing::Fetch::Record(bytes) = fetched else {
            anyhow::bail!("no signed IPNS record for {name}");
        };
        let record = ipns::SignedRecord::decode(key, bytes)?;
        anyhow::ensure!(
            !record.is_expired_at(chrono::Utc::now()),
            "expired signed IPNS record for {name}"
        );
        let selected = select(&record)?;
        accept(key, &record)?;
        Ok(selected)
    }

    pub async fn name_resolve(&self, name: &str) -> Result<String> {
        self.retry("IPNS mount resolution", || self.client.name_resolve(name))
            .await
    }

    pub async fn resolve(&self, path: &str) -> Result<String> {
        self.retry("IPFS subpath resolution", || self.client.resolve(path))
            .await
    }

    pub async fn add_dir(&self, directory: &Path) -> Result<String> {
        self.retry("local mount upload", || self.client.add_dir(directory))
            .await
    }

    pub async fn ls(&self, path: &str) -> Result<Vec<LsEntry>> {
        self.retry("IPFS directory listing", || self.client.ls(path))
            .await
    }

    /// Inspect an immutable UnixFS path under the boot client timeout policy.
    pub async fn unixfs_stat(&self, path: &str) -> Result<MfsStat> {
        self.retry("UnixFS stat", || async {
            self.client.mfs().files_stat(path, false).await
        })
        .await
    }
}

impl HttpClient {
    /// Create a new IPFS client with the given HTTP API endpoint URL.
    pub fn new(ipfs_url: String) -> Self {
        let http_client = reqwest::Client::builder()
            .connect_timeout(KUBO_CONNECT_TIMEOUT)
            .build()
            .expect("fixed Kubo HTTP client configuration must be valid");

        Self::with_http_client(ipfs_url, http_client)
    }

    /// Use an explicitly configured transport, including a private Unix socket.
    /// The caller controls endpoint, redirects, proxy policy, and deadlines.
    pub fn with_http_client(ipfs_url: String, http_client: reqwest::Client) -> Self {
        Self {
            http_client,
            base_url: ipfs_url.trim_end_matches('/').to_string(),
            #[cfg(feature = "test-support")]
            block_body_pending: None,
            #[cfg(test)]
            cat_error_response: None,
        }
    }

    /// The Kubo HTTP API base URL, for diagnostics/logging.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Return the untrusted signed wire record, never a resolved path.
    pub async fn raw_release_record(&self, name: &str) -> Result<Vec<u8>> {
        let request = self
            .http_client
            .post(format!("{}/api/v0/name/get", self.base_url))
            .query(&[("arg", name)]);
        BoundedResponse::send(request, ipns::MAX_RECORD_SIZE, "release IPNS record")
            .await?
            .collect()
            .await
    }

    async fn cat_response(&self, path: &str, max_bytes: usize) -> Result<BoundedResponse> {
        let request = self
            .http_client
            .post(format!("{}/api/v0/cat?arg={}", self.base_url, path));
        let response = BoundedResponse::start_default(
            request,
            max_bytes,
            transfer::ERROR_BYTES,
            &format!("IPFS cat (path: {path})"),
        )
        .await?;
        #[cfg(test)]
        if !response.status().is_success() {
            if let Some(entered) = &self.cat_error_response {
                entered.notify_one();
            }
        }
        response.success().await
    }

    /// Fetch file content subject to the runtime's buffered file ceiling.
    pub async fn cat(&self, path: &str) -> Result<Vec<u8>> {
        self.cat_bounded(path, BUFFERED_FILE_BYTES).await
    }

    pub async fn cat_bounded(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        self.cat_response(path, max_bytes).await?.collect().await
    }

    /// Stream file content from an IPFS path into an [`AsyncWrite`] sink.
    ///
    /// Returns the total number of bytes written.
    pub async fn cat_to_writer<W>(&self, path: &str, dst: &mut W) -> Result<u64>
    where
        W: AsyncWrite + Unpin,
    {
        self.cat_response(path, STREAM_FILE_BYTES)
            .await?
            .copy_to(dst)
            .await
    }

    /// Stream file content from an IPFS path directly to `dst`.
    ///
    /// Accepts IPFS-family paths: `/ipfs/<cid>`, `/ipns/...`, `/ipld/...`.
    /// Exclusively creates `dst` and returns only after every accepted local
    /// write reaches terminal state. This does not provide `fsync` durability.
    pub async fn cat_to_path(&self, path: &str, dst: &Path) -> Result<()> {
        let destination = dst.to_owned();
        let (file, temporary) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            if destination.try_exists()? {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let parent = destination
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            std::fs::create_dir_all(parent)?;
            Ok(tempfile::NamedTempFile::new_in(parent)?.into_parts())
        })
        .await?
        .map_err(PathWriteNotOwned::new)?;
        let pump = HttpFilePump {
            client: self,
            path,
            cancellation: None,
        };
        finish_local_file_write(
            tokio::fs::File::from_std(file),
            pump,
            &mut TokioFileTerminal,
        )
        .await?;
        temporary
            .persist_noclobber(dst)
            .map_err(|error| PathWriteNotOwned::new(error.error))?;
        Ok(())
    }

    async fn cat_file(&self, path: &str, dst: &Path, write: Option<&PathWriteScope>) -> Result<()> {
        let file = open_exclusive_write_only(dst, write).await?;
        let pump = HttpFilePump {
            client: self,
            path,
            cancellation: write.map(PathWriteScope::cancellation),
        };
        finish_local_file_write(file, pump, &mut TokioFileTerminal).await
    }

    /// Fetch an IPFS directory and extract it to a local path.
    ///
    /// Uses kubo's `/api/v0/get?arg=<path>&archive=true` which returns the
    /// directory contents as a TAR archive. The top-level CID directory in
    /// the TAR is stripped so files land directly under `dst`.
    pub async fn get_dir(&self, ipfs_path: &str, dst: &Path) -> Result<()> {
        let url = format!(
            "{}/api/v0/get?arg={}&archive=true",
            self.base_url, ipfs_path
        );
        let bytes = BoundedResponse::send(
            self.http_client.post(url),
            BUFFERED_FILE_BYTES,
            "IPFS directory archive",
        )
        .await?
        .collect()
        .await?;
        // A sparse TAR entry can expand past the wire budget. Validate the
        // full declared output before creating any destination files.
        let mut remaining = BUFFERED_FILE_BYTES as u64;
        for entry in tar::Archive::new(bytes.as_slice()).entries()? {
            let entry = entry?;
            remaining = remaining
                .checked_sub(entry.size())
                .context("IPFS directory archive exceeds extracted file byte limit")?;
        }
        let mut archive = tar::Archive::new(bytes.as_slice());

        // Kubo wraps the directory in a top-level entry named after the CID.
        // Strip that prefix so files land directly under dst.
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();

            let stripped: std::path::PathBuf = path.components().skip(1).collect();
            if stripped.as_os_str().is_empty() {
                continue;
            }

            let target = dst.join(&stripped);
            if entry.header().entry_type().is_dir() {
                std::fs::create_dir_all(&target)?;
            } else {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut file = std::fs::File::create(&target)?;
                std::io::copy(&mut entry, &mut file)?;
            }
        }

        Ok(())
    }

    /// Resolve an IPNS name to a CID path.
    ///
    /// Calls `/api/v0/name/resolve` on the IPFS node. The name should be a
    /// peer ID or IPNS key name (e.g., "k51qzi5uqu5d..." or "self").
    ///
    /// Returns the resolved path (e.g., "/ipfs/QmHash...").
    pub async fn name_resolve(&self, name: &str) -> anyhow::Result<String> {
        let url = format!("{}/api/v0/name/resolve", self.base_url);
        let request = self
            .http_client
            .post(url)
            .query(&[("arg", name), ("nocache", "true")]);
        let bytes = BoundedResponse::send(request, transfer::ERROR_BYTES, "IPNS name resolve")
            .await?
            .collect()
            .await?;
        let body: serde_json::Value =
            serde_json::from_slice(&bytes).context("Failed to parse name resolve response")?;
        body["Path"]
            .as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow::anyhow!("name resolve response missing Path field"))
    }

    /// Resolve an IPFS path, including a subpath, to its canonical CID path.
    pub async fn resolve(&self, path: &str) -> anyhow::Result<String> {
        let url = format!("{}/api/v0/resolve", self.base_url);
        let request = self.http_client.post(url).query(&[("arg", path)]);
        let bytes = BoundedResponse::send(request, transfer::ERROR_BYTES, "IPFS resolve")
            .await?
            .collect()
            .await?;
        let body: serde_json::Value =
            serde_json::from_slice(&bytes).context("Failed to parse IPFS resolve response")?;
        body["Path"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("IPFS resolve response missing Path field"))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::OpenOptions as StdOpenOptions,
        io,
        path::Path,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        time::{Duration, Instant},
    };

    use async_trait::async_trait;
    use cache::{PathWriteNotOwned, PathWriteSourcePanic};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use super::{
        finish_local_file_write, is_retryable_kubo_error, parse_kubo_ls_response,
        parse_kubo_mfs_ls_response, BootClient, FileTerminal, HttpClient, PumpFailure,
    };

    enum AcceptedPumpEnd {
        SourceError,
        SourcePanic,
    }

    struct AcceptedPump {
        accepted: Option<oneshot::Sender<()>>,
        end: AcceptedPumpEnd,
    }

    #[async_trait]
    impl super::LocalFilePump for AcceptedPump {
        async fn pump(
            mut self,
            file: &mut tokio::fs::File,
        ) -> std::result::Result<u64, PumpFailure> {
            file.write_all(b"accepted-local-write")
                .await
                .map_err(|error| PumpFailure::Sink(error.into()))?;
            self.accepted.take().unwrap().send(()).unwrap();
            match self.end {
                AcceptedPumpEnd::SourceError => {
                    Err(PumpFailure::Source(anyhow::anyhow!("source-primary")))
                }
                AcceptedPumpEnd::SourcePanic => panic!("source-panic"),
            }
        }
    }

    struct ProbeNotifier {
        busy: Option<oneshot::Sender<()>>,
    }

    #[async_trait]
    impl FileTerminal for ProbeNotifier {
        fn try_into_std(
            &mut self,
            file: tokio::fs::File,
        ) -> std::result::Result<std::fs::File, tokio::fs::File> {
            match file.try_into_std() {
                Ok(file) => Ok(file),
                Err(file) => {
                    if let Some(busy) = self.busy.take() {
                        busy.send(()).unwrap();
                    }
                    Err(file)
                }
            }
        }

        async fn flush(&mut self, file: &mut tokio::fs::File) -> io::Result<()> {
            file.flush().await
        }
    }

    enum ScriptedFlush {
        Ok,
        Error(&'static str),
        Panic,
    }

    struct ScriptedTerminal {
        busy_probes: usize,
        probes: Arc<AtomicUsize>,
        flushes: Arc<AtomicUsize>,
        flush: ScriptedFlush,
    }

    #[async_trait]
    impl FileTerminal for ScriptedTerminal {
        fn try_into_std(
            &mut self,
            file: tokio::fs::File,
        ) -> std::result::Result<std::fs::File, tokio::fs::File> {
            self.probes.fetch_add(1, Ordering::SeqCst);
            if self.busy_probes > 0 {
                self.busy_probes -= 1;
                return Err(file);
            }
            file.try_into_std()
        }

        async fn flush(&mut self, _file: &mut tokio::fs::File) -> io::Result<()> {
            let prior = self.flushes.fetch_add(1, Ordering::SeqCst);
            assert_eq!(prior, 0, "a consumed terminal completion was repolled");
            match self.flush {
                ScriptedFlush::Ok => Ok(()),
                ScriptedFlush::Error(message) => Err(io::Error::other(message)),
                ScriptedFlush::Panic => panic!("terminal-flush-panic"),
            }
        }
    }

    struct ImmediatePump(std::result::Result<u64, PumpFailure>);

    #[async_trait]
    impl super::LocalFilePump for ImmediatePump {
        async fn pump(self, _file: &mut tokio::fs::File) -> std::result::Result<u64, PumpFailure> {
            self.0
        }
    }

    fn fresh_exclusive_file(path: &Path) -> tokio::fs::File {
        tokio::fs::File::from_std(
            StdOpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)
                .unwrap(),
        )
    }

    fn run_accepted_write_failure(end: AcceptedPumpEnd) -> anyhow::Error {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("staging");
        let file = fresh_exclusive_file(&path);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async move {
            let (blocker_started_tx, blocker_started_rx) = oneshot::channel();
            let (release_blocker_tx, release_blocker_rx) = std::sync::mpsc::sync_channel(0);
            let blocker = tokio::task::spawn_blocking(move || {
                blocker_started_tx.send(()).unwrap();
                release_blocker_rx.recv().unwrap();
            });
            tokio::time::timeout(Duration::from_secs(5), blocker_started_rx)
                .await
                .unwrap()
                .unwrap();

            let (accepted_tx, accepted_rx) = oneshot::channel();
            let (busy_tx, busy_rx) = oneshot::channel();
            let transfer = tokio::spawn(async move {
                let mut terminal = ProbeNotifier {
                    busy: Some(busy_tx),
                };
                finish_local_file_write(
                    file,
                    AcceptedPump {
                        accepted: Some(accepted_tx),
                        end,
                    },
                    &mut terminal,
                )
                .await
            });

            tokio::time::timeout(Duration::from_secs(5), accepted_rx)
                .await
                .unwrap()
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), busy_rx)
                .await
                .unwrap()
                .unwrap();
            assert!(
                !transfer.is_finished(),
                "primary failure returned before the accepted write became terminal"
            );

            release_blocker_tx.send(()).unwrap();
            blocker.await.unwrap();
            let error = tokio::time::timeout(Duration::from_secs(5), transfer)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert_eq!(std::fs::read(path).unwrap(), b"accepted-local-write");
            error
        })
    }

    async fn read_request(stream: &mut tokio::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            request.extend_from_slice(&chunk[..read]);
            if read == 0 || request.windows(4).any(|window| window == b"\r\n\r\n") {
                return String::from_utf8(request).unwrap();
            }
        }
    }

    async fn client_with_json_response(
        body: impl Into<String>,
    ) -> (HttpClient, tokio::task::JoinHandle<()>) {
        let body = body.into();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        (HttpClient::new(format!("http://{address}")), server)
    }

    #[tokio::test]
    async fn find_peer_collects_matching_addresses_from_streamed_events() {
        let peer: libp2p_identity::PeerId = "12D3KooWEKijsAfgWa2845FWucjfYCwCeSwfrKeAy7sUeMU8fav8"
            .parse()
            .unwrap();
        let other: libp2p_identity::PeerId = "12D3KooWRkpugTb12dRkhLPYWpx96KNMwRFP958fyLnQ3N1BHnV5"
            .parse()
            .unwrap();
        let body = format!(
            "{{\"Extra\":\"failed to find any peer in table\",\"ID\":\"\",\"Responses\":null,\"Type\":3}}\n\
             {{\"Extra\":\"\",\"ID\":\"\",\"Responses\":[{{\"ID\":\"{other}\",\"Addrs\":[\"/ip4/10.0.0.1/tcp/1\"]}},{{\"ID\":\"{peer}\",\"Addrs\":[\"/ip4/127.0.0.1/tcp/2025\",\"/ip4/127.0.0.1/udp/2026/quic-v1\",\"/ip4/127.0.0.1/tcp/2025\"]}}],\"Type\":2}}\n"
        );
        let (client, server) = client_with_json_response(body).await;
        let addresses = client.find_peer(&peer).await.unwrap();
        server.await.unwrap();
        assert_eq!(
            addresses,
            vec![
                "/ip4/127.0.0.1/tcp/2025".to_string(),
                "/ip4/127.0.0.1/udp/2026/quic-v1".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn find_peer_reports_kubo_streamed_error_with_http_200() {
        let peer: libp2p_identity::PeerId = "12D3KooWEKijsAfgWa2845FWucjfYCwCeSwfrKeAy7sUeMU8fav8"
            .parse()
            .unwrap();
        let body = "{\"Extra\":\"failed to find any peer in table\",\"ID\":\"\",\"Responses\":null,\"Type\":3}\n\
                    {\"Extra\":\"routing: not found\",\"ID\":\"\",\"Responses\":null,\"Type\":3}\n";
        let (client, server) = client_with_json_response(body).await;
        let error = client.find_peer(&peer).await.unwrap_err();
        server.await.unwrap();
        assert!(
            error.to_string().contains("routing: not found"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn find_peer_reports_http_error_message() {
        let peer: libp2p_identity::PeerId = "12D3KooWEKijsAfgWa2845FWucjfYCwCeSwfrKeAy7sUeMU8fav8"
            .parse()
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            assert!(request.starts_with("POST /api/v0/routing/findpeer?arg="));
            let body = r#"{"Message":"this command must be run in online mode. Try running 'ipfs daemon' first","Code":0,"Type":"error"}"#;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let client = HttpClient::new(format!("http://{address}"));
        let error = client.find_peer(&peer).await.unwrap_err();
        server.await.unwrap();
        assert!(error.to_string().contains("online mode"), "{error:#}");
    }

    #[tokio::test]
    async fn find_peer_rejects_empty_unmatched_and_malformed_events() {
        let peer: libp2p_identity::PeerId = "12D3KooWEKijsAfgWa2845FWucjfYCwCeSwfrKeAy7sUeMU8fav8"
            .parse()
            .unwrap();
        let other: libp2p_identity::PeerId = "12D3KooWRkpugTb12dRkhLPYWpx96KNMwRFP958fyLnQ3N1BHnV5"
            .parse()
            .unwrap();
        for body in [
            format!("{{\"Responses\":[{{\"ID\":\"{other}\",\"Addrs\":[\"/ip4/127.0.0.1/tcp/2025\"]}}],\"Type\":2}}"),
            "{}".to_string(),
            "not-json".to_string(),
        ] {
            let (client, server) = client_with_json_response(body).await;
            assert!(client.find_peer(&peer).await.is_err());
            server.await.unwrap();
        }
    }

    #[test]
    fn parse_kubo_ls_response_decodes_all_raw_entries() {
        let entries = parse_kubo_ls_response(
            br#"{"Objects":[{"Links":[{"Name":"first","Hash":"bafy-first","Size":1,"Type":2},{"Name":"second","Hash":"bafy-second","Size":2,"Type":1}]}]}"#,
        )
        .unwrap();

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "first");
        assert_eq!(entries[0].hash, "bafy-first");
        assert_eq!(entries[0].size, 1);
        assert_eq!(entries[0].entry_type, 2);
        assert_eq!(entries[1].name, "second");
        assert_eq!(entries[1].hash, "bafy-second");
        assert_eq!(entries[1].size, 2);
        assert_eq!(entries[1].entry_type, 1);
    }

    #[test]
    fn parse_kubo_ls_response_rejects_malformed_raw_entry_atomically() {
        let body = br#"{"Objects":[{"Links":[{"Name":"valid","Hash":"bafy-valid","Size":1,"Type":2},{"Name":"invalid","Hash":false,"Size":2,"Type":2}]}]}"#;

        assert!(parse_kubo_ls_response(body).is_err());
    }

    #[test]
    fn parse_kubo_mfs_ls_response_decodes_all_raw_entries() {
        let entries = parse_kubo_mfs_ls_response(
            br#"{"Entries":[{"Name":"first","Hash":"bafy-first","Size":1,"Type":0},{"Name":"second","Hash":"bafy-second","Size":2,"Type":1}]}"#,
        )
        .unwrap();

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "first");
        assert_eq!(entries[0].hash, "bafy-first");
        assert_eq!(entries[0].size, 1);
        assert_eq!(entries[0].entry_type, 0);
        assert_eq!(entries[1].name, "second");
        assert_eq!(entries[1].hash, "bafy-second");
        assert_eq!(entries[1].size, 2);
        assert_eq!(entries[1].entry_type, 1);
    }

    #[test]
    fn parse_kubo_mfs_ls_response_rejects_malformed_raw_entry_atomically() {
        let body = br#"{"Entries":[{"Name":"valid","Hash":"bafy-valid","Size":1,"Type":0},{"Name":"invalid","Hash":false,"Size":2,"Type":0}]}"#;

        assert!(parse_kubo_mfs_ls_response(body).is_err());
    }

    #[tokio::test]
    async fn ls_accepts_valid_populated_and_empty_listings() {
        let (client, server) = client_with_json_response(
            r#"{"Objects":[{"Hash":"bafy-dir","Links":[{"Name":"bin","Hash":"bafy-child","Size":42,"Type":1}]}]}"#,
        )
        .await;
        let entries = client.ls("/ipfs/bafy-dir").await.unwrap();
        server.await.unwrap();

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "bin");
        assert_eq!(entries[0].hash, "bafy-child");
        assert_eq!(entries[0].size, 42);
        assert_eq!(entries[0].entry_type, 1);

        let (client, server) =
            client_with_json_response(r#"{"Objects":[{"Hash":"bafy-empty","Links":[]}]}"#).await;
        assert!(client.ls("/ipfs/bafy-empty").await.unwrap().is_empty());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn ls_rejects_malformed_envelopes() {
        for body in [
            r#"[]"#,
            r#"{}"#,
            r#"{"Objects":"not-an-array"}"#,
            r#"{"Objects":[]}"#,
            r#"{"Objects":[42]}"#,
            r#"{"Objects":[{}]}"#,
            r#"{"Objects":[{"Links":"not-an-array"}]}"#,
        ] {
            let (client, server) = client_with_json_response(body).await;
            let error = client.ls("/ipfs/bafy-dir").await.unwrap_err();
            server.await.unwrap();
            assert!(
                error
                    .to_string()
                    .contains("Malformed IPFS ls response for /ipfs/bafy-dir"),
                "unexpected error for {body}: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn ls_rejects_a_malformed_link_entry() {
        let body = r#"{"Objects":[{"Hash":"bafy-dir","Links":[{"Name":"valid","Hash":"bafy-valid","Size":1,"Type":2},{"Name":42,"Hash":"bafy-invalid","Size":2,"Type":2}]}]}"#;
        let (client, server) = client_with_json_response(body).await;
        let error = client.ls("/ipfs/bafy-dir").await.unwrap_err();
        server.await.unwrap();

        assert!(
            error
                .to_string()
                .contains("Malformed IPFS ls directory entry at Objects[0].Links[1]"),
            "unexpected error: {error:#}"
        );
    }

    #[tokio::test]
    async fn ls_rejects_positional_object_representations() {
        for body in [
            r#"[[{"Links":[]}]]"#,
            r#"{"Objects":[[[]]]}"#,
            r#"{"Objects":[{"Links":[["file","bafy-file",1,2]]}]}"#,
        ] {
            let (client, server) = client_with_json_response(body).await;
            let error = client.ls("/ipfs/bafy-dir").await.unwrap_err();
            server.await.unwrap();
            assert!(
                error.to_string().contains("Malformed IPFS ls"),
                "unexpected error for {body}: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn ls_rejects_duplicate_recognized_entry_fields() {
        for (body, expected_error) in [
            (
                r#"{"Objects":[{"Links":[{"Name":"file","Hash":false,"Hash":"bafy-file","Size":1,"Type":2}]}]}"#,
                "Malformed IPFS ls directory entry at Objects[0].Links[0]",
            ),
            (
                r#"{"Objects":[{"Links":[{"Name":"file","Hash":"bafy-first","Hash":"bafy-second","Size":1,"Type":2}]}]}"#,
                "duplicate field `Hash`",
            ),
        ] {
            let (client, server) = client_with_json_response(body).await;
            let error = client.ls("/ipfs/bafy-dir").await.unwrap_err();
            server.await.unwrap();

            assert!(
                error.to_string().contains(expected_error),
                "unexpected error: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn files_ls_accepts_valid_populated_and_empty_listings() {
        let (client, server) = client_with_json_response(
            r#"{"Entries":[{"Name":"file","Hash":"bafy-file","Size":7,"Type":0}]}"#,
        )
        .await;
        let entries = client.mfs().files_ls("/workspace").await.unwrap();
        server.await.unwrap();

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "file");
        assert_eq!(entries[0].hash, "bafy-file");
        assert_eq!(entries[0].size, 7);
        assert_eq!(entries[0].entry_type, 0);

        for body in [r#"{"Entries":[]}"#, r#"{"Entries":null}"#] {
            let (client, server) = client_with_json_response(body).await;
            assert!(client
                .mfs()
                .files_ls("/workspace")
                .await
                .unwrap()
                .is_empty());
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn files_ls_rejects_malformed_envelopes() {
        for body in [r#"[]"#, r#"{}"#, r#"{"Entries":"not-an-array"}"#] {
            let (client, server) = client_with_json_response(body).await;
            let error = client.mfs().files_ls("/workspace").await.unwrap_err();
            server.await.unwrap();
            assert!(
                error
                    .to_string()
                    .contains("Malformed MFS ls response for /workspace"),
                "unexpected error for {body}: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn files_ls_rejects_malformed_entries_atomically() {
        for (body, expected_index) in [
            (
                r#"{"Entries":[{"Name":"invalid","Hash":false,"Size":2,"Type":0}]}"#,
                0,
            ),
            (
                r#"{"Entries":[{"Name":"valid","Hash":"bafy-valid","Size":1,"Type":0},{"Name":"invalid","Hash":false,"Size":2,"Type":0}]}"#,
                1,
            ),
        ] {
            let (client, server) = client_with_json_response(body).await;
            let error = client.mfs().files_ls("/workspace").await.unwrap_err();
            server.await.unwrap();

            assert!(
                error.to_string().contains(&format!(
                    "Malformed MFS directory entry at Entries[{expected_index}]"
                )),
                "unexpected error: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn files_ls_rejects_positional_object_representations_atomically() {
        for body in [
            r#"[null]"#,
            r#"{"Entries":[["file","bafy-file",1,0]]}"#,
            r#"{"Entries":[{"Name":"valid","Hash":"bafy-valid","Size":1,"Type":0},["invalid","bafy-invalid",2,0]]}"#,
        ] {
            let (client, server) = client_with_json_response(body).await;
            let error = client.mfs().files_ls("/workspace").await.unwrap_err();
            server.await.unwrap();
            assert!(
                error.to_string().contains("Malformed MFS"),
                "unexpected error for {body}: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn files_ls_rejects_duplicate_recognized_entry_fields() {
        for (body, expected_error) in [
            (
                r#"{"Entries":[{"Name":"file","Hash":false,"Hash":"bafy-file","Size":1,"Type":0}]}"#,
                "Malformed MFS directory entry at Entries[0]",
            ),
            (
                r#"{"Entries":[{"Name":"file","Hash":"bafy-first","Hash":"bafy-second","Size":1,"Type":0}]}"#,
                "duplicate field `Hash`",
            ),
        ] {
            let (client, server) = client_with_json_response(body).await;
            let error = client.mfs().files_ls("/workspace").await.unwrap_err();
            server.await.unwrap();

            assert!(
                error.to_string().contains(expected_error),
                "unexpected error: {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn image_merge_requests_preserve_arguments_and_flags() {
        // These values must remain data after Kubo decodes the HTTP query.
        let paths = [
            "/workspace/name?arg=/escape&parents=false&recursive=false&hash=false#fragment",
            "/workspace/space + percent%2F equals= ampersand&",
            "/workspace/café-e\u{301}-日本語",
            "/workspace/control\0\r\n\t",
        ];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..paths.len() * 12 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                let target = request.split_whitespace().nth(1).unwrap();
                let url = reqwest::Url::parse(&format!("http://localhost{target}")).unwrap();
                requests.push((
                    url.path().to_string(),
                    url.query_pairs().into_owned().collect::<Vec<_>>(),
                ));
                let body = r#"{"Path":"/ipfs/resolved","Objects":[{"Links":[]}],"Entries":[],"Hash":"hash","Size":0,"Type":"directory"}"#;
                stream
                    .write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
            requests
        });

        let client = HttpClient::new(format!("http://{address}"));
        let mfs = client.mfs();
        let mut expected = Vec::new();
        for path in paths {
            let arg = ("arg".to_string(), path.to_string());
            for flag in [false, true] {
                mfs.files_mkdir(path, flag).await.unwrap();
                expected.push((
                    "/api/v0/files/mkdir".to_string(),
                    vec![arg.clone(), ("parents".to_string(), flag.to_string())],
                ));
                mfs.files_stat(path, flag).await.unwrap();
                expected.push((
                    "/api/v0/files/stat".to_string(),
                    vec![arg.clone(), ("hash".to_string(), flag.to_string())],
                ));
                mfs.files_rm(path, flag).await.unwrap();
                expected.push((
                    "/api/v0/files/rm".to_string(),
                    vec![arg.clone(), ("recursive".to_string(), flag.to_string())],
                ));
            }
            let destination = format!("{path}-destination&arg=/injected");
            mfs.files_cp(path, &destination).await.unwrap();
            expected.push((
                "/api/v0/files/cp".to_string(),
                vec![arg.clone(), ("arg".to_string(), destination)],
            ));
            mfs.files_ls(path).await.unwrap();
            expected.push((
                "/api/v0/files/ls".to_string(),
                vec![arg.clone(), ("long".to_string(), "true".to_string())],
            ));
            client.ls(path).await.unwrap();
            expected.push(("/api/v0/ls".to_string(), vec![arg.clone()]));
            client.resolve(path).await.unwrap();
            expected.push(("/api/v0/resolve".to_string(), vec![arg.clone()]));
            client.name_resolve(path).await.unwrap();
            expected.push((
                "/api/v0/name/resolve".to_string(),
                vec![arg.clone(), ("nocache".to_string(), "true".to_string())],
            ));
            client.pin_add(path).await.unwrap();
            expected.push(("/api/v0/pin/add".to_string(), vec![arg]));
        }
        assert_eq!(server.await.unwrap(), expected);
    }

    #[tokio::test]
    async fn kubo_info_times_out_after_connection_without_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_connection, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });

        let client = HttpClient::new(format!("http://{address}"));

        let started = Instant::now();
        let error = client
            .kubo_info_with_timeout(Duration::from_millis(100))
            .await
            .expect_err("a Kubo connection that never responds must time out");

        assert!(
            started.elapsed() >= Duration::from_millis(75),
            "request failed before the readiness timeout elapsed: {error:#}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "request timeout was not enforced promptly: {error:#}"
        );
        assert!(
            error.to_string().contains("kubo id timed out"),
            "expected the readiness timeout error, got: {error:#}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn boot_client_retries_gateway_failure_then_recovers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            read_request(&mut first).await;
            first
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 18\r\nConnection: close\r\n\r\n{\"Message\":\"busy\"}")
                .await
                .unwrap();

            let (mut second, _) = listener.accept().await.unwrap();
            read_request(&mut second).await;
            second
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 26\r\nConnection: close\r\n\r\n{\"Path\":\"/ipfs/recovered\"}",
                )
                .await
                .unwrap();
        });

        let client = BootClient::new(HttpClient::new(format!("http://{address}")), 30, 5);
        assert_eq!(
            client.name_resolve("k51-test").await.unwrap(),
            "/ipfs/recovered"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn dropped_inflight_request_is_retryable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            // Dropping an accepted connection before response headers models a
            // Kubo restart after the client has already connected.
            drop(stream);
        });

        let client = HttpClient::new(format!("http://{address}"));
        let error = client.name_resolve("k51-test").await.unwrap_err();
        assert!(
            is_retryable_kubo_error(&error),
            "an in-flight transport reset must retry: {error:#}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn kubo_429_is_retryable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 18\r\nConnection: close\r\n\r\n{\"Message\":\"busy\"}")
                .await
                .unwrap();
        });

        let client = HttpClient::new(format!("http://{address}"));
        let error = client.name_resolve("k51-test").await.unwrap_err();
        assert!(is_retryable_kubo_error(&error));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn add_dir_rejects_links_into_private_native_cache_before_upload() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join(cache::PRIVATE_WASMTIME_DIRECTORY);
        let project = dir.path().join("project");
        std::fs::create_dir(&cache).unwrap();
        std::fs::create_dir(&project).unwrap();
        std::fs::write(cache.join("key"), b"private").unwrap();
        std::os::unix::fs::symlink(cache.join("key"), project.join("alias")).unwrap();
        let client = HttpClient::new("http://127.0.0.1:1".into());
        let error = client.add_dir(&project).await.unwrap_err();
        assert!(
            error.to_string().contains("private Wasmtime cache"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn add_dir_rejects_malformed_root_acknowledgement() {
        for hash in [
            "not-a-cid".to_owned(),
            cid::multibase::encode(cid::multibase::Base::Base32Lower, [1, 0x55, 0, 1, b'x', 0]),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                assert!(request.contains("/api/v0/add?"));
                let body = serde_json::json!({"Name":"", "Hash":hash, "Size":"0"}).to_string();
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            });
            let directory = tempfile::tempdir().unwrap();
            let client = HttpClient::new(format!("http://{address}"));
            let result = client.add_dir(directory.path()).await;
            assert!(
                result.is_err(),
                "accepted malformed upload root: {result:?}"
            );
            assert!(!is_retryable_kubo_error(&result.unwrap_err()));
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn missing_local_directory_is_not_retryable() {
        let directory = tempfile::TempDir::new().unwrap();
        let missing = directory.path().join("does-not-exist");
        let client = HttpClient::new("http://127.0.0.1:1".into());
        let error = client.add_dir(&missing).await.unwrap_err();

        assert!(error.to_string().contains("Failed to read directory"));
        assert!(
            !is_retryable_kubo_error(&error),
            "local filesystem failures must not become boot retry loops: {error:#}"
        );
    }

    #[tokio::test]
    async fn kubo_500_is_terminal_even_with_a_json_error_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 25\r\nConnection: close\r\n\r\n{\"Message\":\"invalid CID\"}")
                .await
                .unwrap();
        });
        let client = HttpClient::new(format!("http://{address}"));
        let error = client.name_resolve("not-a-cid").await.unwrap_err();

        assert!(!is_retryable_kubo_error(&error));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn non_json_success_response_is_terminal() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 18\r\nConnection: close\r\n\r\n<html>error</html>")
                .await
                .unwrap();
        });
        let client = HttpClient::new(format!("http://{address}"));
        let error = client.name_resolve("k51-test").await.unwrap_err();

        assert!(!is_retryable_kubo_error(&error));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn finite_retry_budget_bounds_attempt_when_watchdog_is_disabled() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            std::future::pending::<()>().await;
        });

        let client = BootClient::new(HttpClient::new(format!("http://{address}")), 1, 0);
        let started = Instant::now();
        let error = client.name_resolve("k51-test").await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(error.to_string().contains("did not complete"));
        server.abort();
    }

    #[tokio::test]
    async fn finite_retry_budget_bounds_best_effort_pin_without_watchdog() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            std::future::pending::<()>().await;
        });

        let client = BootClient::new(HttpClient::new(format!("http://{address}")), 1, 0);
        let started = Instant::now();
        let error = client.pin_add_once("bafy-test").await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(error.to_string().contains("IPFS pin add made no progress"));
        server.abort();
    }

    #[tokio::test]
    async fn exclusive_path_creation_preserves_a_preexisting_destination() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("existing");
        std::fs::write(&destination, b"preexisting-owner").unwrap();
        let client = HttpClient::new("http://127.0.0.1:1".into());

        let error = client
            .cat_to_path("/ipfs/bafy-test", &destination)
            .await
            .unwrap_err();

        assert!(error.chain().any(|cause| cause.is::<PathWriteNotOwned>()));
        assert_eq!(std::fs::read(destination).unwrap(), b"preexisting-owner");
    }

    #[tokio::test]
    async fn rejected_or_dropped_unscoped_cat_removes_private_staging() {
        for reject in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let dst = directory.path().join("download");
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
            let output = dst.clone();
            let transfer =
                tokio::spawn(async move { client.cat_to_path("/ipfs/test", &output).await });
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            assert!(!dst.exists());
            if reject {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1073741825\r\n\r\n")
                    .await
                    .unwrap();
                assert!(transfer
                    .await
                    .unwrap()
                    .unwrap_err()
                    .is::<crate::KuboResponseLimit>());
            } else {
                transfer.abort();
                assert!(transfer.await.unwrap_err().is_cancelled());
            }
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn cat_to_path_flushes_streamed_bytes_before_success() {
        let body = "streamed-path-content";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("materialized");
        let client = HttpClient::new(format!("http://{address}"));

        client
            .cat_to_path("/ipfs/bafy-test", &destination)
            .await
            .unwrap();

        server.await.unwrap();
        assert_eq!(std::fs::read(destination).unwrap(), body.as_bytes());
    }

    #[tokio::test]
    async fn scoped_cat_cancels_with_headers_or_error_body_withheld() {
        use cache::Pinner;
        let cid: cid::Cid = "bafkreigh2akiscaildcw453gm7nmiv5df6b5u3rtmw3klhyxqqzkjureme"
            .parse()
            .unwrap();
        let (driver, host) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::default(),
        )
        .unwrap();
        for (with_error_body, subpath) in [(false, None), (true, Some("dir/file"))] {
            let (scope, owner, finalizer, _) = host.try_filesystem_scope().unwrap();
            let write = cache::PathWriteScope::new(scope.cancellation());
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("part");
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
            let response = Arc::new(tokio::sync::Notify::new());
            client.cat_error_response = Some(Arc::clone(&response));
            let (release, released) = oneshot::channel();
            let (received, request) = oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                let path = match subpath {
                    None => format!("/ipfs/{cid}"),
                    Some(subpath) => format!("/ipfs/{cid}/{subpath}"),
                };
                assert_eq!(
                    request.lines().next().unwrap(),
                    format!("POST /api/v0/cat?arg={path} HTTP/1.1"),
                );
                received.send(()).unwrap();
                if with_error_body {
                    stream
                        .write_all(b"HTTP/1.1 500 Error\r\nContent-Length: 2\r\n\r\nx")
                        .await
                        .unwrap();
                }
                released.await.unwrap();
            });

            let transfer = match subpath {
                None => client.fetch_to_path_scoped(&cid, &path, &write),
                Some(subpath) => client.fetch_path_to_path_scoped(&cid, subpath, &path, &write),
            };
            tokio::pin!(transfer);
            let backend_ready = async {
                request.await.unwrap();
                if with_error_body {
                    response.notified().await;
                }
            };
            tokio::select! {
                () = backend_ready => {},
                result = &mut transfer => panic!("transfer returned before gate: {result:?}"),
                () = tokio::time::sleep(Duration::from_secs(5)) => panic!("backend did not reach gate"),
            }
            assert!(write.owns_path());
            drop(owner);
            let error = tokio::time::timeout(Duration::from_secs(5), transfer)
                .await
                .unwrap()
                .unwrap_err();
            assert!(error.chain().any(|cause| cause
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::Interrupted)));
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
            release.send(()).unwrap();
            server.await.unwrap();
            finalizer.run().await.unwrap();
        }
        driver.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn preclosed_cat_reports_unowned_and_skips_parent_creation() {
        let (driver, host) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::default(),
        )
        .unwrap();
        let (scope, owner, finalizer, _) = host.try_filesystem_scope().unwrap();
        let write = cache::PathWriteScope::new(scope.cancellation());
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().join("absent");
        drop(owner);

        let client = HttpClient::new("http://127.0.0.1:1".into());
        let error = client
            .cat_file("/ipfs/test", &parent.join("part"), Some(&write))
            .await
            .unwrap_err();
        assert!(error.is::<PathWriteNotOwned>());
        assert!(!write.owns_path());
        assert!(!parent.exists());
        finalizer.run().await.unwrap();
        driver.shutdown().await.unwrap();
    }

    #[test]
    fn accepted_exclusive_create_observes_ownership_after_closure() {
        use cache::Pinner;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (driver, host) = cache::HostFsOwner::start(
                tokio::runtime::Handle::current(),
                cache::HostLimits::default(),
            )
            .unwrap();

            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let client = HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
            let cid = "bafkreigh2akiscaildcw453gm7nmiv5df6b5u3rtmw3klhyxqqzkjureme"
                .parse()
                .unwrap();

            for preexisting in [false, true] {
                let (scope, owner, finalizer, _) = host.try_filesystem_scope().unwrap();
                let write = cache::PathWriteScope::new(scope.cancellation());
                let directory = tempfile::tempdir().unwrap();
                let path = directory.path().join("part");
                if preexisting {
                    std::fs::write(&path, b"foreign").unwrap();
                }
                let transfer = client.fetch_to_path_scoped(&cid, &path, &write);
                tokio::pin!(transfer);

                // Queue parent setup behind the first blocker. The second
                // blocker runs after setup returns, before we poll the writer
                // again. That next poll accepts and queues the exclusive open.
                let timeout = Duration::from_secs(5);
                let (setup_release, setup_wait) = std::sync::mpsc::channel();
                let (setup_enter, setup_entered) = oneshot::channel();
                let setup_blocker = tokio::task::spawn_blocking(move || {
                    setup_enter.send(()).unwrap();
                    setup_wait.recv_timeout(timeout).unwrap();
                });
                tokio::time::timeout(timeout, setup_entered)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(futures::poll!(&mut transfer).is_pending());
                let (open_release, open_wait) = std::sync::mpsc::channel();
                let (open_enter, open_entered) = oneshot::channel();
                let open_blocker = tokio::task::spawn_blocking(move || {
                    open_enter.send(()).unwrap();
                    open_wait.recv_timeout(timeout).unwrap();
                });
                setup_release.send(()).unwrap();
                setup_blocker.await.unwrap();
                tokio::time::timeout(timeout, open_entered)
                    .await
                    .unwrap()
                    .unwrap();

                assert!(futures::poll!(&mut transfer).is_pending());
                drop(owner);
                assert!(futures::poll!(&mut transfer).is_pending());
                assert_eq!(path.exists(), preexisting);
                assert!(!write.owns_path());

                open_release.send(()).unwrap();
                let error = tokio::time::timeout(timeout, transfer)
                    .await
                    .unwrap()
                    .unwrap_err();
                open_blocker.await.unwrap();
                assert_eq!(write.owns_path(), !preexisting);
                assert_eq!(error.is::<PathWriteNotOwned>(), preexisting);
                let cause = error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<io::Error>())
                    .unwrap();
                if preexisting {
                    assert_eq!(cause.kind(), io::ErrorKind::AlreadyExists);
                    assert_eq!(std::fs::read(&path).unwrap(), b"foreign");
                } else {
                    assert_eq!(cause.kind(), io::ErrorKind::Interrupted);
                    assert!(std::fs::read(&path).unwrap().is_empty());
                }
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
                finalizer.run().await.unwrap();
            }
            driver.shutdown().await.unwrap();
        });
    }

    #[test]
    fn scoped_file_write_orders_each_short_write_against_root_closure() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (driver, host) = cache::HostFsOwner::start(
                tokio::runtime::Handle::current(),
                cache::HostLimits::default(),
            )
            .unwrap();

            for close_first in [true, false] {
                let (scope, owner, finalizer, _) = host.try_filesystem_scope().unwrap();
                let cancellation = scope.cancellation();
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("part");
                let mut file = fresh_exclusive_file(&path);
                file.set_max_buf_size(1);

                let (entered_tx, entered_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let worker = tokio::task::spawn_blocking(move || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                });
                entered_rx.await.unwrap();
                assert_eq!(file.write(b"A").await.unwrap(), 1);
                {
                    let write = super::write_file_chunk(&mut file, b"BC", Some(&cancellation));
                    tokio::pin!(write);
                    if !close_first {
                        // B is accepted, pending the preceding native write of A.
                        assert!(futures::poll!(&mut write).is_pending());
                    }
                    drop(owner);
                    if close_first {
                        assert!(futures::poll!(&mut write).is_ready());
                    }
                    assert!(std::fs::read(&path).unwrap().is_empty());
                    release_tx.send(()).unwrap();
                    if !close_first {
                        write.await.unwrap_err();
                    }
                }
                file.flush().await.unwrap();
                let expected: &[u8] = if close_first { b"A" } else { b"AB" };
                assert_eq!(std::fs::read(path).unwrap(), expected);
                worker.await.unwrap();
                finalizer.run().await.unwrap();
            }
            driver.shutdown().await.unwrap();
        });
    }

    #[test]
    fn source_error_waits_for_an_accepted_real_tokio_file_write() {
        let error = run_accepted_write_failure(AcceptedPumpEnd::SourceError);

        assert_eq!(error.to_string(), "source-primary");
    }

    #[test]
    fn source_panic_is_typed_and_waits_for_an_accepted_real_tokio_file_write() {
        let error = run_accepted_write_failure(AcceptedPumpEnd::SourcePanic);

        assert!(error
            .chain()
            .any(|cause| cause.is::<PathWriteSourcePanic>()));
        assert!(error.to_string().contains("source-panic"));
    }

    #[tokio::test]
    async fn successful_pump_observes_deferred_flush_error_before_returning() {
        let directory = tempfile::tempdir().unwrap();
        let file = fresh_exclusive_file(&directory.path().join("staging"));
        let probes = Arc::new(AtomicUsize::new(0));
        let flushes = Arc::new(AtomicUsize::new(0));
        let mut terminal = ScriptedTerminal {
            busy_probes: 0,
            probes: Arc::clone(&probes),
            flushes: Arc::clone(&flushes),
            flush: ScriptedFlush::Error("deferred-write-failure"),
        };

        let error = finish_local_file_write(file, ImmediatePump(Ok(0)), &mut terminal)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("deferred-write-failure"));
        assert_eq!(flushes.load(Ordering::SeqCst), 1);
        assert_eq!(probes.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn primary_pump_error_wins_and_terminal_completion_is_observed_once() {
        for primary in [
            PumpFailure::Source(anyhow::anyhow!("source-primary")),
            PumpFailure::Sink(anyhow::anyhow!("sink-primary")),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let file = fresh_exclusive_file(&directory.path().join("staging"));
            let probes = Arc::new(AtomicUsize::new(0));
            let flushes = Arc::new(AtomicUsize::new(0));
            let mut terminal = ScriptedTerminal {
                busy_probes: 1,
                probes: Arc::clone(&probes),
                flushes: Arc::clone(&flushes),
                flush: ScriptedFlush::Error("secondary-terminal-failure"),
            };
            let expected = match &primary {
                PumpFailure::Source(_) => "source-primary",
                PumpFailure::Sink(_) => "sink-primary",
                PumpFailure::Panic(_) => unreachable!(),
            };

            let error = finish_local_file_write(file, ImmediatePump(Err(primary)), &mut terminal)
                .await
                .unwrap_err();

            assert_eq!(error.to_string(), expected);
            assert_eq!(flushes.load(Ordering::SeqCst), 1);
            assert_eq!(probes.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn terminal_flush_panic_retains_file_until_ownership_probe_succeeds() {
        let directory = tempfile::tempdir().unwrap();
        let file = fresh_exclusive_file(&directory.path().join("staging"));
        let probes = Arc::new(AtomicUsize::new(0));
        let flushes = Arc::new(AtomicUsize::new(0));
        let mut terminal = ScriptedTerminal {
            // One busy probe enters terminal flush; two more prove that a
            // flush panic does not release the File before backing work ends.
            busy_probes: 3,
            probes: Arc::clone(&probes),
            flushes: Arc::clone(&flushes),
            flush: ScriptedFlush::Panic,
        };

        let error = finish_local_file_write(
            file,
            ImmediatePump(Err(PumpFailure::Source(anyhow::anyhow!("source-primary")))),
            &mut terminal,
        )
        .await
        .unwrap_err();

        assert_eq!(error.to_string(), "source-primary");
        assert_eq!(flushes.load(Ordering::SeqCst), 1);
        assert_eq!(probes.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn already_quiescent_primary_error_skips_terminal_flush() {
        let directory = tempfile::tempdir().unwrap();
        let file = fresh_exclusive_file(&directory.path().join("staging"));
        let flushes = Arc::new(AtomicUsize::new(0));
        let mut terminal = ScriptedTerminal {
            busy_probes: 0,
            probes: Arc::new(AtomicUsize::new(0)),
            flushes: Arc::clone(&flushes),
            flush: ScriptedFlush::Ok,
        };

        let error = finish_local_file_write(
            file,
            ImmediatePump(Err(PumpFailure::Source(anyhow::anyhow!("source-primary")))),
            &mut terminal,
        )
        .await
        .unwrap_err();

        assert_eq!(error.to_string(), "source-primary");
        assert_eq!(flushes.load(Ordering::SeqCst), 0);
    }
}

/// Directory listing entry from Kubo's `/api/v0/ls` endpoint.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct LsEntry {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Hash")]
    pub hash: String,
    #[serde(rename = "Size")]
    pub size: u64,
    #[serde(rename = "Type")]
    pub entry_type: u32, // 1 = directory, 2 = file
}

struct ObjectOnly<T>(T);

impl<'de, T> serde::Deserialize<'de> for ObjectOnly<T>
where
    T: serde::Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ObjectOnlyVisitor<T>(std::marker::PhantomData<fn() -> T>);

        impl<'de, T> serde::de::Visitor<'de> for ObjectOnlyVisitor<T>
        where
            T: serde::Deserialize<'de>,
        {
            type Value = ObjectOnly<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A>(self, map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(ObjectOnly)
            }
        }

        deserializer.deserialize_map(ObjectOnlyVisitor(std::marker::PhantomData))
    }
}

fn deserialize_object_array<'de, D, T>(
    deserializer: D,
    context: &'static str,
) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct ObjectArrayVisitor<T> {
        context: &'static str,
        marker: std::marker::PhantomData<fn() -> T>,
    }

    impl<'de, T> serde::de::Visitor<'de> for ObjectArrayVisitor<T>
    where
        T: serde::Deserialize<'de>,
    {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an array of JSON objects")
        }

        fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut values = Vec::with_capacity(sequence.size_hint().unwrap_or(0));
            let mut index = 0;
            loop {
                match sequence.next_element::<ObjectOnly<T>>() {
                    Ok(Some(ObjectOnly(value))) => values.push(value),
                    Ok(None) => return Ok(values),
                    Err(error) => {
                        return Err(<A::Error as serde::de::Error>::custom(format!(
                            "{}[{index}]: {error}",
                            self.context
                        )));
                    }
                }
                index += 1;
            }
        }
    }

    deserializer.deserialize_seq(ObjectArrayVisitor {
        context,
        marker: std::marker::PhantomData,
    })
}

fn deserialize_ls_objects<'de, D>(deserializer: D) -> std::result::Result<Vec<LsObject>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_object_array(deserializer, "Malformed IPFS ls object at Objects")
}

fn deserialize_ls_links<'de, D>(deserializer: D) -> std::result::Result<Vec<LsEntry>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_object_array(
        deserializer,
        "Malformed IPFS ls directory entry at Objects[0].Links",
    )
}

#[derive(serde::Deserialize)]
struct LsResponse {
    #[serde(rename = "Objects", deserialize_with = "deserialize_ls_objects")]
    objects: Vec<LsObject>,
}

#[derive(serde::Deserialize)]
struct LsObject {
    #[serde(rename = "Links", deserialize_with = "deserialize_ls_links")]
    links: Vec<LsEntry>,
}

/// Parses a raw Kubo `/api/v0/ls` response body.
///
/// This function is public so external fuzz targets can exercise the same
/// JSON boundary as the production HTTP client.
#[doc(hidden)]
pub fn parse_kubo_ls_response(response_body: &[u8]) -> Result<Vec<LsEntry>> {
    let ObjectOnly(body): ObjectOnly<LsResponse> = serde_json::from_slice(response_body)?;

    if body.objects.len() != 1 {
        anyhow::bail!("expected one Objects entry, found {}", body.objects.len());
    }

    Ok(body
        .objects
        .into_iter()
        .next()
        .expect("length checked above")
        .links)
}

impl HttpClient {
    /// Signal when a block response still needs body bytes.
    #[cfg(feature = "test-support")]
    pub fn with_block_body_pending(mut self, signal: Arc<tokio::sync::Notify>) -> Self {
        self.block_body_pending = Some(signal);
        self
    }

    /// List directory entries at an IPFS path.
    ///
    /// Calls Kubo's `/api/v0/ls?arg=<path>` and parses the JSON response.
    pub async fn ls(&self, path: &str) -> Result<Vec<LsEntry>> {
        let url = format!("{}/api/v0/ls", self.base_url);
        let request = self.http_client.post(url).query(&[("arg", path)]);
        let response_body = BoundedResponse::send(request, LISTING_BYTES, "IPFS ls")
            .await?
            .collect()
            .await?;
        parse_kubo_ls_response(&response_body)
            .map_err(|error| anyhow::anyhow!("Malformed IPFS ls response for {path}: {error}"))
    }

    /// Pin a CID on the IPFS node.
    ///
    /// Calls Kubo's `/api/v0/pin/add?arg=<cid>`.
    pub async fn pin_add(&self, cid: &str) -> Result<()> {
        let url = format!("{}/api/v0/pin/add", self.base_url);
        BoundedResponse::send(
            self.http_client.post(url).query(&[("arg", cid)]),
            transfer::ERROR_BYTES,
            "IPFS pin_add",
        )
        .await?
        .collect()
        .await?;
        Ok(())
    }

    /// Store one block with an explicit CID codec and require the exact
    /// expected CID back.
    ///
    /// Calls Kubo's `/api/v0/block/put?cid-codec=<codec>` with the block as
    /// the multipart file part.
    pub async fn block_put(&self, expected: &cid::Cid, codec: &str, bytes: &[u8]) -> Result<()> {
        let url = format!("{}/api/v0/block/put?cid-codec={codec}", self.base_url);
        let part = reqwest::multipart::Part::bytes(bytes.to_vec()).file_name("block");
        let form = reqwest::multipart::Form::new().part("file", part);
        let request = self.http_client.post(&url).multipart(form);
        let body = BoundedResponse::send(request, transfer::ERROR_BYTES, "ipfs block_put")
            .await?
            .collect()
            .await?;
        let body: serde_json::Value = serde_json::from_slice(&body)?;
        let key = body
            .get("Key")
            .and_then(|key| key.as_str())
            .ok_or_else(|| anyhow::anyhow!("ipfs block put: missing Key in response"))?;
        anyhow::ensure!(
            key == expected.to_string(),
            "ipfs block put stored {key}, expected {expected}"
        );
        Ok(())
    }

    /// Unpin a CID from the IPFS node.
    ///
    /// Calls Kubo's `/api/v0/pin/rm?arg=<cid>`.
    pub async fn pin_rm(&self, cid: &str) -> Result<()> {
        let url = format!("{}/api/v0/pin/rm?arg={}", self.base_url, cid);
        BoundedResponse::send(
            self.http_client.post(url),
            transfer::ERROR_BYTES,
            "IPFS pin_rm",
        )
        .await?
        .collect()
        .await?;
        Ok(())
    }

    /// Add a directory tree to IPFS and return the root CID.
    ///
    /// Adds all files in the directory to IPFS and returns
    /// the CID of the root directory. Skips common build artifacts.
    pub async fn add_dir(&self, dir_path: &Path) -> Result<String> {
        use std::collections::VecDeque;
        use std::fs;

        let url = format!(
            "{}/api/v0/add?wrap-with-directory=true&progress=false",
            self.base_url
        );
        let mut form = reqwest::multipart::Form::new();

        // Collect all files first to get directory structure right
        let mut files_to_add: Vec<(String, Vec<u8>)> = Vec::new();

        // Use iterative approach to collect all files
        let mut queue = VecDeque::new();
        queue.push_back((dir_path.to_path_buf(), String::new()));

        while let Some((current_dir, prefix)) = queue.pop_front() {
            let entries = fs::read_dir(&current_dir)
                .with_context(|| format!("Failed to read directory: {}", current_dir.display()))?;

            let mut dir_entries: Vec<_> = entries.collect::<std::result::Result<Vec<_>, _>>()?;
            // Sort for consistent ordering
            dir_entries.sort_by_key(|e| e.file_name());

            for entry in dir_entries {
                let path = entry.path();
                let file_name = entry.file_name();
                let file_name_str = file_name.to_string_lossy().to_string();

                // Skip Cargo build artifacts and version control
                if file_name_str == "target"
                    || file_name_str == ".git"
                    || file_name_str == ".gitignore"
                    || file_name_str == "Cargo.lock"
                {
                    continue;
                }

                let rel_path = if prefix.is_empty() {
                    file_name_str.clone()
                } else {
                    format!("{}/{}", prefix, file_name_str)
                };

                if path.is_dir() {
                    // Queue subdirectories for processing
                    queue.push_back((path, rel_path));
                } else if path.is_file() {
                    // Read regular files only. Non-regular entries (UDS
                    // sockets, FIFOs, dangling symlinks, etc.) would fail
                    // `fs::read` with platform-specific errors and aren't
                    // meaningful as IPFS-added content. The admin UDS
                    // endpoint at `~/.ww/run/<peer-id>.sock` is the
                    // concrete case that motivated this guard.
                    use std::io::Read;
                    let mut file = fs::File::open(&path)
                        .with_context(|| format!("Failed to open file: {}", path.display()))?;
                    cache::check_image_source(&file)?;
                    let mut bytes = Vec::new();
                    file.read_to_end(&mut bytes)
                        .with_context(|| format!("Failed to read file: {}", path.display()))?;
                    files_to_add.push((rel_path, bytes));
                }
                // (else: silently skip non-regular non-directory entries)
            }
        }

        // Add files to form in sorted order for consistent structure
        for (path, bytes) in files_to_add {
            let part = reqwest::multipart::Part::bytes(bytes);
            form = form.part("file".to_string(), part.file_name(path));
        }

        let request = self.http_client.post(&url).multipart(form);
        let bytes = BoundedResponse::send(request, LISTING_BYTES, "IPFS add directory")
            .await?
            .collect()
            .await?;
        let body = std::str::from_utf8(&bytes).context("invalid UTF-8 in add response")?;
        // Parse all lines and find the wrapped root directory
        // With wrap-with-directory=true, the last entry is the wrapping directory
        for line in body.lines().rev() {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(line) {
                if let Some(hash) = json.get("Hash").and_then(|h| h.as_str()) {
                    return cid_identity::parse_cid(hash)
                        .context("IPFS add directory returned an invalid root CID")
                        .map(|cid| cid.to_string());
                }
            }
        }

        anyhow::bail!("Failed to extract CID from IPFS response")
    }
}

// ── Routing / Node Identity API ────────────────────────────────────

/// Node identity returned by Kubo's `/api/v0/id` endpoint.
///
/// Used by the Wetware swarm to bootstrap the in-process Kademlia client
/// against the local Kubo node (Amino DHT).
#[derive(Debug, Clone)]
pub struct KuboInfo {
    /// Kubo's libp2p peer ID as a base58-encoded string (e.g. `"12D3KooW..."`).
    pub peer_id: String,
    /// Kubo's swarm listen addresses (may include `/p2p/<peer-id>` suffix).
    pub swarm_addrs: Vec<String>,
}

impl HttpClient {
    /// Fetch the local Kubo node's identity for Kad bootstrap.
    ///
    /// Calls `POST /api/v0/id` and returns the peer ID and swarm addresses.
    /// Returns an error if Kubo is not reachable.
    pub async fn kubo_info(&self) -> Result<KuboInfo> {
        self.kubo_info_with_timeout(KUBO_INFO_TIMEOUT).await
    }

    async fn kubo_info_with_timeout(&self, request_timeout: Duration) -> Result<KuboInfo> {
        let url = format!("{}/api/v0/id", self.base_url);
        let response = tokio::time::timeout(request_timeout, async {
            let bytes = BoundedResponse::send(self.http_client.post(url), LISTING_BYTES, "kubo id")
                .await?
                .collect()
                .await?;
            serde_json::from_slice(&bytes).context("kubo id: failed to parse JSON response")
        })
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "kubo id timed out after {}s: {}",
                request_timeout.as_secs_f32(),
                self.base_url
            )
        })??;

        let body: serde_json::Value = response;

        let peer_id = body["ID"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("kubo id: missing ID field"))?
            .to_string();

        let swarm_addrs = body["Addresses"]
            .as_array()
            .unwrap_or(&Vec::new())
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();

        Ok(KuboInfo {
            peer_id,
            swarm_addrs,
        })
    }

    /// Fetch Kubo's connected swarm peers.
    ///
    /// Calls `POST /api/v0/swarm/peers` and returns `(PeerId, Multiaddr)` pairs.
    /// Used to populate the in-process Kad client's routing table so iterative
    /// queries have enough peers to converge.
    pub async fn swarm_peers(&self) -> Result<Vec<(String, String)>> {
        let url = format!("{}/api/v0/swarm/peers", self.base_url);
        let request = self.http_client.post(&url);
        let bytes = BoundedResponse::send(request, LISTING_BYTES, "kubo swarm/peers")
            .await?
            .collect()
            .await?;
        let body: serde_json::Value = serde_json::from_slice(&bytes)
            .context("kubo swarm/peers: failed to parse JSON response")?;
        let peers = body["Peers"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|entry| {
                        let peer_id = entry["Peer"].as_str()?.to_string();
                        let addr = entry["Addr"].as_str()?.to_string();
                        Some((peer_id, addr))
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(peers)
    }

    /// Add raw bytes to IPFS, returning the CID.
    ///
    /// Calls Kubo's `POST /api/v0/add`.
    pub async fn add_bytes(&self, data: &[u8]) -> Result<String> {
        let url = format!("{}/api/v0/add", self.base_url);
        let part = reqwest::multipart::Part::bytes(data.to_vec()).file_name("data");
        let form = reqwest::multipart::Form::new().part("file", part);

        let request = self.http_client.post(&url).multipart(form);
        let bytes = BoundedResponse::send(request, transfer::ERROR_BYTES, "ipfs add")
            .await?
            .collect()
            .await?;
        let body: serde_json::Value = serde_json::from_slice(&bytes)?;
        body.get("Hash")
            .and_then(|h| h.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow::anyhow!("ipfs add: missing Hash in response"))
    }

    /// Find providers of a CID via Kubo's routing API.
    ///
    /// Calls `POST /api/v0/routing/findprovs?arg=<cid>&num-providers=<n>`.
    /// Returns `(peer_id, Vec<multiaddr>)` pairs for each provider found.
    /// The response is NDJSON; we collect entries with `Type == 4` (provider).
    pub async fn find_providers(
        &self,
        cid: &str,
        num_providers: usize,
    ) -> Result<Vec<(String, Vec<String>)>> {
        let url = format!(
            "{}/api/v0/routing/findprovs?arg={}&num-providers={}",
            self.base_url, cid, num_providers
        );
        let request = self.http_client.post(&url);
        let bytes = BoundedResponse::send(request, LISTING_BYTES, "kubo routing/findprovs")
            .await?
            .collect()
            .await?;
        let body = std::str::from_utf8(&bytes).context("invalid UTF-8 in provider response")?;
        let mut providers = Vec::new();
        for line in body.lines() {
            let entry: serde_json::Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            // Type 4 = provider response in Kubo's routing API
            if entry.get("Type").and_then(|t| t.as_u64()) != Some(4) {
                continue;
            }
            if let Some(responses) = entry.get("Responses").and_then(|r| r.as_array()) {
                for resp in responses {
                    let peer_id = match resp.get("ID").and_then(|id| id.as_str()) {
                        Some(id) => id.to_string(),
                        None => continue,
                    };
                    let addrs: Vec<String> = resp
                        .get("Addrs")
                        .and_then(|a| a.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                    providers.push((peer_id, addrs));
                }
            }
        }

        Ok(providers)
    }

    /// Resolve a peer's candidate addresses through Kubo's routing API.
    ///
    /// Calls `POST /api/v0/routing/findpeer?arg=<peer-id>`. Kubo streams
    /// NDJSON routing events: `Type == 2` carries peer responses and
    /// `Type == 3` carries error/progress text, including `routing: not
    /// found` with HTTP 200. Collect matching response addresses only.
    pub async fn find_peer(&self, peer_id: &libp2p_identity::PeerId) -> Result<Vec<String>> {
        let request = self
            .http_client
            .post(format!("{}/api/v0/routing/findpeer", self.base_url))
            .query(&[("arg", peer_id.to_string())]);
        let bytes = BoundedResponse::send(request, LISTING_BYTES, "kubo routing/findpeer")
            .await?
            .collect()
            .await?;
        let body = std::str::from_utf8(&bytes).context("invalid UTF-8 in findpeer response")?;
        let expected = peer_id.to_string();
        let mut seen = std::collections::HashSet::new();
        let mut addresses = Vec::new();
        let mut last_error = None;
        let mut saw_event = false;
        for line in body.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let entry: serde_json::Value = serde_json::from_str(line).with_context(|| {
                format!("invalid JSON in Kubo routing/findpeer response: {line}")
            })?;
            saw_event = true;
            match entry.get("Type").and_then(|kind| kind.as_u64()) {
                Some(2) => {
                    let Some(responses) = entry.get("Responses").and_then(|value| value.as_array())
                    else {
                        continue;
                    };
                    for response in responses {
                        if response.get("ID").and_then(|value| value.as_str())
                            != Some(expected.as_str())
                        {
                            continue;
                        }
                        let Some(raw_addresses) =
                            response.get("Addrs").and_then(|value| value.as_array())
                        else {
                            continue;
                        };
                        for address in raw_addresses {
                            let Some(address) = address.as_str() else {
                                continue;
                            };
                            if seen.insert(address.to_owned()) {
                                addresses.push(address.to_string());
                            }
                        }
                    }
                }
                Some(3) => {
                    if let Some(extra) = entry.get("Extra").and_then(|value| value.as_str()) {
                        if !extra.is_empty() {
                            last_error = Some(extra.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        if addresses.is_empty() {
            if let Some(extra) = last_error {
                anyhow::bail!("Kubo routing/findpeer could not resolve {expected}: {extra}");
            }
            if !saw_event {
                anyhow::bail!("Kubo routing/findpeer returned an empty response for {expected}");
            }
            anyhow::bail!("Kubo routing/findpeer returned no addresses for {expected}");
        }
        Ok(addresses)
    }
}

// ── Pinner impl for cache crate ────────────────────────────────────

#[async_trait]
impl cache::Pinner for HttpClient {
    async fn pin(&self, cid: &cid::Cid) -> Result<()> {
        self.pin_add(&cid.to_string()).await
    }

    async fn unpin(&self, cid: &cid::Cid) -> Result<()> {
        self.pin_rm(&cid.to_string()).await
    }

    async fn fetch(&self, cid: &cid::Cid) -> Result<Vec<u8>> {
        self.cat(&format!("/ipfs/{cid}")).await
    }

    async fn fetch_path(&self, cid: &cid::Cid, subpath: &str) -> Result<Vec<u8>> {
        let path = if subpath.is_empty() {
            format!("/ipfs/{cid}")
        } else {
            format!("/ipfs/{cid}/{subpath}")
        };
        self.cat(&path).await
    }

    async fn fetch_to_path(&self, cid: &cid::Cid, dst: &Path) -> Result<()> {
        self.cat_to_path(&format!("/ipfs/{cid}"), dst).await
    }

    async fn fetch_path_to_path(&self, cid: &cid::Cid, subpath: &str, dst: &Path) -> Result<()> {
        let path = if subpath.is_empty() {
            format!("/ipfs/{cid}")
        } else {
            format!("/ipfs/{cid}/{subpath}")
        };
        self.cat_to_path(&path, dst).await
    }

    async fn fetch_to_path_scoped(
        &self,
        cid: &cid::Cid,
        dst: &Path,
        write: &PathWriteScope,
    ) -> Result<()> {
        self.cat_file(&format!("/ipfs/{cid}"), dst, Some(write))
            .await
    }

    async fn fetch_path_to_path_scoped(
        &self,
        cid: &cid::Cid,
        subpath: &str,
        dst: &Path,
        write: &PathWriteScope,
    ) -> Result<()> {
        if subpath.is_empty() {
            return self.fetch_to_path_scoped(cid, dst, write).await;
        }
        self.cat_file(&format!("/ipfs/{cid}/{subpath}"), dst, Some(write))
            .await
    }

    async fn size(&self, cid: &cid::Cid) -> Result<u64> {
        let entries = self.ls(&format!("/ipfs/{cid}")).await?;
        Ok(entries.iter().map(|e| e.size).sum())
    }
}

/// Check if a path is a valid IPFS-family path (IPFS, IPNS, or IPLD)
///
/// This centralizes IPFS path validation similar to Go's `path.NewPath(str)`.
/// Returns true if the path starts with a valid IPFS namespace prefix.
pub fn is_ipfs_path(path: &str) -> bool {
    path.starts_with("/ipfs/") || path.starts_with("/ipns/") || path.starts_with("/ipld/")
}

// ── MFS (Mutable File System) API ──────────────────────────────────

/// MFS directory entry from `/api/v0/files/ls`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct MfsEntry {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Hash")]
    pub hash: String,
    #[serde(rename = "Size")]
    pub size: u64,
    /// 0 = file, 1 = directory
    #[serde(rename = "Type")]
    pub entry_type: u32,
}

#[derive(serde::Deserialize)]
struct MfsLsResponse {
    #[serde(
        rename = "Entries",
        deserialize_with = "deserialize_nullable_mfs_entries"
    )]
    entries: Vec<MfsEntry>,
}

fn deserialize_nullable_mfs_entries<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<MfsEntry>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct NullableEntriesVisitor;

    impl<'de> serde::de::Visitor<'de> for NullableEntriesVisitor {
        type Value = Vec<MfsEntry>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("null or an array of MFS entry objects")
        }

        fn visit_none<E>(self) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Vec::new())
        }

        fn visit_some<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserialize_object_array(deserializer, "Malformed MFS directory entry at Entries")
        }
    }

    deserializer.deserialize_option(NullableEntriesVisitor)
}

/// Parses a raw Kubo `/api/v0/files/ls` response body.
///
/// This function is public so external fuzz targets can exercise the same
/// JSON boundary as the production HTTP client.
#[doc(hidden)]
pub fn parse_kubo_mfs_ls_response(response_body: &[u8]) -> Result<Vec<MfsEntry>> {
    let ObjectOnly(body): ObjectOnly<MfsLsResponse> = serde_json::from_slice(response_body)?;
    Ok(body.entries)
}

/// MFS stat result from `/api/v0/files/stat`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct MfsStat {
    #[serde(rename = "Hash")]
    pub hash: String,
    #[serde(rename = "Size")]
    pub size: u64,
    #[serde(rename = "Type")]
    pub entry_type: String,
}

/// Borrowing reference to the MFS API.
pub struct MFS<'a> {
    client: &'a HttpClient,
}

impl HttpClient {
    /// Get a borrowing reference to the MFS API.
    pub fn mfs(&self) -> MFS<'_> {
        MFS { client: self }
    }
}

impl MFS<'_> {
    /// Create a directory in MFS.
    pub async fn files_mkdir(&self, path: &str, parents: bool) -> Result<()> {
        let url = format!("{}/api/v0/files/mkdir", self.client.base_url);
        let request = self
            .client
            .http_client
            .post(&url)
            .query(&[("arg", path)])
            .query(&[("parents", parents)]);
        BoundedResponse::send(request, transfer::ERROR_BYTES, "MFS mkdir")
            .await?
            .collect()
            .await?;
        Ok(())
    }

    /// Copy a file or directory in MFS. Source can be `/ipfs/<cid>`.
    pub async fn files_cp(&self, src: &str, dst: &str) -> Result<()> {
        let url = format!("{}/api/v0/files/cp", self.client.base_url);
        let request = self
            .client
            .http_client
            .post(&url)
            .query(&[("arg", src), ("arg", dst)]);
        BoundedResponse::send(request, transfer::ERROR_BYTES, "MFS copy")
            .await?
            .collect()
            .await?;
        Ok(())
    }

    /// List entries in an MFS directory.
    pub async fn files_ls(&self, path: &str) -> Result<Vec<MfsEntry>> {
        let url = format!("{}/api/v0/files/ls", self.client.base_url);
        let request = self
            .client
            .http_client
            .post(&url)
            .query(&[("arg", path), ("long", "true")]);
        let bytes = BoundedResponse::send(request, LISTING_BYTES, "MFS ls")
            .await?
            .collect()
            .await?;
        parse_kubo_mfs_ls_response(&bytes)
            .map_err(|error| anyhow::anyhow!("Malformed MFS ls response for {path}: {error}"))
    }

    /// Stat an MFS path, optionally computing its hash.
    pub async fn files_stat(&self, path: &str, hash: bool) -> Result<MfsStat> {
        let url = format!("{}/api/v0/files/stat", self.client.base_url);
        let request = self
            .client
            .http_client
            .post(&url)
            .query(&[("arg", path)])
            .query(&[("hash", hash)]);
        let bytes = BoundedResponse::send(request, transfer::ERROR_BYTES, "MFS stat")
            .await?
            .collect()
            .await?;
        serde_json::from_slice(&bytes).context("Failed to parse MFS stat response")
    }

    /// Remove an MFS path.
    pub async fn files_rm(&self, path: &str, recursive: bool) -> Result<()> {
        let url = format!("{}/api/v0/files/rm", self.client.base_url);
        let request = self
            .client
            .http_client
            .post(&url)
            .query(&[("arg", path)])
            .query(&[("recursive", recursive)]);
        BoundedResponse::send(request, transfer::ERROR_BYTES, "MFS rm")
            .await?
            .collect()
            .await?;
        Ok(())
    }
}
