//! Post-claim RPCs can outlive an interrupted launch or pipe consumer.
//! Keep their observers bounded independently of launch and cleanup slots.
use super::acceptance::Event;
use super::{pause, stopped, Boundary, Build, Cause, Role};
use std::{cell::OnceCell, future::Future, rc::Rc};
use tokio::sync::OwnedSemaphorePermit;
use ww::system_capnp::{byte_stream, process};

// Losing the observer before the RPC settles must not reopen capacity.
struct PendingCall(Option<OwnedSemaphorePermit>);

impl Drop for PendingCall {
    fn drop(&mut self) {
        if let Some(permit) = self.0.take() {
            permit.forget();
        }
    }
}

impl Build {
    pub(super) async fn operation<T: 'static, F: Future<Output = capnp::Result<T>> + 'static>(
        self: &Rc<Self>,
        role: Role,
        at: Boundary,
        send: impl FnOnce() -> F,
    ) -> capnp::Result<T> {
        if self.stopped.is_cancelled() {
            return Err(stopped());
        }
        let permit = self
            .operations
            .get()
            .expect("supervised build")
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                self.stop(Cause::OperationFailed);
                capnp::Error::overloaded("compiler RPC capacity exhausted".into())
            })?;
        let mut charge = PendingCall(Some(permit));
        let barrier = self.barrier.clone();
        let reply = send();
        // Detaching this observer cannot send a subsequent RPC or spawn.
        let observer = tokio::task::spawn_local(async move {
            // Exercise the real call before pausing observation of its reply.
            tokio::pin!(reply);
            let first = futures::poll!(&mut reply);
            let delivered = pause(&barrier, role, at).await;
            let result = match first {
                std::task::Poll::Ready(result) => result,
                std::task::Poll::Pending => reply.await,
            };
            // Disconnection gives no proof the peer finished the call.
            if !matches!(&result, Err(e) if e.kind == capnp::ErrorKind::Disconnected) {
                drop(charge.0.take());
            }
            if !delivered {
                return Err(capnp::Error::failed("injected RPC reply loss".into()));
            }
            result
        });
        tokio::select! {
            biased;
            _ = self.stopped() => Err(stopped()),
            result = observer => result.map_err(|_| {
                self.stop(Cause::SupervisorLost);
                capnp::Error::failed("lost operation observer".into())
            })?,
        }
    }
}

// Only public pipe methods and wait are forwarded. The private control is
// weak and private wait goes straight to the backend, outside this proxy.
pub(super) struct Owner {
    pub(super) process: process::Client,
    pub(super) build: Rc<Build>,
    pub(super) role: Role,
    pipes: [OnceCell<byte_stream::Client>; 3],
}

impl Owner {
    pub(super) fn new(process: process::Client, build: Rc<Build>, role: Role) -> Self {
        Self {
            process,
            build,
            role,
            pipes: Default::default(),
        }
    }

    pub(super) fn close_pipes(&self) -> impl Future<Output = ()> + 'static {
        // ProcessImpl returns the same endpoint on repeated lookups.
        let replies = futures::future::join_all(
            self.pipes
                .iter()
                .filter_map(OnceCell::get)
                .map(|pipe| pipe.close_request().send().promise),
        );
        async move {
            drop(replies.await);
        }
    }

    fn stream(&self, stream: byte_stream::Client, pipe: Boundary) -> byte_stream::Client {
        let index = match pipe {
            Boundary::Stdin => 0,
            Boundary::Stdout => 1,
            Boundary::Stderr => 2,
            _ => unreachable!("not a pipe"),
        };
        self.pipes[index].get_or_init(|| stream.clone());
        capnp_rpc::new_client(Stream {
            stream,
            pipe,
            build: self.build.clone(),
            role: self.role,
        })
    }
}

