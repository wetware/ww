//! Only a completed, supervised execution can populate the output stream.
use super::super::{transfer, SOURCE_LIMIT};
use super::*;
use std::time::Duration;
use tokio::sync::Mutex;

struct Input {
    data: RefCell<Vec<u8>>,
    close: RefCell<Option<oneshot::Sender<Vec<u8>>>>,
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
            || data.len() > SOURCE_LIMIT - bytes.len()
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

struct Output {
    ready: Mutex<Option<oneshot::Receiver<Vec<u8>>>>,
    bytes: RefCell<std::vec::IntoIter<u8>>,
}
impl Output {
    fn channel() -> (oneshot::Sender<Vec<u8>>, byte_stream::Client) {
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
            self.bytes.replace(bytes.map_err(|_| denied())?.into_iter());
        }
        let mut bytes = self.bytes.borrow_mut();
        let count = bytes.len().min(limit).min(super::super::CHUNK);
        r.get().set_data(&bytes.as_slice()[..count]);
        if count > 0 {
            bytes.nth(count - 1);
        }
        if bytes.len() == 0 {
            *bytes = Default::default();
        }
        Ok(())
    }
}

pub(super) fn project(
    scope: Scope,
    driver: process::Client,
    kill: watch::Sender<bool>,
) -> process::Client {
    let (submit, input) = oneshot::channel();
    let stdin = capnp_rpc::new_client(Input {
        data: Default::default(),
        close: RefCell::new(Some(submit)),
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
                code == 0 && exits == [0, 0, 0],
                "incomplete or failed pipeline"
            );
            ensure!(
                build.transfers.iter().all(Transfer::complete),
                "stage transfer incomplete"
            );
            let validated = build.validated.take();
            ensure!(
                !validated.is_empty() && validated == bytes,
                "final output mismatch"
            );
            Ok(validated)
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
            candidate.filter(|_| live.is_ok() && !*killed && !build.stop.is_cancelled())
        };
        let _ = diagnose.send(diagnostics);
        if let Some(bytes) = accepted {
            let _ = publish.send(bytes);
            done.cleaned(0);
        } else {
            build.stop.cancel();
            let _ = publish.send(Vec::new());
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
