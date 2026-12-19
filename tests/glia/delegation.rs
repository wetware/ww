//! Private qualification boundary. Only an admitted set can construct the
//! driver graft. No request parameter selects an image, role or issuer.
use super::super::pipes;
use super::{Admitted, Binding, Mode, Role};
use anyhow::Result;
use authority::{EpochGuard, GraftBuilder, MembraneServer};
use capnp::capability::{Promise, Response};
use cid::Cid;
use membrane::{Allowlist, CallGuard, GuardedPolicy, MethodProfile, Policy};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
use ww::{
    rpc::{encode_exports, NamedCapabilities},
    system_capnp::{byte_stream, executor, membrane as grants, process},
};

#[path = "delegation_tests.rs"]
mod tests;

impl Binding {
    fn current(&self) -> capnp::Result<tokio::sync::watch::Ref<'_, authority::Epoch>> {
        self.live()
            .map_err(|error| membrane::stale_epoch_error(&error.to_string()))
    }
}

impl CallGuard for Binding {
    fn check(&self) -> capnp::Result<()> {
        self.current().map(drop)
    }
}

fn stage_policy(binding: Rc<Binding>) -> Result<Rc<dyn Policy>> {
    let spawn = MethodProfile::new().allow_method(executor::Client::spawn_request)?;
    let pipes = MethodProfile::new()
        .allow_method(process::Client::stdin_request)?
        .allow_method(process::Client::stdout_request)?
        .allow_method(process::Client::stderr_request)?
        .allow_method(process::Client::wait_request)?;
    let stream = MethodProfile::new()
        .allow_method(byte_stream::Client::read_request)?
        .allow_method(byte_stream::Client::write_request)?
        .allow_method(byte_stream::Client::close_request)?;
    let methods = [
        spawn.method_keys(),
        pipes.method_keys(),
        stream.method_keys(),
    ]
    .into_iter()
    .flatten()
    .fold(Allowlist::new(), |list, key| {
        list.allow(key.interface_id, key.method_id)
    });
    Ok(Rc::new(
        GuardedPolicy::new(Box::new(methods)).with_guard(binding),
    ))
}

struct DriverGraft {
    binding: Rc<Binding>,
    tools: NamedCapabilities,
    trace: Rc<Trace>,
}

impl GraftBuilder for DriverGraft {
    fn build(
        &self,
        _: &EpochGuard,
        mut graft: grants::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        if let Some(retire) = self.trace.before_graft.take() {
            retire();
        }
        // MembraneServer samples a fresh guard. Only the original binding
        // authorizes this immutable set, including on repeated grafts.
        let _live = self.binding.current()?;
        graft.set_peer_id(b"glia-test");
        encode_exports(&self.tools, graft.init_extras(self.tools.len() as u32))?;
        self.trace.grafts.set(self.trace.grafts.get() + 1);
        Ok(())
    }
}

impl Admitted<'_> {
    fn driver_graft(&self, trace: &Rc<Trace>) -> Result<grants::Client> {
        let binding = &self.grant.generation.binding;
        let _live = binding.live()?;
        let policy = stage_policy(binding.clone())?;
        let export = |tool: &executor::Client, role| {
            let client: executor::Client = capnp_rpc::new_client(Stage {
                tool: tool.clone(),
                role,
                binding: binding.clone(),
                trace: trace.clone(),
            });
            membrane::membrane_with_guarded_handoff(client, policy.clone()).client
        };
        let mut pairs = Vec::new();
        if let Some(frontend) = &self.frontend {
            pairs.push(("glia.frontend", export(frontend, Role::Frontend)));
        }
        pairs.push(("glia.assembler", export(&self.assembler, Role::Assembler)));
        let tools = NamedCapabilities::try_from_pairs(pairs)?;
        Ok(capnp_rpc::new_client(MembraneServer::new(
            binding.guard.receiver.clone(),
            DriverGraft {
                binding: binding.clone(),
                tools,
                trace: trace.clone(),
            },
        )))
    }

    async fn invoke(
        &self,
        trace: &Rc<Trace>,
        input: &[u8],
        close_stdout: bool,
    ) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let binding = &self.grant.generation.binding;
        let mut request = self.driver.spawn_request();
        request.get().set_pipe_stderr(true);
        request.get().set_membrane(self.driver_graft(trace)?);
        let mut args = request.get().init_args(2);
        args.set(0, "driver");
        args.set(
            1,
            match self.grant.mode {
                Mode::Source => "delegated-source",
                Mode::CoreWat => "delegated-core",
                Mode::ComponentWat => "delegated-component",
            },
        );
        let cid = identity(&self.driver).await?;
        trace.prepared.set(true);
        if let Some(retire) = trace.before_driver.take() {
            retire();
        }
        let pending = {
            let _live = binding.live()?;
            trace.record(binding, Role::Driver, cid);
            request.send().promise
        };
        let driver = pending.await?.get()?.get_process()?;
        Ok(pipes::transfer(driver, input, close_stdout).await?)
    }
}

