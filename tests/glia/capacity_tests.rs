//! Deterministic capacity controls. The qualification owner has five slots.
use super::super::capacity::{Phase, Pool};
use super::supervision::{Boundary, Cleanup};
use super::*;
use authority::Epoch;
use tokio::sync::watch;

const WAT: &[u8] = include_bytes!("../fixtures/counted-start-component.wat");

fn overloaded<T>(result: capnp::Result<T>) {
    let error = result.err().expect("unexpected admission");
    assert_eq!(error.kind, capnp::ErrorKind::Overloaded, "{error}");
}

// These synthetic workers lose all three forms of evidence. No live Cell
// or deployment is created. Admission must stay closed for this owner.
#[tokio::test]
async fn permanent_loss() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let pool = Pool::new(3);
            let roles = [Role::Driver, Role::Frontend, Role::Assembler];
            assert!(pool.reserve(1, &[]).is_err());
            assert!(pool.reserve(1, &[Role::Driver; 2]).is_err());
            overloaded(Pool::new(2).reserve(1, &roles));
            assert_eq!(pool.available(), 3);

            let build = Rc::new(Build::new(pool.reserve(1, &roles).unwrap()));
            let mut observations = Vec::new();
            for role in roles {
                let mut slot = build.claim(role).unwrap();
                slot.dispatch();
                let observation = Observation::new(build.clone());
                let task = tokio::task::spawn_local(async move {
                    if role == Role::Frontend {
                        slot.returned();
                    }
                    (slot, Cleanup::Unconfirmed)
                });
                if role == Role::Assembler {
                    // Abort before the first poll, after possible backend send.
                    task.abort();
                }
                observation.track(task);
                observations.push(observation);
            }
            for observation in observations {
                assert_eq!(observation.cleanup().await, Cleanup::Unconfirmed);
            }
            drop(build);
            assert_eq!(pool.count(Role::Driver, Phase::ReplyLost), 1);
            assert_eq!(pool.count(Role::Frontend, Phase::WaitLost), 1);
            assert_eq!(pool.count(Role::Assembler, Phase::SupervisorLost), 1);
            assert_eq!(pool.available(), 0);
            overloaded(pool.clone().reserve(2, &[Role::Driver]));
            println!("all three launches unconfirmed");
        })
        .await;
}

// End the first isolated process before starting the second. A new process
// has fresh capacity but cannot change the prior failed cleanup report.
async fn isolated_recovery() -> Result<()> {
    for _ in 0..2 {
        let child = tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "glia_installation::admission::delegation::capacity_tests::permanent_loss",
                "--nocapture",
            ])
            .kill_on_drop(true)
            .output()
            .await?;
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("all three launches unconfirmed"));
    }
    Ok(())
}

