//! Qualification-only ownership of a spawn from reservation to private wait.
//! No backend promise is ever polled by a driver or tool RPC requester.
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
}

impl Build {
    pub(super) fn stop(&self, cause: Cause) {
        if self.cause.get().is_none() {
            self.cause.set(Some(cause));
            self.stopped.cancel();
        }
    }

    pub(super) async fn stopped(&self) {
        self.stopped.cancelled().await
    }

    fn check(&self) -> capnp::Result<()> {
        if self.stopped.is_cancelled() {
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
    completion: OnceCell<Shared<LocalBoxFuture<'static, Cleanup>>>,
}

impl Observation {
    fn new(build: Rc<Build>) -> Self {
        Self {
            build,
            control: RefCell::default(),
            handed_off: Cell::new(false),
            termination_requested: Cell::new(false),
            completion: OnceCell::new(),
        }
    }

    fn track(&self, task: tokio::task::JoinHandle<Cleanup>) {
        let build = self.build.clone();
        let completion = task.map(move |result| {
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
        role: Role,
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
                if role == Role::Driver && code != 0 {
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

impl Trace {
    pub(super) async fn dispatch<T>(
        &self,
        binding: &Binding,
        role: Role,
        cid: Cid,
        request: Spawn,
        handoff: impl FnOnce(process::Client) -> T,
    ) -> capnp::Result<T> {
        let caller = self.build.requester();
        pause(&self.barrier, role, Boundary::BeforeDispatch).await;
        let (ready, receive) = oneshot::channel();
        let (accepted, ack) = oneshot::channel();
        let observation = Rc::new(Observation::new(self.build.clone()));
        {
            let _live = binding
                .current()
                .inspect_err(|_| self.build.stop(Cause::Retired))?;
            self.build.check()?;
            // Reserve before send. Install the join handle before any suspension.
            self.observations.borrow_mut().push(observation.clone());
            self.record(binding, role, cid);
            let pending = request.send().promise;
            let barrier = self.barrier.clone();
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
                entry.reconcile(role, epoch, reply, ready, ack).await
            });
            observation.track(task);
        }
        let offer = tokio::select! {
            biased;
            result = receive => result.map_err(|_| {
                self.build.stop(Cause::SupervisorLost);
                capnp::Error::failed("lost spawn supervisor".into())
            })??,
            _ = self.build.stopped() => {
                drop(binding.current()?);
                return Err(capnp::Error::failed("build stopped".into()));
            }
        };
        pause(&self.barrier, role, Boundary::Handoff).await;
        let _live = binding
            .current()
            .inspect_err(|_| self.build.stop(Cause::Retired))?;
        self.build.check()?;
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
