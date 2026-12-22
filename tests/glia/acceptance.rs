//! Private result of one supervised invocation. Publication conveys bytes only.
//! The existing transport probes can never opt into acceptance with a raw watch.
use super::super::{Admitted, Binding, Role};
use super::{launch::BuildHandle, Build, Cause, Cleanup, Requester};
use anyhow::{ensure, Context, Result};
use authority::Epoch;
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};
use tokio::sync::watch;

#[path = "transfer_proof.rs"]
mod transfer;
pub(super) use transfer::Event;
use transfer::Transfers;

#[path = "acceptance_tests.rs"]
mod tests;

// A watch read guard orders epoch writes, but Tokio's last Sender drop sets
// the closed bit without the value lock. Never expose or clone this sender.
// Invalidate synchronously before releasing it, including on owner loss.
struct GenerationOwner {
    tx: watch::Sender<Epoch>,
    issued: u64,
    next: u64,
}

impl GenerationOwner {
    fn new(epoch: Epoch) -> Result<(Self, watch::Receiver<Epoch>)> {
        let issued = epoch.seq;
        let next = issued.checked_add(1).context("epoch exhausted")?;
        let (tx, rx) = watch::channel(epoch);
        Ok((Self { tx, issued, next }, rx))
    }

    fn retire(&self) {
        self.tx.send_if_modified(|epoch| {
            if epoch.seq != self.issued {
                return false;
            }
            epoch.seq = self.next;
            epoch.root = None;
            true
        });
    }

    fn start<'a>(&self, admitted: &'a Admitted<'a>) -> Result<Request<'a>> {
        let binding = &admitted.grant.generation.binding;
        ensure!(
            binding.guard.issued_seq == self.issued
                && self.tx.subscribe().same_channel(&binding.guard.receiver),
            "foreign generation"
        );
        let handle = admitted.begin()?;
        let build = &handle.trace().build;
        build.decision.track(binding.clone(), admitted.grant.roles);
        let owner = build.requester();
        Ok(Request {
            owner,
            handle,
            candidate: None,
        })
    }
}

impl Drop for GenerationOwner {
    fn drop(&mut self) {
        self.retire();
    }
}

enum Outcome {
    Rejected(Cause),
    // None is a permanent tombstone, even if delivery was abandoned.
    Accepted(Cell<Option<Vec<u8>>>),
}

#[derive(Default)]
pub(super) struct Decision {
    evidence: OnceCell<(Rc<Binding>, Transfers)>,
    outcome: OnceCell<Outcome>,
}

impl Decision {
    fn track(&self, binding: Rc<Binding>, roles: &[Role]) {
        assert!(self.evidence.set((binding, Transfers::new(roles))).is_ok());
    }

    // All decision writers are synchronous on the Build's LocalSet.
    // The generation owner can retire from another thread. Hold the original
    // read guard through the one irreversible state replacement. Never notify,
    // call out, or await while holding the epoch borrow.
    fn decide(&self, outcome: Outcome) -> bool {
        if self.outcome.get().is_some() {
            return false;
        }
        let guard = self.evidence.get().map(|(binding, _)| binding.live());
        let next = match &guard {
            Some(Ok(_)) => outcome,
            Some(Err(_)) => Outcome::Rejected(Cause::Retired),
            // Transport-only probes may stop, but cannot publish.
            None if matches!(outcome, Outcome::Rejected(_)) => outcome,
            None => return false,
        };
        let won = self.outcome.set(next).is_ok();
        drop(guard);
        won
    }

    pub(super) fn reject(&self, cause: Cause) -> bool {
        self.decide(Outcome::Rejected(cause))
    }

    fn take(&self) -> Option<Vec<u8>> {
        match self.outcome.get()? {
            Outcome::Accepted(bytes) => bytes.take(),
            Outcome::Rejected(_) => None,
        }
    }
}

impl Build {
    pub(super) fn assert_frontend_complete(&self) {
        if let Some((_, transfers)) = self.decision.evidence.get() {
            transfers.assert_frontend_complete();
        }
    }

    pub(in super::super) fn cause(&self) -> Option<Cause> {
        match self.decision.outcome.get() {
            Some(Outcome::Rejected(cause)) => Some(*cause),
            _ => None,
        }
    }

    pub(super) fn record(&self, role: Role, event: Event<'_>) -> capnp::Result<()> {
        let Some((_, transfers)) = self.decision.evidence.get() else {
            return Ok(());
        };
        let cause = match event {
            Event::Waited(code) if code != 0 && role == Role::Driver => Cause::DriverFailed,
            Event::Waited(code) if code != 0 => Cause::StageFailed,
            _ => Cause::OperationFailed,
        };
        if self.decision.outcome.get().is_some() || !transfers.record(role, event) {
            self.stop(cause);
            return Err(super::stopped());
        }
        Ok(())
    }
}

// Only this requester can seal, publish and consume the original result.
// The outer Requester stays active across transfer, private waits and handoff.
struct Request<'a> {
    owner: Requester,
    handle: BuildHandle<'a>,
    candidate: Option<Vec<u8>>,
}

impl Request<'_> {
    async fn prepare(&mut self, input: &[u8]) -> Result<()> {
        let result = self.collect(input).await;
        match result {
            Ok(bytes) => {
                self.candidate = Some(bytes);
                Ok(())
            }
            Err(error) => {
                self.owner.build.stop(Cause::OperationFailed);
                Err(error)
            }
        }
    }

    async fn collect(&self, input: &[u8]) -> Result<Vec<u8>> {
        let trace = self.handle.trace();
        let build = &trace.build;
        let (status, bytes, _) = self.handle.invoke(input, false).await?;
        ensure!(status == 0 && build.closed.get(), "driver failed");
        // No new dispatch after closure. Every admitted role must have a
        // distinct handed-off launch and its own joined private observer.
        let (_, transfers) = build.decision.evidence.get().unwrap();
        transfers.seal(&trace.launches.borrow(), &bytes)?;
        let launches = trace.observations.borrow().clone();
        ensure!(
            launches.len() == trace.launches.borrow().len(),
            "missing launch"
        );
        for launch in launches {
            ensure!(launch.handed_off.get(), "incomplete handoff");
            let cleanup = tokio::select! {
                biased;
                _ = build.stopped() => anyhow::bail!("build stopped"),
                result = launch.cleanup() => result,
            };
            ensure!(cleanup == Cleanup::Confirmed(0), "failed private exit");
        }
        // The only remaining requester is this invocation. Every monitor
        // has joined its worker and consumed its own dispatched ticket.
        ensure!(build.active.get() == 1, "outstanding work");
        Ok(bytes)
    }

    fn publish(&mut self) -> bool {
        let Some(bytes) = self.candidate.take() else {
            return false;
        };
        let build = &self.owner.build;
        if !build
            .decision
            .decide(Outcome::Accepted(Cell::new(Some(bytes))))
        {
            return false;
        }
        if build.cause().is_some() {
            build.interrupt();
            return false;
        }
        true
    }

    fn take(&self) -> Option<Vec<u8>> {
        self.owner.build.decision.take()
    }

    async fn compile(mut self, input: &[u8]) -> Result<Vec<u8>> {
        self.prepare(input).await?;
        ensure!(self.publish(), "artifact rejected");
        self.take().context("missing accepted artifact")
    }
}

impl Drop for Request<'_> {
    fn drop(&mut self) {
        // Requester::drop rejects pending builds. Never make an accepted but
        // undelivered result available to a retained graft.
        drop(self.take());
    }
}