impl process::Server for Owner {
    async fn stdin(
        self: Rc<Self>,
        _: process::StdinParams,
        mut results: process::StdinResults,
    ) -> capnp::Result<()> {
        self.build
            .record(self.role, Event::Lookup(Boundary::Stdin))?;
        let reply = self
            .build
            .operation(self.role, Boundary::Stdin, || {
                self.process.stdin_request().send().promise
            })
            .await?;
        results
            .get()
            .set_stream(self.stream(reply.get()?.get_stream()?, Boundary::Stdin));
        Ok(())
    }

    async fn stdout(
        self: Rc<Self>,
        _: process::StdoutParams,
        mut results: process::StdoutResults,
    ) -> capnp::Result<()> {
        self.build
            .record(self.role, Event::Lookup(Boundary::Stdout))?;
        let reply = self
            .build
            .operation(self.role, Boundary::Stdout, || {
                self.process.stdout_request().send().promise
            })
            .await?;
        results
            .get()
            .set_stream(self.stream(reply.get()?.get_stream()?, Boundary::Stdout));
        Ok(())
    }

    async fn stderr(
        self: Rc<Self>,
        _: process::StderrParams,
        mut results: process::StderrResults,
    ) -> capnp::Result<()> {
        self.build
            .record(self.role, Event::Lookup(Boundary::Stderr))?;
        let reply = self
            .build
            .operation(self.role, Boundary::Stderr, || {
                self.process.stderr_request().send().promise
            })
            .await?;
        results
            .get()
            .set_stream(self.stream(reply.get()?.get_stream()?, Boundary::Stderr));
        Ok(())
    }

    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut results: process::WaitResults,
    ) -> capnp::Result<()> {
        let build = self.build.clone();
        let role = self.role;
        build.record(role, Event::Waiting)?;
        let reply = build
            .operation(role, Boundary::Wait, move || {
                self.process.wait_request().send().promise
            })
            .await?;
        results.set(reply.get()?)?;
        build.record(role, Event::Waited(reply.get()?.get_exit_code()))
    }
}

struct Stream {
    stream: byte_stream::Client,
    pipe: Boundary,
    build: Rc<Build>,
    role: Role,
}

impl byte_stream::Server for Stream {
    async fn read(
        self: Rc<Self>,
        params: byte_stream::ReadParams,
        mut results: byte_stream::ReadResults,
    ) -> capnp::Result<()> {
        let at = if self.pipe == Boundary::Stderr {
            Boundary::ReadDiagnostic
        } else {
            Boundary::ReadOutput
        };
        self.build.record(self.role, Event::Reading(self.pipe))?;
        let mut request = self.stream.read_request();
        request.set(params.get()?)?;
        let reply = self
            .build
            .operation(self.role, at, || request.send().promise)
            .await?;
        let chunk = reply.get()?;
        if self.pipe == Boundary::Stdout && chunk.get_data()?.is_empty() {
            tokio::select! {
                biased;
                _ = self.build.stopped() => return Err(stopped()),
                _ = pause(&self.build.barrier, self.role, Boundary::OutputEof) => (),
            }
        }
        results.set(chunk)?;
        self.build
            .record(self.role, Event::Read(self.pipe, chunk.get_data()?))
    }

    async fn write(
        self: Rc<Self>,
        params: byte_stream::WriteParams,
        _: byte_stream::WriteResults,
    ) -> capnp::Result<()> {
        self.build.record(self.role, Event::Writing(self.pipe))?;
        let mut request = self.stream.write_request();
        request.set(params.get()?)?;
        self.build
            .operation(self.role, Boundary::Write, || request.send().promise)
            .await?;
        self.build
            .record(self.role, Event::Written(params.get()?.get_data()?))
    }

    async fn close(
        self: Rc<Self>,
        _: byte_stream::CloseParams,
        _: byte_stream::CloseResults,
    ) -> capnp::Result<()> {
        self.build.record(self.role, Event::Writing(self.pipe))?;
        self.build
            .operation(self.role, Boundary::Close, || {
                self.stream.close_request().send().promise
            })
            .await?;
        self.build.record(self.role, Event::Closed)
    }
}
