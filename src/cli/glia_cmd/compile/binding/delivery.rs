//! Only a completed, supervised execution can populate the output stream.
use super::super::{program::Receipt, transfer, Mode};
use super::*;
use std::time::Duration;
use tokio::sync::Mutex;

struct Input {
    data: RefCell<Vec<u8>>,
    close: RefCell<Option<oneshot::Sender<Vec<u8>>>>,
    limit: usize,
}
impl byte_stream::Server for Input {
    async fn write(
        self: Rc<Self>,
        p: byte_stream::WriteParams,
        _: byte_stream::WriteResults,
    ) -> capnp::Result<()> {
        let data = p.get()?.get_data()?;
        let mut bytes = self.data.borrow_mut();
        if self
            .close
            .borrow()
            .as_ref()
            .is_none_or(oneshot::Sender::is_closed)
            || data.len() > self.limit.saturating_sub(bytes.len())
        {
            self.close.take();
            return Err(denied());
        }
        bytes.extend_from_slice(data);
        Ok(())
    }
    async fn close(
        self: Rc<Self>,
        _: byte_stream::CloseParams,
        _: byte_stream::CloseResults,
    ) -> capnp::Result<()> {
        self.close
            .take()
            .ok_or_else(denied)?
            .send(self.data.take())
            .map_err(|_| denied())
    }
}

type Buffer = Rc<Vec<u8>>;

struct Output {
    ready: Mutex<Option<oneshot::Receiver<Buffer>>>,
    bytes: RefCell<Option<(Buffer, usize)>>,
}
impl Output {
    fn channel() -> (oneshot::Sender<Buffer>, byte_stream::Client) {
        let (tx, rx) = oneshot::channel();
        (
            tx,
            capnp_rpc::new_client(Self {
                ready: Mutex::new(Some(rx)),
                bytes: Default::default(),
            }),
        )
    }
}
impl byte_stream::Server for Output {
    async fn read(
        self: Rc<Self>,
        p: byte_stream::ReadParams,
        mut r: byte_stream::ReadResults,
    ) -> capnp::Result<()> {
        let limit = p.get()?.get_max_bytes() as usize;
        let mut ready = self.ready.lock().await;
        if let Some(rx) = ready.as_mut() {
            let bytes = rx.await;
            *ready = None;
            self.bytes.replace(Some((bytes.map_err(|_| denied())?, 0)));
        }
        let mut remaining = self.bytes.borrow_mut();
        if let Some((bytes, offset)) = remaining.as_mut() {
            let count = (bytes.len() - *offset).min(limit).min(super::super::CHUNK);
            r.get().set_data(&bytes[*offset..*offset + count]);
            *offset += count;
            if *offset == bytes.len() {
                *remaining = None;
            }
        }
        Ok(())
    }
}

pub(super) fn project(
    scope: Scope,
    driver: process::Client,
    kill: watch::Sender<bool>,
    receipt: Receipt,
) -> process::Client {
    let (submit, input) = oneshot::channel();
    let limit = scope.0.tools.mode.input_limit();
    let stdin = capnp_rpc::new_client(Input {
        data: Default::default(),
        close: RefCell::new(Some(submit)),
        limit,
    });
    let (publish, stdout) = Output::channel();
    let (diagnose, stderr) = Output::channel();
    let (done, cleanup) = rpc::cleanup_channel();
    let mut cancelled = scope.0.cancelled.clone();
    let owner = rpc::ProcessImpl::new(
        stdin,
        stdout,
        stderr,
        cleanup,
        rpc::TerminationHandle::new(kill),
    );
    tokio::task::spawn_local(async move {
        let build = &scope.0;
        let mut diagnostics = Vec::new();
        let collect = async {
            let source: Vec<u8> = input.await?;
            let (code, bytes) = transfer(&driver, &source, &mut diagnostics).await?;
            build.close();
            let exits = build.cleanup().await?;
            ensure!(
                code == 0
                    && exits.len() == build.tools.mode.roles()
                    && exits.iter().all(|code| *code == 0),
                "incomplete or failed pipeline"
            );
            ensure!(
                match build.tools.mode {
                    Mode::Source => build.transfers.iter().all(Transfer::complete),
                    Mode::Wat => build.transfers[1].complete(),
                },
                "stage transfer incomplete"
            );
            let validated = build.validated.take();
            ensure!(
                !validated.is_empty() && validated == bytes,
                "final output mismatch"
            );
            Ok(Rc::new(validated))
        };
        let candidate = tokio::select! {
            biased;
            _=cancelled.changed()=>None,
            _=build.stop.cancelled()=>None,
            result=build.generation().until_retired(collect)=>result.ok(),
        };
        // One owner, one decision. Hold the termination and epoch borrows
        // through the move. No notification or RPC occurs under either lock.
        let accepted = {
            let killed = cancelled.borrow();
            let live = build.generation().live();
            candidate.filter(|bytes| {
                if live.is_err() || *killed || build.stop.is_cancelled() {
                    return false;
                }
                // The policy can bind only this same immutable buffer.
                receipt.accept(bytes);
                true
            })
        };
        let _ = diagnose.send(Rc::new(diagnostics));
        if let Some(bytes) = accepted {
            let _ = publish.send(bytes);
            done.cleaned(0);
        } else {
            build.stop.cancel();
            let _ = publish.send(Rc::default());
            // The private observers continue even if public proof is lost.
            if let Ok(Ok(exits)) =
                tokio::time::timeout(Duration::from_secs(5), build.cleanup()).await
            {
                let status = exits.into_iter().find(|code| *code != 0).unwrap_or(1);
                done.cleaned(status);
            }
        }
    });
    capnp_rpc::new_client(owner)
}
