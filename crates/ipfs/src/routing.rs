//! HTTP Routing V1 transport for raw IPNS records.
use std::time::Duration;

use anyhow::{Context, Result};
use libp2p_identity::PeerId;
use reqwest::StatusCode;

use crate::ipns::{canonical_name, MAX_RECORD_SIZE};

pub const IPNS_RECORD_MEDIA_TYPE: &str = "application/vnd.ipfs.ipns-record";
pub const ROUTING_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoutingErrorKind {
    Unsupported,
    Temporary,
    Malformed,
    Rejected,
}

#[derive(Debug)]
pub struct RoutingError {
    kind: RoutingErrorKind,
    message: String,
}

impl RoutingError {
    fn new(kind: RoutingErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> RoutingErrorKind {
        self.kind
    }
}

impl std::fmt::Display for RoutingError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RoutingError {}

/// Return true when an operation failed only because Routing V1 is temporarily
/// unavailable. Local state, signing, and protocol-policy failures are fatal.
pub fn is_temporary_routing_failure(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RoutingError>())
        .is_some_and(|error| error.kind() == RoutingErrorKind::Temporary)
}

#[derive(Debug)]
pub enum Fetch {
    Record(Vec<u8>),
    NotFound,
}

/// Narrow HTTP Routing V1 raw-record client.
#[derive(Clone)]
pub struct RoutingClient {
    base_url: String,
    http: reqwest::Client,
}

impl RoutingClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
        Self::with_timeout(base_url, ROUTING_REQUEST_TIMEOUT)
    }

    pub fn with_timeout(base_url: impl Into<String>, timeout: Duration) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(timeout)
            .build()
            .context("build Routing V1 HTTP client")?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http,
        })
    }

    fn record_url(&self, name: PeerId) -> String {
        format!("{}/routing/v1/ipns/{}", self.base_url, canonical_name(name))
    }

    /// Verify that the configured listener exposes Routing V1.
    ///
    /// Kubo returns 400 for a malformed IPNS name when the route exists and
    /// 404 from the ordinary Gateway when `Gateway.ExposeRoutingAPI` is false.
    pub async fn probe(&self) -> std::result::Result<(), RoutingError> {
        let response = self
            .http
            .get(format!(
                "{}/routing/v1/ipns/not-an-ipns-name",
                self.base_url
            ))
            .header(reqwest::header::ACCEPT, IPNS_RECORD_MEDIA_TYPE)
            .send()
            .await
            .map_err(|error| {
                RoutingError::new(
                    RoutingErrorKind::Temporary,
                    format!("Routing V1 probe transport failure: {error}"),
                )
            })?;
        match response.status() {
            StatusCode::BAD_REQUEST => Ok(()),
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => {
                Err(RoutingError::new(
                    RoutingErrorKind::Unsupported,
                    "Routing V1 endpoint is unavailable; set Kubo Gateway.ExposeRoutingAPI=true and configure the Gateway listener, not the port 5001 RPC listener",
                ))
            }
            status
                if status.is_server_error()
                    || matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS) =>
            {
                Err(RoutingError::new(
                RoutingErrorKind::Temporary,
                format!("Routing V1 probe returned {status}"),
                ))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(RoutingError::new(
                RoutingErrorKind::Rejected,
                format!("Routing V1 probe rejected access with {}", response.status()),
            )),
            status => Err(RoutingError::new(
                RoutingErrorKind::Malformed,
                format!("Routing V1 probe returned unexpected status {status}"),
            )),
        }
    }

    pub async fn get(&self, name: PeerId) -> std::result::Result<Fetch, RoutingError> {
        let mut response = self
            .http
            .get(self.record_url(name))
            .header(reqwest::header::ACCEPT, IPNS_RECORD_MEDIA_TYPE)
            .send()
            .await
            .map_err(|error| {
                RoutingError::new(
                    RoutingErrorKind::Temporary,
                    format!("Routing V1 GET transport failure: {error}"),
                )
            })?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(Fetch::NotFound);
        }
        if matches!(
            status,
            StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
        ) {
            return Err(RoutingError::new(
                RoutingErrorKind::Unsupported,
                "Routing V1 endpoint does not support raw IPNS GET; enable Kubo Gateway.ExposeRoutingAPI",
            ));
        }
        if status.is_server_error()
            || matches!(
                status,
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
            )
        {
            return Err(RoutingError::new(
                RoutingErrorKind::Temporary,
                format!("Routing V1 GET returned {status}"),
            ));
        }
        if !status.is_success() {
            return Err(RoutingError::new(
                RoutingErrorKind::Rejected,
                format!("Routing V1 GET returned {status}"),
            ));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let media_type = content_type
            .split(';')
            .next()
            .map(str::trim)
            .unwrap_or_default();
        if media_type.eq_ignore_ascii_case("text/plain") {
            return Ok(Fetch::NotFound);
        }
        if !content_type
            .to_ascii_lowercase()
            .starts_with(IPNS_RECORD_MEDIA_TYPE)
        {
            return Err(RoutingError::new(
                RoutingErrorKind::Malformed,
                format!("Routing V1 GET returned unexpected media type {content_type:?}"),
            ));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RECORD_SIZE as u64)
        {
            return Err(RoutingError::new(
                RoutingErrorKind::Malformed,
                "Routing V1 GET record exceeds 10,240 bytes",
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            RoutingError::new(
                RoutingErrorKind::Temporary,
                format!("Routing V1 GET response body failed: {error}"),
            )
        })? {
            if bytes.len() + chunk.len() > MAX_RECORD_SIZE {
                return Err(RoutingError::new(
                    RoutingErrorKind::Malformed,
                    "Routing V1 GET record exceeds 10,240 bytes",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Fetch::Record(bytes))
    }

    pub async fn put(&self, name: PeerId, raw: &[u8]) -> std::result::Result<(), RoutingError> {
        if raw.len() > MAX_RECORD_SIZE {
            return Err(RoutingError::new(
                RoutingErrorKind::Malformed,
                "refusing to PUT an IPNS record larger than 10,240 bytes",
            ));
        }
        let response = self
            .http
            .put(self.record_url(name))
            .header(reqwest::header::CONTENT_TYPE, IPNS_RECORD_MEDIA_TYPE)
            .body(raw.to_vec())
            .send()
            .await
            .map_err(|error| {
                RoutingError::new(
                    RoutingErrorKind::Temporary,
                    format!("Routing V1 PUT transport failure: {error}"),
                )
            })?;
        let status = response.status();
        if matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
        ) {
            return Err(RoutingError::new(
                RoutingErrorKind::Unsupported,
                "Routing V1 endpoint is unavailable; enable Kubo Gateway.ExposeRoutingAPI and use the Gateway listener",
            ));
        }
        if status.is_server_error()
            || matches!(
                status,
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
            )
        {
            return Err(RoutingError::new(
                RoutingErrorKind::Temporary,
                format!("Routing V1 PUT returned {status}"),
            ));
        }
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            let detail = detail.trim();
            return Err(RoutingError::new(
                RoutingErrorKind::Rejected,
                if detail.is_empty() {
                    format!("Routing V1 PUT rejected the record with {status}")
                } else {
                    format!("Routing V1 PUT rejected the record with {status}: {detail}")
                },
            ));
        }
        Ok(())
    }
}
