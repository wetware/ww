//! Qualification-only ownership of a spawn from reservation to private wait.
//! No backend promise is ever polled by a driver or tool RPC requester.
use super::super::capacity::Ticket;
use super::{Binding, Role, Trace};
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
    sync::Arc,
};
use tokio::sync::{oneshot, watch, Semaphore};
use tokio_util::sync::CancellationToken;
use ww::system_capnp::{executor, process};

#[path = "acceptance.rs"]
mod acceptance;
#[path = "cleanup_tests.rs"]
mod cleanup_tests;
pub(super) use cleanup_tests::cleanup_faults;
#[path = "launch.rs"]
mod launch;

#[path = "operations.rs"]
mod operations;
use operations::Owner;

type Spawn = Request<executor::spawn_params::Owned, executor::spawn_results::Owned>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cause {
    CallerLost,
    Cancelled,
    Retired,
    DriverFailed,
    StageFailed,
    Deadline,
    ReplyLost,
    WaitLost,
    SupervisorLost,
    OperationFailed,
}

#[derive(Default)]
pub(super) struct Build {
    decision: acceptance::Decision,
    stopped: CancellationToken,
    unused: RefCell<Vec<Ticket>>,
    closed: Cell<bool>,
    controls: RefCell<Vec<Weak<Observation>>>,
    operations: OnceCell<Arc<Semaphore>>,
    pub(super) barrier: Rc<Cell<Option<Barrier>>>,
    watcher: OnceCell<tokio::task::AbortHandle>,
    active: Cell<usize>,
    // Fault control for the ordering where public diagnostics finish first.
    pub(super) defer_failure: OnceCell<CancellationToken>,
}

impl Drop for Build {
    fn drop(&mut self) {
        if let Some(task) = self.watcher.get() {
            task.abort();
        }
    }
}

impl Build {
    // Observe the original watch even when no caller is polling a launch.
    fn watch(self: &Rc<Self>, mut epoch: watch::Receiver<Epoch>, operations: Arc<Semaphore>) {
        self.operations.set(operations).unwrap();
        let weak = Rc::downgrade(self);
        let stopped = self.stopped.clone();
        let task = tokio::task::spawn_local(async move {
            tokio::select! {
                _ = stopped.cancelled() => (),
                _ = epoch.changed() => if let Some(build) = weak.upgrade() {
                    build.stop(Cause::Retired);
                },
            }
        });
        self.watcher.set(task.abort_handle()).unwrap();
    }

    pub(super) fn new(tickets: Vec<Ticket>) -> Self {
        let build = Self::default();
        build.unused.replace(tickets);
        build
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
        self.finish_watch();
    }

    // Retained grafts keep their reservation but need no watcher after
    // closure and the last requester and join monitor have finished.
    fn finish_watch(&self) {
        if self.closed.get() && self.active.get() == 0 {
            if let Some(task) = self.watcher.get() {
                task.abort();
            }
        }
    }

    pub(super) fn stop(&self, cause: Cause) {
        if self.decision.reject(cause) {
            self.interrupt();
        }
    }

