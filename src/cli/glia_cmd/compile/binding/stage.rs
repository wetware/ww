//! Only pipe transfer and wait cross the driver boundary. Never return the
//! original Process, bootstrap, kill, loader or driver Executor.
use super::*;
use std::future::Future;

pub(super) struct Stage(pub(super) Rc<Build>, pub(super) usize);
impl executor::Server for Stage {
    async fn spawn(
        self: Rc<Self>,
        p: executor::SpawnParams,
        mut r: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let role = self.1;
        let build = &self.0;
        let a = p.get()?;
        let expected = if role == FRONTEND {
            "frontend"
        } else {
            "assembler"
        };
        if !a.has_membrane()
            || a.has_fuel_policy()
            || !a.get_env()?.is_empty()
            || !a.get_pipe_stderr()
            || a.get_args()?.len() != 1
            || a.get_args()?.get(0)?.to_str()? != expected
        {
            return Err(denied());
        }
        // Substitute a fresh peer-only membrane. Never follow a mutable
        // guest graft or let a second graft acquire a fresh launch budget.
        let cancel = build.stop.clone().drop_guard();
        let (owner, id) = build
            .dispatch(role, capnp_rpc::new_client(Empty))
            .await
            .map_err(|_| denied())?;
        let _live = build.generation().live().map_err(|_| denied())?;
        r.get().init_instance_id().set_bytes(id.as_bytes());
        r.get().set_process(capnp_rpc::new_client(View {
            stage: self.clone(),
            owner,
        }));
        cancel.disarm();
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Transfer {
    input: Cell<Phase>,
    output: Cell<Phase>,
    diagnostic: Cell<Phase>,
    waited: Cell<Phase>,
}
#[derive(Copy, Clone, Default, PartialEq)]
enum Phase {
    #[default]
    Missing,
    Pending,
    Ready,
    Complete,
}

fn claim(state: &Cell<Phase>, expected: Phase) -> capnp::Result<()> {
    if state.get() != expected {
        return Err(denied());
    }
    // A dropped or failed operation stays incomplete.
    state.set(Phase::Pending);
    Ok(())
}

impl Transfer {
    pub(super) fn complete(&self) -> bool {
        [&self.input, &self.output, &self.diagnostic, &self.waited]
            .into_iter()
            .all(|s| s.get() == Phase::Complete)
    }
}

impl Stage {
    fn transfer(&self) -> &Transfer {
        &self.0.transfers[self.1 - 1]
    }
    async fn call<T>(&self, work: impl Future<Output = capnp::Result<T>>) -> capnp::Result<T> {
        let b = &self.0;
        if !b.active() {
            return Err(denied());
        }
        tokio::select! {
            biased;
            _=b.stop.cancelled()=>Err(denied()),
            value=b.generation().until_retired(async {Ok(work.await?)})=>value.map_err(|_|denied()),
        }
    }
}

struct View {
    stage: Rc<Stage>,
    owner: process::Client,
}
macro_rules! pipe {
    ($name:ident,$method:ident,$params:ident,$results:ident,$kind:ident) => {
        async fn $name(
            self: Rc<Self>,
            _: process::$params,
            mut r: process::$results,
        ) -> capnp::Result<()> {
            let state = Kind::$kind.state(self.stage.transfer());
            claim(state, Phase::Missing)?;
            let stream = self
                .stage
                .call(async {
                    self.owner
                        .$method()
                        .send()
                        .promise
                        .await?
                        .get()?
                        .get_stream()
                })
                .await?;
            state.set(Phase::Ready);
            r.get().set_stream(capnp_rpc::new_client(Pipe {
                stage: self.stage.clone(),
                stream,
                kind: Kind::$kind,
            }));
            Ok(())
        }
    };
}
impl process::Server for View {
    pipe!(stdin, stdin_request, StdinParams, StdinResults, Input);
    pipe!(stdout, stdout_request, StdoutParams, StdoutResults, Output);
    pipe!(
        stderr,
        stderr_request,
        StderrParams,
        StderrResults,
        Diagnostic
    );
    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut results: process::WaitResults,
    ) -> capnp::Result<()> {
        claim(&self.stage.transfer().waited, Phase::Missing)?;
        let code = self
            .stage
            .call(async {
                Ok(self
                    .owner
                    .wait_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_exit_code())
            })
            .await?;
        if code == 0 {
            self.stage.transfer().waited.set(Phase::Complete);
        }
        results.get().set_exit_code(code);
        Ok(())
    }
}

enum Kind {
    Input,
    Output,
    Diagnostic,
}
impl Kind {
    fn state<'a>(&self, t: &'a Transfer) -> &'a Cell<Phase> {
        match self {
            Self::Input => &t.input,
            Self::Output => &t.output,
            Self::Diagnostic => &t.diagnostic,
        }
    }
}

struct Pipe {
    stage: Rc<Stage>,
    stream: byte_stream::Client,
    kind: Kind,
}
impl byte_stream::Server for Pipe {
    async fn read(
        self: Rc<Self>,
        params: byte_stream::ReadParams,
        mut r: byte_stream::ReadResults,
    ) -> capnp::Result<()> {
        let done = match self.kind {
            Kind::Input => return Err(denied()),
            Kind::Output => &self.stage.transfer().output,
            Kind::Diagnostic => &self.stage.transfer().diagnostic,
        };
        let limit = params.get()?.get_max_bytes();
        if limit == 0 {
            return Err(denied());
        }
        claim(done, Phase::Ready)?;
        let mut req = self.stream.read_request();
        req.get().set_max_bytes(limit);
        let reply = self.stage.call(async { req.send().promise.await }).await?;
        let data = reply.get()?.get_data()?;
        if self.stage.1 == ASSEMBLER && matches!(self.kind, Kind::Output) {
            let mut validated = self.stage.0.validated.borrow_mut();
            if data.len() > MAX_COMPONENT_BYTES - validated.len() {
                return Err(denied());
            }
            validated.extend_from_slice(data);
        }
        done.set(if data.is_empty() {
            Phase::Complete
        } else {
            Phase::Ready
        });
        r.get().set_data(data);
        Ok(())
    }
    async fn write(
        self: Rc<Self>,
        p: byte_stream::WriteParams,
        _: byte_stream::WriteResults,
    ) -> capnp::Result<()> {
        if !matches!(self.kind, Kind::Input) {
            return Err(denied());
        }
        let state = &self.stage.transfer().input;
        claim(state, Phase::Ready)?;
        let mut req = self.stream.write_request();
        req.set(p.get()?)?;
        self.stage.call(async { req.send().promise.await }).await?;
        state.set(Phase::Ready);
        Ok(())
    }
    async fn close(
        self: Rc<Self>,
        _: byte_stream::CloseParams,
        _: byte_stream::CloseResults,
    ) -> capnp::Result<()> {
        let state = self.kind.state(self.stage.transfer());
        claim(state, Phase::Ready)?;
        self.stage
            .call(async { self.stream.close_request().send().promise.await })
            .await?;
        if matches!(self.kind, Kind::Input) {
            state.set(Phase::Complete);
        }
        Ok(())
    }
}