impl Admitted<'_> {
    pub(in crate::glia_installation) async fn capacity_controls(
        &self,
        wat: &Admitted<'_>,
    ) -> Result<()> {
        let pool = &self.grant.generation.pool;
        isolated_recovery().await?;
        assert_eq!(pool.available(), 5);
        for (first, second) in [(self, wat), (wat, self)] {
            let first_build = first.begin()?;
            let a = first_build.trace();
            let second_build = second.begin()?;
            let b = second_build.trace();
            assert_eq!(pool.available(), 0);
            for _ in 0..32 {
                overloaded(self.begin());
                overloaded(wat.begin());
            }
            // Each already admitted driver can dispatch without another slot.
            let (entered_a, release_a) = a.hold(Role::Driver, Boundary::BeforeReply);
            let (entered_b, release_b) = b.hold(Role::Driver, Boundary::BeforeReply);
            let mut caller_a = Box::pin(first_build.invoke(WAT, false));
            let mut caller_b = Box::pin(second_build.invoke(WAT, false));
            tokio::select! {
                ready = async {tokio::try_join!(entered_a,entered_b)} => { ready?; },
                result = &mut caller_a => panic!("missing first driver: {result:?}"),
                result = &mut caller_b => panic!("missing second driver: {result:?}"),
            }
            assert_eq!(pool.count(Role::Driver, Phase::ReplyPending), 2);
            overloaded(a.build.claim(Role::Driver));
            drop(caller_a);
            drop(caller_b);
            assert_eq!(pool.available(), 3); // unclaimed child roles only
            let replacement = self.begin()?;
            assert_eq!(pool.available(), 0);
            let late = a.latest(Role::Driver);
            release_a.send(()).unwrap();
            // The join monitor must run even when nobody awaits cleanup.
            late.settled.notified().await;
            assert_eq!(pool.available(), 1);
            overloaded(wat.begin());
            late.assert_late().await;
            assert_eq!(pool.available(), 1);
            release_b.send(()).unwrap();
            b.latest(Role::Driver).assert_late().await;
            assert_eq!(pool.available(), 2);
            overloaded(self.begin());
            assert_eq!(pool.available(), 2);
            let retry = wat.begin()?;
            assert_eq!(pool.available(), 0);
            // Old cleanup readers cannot release a recycled slot.
            late.assert_late().await;
            assert_eq!(pool.available(), 0);
            drop((retry, replacement));
            assert_eq!(pool.available(), 5);
        }
        // Stopping returns only unused reservations. An in-flight preflight
        // retains its slot until it can no longer reach dispatch.
        let interrupted = self.begin()?;
        let pending = interrupted.trace().build.claim(Role::Assembler)?;
        overloaded(interrupted.trace().build.claim(Role::Assembler));
        interrupted.trace().build.stop(Cause::Cancelled);
        assert_eq!(pool.available(), 4);
        drop(pending);
        assert_eq!(pool.available(), 5);
        self.same_boundary_handback().await?;
        self.duplicate_role().await?;
        assert_eq!(pool.available(), 5);
        Ok(())
    }

    // Hand a guarded capability back through the same boundary while the
    // role is still available. Its disallowed graft must hit policy first.
    async fn same_boundary_handback(&self) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let graft = build.driver_graft()?.graft_request().send().promise.await?;
        let tool: executor::Client =
            authority::get_extra(&graft.get()?.get_extras()?, "glia.frontend")?;
        let mut request = tool.spawn_request();
        request.get().set_membrane(grants::Client {
            client: tool.client.clone(),
        });
        let err = request.send().promise.await.err().expect("allowed graft");
        assert_eq!(
            membrane::call_failure_code(&err),
            Some(membrane::CallFailureCode::PermissionDenied)
        );
        assert!(trace.launches.borrow().is_empty());
        trace.build.close();
        Ok(())
    }

    async fn duplicate_role(&self) -> Result<()> {
        let pool = &self.grant.generation.pool;
        let build = self.begin()?;
        let trace = build.trace();
        let membrane = build.driver_graft()?;
        let frontend = async || -> capnp::Result<executor::Client> {
            let graft = membrane.graft_request().send().promise.await?;
            authority::get_extra(&graft.get()?.get_extras()?, "glia.frontend")
        };
        let tool = frontend().await?;
        let mut request = tool.spawn_request();
        request.get().set_pipe_stderr(true);
        request.get().set_membrane(authority::membrane_client(
            self.grant.generation.binding.guard.receiver.clone(),
            b"probe",
        ));
        let mut args = request.get().init_args(2);
        args.set(0, "frontend");
        args.set(1, "copy");
        let (entered, release) = trace.hold(Role::Frontend, Boundary::BeforeDispatch);
        let mut first = request.send().promise;
        tokio::select! {
            done = entered => done?,
            _ = &mut first => panic!("missed stage preflight"),
        }
        assert_eq!(pool.count(Role::Frontend, Phase::Preparing), 1);
        // No child membrane on the duplicate. Reject before inspecting it.
        let again = frontend().await?;
        overloaded(again.spawn_request().send().promise.await);
        assert!(trace.launches.borrow().is_empty());
        assert_eq!(pool.count(Role::Assembler, Phase::Reserved), 1);
        release.send(()).unwrap();
        let child = first.await?.get()?.get_process()?;
        assert_eq!(pool.count(Role::Frontend, Phase::WaitPending), 1);
        overloaded(tool.spawn_request().send().promise.await);
        // Private observation must not keep the final owner alive.
        let observation = trace.latest(Role::Frontend);
        drop(child);
        assert_eq!(observation.cleanup().await, Cleanup::Confirmed(137));
        assert!(observation.request_termination().is_none());
        assert_eq!(trace.build.cause.get(), Some(Cause::StageFailed));
        assert!(again.spawn_request().send().promise.await.is_err());
        assert_eq!(trace.launches.borrow().len(), 1);
        assert_eq!(pool.available(), 5);
        Ok(())
    }

    // Two earlier synthetic requests have lost or indefinitely delayed replies.
    pub(in crate::glia_installation) async fn replace_while_charged(
        &self,
        tx: &watch::Sender<Epoch>,
        replacement: &Admitted<'_>,
    ) -> Result<()> {
        let pool = &self.grant.generation.pool;
        assert_eq!(pool.count(Role::Driver, Phase::ReplyLost), 1);
        assert_eq!(pool.count(Role::Driver, Phase::ReplyPending), 1);
        assert_eq!(pool.available(), 3);
        let build = self.begin()?;
        let trace = build.trace();
        let (entered, release) = trace.hold(Role::Driver, Boundary::BeforeReply);
        let mut caller = Box::pin(build.invoke(WAT, false));
        tokio::select! {
            done = entered => done?,
            result = &mut caller => panic!("missing old driver: {result:?}"),
        }
        overloaded(replacement.begin());
        tx.send_modify(|e| {
            e.seq += 1;
            e.root = None;
        });
        trace.build.stopped().await;
        assert!(caller.await.is_err());
        assert_eq!(pool.available(), 2);
        let next = replacement.begin()?;
        assert_eq!(pool.available(), 0);
        assert!(self
            .begin()
            .is_err_and(|e| e.kind != capnp::ErrorKind::Overloaded));
        let old = trace.latest(Role::Driver);
        release.send(()).unwrap();
        old.assert_late().await;
        assert_eq!(pool.available(), 1);
        assert_eq!(trace.build.cause.get(), Some(Cause::Retired));
        assert_eq!(next.invoke(WAT, false).await?.0, 0);
        assert_eq!(next.trace().exits().await?, [0, 0]);
        assert_eq!(pool.available(), 3);
        Ok(())
    }
}
