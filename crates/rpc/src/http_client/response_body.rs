//! One pull-driven upstream response. The driver owns the response and drops
//! it before releasing the initiating Cell's outbound admission.
use super::{EpochGuardedHttpProxy, Upload};
use crate::outbound::{Admission, EffectOutcome};
use authority::{http_capnp::response_body, EpochGuard};
use bytes::Bytes;
use capnp::capability::Promise;
use capnp_rpc::pry;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use tokio_util::sync::CancellationToken;

pub(super) const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const MAX_READ_BYTES: usize = 64 * 1024;
pub(super) const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
// Covers Hyper's maximum HTTP/1 read buffer (417792 bytes). The proxy
// retains at most one frame between pulls regardless of the total body size.
const MAX_FRAME_BYTES: usize = 512 * 1024;

pub(super) struct Head {
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

struct Pull {
    limit: usize,
    reply: oneshot::Sender<Bytes>,
}

pub(super) struct ResponseBody {
    pulls: mpsc::Sender<Pull>,
    closed: CancellationToken,
    terminal: watch::Receiver<Option<capnp::Result<()>>>,
    reading: Arc<Mutex<()>>,
    guard: EpochGuard,
}

impl Drop for ResponseBody {
    fn drop(&mut self) {
        self.closed.cancel();
    }
}

impl ResponseBody {
    pub(super) fn open(
        client: reqwest::Client,
        request: reqwest::Request,
        upload: Option<Upload>,
        admission: Admission,
        guard: EpochGuard,
    ) -> impl Future<Output = capnp::Result<(Head, response_body::Client)>> {
        let (head_tx, head_rx) = oneshot::channel();
        let (pulls, pull_rx) = mpsc::channel(1);
        let (finished, terminal) = watch::channel(None);
        let closed = CancellationToken::new();
        let close = closed.clone();
        let body = Self {
            pulls,
            closed,
            terminal,
            reading: Arc::default(),
            guard,
        };
        tokio::task::spawn_local(async move {
            let outcome = if admission.submission().authorize() {
                tokio::select! {
                    biased;
                    _ = admission.scope.closed.cancelled() => Err(capnp::Error::failed("outbound Cell scope closed".into())),
                    _ = close.cancelled() => Err(capnp::Error::failed("response body closed".into())),
                    _ = tokio::time::sleep(RESPONSE_TIMEOUT) => Err(capnp::Error::failed("HTTP response timed out".into())),
                    result = serve(client, request, upload, head_tx, pull_rx) => result,
                }
            } else {
                Err(capnp::Error::failed("outbound Cell scope closed".into()))
            };
            // The select above drops the upstream future, its Response and
            // any retained frame before the registry signals Cell completion.
            admission.finish(EffectOutcome::default());
            finished.send_replace(Some(outcome));
        });
        async move {
            match head_rx.await {
                Ok(head) => Ok((head, capnp_rpc::new_client(body))),
                Err(_) => {
                    body.wait_terminal().await?;
                    Err(capnp::Error::failed("missing upstream response".into()))
                }
            }
        }
    }

    async fn wait_terminal(&self) -> capnp::Result<()> {
        let mut receiver = self.terminal.clone();
        let result = receiver
            .wait_for(Option::is_some)
            .await
            .map_err(|_| capnp::Error::failed("HTTP response worker stopped".into()))?;
        result.as_ref().unwrap().clone()
    }
}

async fn serve(
    client: reqwest::Client,
    request: reqwest::Request,
    upload: Option<Upload>,
    head: oneshot::Sender<Head>,
    mut pulls: mpsc::Receiver<Pull>,
) -> capnp::Result<()> {
    let sending = client.execute(request);
    tokio::pin!(sending);
    let (response, complete) = if let Some(upload) = upload {
        tokio::select! {
            biased;
            complete = upload.serve() => {
                let complete = complete?;
                (sending.await, complete)
            }
            response = &mut sending => (response, false),
        }
    } else {
        (sending.await, true)
    };
    let mut response = response.map_err(|error| {
        capnp::Error::failed(format!(
            "HTTP request failed: {}",
            EpochGuardedHttpProxy::format_reqwest_error(&error)
        ))
    })?;
    if response.status().is_success() && !complete {
        return Err(capnp::Error::failed(
            "upstream returned success before POST body EOF".into(),
        ));
    }
    let headers = response
        .headers()
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_str().unwrap_or("").to_owned()))
        .collect();
    if head
        .send(Head {
            status: response.status().as_u16(),
            headers,
        })
        .is_err()
    {
        return Ok(());
    }

    let mut frame = Bytes::new();
    let mut remaining = MAX_RESPONSE_BYTES;
    while let Some(Pull { limit, reply }) = pulls.recv().await {
        while frame.is_empty() {
            let Some(chunk) = response.chunk().await.map_err(|error| {
                capnp::Error::failed(format!("failed to read response body: {error}"))
            })?
            else {
                // Dropping reply routes the read through the terminal result.
                return Ok(());
            };
            if chunk.len() > MAX_FRAME_BYTES {
                return Err(capnp::Error::failed(
                    "upstream frame exceeds buffer limit".into(),
                ));
            }
            remaining = remaining
                .checked_sub(chunk.len())
                .ok_or_else(|| capnp::Error::failed("HTTP response exceeds byte limit".into()))?;
            frame = chunk;
        }
        let count = limit.min(frame.len());
        if reply.send(frame.split_to(count)).is_err() {
            return Err(capnp::Error::failed("response read cancelled".into()));
        }
    }
    Ok(())
}

#[allow(refining_impl_trait)]
impl response_body::Server for ResponseBody {
    fn read(
        self: Rc<Self>,
        params: response_body::ReadParams,
        mut results: response_body::ReadResults,
    ) -> Promise<(), capnp::Error> {
        if let Err(error) = self.guard.check() {
            self.closed.cancel();
            return Promise::err(error);
        }
        let limit = (pry!(params.get()).get_max_bytes() as usize).min(MAX_READ_BYTES);
        if limit == 0 {
            return Promise::err(capnp::Error::failed("maxBytes must be positive".into()));
        }
        let Ok(reading) = self.reading.clone().try_lock_owned() else {
            return Promise::err(capnp::Error::overloaded(
                "response read already in progress".into(),
            ));
        };
        // Cancelling a pending RPC terminates the stream. Retrying that read
        // could otherwise silently skip a chunk already consumed upstream.
        let cancellation = self.closed.clone().drop_guard();
        Promise::from_future(async move {
            let (reply, data) = oneshot::channel();
            let sent = self.pulls.try_send(Pull { limit, reply }).is_ok();
            let result = if sent {
                match data.await {
                    Ok(bytes) => {
                        results.get().set_data(&bytes);
                        Ok(())
                    }
                    Err(_) => self.wait_terminal().await,
                }
            } else {
                self.wait_terminal().await
            };
            cancellation.disarm();
            drop(reading);
            result
        })
    }

    fn close(
        self: Rc<Self>,
        _: response_body::CloseParams,
        _: response_body::CloseResults,
    ) -> Promise<(), capnp::Error> {
        self.closed.cancel();
        Promise::from_future(async move {
            let _ = self.wait_terminal().await;
            Ok(())
        })
    }
}