// Test evidence at the trusted boundary, never returned to the guest.
#[derive(Default)]
struct Trace {
    prepared: Cell<bool>,
    before_driver: Cell<Option<Box<dyn FnOnce()>>>,
    before_graft: Cell<Option<Box<dyn FnOnce()>>>,
    before_tool: Cell<Option<Box<dyn FnOnce()>>>,
    grafts: Cell<usize>,
    launches: RefCell<Vec<(Role, Cid)>>,
    children: RefCell<Vec<grants::Client>>,
    observations: RefCell<Vec<Observation>>,
}

impl Trace {
    fn record(&self, binding: &Binding, role: Role, cid: Cid) {
        eprintln!(
            "Glia epoch={} descriptor={} root={} {role:?}={cid}",
            binding.guard.issued_seq, binding.descriptor, binding.root
        );
        self.launches.borrow_mut().push((role, cid));
    }
}

async fn identity(tool: &executor::Client) -> capnp::Result<Cid> {
    let reply = tool.bytecode_cid_request().send().promise.await?;
    reply
        .get()?
        .get_cid()?
        .to_str()?
        .parse()
        .map_err(|_| capnp::Error::failed("invalid tool CID".into()))
}

struct Stage {
    tool: executor::Client,
    role: Role,
    binding: Rc<Binding>,
    trace: Rc<Trace>,
}

impl executor::Server for Stage {
    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> capnp::Result<()> {
        self.binding.check()?;
        let child = params.get()?.get_membrane()?;
        for _ in 0..2 {
            let reply = child.graft_request().send().promise.await?;
            self.binding.check()?;
            let g = reply.get()?;
            assert!(!g.get_peer_id()?.is_empty());
            assert!(!g.has_runtime() && !g.has_stat() && !g.has_identity() && !g.has_authority());
            assert!(!g.has_network() && !g.has_routing());
            assert_eq!(g.get_extras()?.len(), 0);
        }
        let cid = identity(&self.tool).await?;
        let mut request = self.tool.spawn_request();
        request.set(params.get()?)?;
        if let Some(retire) = self.trace.before_tool.take() {
            retire();
        }
        let pending = {
            let _live = self.binding.current()?;
            self.trace.record(&self.binding, self.role, cid);
            self.trace.children.borrow_mut().push(child);
            request.send().promise
        };
        let process = pending.await?.get()?.get_process()?;
        let owner = Rc::new(Owner(process));
        self.trace.observations.borrow_mut().push(Observation {
            control: Rc::downgrade(&owner),
            wait: owner.0.wait_request().send().promise,
        });
        let _live = self.binding.current()?;
        results
            .get()
            .set_process(capnp_rpc::new_client_from_rc(owner));
        Ok(())
    }
}

// Minimum supervision seam for a returned Process. The dispatched wait
// observes backend cleanup. A weak control can request termination without
// keeping the child alive when the driver drops its final owner.
struct Observation {
    control: Weak<Owner>,
    wait: Promise<Response<process::wait_results::Owned>, capnp::Error>,
}

impl Observation {
    async fn request_termination(&self) -> capnp::Result<()> {
        let owner = self
            .control
            .upgrade()
            .expect("expected an outstanding stage");
        let request = owner.0.kill_request().send();
        drop(owner);
        request.promise.await?;
        Ok(())
    }
}

struct Owner(process::Client);

impl process::Server for Owner {
    async fn stdin(
        self: Rc<Self>,
        _: process::StdinParams,
        mut results: process::StdinResults,
    ) -> capnp::Result<()> {
        results.set(self.0.stdin_request().send().promise.await?.get()?)
    }

    async fn stdout(
        self: Rc<Self>,
        _: process::StdoutParams,
        mut results: process::StdoutResults,
    ) -> capnp::Result<()> {
        results.set(self.0.stdout_request().send().promise.await?.get()?)
    }

    async fn stderr(
        self: Rc<Self>,
        _: process::StderrParams,
        mut results: process::StderrResults,
    ) -> capnp::Result<()> {
        results.set(self.0.stderr_request().send().promise.await?.get()?)
    }

    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut results: process::WaitResults,
    ) -> capnp::Result<()> {
        let waiting = self.0.wait_request().send().promise;
        drop(self);
        results.set(waiting.await?.get()?)
    }
}
