//! Qualification-only ownership of a spawn from reservation to private wait.
//! No backend promise is ever polled by a driver or tool RPC requester.
use super::super::capacity::Ticket;
use super::{Binding, Owner, Role, Trace};
use authority::Epoch;
use capnp::capability::Request;
use cid::Cid;
use futures::{
    future::{LocalBoxFuture, Shared},
    FutureExt,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    future::Future,
    rc::{Rc, Weak},
};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use ww::system_capnp::{executor, process};

#[path = "launch.rs"]
mod launch;

type Spawn = Request<executor::spawn_params::Owned, executor::spawn_results::Owned>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cause {
    CallerLost,
    Cancelled,
    Retired,
    DriverFailed,
    Deadline,
    ReplyLost,
    WaitLost,
    SupervisorLost,
}

#[derive(Default)]
pub(super) struct Build {
    pub(super) cause: Cell<Option<Cause>>,
    stopped: CancellationToken,
    unused: RefCell<Vec<Ticket>>,
    closed: Cell<bool>,
}

impl Build {
    pub(super) fn new(tickets: Vec<Ticket>) -> Self {
        Self {
            unused: RefCell::new(tickets),
            ..Self::default()
        }
    }

    pub(super) fn claim(&self, role: Role) -> capnp::Result<Ticket> {
        self.check()?;
        let mut unused = self.unused.borrow_mut();
        let index = unused
            .iter()
            .position(|ticket| ticket.role() == role)
            .ok_or_else(|| capnp::Error::overloaded("compiler role limit reached".into()))?;
        let mut ticket = unused.swap_remove(index);
        ticket.prepare();
        Ok(ticket)
    }

    pub(super) fn close(&self) {
        self.closed.set(true);
        self.unused.borrow_mut().clear();
    }

    pub(super) fn stop(&self, cause: Cause) {
        if self.cause.get().is_none() {
            self.cause.set(Some(cause));
            self.close();
            self.stopped.cancel();
        }
    }

    pub(super) async fn stopped(&self) {
        self.stopped.cancelled().await
    }

    fn check(&self) -> capnp::Result<()> {
        if self.closed.get() {
            return Err(capnp::Error::failed("build stopped".into()));
        }
        Ok(())
    }

    pub(super) fn requester(&self) -> Requester<'_> {
        Requester(Some(self))
    }
}

pub(super) struct Requester<'a>(Option<&'a Build>);
impl Requester<'_> {
    pub(super) fn complete(mut self) {
        self.0 = None;
    }
}
impl Drop for Requester<'_> {
    fn drop(&mut self) {
        if let Some(build) = self.0 {
            build.stop(Cause::CallerLost);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cleanup {
    Confirmed(i32),
    Unconfirmed,
}

pub(super) struct Observation {
    build: Rc<Build>,
    pub(super) control: RefCell<Weak<Owner>>,
    pub(super) handed_off: Cell<bool>,
    pub(super) termination_requested: Cell<bool>,
    pub(super) settled: Rc<tokio::sync::Notify>,
    completion: OnceCell<Shared<LocalBoxFuture<'static, Cleanup>>>,
}

impl Observation {
    pub(super) fn new(build: Rc<Build>) -> Self {
        Self {
            build,
            control: RefCell::default(),
            handed_off: Cell::new(false),
            termination_requested: Cell::new(false),
            settled: Rc::default(),
            completion: OnceCell::new(),
        }
    }

    pub(super) fn track(&self, task: tokio::task::JoinHandle<(Ticket, Cleanup)>) {
        // A dropped requester may never poll cleanup(). Reconcile capacity
        // independently after joining the worker, even with no free slots.
        let build = self.build.clone();
        let settled = self.settled.clone();
        let monitor = tokio::task::spawn_local(async move {
            let outcome = match task.await {
                Ok((ticket, outcome)) => {
                    ticket.finish(matches!(outcome, Cleanup::Confirmed(_)));
                    outcome
                }
                Err(_) => {
                    build.stop(Cause::SupervisorLost);
                    Cleanup::Unconfirmed
                }
            };
            settled.notify_one();
            outcome
        });
        let build = self.build.clone();
        let completion = monitor.map(move |result| {
            result.unwrap_or_else(|_| {
                build.stop(Cause::SupervisorLost);
                Cleanup::Unconfirmed
            })
        });
        self.completion
            .set(completion.boxed_local().shared())
            .expect("single reservation");
    }

    pub(super) async fn cleanup(&self) -> Cleanup {
        self.completion
            .get()
            .expect("registered task")
            .clone()
            .await
    }

    // Final release can win the race. Keep the independent wait in either case.
    pub(super) fn request_termination(&self) -> Option<impl Future<Output = capnp::Result<()>>> {
        let owner = self.control.borrow().upgrade()?;
        let reply = owner.0.kill_request().send().promise;
        self.termination_requested.set(true);
        Some(async move { reply.await.map(drop) })
    }

    pub(super) async fn observe_until(&self, deadline: impl Future<Output = ()>) -> Cleanup {
        tokio::select! {
            biased;
            outcome = self.cleanup() => outcome,
            () = deadline => {
                self.build.stop(Cause::Deadline);
                Cleanup::Unconfirmed
            }
        }
    }

    // The request may never complete. Retirement closes the build but never
    // drops the reply future. Only the private wait can establish an exit.
    async fn reconcile(
        &self,
        ticket: &mut Ticket,
        mut epoch: watch::Receiver<Epoch>,
        reply: impl Future<Output = capnp::Result<process::Client>>,
        ready: oneshot::Sender<capnp::Result<Weak<Owner>>>,
        ack: oneshot::Receiver<()>,
    ) -> Cleanup {
        tokio::pin!(reply);
        let result = tokio::select! {
            biased;
            _ = epoch.changed() => {
                self.build.stop(Cause::Retired);
                reply.await
            }
            result = &mut reply => result,
        };
        let process = match result {
            Ok(process) => process,
            Err(error) => {
                self.build.stop(Cause::ReplyLost);
                let _ = ready.send(Err(error));
                return Cleanup::Unconfirmed;
            }
        };
        ticket.returned();
        let owner = Rc::new(Owner(process));
        let wait = owner.0.wait_request().send().promise;
        self.control.replace(Rc::downgrade(&owner));
        // A queued offer cannot keep the process alive. Keep the sole
        // strong reference until synchronous handoff or cancellation.
        let offered = ready.send(Ok(Rc::downgrade(&owner))).is_ok();
        let delivered = offered
            && tokio::select! {
                biased;
                result = ack => result.is_ok(),
                _ = epoch.changed() => { self.build.stop(Cause::Retired); false },
                _ = self.build.stopped() => false,
            };
        let kill = if delivered {
            None
        } else {
            self.request_termination()
        };
        drop(owner);
        // Never serialize the wait behind a kill acknowledgement.
        tokio::pin!(wait);
        let result = if let Some(kill) = kill {
            tokio::select! {
                result = &mut wait => result,
                _ = kill => wait.await,
            }
        } else {
            wait.await
        };
        match result.and_then(|r| Ok(r.get()?.get_exit_code())) {
            Ok(code) => {
                if ticket.role() == Role::Driver && code != 0 {
                    self.build.stop(Cause::DriverFailed);
                }
                Cleanup::Confirmed(code)
            }
            Err(_) => {
                self.build.stop(Cause::WaitLost);
                Cleanup::Unconfirmed
            }
        }
    }
}

// One-shot gates pause actual requests without holding a watch borrow.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Boundary {
    BeforeDispatch,
    AfterDispatch,
    BeforeReply,
    Handoff,
}

pub(super) struct Barrier {
    pub(super) role: Role,
    pub(super) at: Boundary,
    pub(super) entered: oneshot::Sender<()>,
    pub(super) resume: oneshot::Receiver<()>,
}

async fn pause(barrier: &Cell<Option<Barrier>>, role: Role, at: Boundary) {
    let gate = barrier.take();
    if let Some(gate) = gate {
        if (gate.role, gate.at) == (role, at) {
            let _ = gate.entered.send(());
            let _ = gate.resume.await;
        } else {
            barrier.set(Some(gate));
        }
    }
}

// A retained stage shares the original watch and budget, never the driver.
struct Reservation {
    binding: Rc<Binding>,
    trace: Trace,
}

struct Pending<'a> {
    reservation: &'a Reservation,
    ticket: Ticket,
    request: Spawn,
}

