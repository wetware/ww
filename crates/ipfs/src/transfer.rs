//! Byte and time limits for Kubo downloads, from the request through the last body frame.

use std::{future::Future, time::Duration};

use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use http_body_util::BodyExt;
use tokio::time::{sleep_until, Instant};

use crate::{KuboApiError, KuboOperationTimeout, KuboResponseLimit};

pub(crate) const ERROR_BYTES: usize = 64 * 1024;
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const IDLE: Duration = Duration::from_secs(30);

struct Deadlines {
    end: Instant,
    progress: Instant,
    idle: Duration,
}

impl Deadlines {
    fn new(total: Duration, idle: Duration) -> Self {
        let start = Instant::now();
        Self {
            end: start + total,
            progress: start,
            idle,
        }
    }

    async fn wait<T>(&self, operation: &str, future: impl Future<Output = T>) -> Result<T> {
        tokio::select! {
            biased;
            () = sleep_until(self.end) => Err(KuboOperationTimeout::total(operation).into()),
            () = sleep_until(self.progress + self.idle) => Err(KuboOperationTimeout::new(operation, self.idle).into()),
            result = future => Ok(result),
        }
    }
}

/// A response whose advertised and streamed lengths cannot exceed the caller's ceiling.
/// Only nonempty body data renews the progress deadline. The total deadline never moves.
pub(crate) struct BoundedResponse {
    body: reqwest::Body,
    status: reqwest::StatusCode,
    operation: String,
    limit: usize,
    remaining: usize,
    deadlines: Deadlines,
}

impl BoundedResponse {
    pub(crate) async fn send(
        request: reqwest::RequestBuilder,
        max_bytes: usize,
        operation: &str,
    ) -> Result<Self> {
        Self::start_default(request, max_bytes, ERROR_BYTES, operation)
            .await?
            .success()
            .await
    }

    async fn start(
        request: reqwest::RequestBuilder,
        max_bytes: usize,
        error_bytes: usize,
        operation: &str,
        total: Duration,
        idle: Duration,
    ) -> Result<Self> {
        let mut deadlines = Deadlines::new(total, idle);
        let response = deadlines
            .wait(operation, request.send())
            .await?
            .with_context(|| format!("{operation} request failed"))?;
        deadlines.progress = Instant::now();
        let status = response.status();
        let limit = if status.is_success() {
            max_bytes
        } else {
            error_bytes
        };
        ensure!(
            response
                .content_length()
                .is_none_or(|length| length <= limit as u64),
            KuboResponseLimit {
                operation: operation.into(),
                status,
                limit
            }
        );
        check_stream_error(response.headers(), operation, "header")?;
        let response: http::Response<reqwest::Body> = response.into();
        Ok(Self {
            body: response.into_body(),
            status,
            operation: operation.into(),
            limit,
            remaining: limit,
            deadlines,
        })
    }