    fn interrupt(&self) {
        self.close();
        // Capture reachable controls before waking any transfer that
        // might release the last owner. Never await an acknowledgement here.
        let controls = self.controls.borrow().clone();
        for entry in controls.into_iter().filter_map(|weak| weak.upgrade()) {
            entry.interrupt();
        }
        self.stopped.cancel();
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

    pub(super) fn requester(self: &Rc<Self>) -> Requester {
        self.active.set(self.active.get() + 1);
        Requester {
            build: self.clone(),
            on_loss: Some(Cause::CallerLost),
        }
    }
}

pub(super) struct Requester {
    build: Rc<Build>,
    on_loss: Option<Cause>,
}

impl Requester {
    pub(super) fn complete(mut self) {
        self.on_loss = None;
    }
}

impl Drop for Requester {
    fn drop(&mut self) {
        if let Some(cause) = self.on_loss {
            self.build.stop(cause);
        }
        self.build.active.set(self.build.active.get() - 1);
        self.build.finish_watch();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cleanup {
    Confirmed(i32),
    Unconfirmed,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Termination {
    #[default]
    None,
    Unavailable,
    Sent,
    Acknowledged,
    Lost,
}

pub(super) struct Observation {
    build: Rc<Build>,
    control: RefCell<Weak<Owner>>,
    pub(super) handed_off: Cell<bool>,
    termination: Rc<Cell<Termination>>,
    kill: Cell<Option<LocalBoxFuture<'static, capnp::Result<()>>>>,
    pub(super) settled: Rc<tokio::sync::Notify>,
    completion: OnceCell<Shared<LocalBoxFuture<'static, Cleanup>>>,
}

impl Observation {
    pub(super) fn new(build: Rc<Build>) -> Self {
        Self {
            build,
            control: RefCell::default(),
            handed_off: Cell::new(false),
            termination: Rc::default(),
            kill: Cell::default(),
            settled: Rc::default(),
            completion: OnceCell::new(),
        }
    }

    pub(super) fn track(
        &self,
        task: tokio::task::JoinHandle<(Ticket, Cleanup)>,
    ) -> tokio::task::AbortHandle {
        // A dropped requester may never poll cleanup(). Reconcile capacity
        // independently after joining the worker, even with no free slots.
        let build = self.build.clone();
        let settled = self.settled.clone();
        let mut guard = build.requester();
        guard.on_loss = Some(Cause::SupervisorLost);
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
            guard.complete();
            settled.notify_one();
            outcome
        });
        let build = self.build.clone();
        let abort = monitor.abort_handle();
        let completion = monitor.map(move |result| {
            result.unwrap_or_else(|_| {
                build.stop(Cause::SupervisorLost);
                Cleanup::Unconfirmed
            })
        });
        self.completion
            .set(completion.boxed_local().shared())
            .expect("single reservation");
        abort
    }

    pub(super) async fn cleanup(&self) -> Cleanup {
        self.completion
            .get()
            .expect("registered task")
            .clone()
            .await
    }

    // Final release can win the race. Keep the independent wait in either case.
    pub(super) fn request_termination(&self) -> Option<LocalBoxFuture<'static, capnp::Result<()>>> {
        if self.termination.get() != Termination::None {
            return None;
        }
        let Some(owner) = self.control.borrow().upgrade() else {
            self.termination.set(Termination::Unavailable);
            return None;
        };
        let state = self.termination.clone();
        state.set(Termination::Sent);
        let reply = owner.process.kill_request().send().promise;
        let closing = owner.close_pipes();
        Some(
            async move {
                let acknowledge = async {
                    let result = reply.await.map(drop);
                    state.set(if result.is_ok() {
                        Termination::Acknowledged
                    } else {
                        Termination::Lost
                    });
                    result
                };
                // All sends precede any wait. The private terminal observation
                // can still finish if a close or kill reply never arrives.
                tokio::join!(biased; acknowledge, closing).0
            }
            .boxed_local(),
        )
    }

    pub(super) fn available(&self) -> bool {
        self.control.borrow().strong_count() > 0
    }

    pub(super) fn requested(&self) -> bool {
        matches!(
            self.termination.get(),
            Termination::Sent | Termination::Acknowledged | Termination::Lost
        )
    }

