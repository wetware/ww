//! Hold the selected RPC until interruption and private cleanup are observable.
//! All launches in these tests use the provisioned Executors.
use super::supervision::{Boundary, Cleanup};
use super::*;
use authority::Epoch;
use tokio::sync::{oneshot, watch};

const WAT: &[u8] = include_bytes!("../fixtures/counted-start-component.wat");

// A real child membrane server whose first or second graft never returns
// before the test has dropped the incoming stage RPC.
struct SlowChild {
    skip: Cell<bool>,
    entered: Cell<Option<oneshot::Sender<()>>>,
    release: Cell<Option<oneshot::Receiver<()>>>,
}

impl grants::Server for SlowChild {
    async fn graft(
        self: Rc<Self>,
        _: grants::GraftParams,
        mut results: grants::GraftResults,
    ) -> capnp::Result<()> {
        if !self.skip.replace(false) {
            self.entered.take().unwrap().send(()).unwrap();
            self.release
                .take()
                .unwrap()
                .await
                .map_err(|_| capnp::Error::failed("late graft failure".into()))?;
        }
        results.get().set_peer_id(b"test");
        Ok(())
    }
}

async fn drain_limits() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    use ww::rpc::{ByteStreamImpl, StreamMode};
    for size in [8 * 1024 * 1024, 8 * 1024 * 1024 + 1] {
        let (mut output, input) = tokio::io::duplex(64 * 1024);
        let stream = capnp_rpc::new_client(ByteStreamImpl::new(input, StreamMode::ReadOnly));
        let send = async move {
            output.write_all(&vec![42; size]).await?;
            output.shutdown().await
        };
        let (sent, received) = tokio::join!(send, crate::glia_installation::pipes::collect(stream));
        sent?;
        if size == 8 * 1024 * 1024 {
            assert_eq!(received?.len(), size);
        } else {
            assert!(received.unwrap_err().to_string().contains("exceeds limit"));
        }
    }
    Ok(())
}