    pub(crate) async fn start_default(
        request: reqwest::RequestBuilder,
        max_bytes: usize,
        error_bytes: usize,
        operation: &str,
    ) -> Result<Self> {
        Self::start(
            request,
            max_bytes,
            error_bytes,
            operation,
            TOTAL_TIMEOUT,
            IDLE,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) fn status(&self) -> reqwest::StatusCode {
        self.status
    }

    pub(crate) async fn success(self) -> Result<Self> {
        if self.status.is_success() {
            return Ok(self);
        }
        let status = self.status;
        let operation = self.operation.clone();
        let body = self.collect().await?;
        Err(KuboApiError {
            status,
            operation,
            message: String::from_utf8_lossy(&body).into_owned(),
        }
        .into())
    }

    pub(crate) async fn next_chunk(&mut self) -> Result<Option<Bytes>> {
        while let Some(frame) = self
            .deadlines
            .wait(&self.operation, self.body.frame())
            .await?
        {
            let frame =
                frame.with_context(|| format!("Failed to read {} response", self.operation))?;
            match frame.into_data() {
                Ok(chunk) if !chunk.is_empty() => {
                    ensure!(
                        chunk.len() <= self.remaining,
                        KuboResponseLimit {
                            operation: self.operation.clone(),
                            status: self.status,
                            limit: self.limit
                        }
                    );
                    self.remaining -= chunk.len();
                    self.deadlines.progress = Instant::now();
                    return Ok(Some(chunk));
                }
                Err(frame) => {
                    if let Some(trailers) = frame.trailers_ref() {
                        check_stream_error(trailers, &self.operation, "trailer")?;
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    pub(crate) async fn copy_to<W: tokio::io::AsyncWrite + Unpin>(
        mut self,
        dst: &mut W,
    ) -> Result<u64> {
        use tokio::io::AsyncWriteExt;
        while let Some(chunk) = self.next_chunk().await? {
            self.deadlines
                .wait(&self.operation, dst.write_all(&chunk))
                .await??;
        }
        self.deadlines.wait(&self.operation, dst.flush()).await??;
        Ok((self.limit - self.remaining) as u64)
    }

    pub(crate) async fn collect(mut self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.next_chunk().await? {
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

fn check_stream_error(headers: &http::HeaderMap, operation: &str, location: &str) -> Result<()> {
    ensure!(
        headers
            .get_all("X-Stream-Error")
            .iter()
            .all(|value| value.as_bytes().is_empty()),
        "{operation} returned a streaming error {location}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use tokio::io::AsyncWriteExt;

    fn drip(total: Duration, idle: Duration, interval: Duration) -> BoundedResponse {
        let chunks = stream::unfold((), move |()| async move {
            tokio::time::sleep(interval).await;
            Some((Ok::<_, std::io::Error>(Bytes::from_static(b"x")), ()))
        });
        BoundedResponse {
            body: reqwest::Body::wrap_stream(chunks),
            status: reqwest::StatusCode::OK,
            operation: "test transfer".into(),
            limit: 64,
            remaining: 64,
            deadlines: Deadlines::new(total, idle),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn steady_progress_cannot_extend_total_deadline() {
        let mut response = drip(
            Duration::from_secs(5),
            Duration::from_secs(3),
            Duration::from_secs(2),
        );
        for _ in 0..2 {
            assert_eq!(response.next_chunk().await.unwrap().unwrap(), b"x"[..]);
        }
        let error = response.next_chunk().await.unwrap_err();
        assert!(error.to_string().contains("total transfer deadline"));
        assert!(crate::is_retryable_kubo_error(&error));
        assert!(crate::is_kubo_unavailable_error(&error));
    }

    #[tokio::test(start_paused = true)]
    async fn success_and_error_body_obey_idle_deadline() {
        for status in [reqwest::StatusCode::OK, reqwest::StatusCode::BAD_REQUEST] {
            let mut response = drip(
                Duration::from_secs(60),
                Duration::from_secs(3),
                Duration::from_secs(5),
            );
            response.status = status;
            let result = async { response.success().await?.collect().await }.await;
            assert!(result.unwrap_err().is::<KuboOperationTimeout>());
        }
    }

    #[tokio::test]
    async fn idle_deadline_includes_response_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request =
            reqwest::Client::new().get(format!("http://{}", listener.local_addr().unwrap()));
        let mut start = Box::pin(BoundedResponse::start(
            request,
            64,
            64,
            "headers",
            Duration::from_secs(60),
            Duration::from_secs(5),
        ));
        let (mut socket, _) = tokio::select! {
            result = &mut start => panic!("transfer completed before accept: {:?}", result.err()),
            result = listener.accept() => result.unwrap(),
        };
        socket.write_all(b"HTTP/1.1 ").await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(6)).await;
        assert!(start.await.err().unwrap().is::<KuboOperationTimeout>());
    }

    #[tokio::test(start_paused = true)]
    async fn byte_ceiling_rejects_excess_before_delivery() {
        let mut response = drip(
            Duration::from_secs(60),
            Duration::from_secs(3),
            Duration::from_secs(1),
        );
        response.limit = 2;
        response.remaining = 2;
        for _ in 0..2 {
            assert_eq!(response.next_chunk().await.unwrap().unwrap(), b"x"[..]);
        }
        let error = response.next_chunk().await.unwrap_err();
        assert_eq!(error.downcast_ref::<KuboResponseLimit>().unwrap().limit, 2);
    }
}
