//! Exercise the real qualification driver and both real stage dispatches.
//! Only the lost-reply case substitutes a backend with no observable result.
use super::{
    supervision::{Barrier, Boundary, Cleanup},
    *,
};
use authority::Epoch;
use futures::FutureExt;
use std::future::Future;
use tokio::sync::{oneshot, watch};

const WAT: &[u8] = include_bytes!("../fixtures/counted-start-component.wat");

// The probe frontend makes two grafts through its driver before blocking
// on stdin. A spawn reply alone does not establish that either has finished.
// Forward both real calls before cutting the driver connection. Otherwise
// the probe can exit on a failed graft before its late owner sends kill.
pub(super) fn observe_grafts(child: grants::Client, ready: oneshot::Sender<()>) -> grants::Client {
    struct Probe {
        child: grants::Client,
        first: Cell<bool>,
        ready: Cell<Option<oneshot::Sender<()>>>,
    }

    impl grants::Server for Probe {
        async fn graft(
            self: Rc<Self>,
            _: grants::GraftParams,
            mut results: grants::GraftResults,
        ) -> capnp::Result<()> {
            let reply = self.child.graft_request().send().promise.await?;
            results.set(reply.get()?)?;
            if !self.first.replace(false) {
                self.ready.take().unwrap().send(()).unwrap();
            }
            Ok(())
        }
    }

    capnp_rpc::new_client(Probe {
        child,
        first: Cell::new(true),
        ready: Cell::new(Some(ready)),
    })
}

impl Trace {
    fn hold_frontend(
        &self,
        at: Boundary,
    ) -> (impl Future<Output = Result<()>>, oneshot::Sender<()>) {
        let (ready, grafts) = oneshot::channel();
        self.frontend_ready.set(Some(ready));
        let (reached, release) = self.hold(Role::Frontend, at);
        let waiting = async move {
            reached.await?;
            grafts.await?;
            Ok(())
        };
        (waiting, release)
    }

    pub(super) fn hold(
        &self,
        role: Role,
        at: Boundary,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, reached) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        self.build.barrier.set(Some(Barrier {
            role,
            at,
            entered,
            resume,
        }));
        (reached, release)
    }

    pub(super) fn latest(&self, role: Role) -> Rc<Observation> {
        let launches = self.launches.borrow();
        let records = self.observations.borrow();
        assert_eq!(launches.len(), records.len());
        assert_eq!(launches.last().unwrap().0, role);
        records.last().unwrap().clone()
    }
}

impl Observation {
    pub(super) async fn assert_late(&self) {
        assert_eq!(self.cleanup().await, Cleanup::Confirmed(137));
        assert!(self.requested());
        assert!(!self.handed_off.get());
        assert!(self.request_termination().is_none());
    }
}

