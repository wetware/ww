//! Bridge HTTP transport demand (Send) to the Cell's local RPC capability.
use super::response_body::MAX_READ_BYTES;
use authority::{http_capnp::request_body, EpochGuard};
use bytes::Bytes;
use std::io;
use tokio::sync::{mpsc, oneshot};

const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct Upload {
    source: request_body::Client,
    demand: mpsc::Receiver<oneshot::Sender<Bytes>>,
    guard: EpochGuard,
}

impl Upload {
    pub(super) fn new(source: request_body::Client, guard: EpochGuard) -> (Self, reqwest::Body) {
        let (sender, demand) = mpsc::channel(1);
        let stream = futures::stream::try_unfold(sender, |sender| async move {
            let (reply, data) = oneshot::channel();
            let stopped = || io::Error::other("HTTP upload stopped before EOF");
            sender.send(reply).await.map_err(|_| stopped())?;
            let bytes: Bytes = data.await.map_err(|_| stopped())?;
            Ok::<_, io::Error>((!bytes.is_empty()).then_some((bytes, sender)))
        });
        (
            Self {
                source,
                demand,
                guard,
            },
            reqwest::Body::wrap_stream(stream),
        )
    }

    pub(super) async fn serve(mut self) -> capnp::Result<bool> {
        let mut remaining = MAX_REQUEST_BYTES;
        while let Some(mut reply) = self.demand.recv().await {
            self.guard.check()?;
            // At the byte limit ask for one byte to distinguish EOF from overflow.
            let limit = MAX_READ_BYTES.min(remaining.max(1));
            let mut read = self.source.read_request();
            read.get().set_max_bytes(limit as u32);
            let response = tokio::select! {
                biased;
                _ = reply.closed() => return Ok(false),
                result = read.send().promise => result?,
            };
            let data = response.get()?.get_data()?;
            if data.len() > limit {
                return Err(capnp::Error::failed(
                    "request body exceeded maxBytes".into(),
                ));
            }
            remaining = remaining
                .checked_sub(data.len())
                .ok_or_else(|| capnp::Error::failed("HTTP request exceeds byte limit".into()))?;
            if reply.send(Bytes::copy_from_slice(data)).is_err() {
                break;
            }
            if data.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
