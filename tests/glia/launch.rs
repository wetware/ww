//! Keep the admitted tools and their build reservation behind one handle.
use super::super::{stage_policy, Admitted, Mode};
use super::{Boundary, Build, Cause, Pending, Reservation, Role, Trace};
use crate::glia_installation::admission::DriverProfile;
use crate::glia_installation::pipes;
use anyhow::Result;
use authority::{EpochGuard, GraftBuilder, MembraneServer};
use cid::Cid;
use membrane::CallGuard;
use std::{cell::Cell, rc::Rc};
use tokio::sync::oneshot;
use ww::{
    rpc::{encode_exports, NamedCapabilities},
    system_capnp::{executor, membrane as grants},
};

#[path = "identity_tests.rs"]
mod identity_tests;

struct DriverGraft {
    reservation: Rc<Reservation>,
    tools: NamedCapabilities,
}

impl GraftBuilder for DriverGraft {
    fn build(
        &self,
        _: &EpochGuard,
        mut graft: grants::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        if let Some(retire) = self.reservation.trace.before_graft.take() {
            retire();
        }
        // MembraneServer samples a fresh guard. Only the original binding
        // authorizes this immutable set, including on repeated grafts.
        let _live = self.reservation.binding.current()?;
        self.reservation.trace.build.check()?;
        graft.set_peer_id(b"glia-test");
        encode_exports(&self.tools, graft.init_extras(self.tools.len() as u32))?;
        let grafts = &self.reservation.trace.grafts;
        grafts.set(grafts.get() + 1);
        Ok(())
    }
}

// The launch API has no independent admission, trace or ticket parameter.
// Only this module can construct a handle or a stage from its reservation.
pub(in super::super) struct BuildHandle<'a> {
    admitted: &'a Admitted<'a>,
    reservation: Rc<Reservation>,
}

impl Admitted<'_> {
    pub(in super::super) fn begin(&self) -> capnp::Result<BuildHandle<'_>> {
        let generation = self.grant.generation;
        let _live = generation.binding.current()?;
        let tickets = generation
            .pool
            .reserve(generation.binding.guard.issued_seq, self.grant.roles)?;
        let build = Rc::new(Build::new(tickets));
        build.watch(
            generation.binding.guard.receiver.clone(),
            generation.pool.operations(),
        );
        Ok(BuildHandle {
            admitted: self,
            reservation: Rc::new(Reservation {
                binding: generation.binding.clone(),
                trace: Trace {
                    build,
                    ..Trace::default()
                },
            }),
        })
    }
}

impl Drop for BuildHandle<'_> {
    fn drop(&mut self) {
        // Retained grafts cannot outlive the right to spend unused roles.
        self.trace().build.close();
    }
}

impl BuildHandle<'_> {
    pub(in super::super) fn trace(&self) -> &Trace {
        &self.reservation.trace
    }

    pub(in super::super) fn driver_graft(&self) -> Result<grants::Client> {
        let trace = self.trace();
        let binding = &self.reservation.binding;
        let _live = binding.live()?;
        trace.build.check()?;
        let policy = stage_policy(binding.clone())?;
        let export = |tool: &executor::Client, role| {
            let client: executor::Client = capnp_rpc::new_client(Stage {
                tool: tool.clone(),
                role,
                reservation: self.reservation.clone(),
            });
            membrane::membrane_with_guarded_handoff(client, policy.clone()).client
        };
        let mut pairs = Vec::new();
        if let Some(frontend) = &self.admitted.frontend {
            pairs.push(("glia.frontend", export(frontend, Role::Frontend)));
        }
        pairs.push((
            "glia.assembler",
            export(&self.admitted.assembler, Role::Assembler),
        ));
        let tools = NamedCapabilities::try_from_pairs(pairs)?;
        Ok(capnp_rpc::new_client(MembraneServer::new(
            binding.guard.receiver.clone(),
            DriverGraft {
                tools,
                reservation: self.reservation.clone(),
            },
        )))
    }

    // The lost-reply control substitutes only the fixed no-reply backend.
    pub(in super::super) async fn lost_reply(
        &self,
        entered: oneshot::Sender<()>,
        signal: Option<oneshot::Receiver<()>>,
    ) -> capnp::Result<()> {
        self.reservation.binding.check()?;
        let fake: executor::Client = capnp_rpc::new_client(NoReply {
            entered: Cell::new(Some(entered)),
            reservation: Rc::downgrade(&self.reservation),
            signal: Cell::new(signal),
        });
        let pending = Pending {
            reservation: &self.reservation,
            ticket: self.trace().build.claim(Role::Driver)?,
            request: fake.spawn_request(),
        };
        let caller = self.trace().build.requester();
        let cid = pending.identity(&self.admitted.driver).await?;
        caller.complete();
        pending
            .dispatch(cid, |_| panic!("unknown spawn handed off"))
            .await
    }

    pub(in super::super) async fn invoke(
        &self,
        input: &[u8],
        close_stdout: bool,
    ) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let trace = self.trace();
        let binding = &self.reservation.binding;
        binding
            .check()
            .inspect_err(|_| trace.build.stop(Cause::Retired))?;
        let mut driver = Pending {
            reservation: &self.reservation,
            ticket: trace.build.claim(Role::Driver)?,
            request: self.admitted.driver.spawn_request(),
        };
        let caller = trace.build.requester();
        let request = &mut driver.request;
        request.get().set_pipe_stderr(true);
        request.get().set_membrane(self.driver_graft()?);
        let mut args = request.get().init_args(2);
        let (program, mode) = match (binding.profile, self.admitted.grant.mode) {
            (DriverProfile::Probe, Mode::Source) => ("driver", "delegated-source"),
            (DriverProfile::Probe, Mode::CoreWat) => ("driver", "delegated-core"),
            (DriverProfile::Probe, Mode::ComponentWat) => ("driver", "delegated-component"),
            (DriverProfile::Command, Mode::Source) => ("command-driver", "source"),
            (DriverProfile::Command, Mode::CoreWat | Mode::ComponentWat) => {
                ("command-driver", "wat")
            }
        };
        args.set(0, program);
        args.set(1, mode);
        let cid = driver.identity(&self.admitted.driver).await?;
        trace.prepared.set(true);
        if let Some(retire) = trace.before_driver.take() {
            retire();
        }
        let driver = driver.dispatch(cid, std::convert::identity).await?;
        caller.complete();
        // Drop the requester before the transfer's last Process reference.
        // This lets stop reach the weak control on invocation loss.
        let transfer = pipes::transfer(driver, input, close_stdout);
        tokio::pin!(transfer);
        let caller = trace.build.requester();
        let result = tokio::select! {
            biased;
            _ = trace.build.stopped() => Err(super::stopped()),
            result = &mut transfer => result,
        };
        match result {
            Err(_) => trace.build.stop(Cause::OperationFailed),
            Ok((0, _, _)) => (),
            Ok(_) => trace.build.stop(Cause::DriverFailed),
        }
        trace.build.close();
        caller.complete();
        Ok(result?)
    }
}