impl Admitted<'_> {
    pub(in crate::glia_installation) async fn spawn_races(&self) -> Result<()> {
        for role in [Role::Driver, Role::Frontend, Role::Assembler] {
            for at in [
                Boundary::BeforeDispatch,
                Boundary::AfterDispatch,
                Boundary::BeforeReply,
                Boundary::Handoff,
            ] {
                if role == Role::Frontend {
                    self.resume(at).await?;
                }
                self.interrupt(role, at, Cause::CallerLost).await?;
                self.interrupt(role, at, Cause::Cancelled).await?;
            }
        }
        self.interrupt(Role::Driver, Boundary::BeforeReply, Cause::Deadline)
            .await?;
        self.drop_stage_request().await?;
        self.driver_loss().await?;
        self.lost_reply(false).await?;
        self.lost_reply(true).await
    }

    async fn resume(&self, at: Boundary) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let (reached, release) = trace.hold(Role::Frontend, at);
        let resume = async {
            reached.await.unwrap();
            release.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(build.invoke(WAT, false), resume);
        let (status, out, _) = result?;
        assert_eq!(status, 0);
        assert_eq!(out, wat::parse_bytes(WAT)?.as_ref());
        assert_eq!(trace.exits().await?, [0, 0, 0]);
        assert!(trace.build.cause().is_none());
        for entry in trace.observations.borrow().iter() {
            assert!(entry.handed_off.get());
            assert!(!entry.requested());
        }
        Ok(())
    }

    // Drop just the incoming stage RPC, with no Host invocation guard.
    async fn drop_stage_request(&self) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let (reached, release) = trace.hold(Role::Frontend, Boundary::BeforeReply);
        let graft = build.driver_graft()?.graft_request().send().promise.await?;
        let tool: executor::Client =
            authority::get_extra(&graft.get()?.get_extras()?, "glia.frontend")?;
        let mut request = tool.spawn_request();
        request.get().set_pipe_stderr(true);
        request.get().set_membrane(authority::membrane_client(
            self.grant.generation.binding.guard.receiver.clone(),
            b"probe",
        ));
        let mut args = request.get().init_args(2);
        args.set(0, "frontend");
        args.set(1, "copy");
        let mut call = request.send().promise;
        tokio::select! {
            done = reached => done?,
            _ = &mut call => panic!("missing stage barrier"),
        }
        drop(call);
        assert_eq!(trace.build.cause(), Some(Cause::CallerLost));
        release.send(()).unwrap();
        trace.latest(Role::Frontend).assert_late().await;
        assert!(trace.children.borrow().is_empty());
        Ok(())
    }

    async fn interrupt(&self, role: Role, at: Boundary, cause: Cause) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let (reached, release) = trace.hold(role, at);
        let mut caller = Box::pin(build.invoke(WAT, false));
        tokio::select! {
            ready = reached => ready?,
            result = &mut caller => panic!("{role:?} {at:?} missed barrier: {result:?}"),
        }
        let dispatched = at != Boundary::BeforeDispatch;
        let entry = dispatched.then(|| trace.latest(role));
        if let Some(entry) = &entry {
            assert!(!entry.handed_off.get());
            assert_eq!(entry.available(), at == Boundary::Handoff);
        }
        match cause {
            Cause::CallerLost => {
                drop(caller);
                assert_eq!(trace.build.cause(), Some(cause));
                let _ = release.send(());
            }
            Cause::Deadline => {
                let pending = entry.as_ref().unwrap();
                assert_eq!(
                    pending.observe_until(std::future::ready(())).await,
                    Cleanup::Unconfirmed
                );
                // The caller can finish while the late reply is still held.
                assert!(caller.await.is_err());
                release.send(()).unwrap();
            }
            Cause::Cancelled => {
                trace.build.stop(cause);
                assert!(caller.await.is_err());
                let _ = release.send(());
            }
            _ => unreachable!("not a test trigger"),
        }
        if let Some(entry) = entry {
            entry.assert_late().await;
        }
        let exits = trace.exits().await?;
        let prefix = match role {
            Role::Driver => 0,
            Role::Frontend => 1,
            Role::Assembler => 2,
        };
        assert_eq!(exits.len(), prefix + usize::from(dispatched));
        assert_eq!(trace.children.borrow().len(), prefix.saturating_sub(1));
        assert_eq!(trace.build.cause(), Some(cause));
        Ok(())
    }

    async fn driver_loss(&self) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let (reached, release) = trace.hold_frontend(Boundary::BeforeReply);
        let mut caller = Box::pin(build.invoke(WAT, false));
        tokio::select! {
            ready = reached => ready?,
            result = &mut caller => panic!("missing frontend: {result:?}"),
        }
        let driver = trace.observations.borrow()[0].clone();
        let child = trace.latest(Role::Frontend);
        driver.request_termination().unwrap().await?;
        assert_eq!(driver.cleanup().await, Cleanup::Confirmed(137));
        // Killing the driver can drop its pending RPC before its private
        // wait resolves. Preserve whichever signal arrived first.
        let first = trace.build.cause();
        assert!(matches!(
            first,
            Some(Cause::CallerLost | Cause::DriverFailed)
        ));
        assert!(caller.await.is_err());
        let _ = release.send(());
        child.assert_late().await;
        assert_eq!(trace.launches.borrow().len(), 2);
        assert_eq!(trace.build.cause(), first);
        Ok(())
    }

    pub(in crate::glia_installation) async fn retire_during_spawn(
        &self,
        tx: &watch::Sender<Epoch>,
        before_reply: bool,
    ) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let at = if before_reply {
            Boundary::BeforeReply
        } else {
            Boundary::Handoff
        };
        let (reached, release) = trace.hold_frontend(at);
        let mut caller = Box::pin(build.invoke(WAT, false));
        tokio::select! {
            ready = reached => ready?,
            result = &mut caller => panic!("missing handoff: {result:?}"),
        }
        let child = trace.latest(Role::Frontend);
        tx.send_modify(|e| {
            e.seq += 1;
            e.root = None;
        });
        trace.build.stopped().await;
        if before_reply {
            assert!(child.cleanup().now_or_never().is_none());
            release.send(()).unwrap();
            child.assert_late().await;
        } else {
            child.assert_late().await;
            let _ = release.send(());
        }
        assert!(caller.await.is_err());
        assert_eq!(trace.build.cause(), Some(Cause::Retired));
        let exits = trace.exits().await?;
        assert_ne!(exits[0], 0);
        assert_eq!(exits[1..], [137]);
        Ok(())
    }

    async fn lost_reply(&self, never: bool) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let (entered, ready) = oneshot::channel();
        let (lose, signal) = oneshot::channel();
        let mut caller = Box::pin(build.lost_reply(entered, (!never).then_some(signal)));
        tokio::select! {
            done = ready => done?,
            _ = &mut caller => panic!("early result"),
        }
        let entry = trace.latest(Role::Driver);
        // Fire the observation deadline while the backend is still pending.
        assert_eq!(
            entry.observe_until(std::future::ready(())).await,
            Cleanup::Unconfirmed
        );
        drop(caller);
        if never {
            // This LocalSet owns the task until shutdown. There is no reply,
            // no kill capability and no terminal evidence.
            assert!(entry.cleanup().now_or_never().is_none());
        } else {
            assert!(!lose.is_closed());
            drop(lose);
            assert_eq!(entry.cleanup().await, Cleanup::Unconfirmed);
        }
        assert_eq!(trace.build.cause(), Some(Cause::Deadline));
        assert!(!entry.requested() && !entry.handed_off.get());
        Ok(())
    }
}
