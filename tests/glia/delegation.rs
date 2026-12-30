//! Private qualification boundary. Only an admitted set can construct the
//! driver graft. No request parameter selects an image, role or issuer.
use super::{Admitted, Binding, Mode, Role};
use anyhow::Result;
use cid::Cid;
use membrane::{Allowlist, CallGuard, GuardedPolicy, MethodProfile, Policy};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use supervision::{Build, Cause, Observation};
use ww::system_capnp::{byte_stream, executor, membrane as grants, process};

#[path = "blocked_tests.rs"]
mod blocked_tests;
#[path = "capacity_tests.rs"]
mod capacity_tests;
#[path = "spawn_tests.rs"]
mod spawn_tests;
#[path = "supervision.rs"]
mod supervision;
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

// Test evidence at the trusted boundary, never returned to the guest.
#[derive(Default)]
struct Trace {
    prepared: Cell<bool>,
    before_driver: Cell<Option<Box<dyn FnOnce()>>>,
    before_graft: Cell<Option<Box<dyn FnOnce()>>>,
    before_tool: Cell<Option<Box<dyn FnOnce()>>>,
    frontend_ready: Cell<Option<tokio::sync::oneshot::Sender<()>>>,
    grafts: Cell<usize>,
    launches: RefCell<Vec<(Role, Cid)>>,
    children: RefCell<Vec<grants::Client>>,
    observations: RefCell<Vec<Rc<Observation>>>,
    build: Rc<Build>,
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