impl Pending<'_> {
    async fn dispatch<T>(
        self,
        cid: Cid,
        handoff: impl FnOnce(process::Client) -> T,
    ) -> capnp::Result<T> {
        let Self {
            reservation,
            mut ticket,
            request,
        } = self;
        let binding = &reservation.binding;
        let trace = &reservation.trace;
        let role = ticket.role();
        let caller = trace.build.requester();
        pause(&trace.barrier, role, Boundary::BeforeDispatch).await;
        let (ready, receive) = oneshot::channel();
        let (accepted, ack) = oneshot::channel();
        let observation = Rc::new(Observation::new(trace.build.clone()));
        {
            let _live = binding
                .current()
                .inspect_err(|_| trace.build.stop(Cause::Retired))?;
            trace.build.check()?;
            // Reserve before send. Install the join handle before any suspension.
            trace.observations.borrow_mut().push(observation.clone());
            trace.record(binding, role, cid);
            ticket.dispatch();
            let pending = request.send().promise;
            let barrier = trace.barrier.clone();
            let reply = async move {
                pause(&barrier, role, Boundary::AfterDispatch).await;
                // Hold the real result on the backend side of the
                // supervisor's reply boundary. No guest has the owner yet.
                let reply = pending.await.and_then(|r| r.get()?.get_process());
                pause(&barrier, role, Boundary::BeforeReply).await;
                reply
            };
            let epoch = binding.guard.receiver.clone();
            let entry = observation.clone();
            let task = tokio::task::spawn_local(async move {
                let outcome = entry.reconcile(&mut ticket, epoch, reply, ready, ack).await;
                (ticket, outcome)
            });
            observation.track(task);
        }
        let offer = tokio::select! {
            biased;
            result = receive => result.map_err(|_| {
                trace.build.stop(Cause::SupervisorLost);
                capnp::Error::failed("lost spawn supervisor".into())
            })??,
            _ = trace.build.stopped() => {
                drop(binding.current()?);
                return Err(capnp::Error::failed("build stopped".into()));
            }
        };
        pause(&trace.barrier, role, Boundary::Handoff).await;
        let _live = binding
            .current()
            .inspect_err(|_| trace.build.stop(Cause::Retired))?;
        trace.build.check()?;
        let owner = offer
            .upgrade()
            .ok_or_else(|| capnp::Error::failed("lost spawn owner".into()))?;
        let result = handoff(capnp_rpc::new_client_from_rc(owner));
        observation.handed_off.set(true);
        let _ = accepted.send(());
        caller.complete();
        Ok(result)
    }
}