impl Pending<'_> {
    async fn identity(&self, tool: &executor::Client) -> capnp::Result<Cid> {
        let reply = self
            .prepare(Boundary::Identity, || {
                tool.executable_cid_request().send().promise
            })
            .await?;
        parse_identity(reply.get()?.get_cid()?)
    }

    async fn prepare<T: 'static, F: std::future::Future<Output = capnp::Result<T>> + 'static>(
        &self,
        at: Boundary,
        send: impl FnOnce() -> F,
    ) -> capnp::Result<T> {
        let build = &self.reservation.trace.build;
        let check = || {
            self.reservation
                .binding
                .check()
                .inspect_err(|_| build.stop(Cause::Retired))?;
            build.check()
        };
        check()?;
        let result = build.operation(self.ticket.role(), at, send).await;
        check()?;
        result.inspect_err(|_| build.stop(Cause::OperationFailed))
    }
}

fn parse_identity(bytes: &[u8]) -> capnp::Result<Cid> {
    ipfs::cid_identity::decode_cid(bytes)
        .ok()
        .filter(cell::routing_key::is_canonical)
        .ok_or_else(|| capnp::Error::failed("invalid tool CID".into()))
}

struct Stage {
    tool: executor::Client,
    role: Role,
    reservation: Rc<Reservation>,
}

impl executor::Server for Stage {
    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> capnp::Result<()> {
        self.reservation.binding.check()?;
        if self.reservation.binding.profile == DriverProfile::Command {
            let p = params.get()?;
            assert!(p.get_pipe_stderr());
            assert_eq!(p.get_env()?.len(), 0);
            assert_eq!(p.get_args()?.len(), 1);
            let name = match self.role {
                Role::Frontend => "frontend",
                Role::Assembler => "assembler",
                Role::Driver => unreachable!("driver cannot delegate itself"),
            };
            assert_eq!(p.get_args()?.get(0)?.to_str()?, name);
        }
        let mut pending = Pending {
            reservation: &self.reservation,
            ticket: self.reservation.trace.build.claim(self.role)?,
            request: self.tool.spawn_request(),
        };
        let caller = self.reservation.trace.build.requester();
        let child = params.get()?.get_membrane()?;
        for index in 0..2 {
            let reply = pending
                .prepare(Boundary::Graft(index), || {
                    child.graft_request().send().promise
                })
                .await?;
            let g = reply.get()?;
            assert!(!g.get_peer_id()?.is_empty());
            assert!(!g.has_runtime() && !g.has_stat() && !g.has_identity() && !g.has_authority());
            assert!(!g.has_network() && !g.has_routing());
            assert_eq!(g.get_extras()?.len(), 0);
        }
        let cid = pending.identity(&self.tool).await?;
        pending.request.set(params.get()?)?;
        if self.role == Role::Frontend {
            if let Some(ready) = self.reservation.trace.frontend_ready.take() {
                let observed = super::super::spawn_tests::observe_grafts(child.clone(), ready);
                pending.request.get().set_membrane(observed);
            }
        }
        if let Some(retire) = self.reservation.trace.before_tool.take() {
            retire();
        }
        caller.complete();
        pending
            .dispatch(cid, |process| {
                self.reservation.trace.children.borrow_mut().push(child);
                results.get().set_process(process);
            })
            .await
    }
}

struct NoReply {
    reservation: std::rc::Weak<Reservation>,
    entered: Cell<Option<oneshot::Sender<()>>>,
    signal: Cell<Option<oneshot::Receiver<()>>>,
}

impl executor::Server for NoReply {
    async fn spawn(
        self: Rc<Self>,
        _: executor::SpawnParams,
        _: executor::SpawnResults,
    ) -> capnp::Result<()> {
        // Check the reservation from inside the backend at first receipt.
        let record = self
            .reservation
            .upgrade()
            .unwrap()
            .trace
            .latest(Role::Driver);
        assert!(!record.handed_off.get());
        drop(record);
        self.entered.take().unwrap().send(()).unwrap();
        let Some(signal) = self.signal.take() else {
            return std::future::pending().await;
        };
        let _ = signal.await;
        Err(capnp::Error::disconnected("lost spawn reply".into()))
    }
}