impl Admitted<'_> {
    pub(in crate::glia_installation) async fn blocked_operations(
        &self,
        sibling: &Self,
    ) -> Result<()> {
        use Boundary::*;
        super::supervision::cleanup_faults().await;
        drain_limits().await?;
        self.incomplete_transfer().await?;
        self.failed_stage().await?;
        self.grant.generation.pool.drained().await;
        for second in [false, true] {
            self.abandon_graft(second).await?;
        }
        for (role, at) in [
            (Role::Driver, Identity),
            (Role::Frontend, Graft(0)),
            (Role::Frontend, Graft(1)),
            (Role::Frontend, Identity),
            (Role::Assembler, Identity),
            (Role::Driver, Stdin),
            (Role::Driver, Stdout),
            (Role::Driver, Stderr),
            (Role::Driver, Write),
            (Role::Driver, Close),
            (Role::Driver, ReadOutput),
            (Role::Driver, ReadDiagnostic),
            (Role::Driver, Wait),
            (Role::Frontend, Write),
            (Role::Frontend, ReadOutput),
            (Role::Assembler, Wait),
        ] {
            self.resume_rpc(role, at).await?;
            self.interrupt_rpc(role, at, sibling, false).await?;
        }
        self.interrupt_rpc(Role::Driver, Close, sibling, true)
            .await?;
        Ok(())
    }

    // Successful private exits are insufficient when the caller has not
    // observed EOF or the forwarded public wait fails.
    async fn incomplete_transfer(&self) -> Result<()> {
        for at in [Boundary::OutputEof, Boundary::Wait] {
            let build = self.begin()?;
            let trace = build.trace();
            let (entered, release) = trace.hold(Role::Driver, at);
            let mut invocation = Box::pin(build.invoke(WAT, false));
            tokio::select! {
                done = entered => done?,
                result = &mut invocation => panic!("missing {at:?}: {result:?}"),
            }
            let driver = trace.observations.borrow()[0].clone();
            tokio::select! {
                cleanup = driver.cleanup() => assert_eq!(cleanup, Cleanup::Confirmed(0)),
                result = &mut invocation => panic!("incomplete transfer returned: {result:?}"),
            }
            assert_eq!(trace.exits().await?, [0, 0, 0]);
            if at == Boundary::OutputEof {
                trace.build.stop(Cause::Cancelled);
                assert!(invocation.await.is_err());
                assert!(release.is_closed());
            } else {
                drop(release);
                assert!(invocation.await.is_err());
                assert_eq!(trace.build.cause.get(), Some(Cause::OperationFailed));
            }
        }
        Ok(())
    }

    // Hold the frontend's public drain while it fails. Private failure
    // must interrupt the driver without waiting for its stage coordinator.
    async fn failed_stage(&self) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let (entered, release) = trace.hold(Role::Frontend, Boundary::ReadOutput);
        let mut invoke = Box::pin(build.invoke(b"reject probe", false));
        tokio::select! {
            done = entered => done?,
            result = &mut invoke => panic!("missing blocked stage: {result:?}"),
        }
        assert!(invoke.await.is_err());
        assert_eq!(trace.build.cause.get(), Some(Cause::StageFailed));
        assert_eq!(trace.exits().await?, [137, 1]);
        assert!(trace.observations.borrow()[0].requested());
        assert!(!release.is_closed());
        release.send(()).unwrap();
        Ok(())
    }

    async fn abandon_graft(&self, second: bool) -> Result<()> {
        let pool = &self.grant.generation.pool;
        let budget = pool.operations();
        let initial = budget.available_permits();
        let build = self.begin()?;
        let trace = build.trace();
        let (entered, blocked) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let graft = build.driver_graft()?.graft_request().send().promise.await?;
        let tool: executor::Client =
            authority::get_extra(&graft.get()?.get_extras()?, "glia.frontend")?;
        let mut spawn = tool.spawn_request();
        spawn.get().set_membrane(capnp_rpc::new_client(SlowChild {
            skip: Cell::new(second),
            entered: Cell::new(Some(entered)),
            release: Cell::new(Some(gate)),
        }));
        let mut call = spawn.send().promise;
        tokio::select! {
            done = blocked => done?,
            _ = &mut call => panic!("missing child graft"),
        }
        drop(call);
        assert_eq!(trace.build.cause.get(), Some(Cause::CallerLost));
        assert!(trace.launches.borrow().is_empty());
        assert_eq!(pool.available(), 5);
        assert_eq!(budget.available_permits(), initial - 1);
        assert!(!release.is_closed());
        if second {
            drop(release);
        } else {
            release.send(()).unwrap();
        }
        pool.drained().await;
        assert!(trace.launches.borrow().is_empty());
        Ok(())
    }

    async fn resume_rpc(&self, role: Role, at: Boundary) -> Result<()> {
        let build = self.begin()?;
        let trace = build.trace();
        let (entered, release) = trace.hold(role, at);
        let mut invocation = Box::pin(build.invoke(WAT, false));
        tokio::select! {
            done = entered => done?,
            result = &mut invocation => panic!("missing {role:?} {at:?}: {result:?}"),
        }
        release.send(()).unwrap();
        let (status, bytes, _) = invocation.await?;
        assert_eq!(status, 0);
        assert_eq!(bytes, wat::parse_bytes(WAT)?.as_ref());
        assert_eq!(trace.exits().await?, [0, 0, 0]);
        assert!(trace.build.cause.get().is_none());
        assert!(trace.observations.borrow().iter().all(|e| !e.requested()));
        Ok(())
    }

    async fn interrupt_rpc(
        &self,
        role: Role,
        at: Boundary,
        sibling: &Self,
        close_output: bool,
    ) -> Result<()> {
        let pool = &self.grant.generation.pool;
        let budget = pool.operations();
        let initial = budget.available_permits();
        let build = self.begin()?;
        let trace = build.trace();
        let (entered, release) = trace.hold(role, at);
        let mut invoke = Box::pin(build.invoke(WAT, close_output));
        tokio::select! {
            done = entered => done?,
            result = &mut invoke => panic!("missed {role:?} {at:?}: {result:?}"),
        }
        let before = trace.launches.borrow().clone();
        if matches!(at, Boundary::Identity | Boundary::Graft(_)) {
            assert!(before.iter().all(|(sent, _)| *sent != role));
        }
        let driver = trace.observations.borrow().first().cloned();
        if at == Boundary::Write && role == Role::Driver {
            drop(invoke);
            assert_eq!(trace.build.cause.get(), Some(Cause::CallerLost));
        } else {
            trace.build.stop(Cause::Cancelled);
            assert!(invoke.await.is_err());
            assert_eq!(trace.build.cause.get(), Some(Cause::Cancelled));
        }
        if let Some(driver) = driver {
            assert!(driver.requested(), "{role:?} {at:?}");
            assert_eq!(
                driver.cleanup().await,
                Cleanup::Confirmed(137),
                "{role:?} {at:?}"
            );
        }
        trace.exits().await?;
        assert_eq!(*trace.launches.borrow(), before);
        assert!(!release.is_closed());
        assert!(budget.available_permits() < initial);
        assert_eq!(pool.available(), 5, "{role:?} {at:?}");
        if at == Boundary::Graft(1) {
            let other = sibling.begin()?;
            assert_eq!(other.invoke(WAT, false).await?.0, 0);
            assert_eq!(other.trace().exits().await?, [0, 0]);
            assert_eq!(other.trace().build.cause.get(), None);
        }
        release.send(()).unwrap();
        pool.drained().await;
        assert_eq!(*trace.launches.borrow(), before);
        Ok(())
    }

    // Retire two builds while neither caller is being polled. A replacement
    // with an identical initial descriptor, sequence and root stays live.
    pub(in crate::glia_installation) async fn retire_blocked(
        &self,
        tx: watch::Sender<Epoch>,
        close: bool,
        replacement: &Self,
    ) -> Result<()> {
        let pool = &self.grant.generation.pool;
        let a = self.begin()?;
        let b = self.begin()?;
        let (first, release_a) = a.trace().hold(Role::Driver, Boundary::Write);
        let (second, release_b) = b.trace().hold(Role::Assembler, Boundary::Identity);
        let mut invoke_a = Box::pin(a.invoke(WAT, false));
        let mut invoke_b = Box::pin(b.invoke(WAT, false));
        tokio::select! {
            done = async { tokio::try_join!(first, second) } => {done?;},
            result = &mut invoke_a => panic!("missing input gate: {result:?}"),
            result = &mut invoke_b => panic!("missing identity gate: {result:?}"),
        }
        if close {
            drop(tx);
        } else {
            tx.send_modify(|e| e.seq += 1);
        }
        for trace in [a.trace(), b.trace()] {
            trace.build.stopped().await;
            assert_eq!(trace.build.cause.get(), Some(Cause::Retired));
            assert!(trace.latest(Role::Driver).requested());
            assert_eq!(trace.exits().await?, [137]);
        }
        assert!(invoke_a.await.is_err());
        assert!(invoke_b.await.is_err());
        assert!(!release_a.is_closed() && !release_b.is_closed());
        assert_eq!(pool.available(), 5);
        let next = replacement.begin()?;
        assert_eq!(next.invoke(WAT, false).await?.0, 0);
        assert_eq!(next.trace().exits().await?, [0, 0]);
        release_a.send(()).unwrap();
        release_b.send(()).unwrap();
        pool.drained().await;
        assert_eq!(next.trace().build.cause.get(), None);
        Ok(())
    }
}