    fn interrupt(&self) {
        if let Some(kill) = self.request_termination() {
            self.kill.set(Some(kill));
        }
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
        self: &Rc<Self>,
        ticket: &mut Ticket,
        reply: impl Future<Output = capnp::Result<process::Client>>,
        ready: oneshot::Sender<capnp::Result<Weak<Owner>>>,
        ack: oneshot::Receiver<()>,
    ) -> Cleanup {
        let process = match reply.await {
            Ok(process) => process,
            Err(error) => {
                self.build.stop(Cause::ReplyLost);
                let _ = ready.send(Err(error));
                return Cleanup::Unconfirmed;
            }
        };
        ticket.returned();
        let owner = Rc::new(Owner::new(process, self.build.clone(), ticket.role()));
        let wait = owner.process.wait_request().send().promise;
        self.build.controls.borrow_mut().push(Rc::downgrade(self));
        self.control.replace(Rc::downgrade(&owner));
        // A queued offer cannot keep the process alive. Keep the sole
        // strong reference until synchronous handoff or cancellation.
        let offered = ready.send(Ok(Rc::downgrade(&owner))).is_ok();
        let delivered = offered
            && tokio::select! {
                biased;
                result = ack => result.is_ok(),
                _ = self.build.stopped() => false,
            };
        if !delivered || self.build.cause().is_some() {
            self.interrupt();
        }
        drop(owner);
        // Keep the private wait independent of the acknowledgement. If
        // the wait wins, a missing acknowledgement remains unconfirmed.
        let interrupted = async {
            if delivered {
                self.build.stopped().await;
            }
            if let Some(kill) = self.kill.take() {
                let _ = kill.await;
            }
        };
        tokio::pin!(wait);
        let result = tokio::select! {
            biased;
            _ = interrupted => wait.await,
            result = &mut wait => result,
        };
        let exit = if pause(&self.build.barrier, ticket.role(), Boundary::PrivateWait).await {
            result.and_then(|r| Ok(r.get()?.get_exit_code()))
        } else {
            Err(capnp::Error::disconnected("lost private wait".into()))
        };
        if exit.is_err() {
            // A failed private wait can itself be the first fault. The
            // Process may still be running. Signal it while control exists.
            self.build.stop(Cause::WaitLost);
            if let Some(kill) = self.kill.take() {
                let _ = kill.now_or_never();
            }
        }
        self.control.replace(Weak::new());
        if self.termination.get() == Termination::Sent {
            self.termination.set(Termination::Lost);
        }
        match exit {
            Ok(code) => {
                if code != 0 {
                    if let Some(gate) = self.build.defer_failure.get() {
                        gate.cancelled().await;
                    }
                    self.build.stop(match ticket.role() {
                        Role::Driver => Cause::DriverFailed,
                        _ => Cause::StageFailed,
                    });
                }
                Cleanup::Confirmed(code)
            }
            Err(_) => Cleanup::Unconfirmed,
        }
    }
}

// One-shot gates pause actual requests without holding a watch borrow.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Boundary {
    Identity,
    Graft(usize),
    Stdin,
    Stdout,
    Stderr,
    Write,
    Close,
    ReadOutput,
    ReadDiagnostic,
    OutputEof,
    Wait,
    PrivateWait,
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

async fn pause(barrier: &Cell<Option<Barrier>>, role: Role, at: Boundary) -> bool {
    let gate = barrier.take();
    if let Some(gate) = gate {
        if (gate.role, gate.at) == (role, at) {
            let _ = gate.entered.send(());
            return gate.resume.await.is_ok();
        } else {
            barrier.set(Some(gate));
        }
    }
    true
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

fn stopped() -> capnp::Error {
    capnp::Error::failed("build stopped".into())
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
        tokio::select! {
            biased;
            _ = trace.build.stopped() => { drop(binding.current()?); return Err(stopped()); },
            _ = pause(&trace.build.barrier, role, Boundary::BeforeDispatch) => (),
        }
        let (ready, receive) = oneshot::channel();
        let (accepted, ack) = oneshot::channel();
        let observation = Rc::new(Observation::new(trace.build.clone()));
        {
            let _live = binding
                .current()
                .inspect_err(|_| trace.build.stop(Cause::Retired))?;
            trace.build.check()?;
            if role == Role::Assembler {
                trace.build.assert_frontend_complete();
            }
            // Reserve before send. Install the join handle before any suspension.
            trace.observations.borrow_mut().push(observation.clone());
            trace.record(binding, role, cid);
            ticket.dispatch();
            let pending = request.send().promise;
            let barrier = trace.build.barrier.clone();
            let reply = async move {
                pause(&barrier, role, Boundary::AfterDispatch).await;
                // Hold the real result on the backend side of the
                // supervisor's reply boundary. No guest has the owner yet.
                let reply = pending.await.and_then(|r| r.get()?.get_process());
                pause(&barrier, role, Boundary::BeforeReply).await;
                reply
            };
            let entry = observation.clone();
            let task = tokio::task::spawn_local(async move {
                let outcome = entry.reconcile(&mut ticket, reply, ready, ack).await;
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
        tokio::select! {
            biased;
            _ = trace.build.stopped() => { drop(binding.current()?); return Err(stopped()); },
            _ = pause(&trace.build.barrier, role, Boundary::Handoff) => (),
        }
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
