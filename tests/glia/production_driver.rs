//! Supervise the real command driver under a separate authenticated test
//! inventory. The only delivered result is a vector, never an Executor.
use super::*;
use crate::glia_installation::{
    admission::DriverProfile,
    admission_tests::{denied_grants, epoch, no_read, rejected, signed},
    pipes::DRAIN_LIMIT,
};
use std::fs;
use tokio::sync::mpsc;
use ww::services::CompileRequest;

#[path = "../support/ticked_executor.rs"]
mod ticked_executor;

const SOURCE: &[u8] = include_bytes!("conformance/m1/unit-main.glia");
const ARITHMETIC: &[u8] =
    include_bytes!("../../glia/frontend/tests/fixtures/emission/arithmetic.glia");
const ROLES: [Role; 3] = [Role::Driver, Role::Frontend, Role::Assembler];

impl Generation {
    pub(in crate::glia_installation) async fn command_controls(
        pool: &Pool,
        compiler: mpsc::Sender<CompileRequest>,
    ) -> Result<()> {
        let images = ["command-driver", "frontend", "assembler"]
            .map(|name| fs::read(format!("target/glia/{name}.wasm")).unwrap());
        let release = signed(&images)?;
        let identities: [(Role, Cid); 3] =
            std::array::from_fn(|i| (ROLES[i], cell::routing_key::derive(&images[i])));
        let wat = [identities[0], identities[2]];
        let read = async |root, path: &'static str| {
            assert_eq!(Some(root), epoch().root);
            let index = ROLES.iter().position(|role| role.path() == path).unwrap();
            Ok(images[index].clone())
        };
        // Scheduling ticks are independent of deployment retirement.
        let ticker = ticked_executor::TickedExecutor::new();
        let bind = |pool: &Pool, rx| {
            Self::bind_profile(
                pool,
                rx,
                release.descriptor_cid(),
                ticker.runtime_engine(),
                compiler.clone(),
                DriverProfile::Command,
            )
        };
        let (owner, rx) = GenerationOwner::new(epoch())?;
        let generation = bind(pool, rx)?;
        let component = grant(&generation, Mode::ComponentWat);
        let core = grant(&generation, Mode::CoreWat);
        let source = grant(&generation, Mode::Source);
        denied_grants(&generation, &release).await;
        // Only the signed command inventory can supply these roles.
        let mut overlay = grant(&generation, Mode::Source);
        overlay.overlay = Some(&release.descriptor().deployment.files);
        rejected(
            overlay
                .admit(overlay.recipient, overlay.mode, &release, no_read)
                .await,
            "signed inventory",
        );
        let corrupt = async |root, path: &'static str| {
            let mut bytes = read(root, path).await?;
            if path == Role::Frontend.path() {
                bytes[0] ^= 1;
            }
            Ok(bytes)
        };
        rejected(
            source
                .admit(source.recipient, source.mode, &release, corrupt)
                .await,
            "SHA-256 mismatch: fhs/bin/glia/frontend.wasm",
        );
        assert_eq!(pool.available(), 5);
        let component = component
            .admit(component.recipient, component.mode, &release, &read)
            .await?;
        let core = core
            .admit(core.recipient, core.mode, &release, &read)
            .await?;
        let source = source
            .admit(source.recipient, source.mode, &release, &read)
            .await?;
        let replay = async |input: &[u8]| -> Result<Vec<u8>> {
            let mut request = owner.start(&source)?;
            let build = request.owner.build.clone();
            let (_, transfers) = build.decision.evidence.get().unwrap();
            let capture = transfers.replay.get_or_init(Default::default);
            let binary = request.success(input, &identities).await?;
            let replay = capture.take();
            assert!(!replay.core.is_empty());
            assert_eq!(wat::parse_bytes(&replay.component)?.as_ref(), binary);
            // Each replay has its own admission for that mode and a fresh
            // budget. The driver must pass through the real assembler again.
            assert_eq!(
                owner.start(&core)?.success(&replay.core, &wat).await?,
                binary
            );
            assert_eq!(
                owner
                    .start(&component)?
                    .success(&replay.component, &wat)
                    .await?,
                binary
            );
            Ok(binary)
        };
        let expected = replay(SOURCE).await?;
        assert_ne!(expected, replay(ARITHMETIC).await?);
        reject_inputs(&owner, &source, &core, &component).await?;
        handoff(&owner, &source, SOURCE).await?;
        late_spawn(&owner, &source, Role::Frontend, SOURCE).await?;
        public_completion(&owner, &source).await?;
        private_completion(&owner, &source, Finish::Confirm).await?;
        private_completion(&owner, &source, Finish::Cancel).await?;
        retire_before_assembly(&owner, &source).await?;
        assert_eq!(pool.available(), 5);

        // A missing private result costs a slot even after its sender goes
        // away. Use the same fault pool for the replacement generation.
        let faults = Pool::new(5);
        let (old, rx) = GenerationOwner::new(epoch())?;
        let previous = bind(&faults, rx)?;
        let plan = grant(&previous, Mode::Source);
        let prior = plan
            .admit(plan.recipient, plan.mode, &release, &read)
            .await?;
        private_completion(&old, &prior, Finish::Lose).await?;
        drop(old);
        let (new, rx) = GenerationOwner::new(epoch())?;
        let replacement = bind(&faults, rx)?;
        let plan = grant(&replacement, Mode::Source);
        let next = plan
            .admit(plan.recipient, plan.mode, &release, &read)
            .await?;
        assert!(new.start(&prior).is_err());
        let mut request = new.start(&next)?;
        assert_eq!(faults.available(), 1);
        assert_eq!(request.success(SOURCE, &identities).await?, expected);
        assert_eq!(faults.count(Role::Frontend, Phase::WaitLost), 1);
        assert_eq!(faults.available(), 4);

        // Repeat all seven existing decision races with the command image.
        Self::acceptance_controls(
            pool,
            epoch(),
            bind,
            &release,
            read,
            Some((SOURCE, &expected)),
        )
        .await
    }
}

impl Request<'_> {
    async fn success(&mut self, input: &[u8], expected: &[(Role, Cid)]) -> Result<Vec<u8>> {
        self.prepare(input).await?;
        let trace = self.handle.trace();
        assert_eq!(*trace.launches.borrow(), expected);
        assert_eq!(trace.grafts.get(), 1);
        {
            let children = trace.children.borrow();
            assert_eq!(children.len(), expected.len() - 1);
            if let [a, b] = children.as_slice() {
                assert_ne!(a.client.hook.get_ptr(), b.client.hook.get_ptr());
            }
        }
        assert!(self.publish());
        let output = self.take().unwrap();
        assert!(self.take().is_none());
        Ok(output)
    }

    async fn invalid(&mut self, input: &[u8], roles: &[Role]) -> Result<()> {
        assert!(self.prepare(input).await.is_err());
        assert!(!self.publish());
        assert!(self.take().is_none());
        let trace = self.handle.trace();
        let actual: Vec<_> = trace.launches.borrow().iter().map(|x| x.0).collect();
        assert_eq!(actual, roles);
        let codes = trace.exits().await?;
        assert_ne!(*codes.last().unwrap(), 0);
        Ok(())
    }
}

async fn reject_inputs(
    owner: &GenerationOwner,
    source: &Admitted<'_>,
    core: &Admitted<'_>,
    component: &Admitted<'_>,
) -> Result<()> {
    use Role::*;
    for input in [
        &b"let main () ="[..],
        b"let main () = bad",
        include_bytes!("../../glia/frontend/tests/fixtures/specialize/computed-callback.glia"),
    ] {
        owner
            .start(source)?
            .invalid(input, &[Driver, Frontend])
            .await?;
    }
    owner.start(core)?.invalid(b"(module)", &[Driver]).await?;
    for input in [
        &b"(component"[..],
        b"(component)",
        br#"(component (import "other:tool/cap" (instance)))"#,
    ] {
        owner
            .start(component)?
            .invalid(input, &[Driver, Assembler])
            .await?;
    }
    for (tools, limit) in [
        (source, 1 << 20),
        (core, DRAIN_LIMIT),
        (component, DRAIN_LIMIT),
    ] {
        owner
            .start(tools)?
            .invalid(&vec![b' '; limit + 1], &[Driver])
            .await?;
    }
    Ok(())
}

async fn public_completion(owner: &GenerationOwner, source: &Admitted<'_>) -> Result<()> {
    let pool = &source.grant.generation.pool;
    for at in [Boundary::OutputEof, Boundary::Wait] {
        for cancel in [false, true] {
            let mut request = owner.start(source)?;
            let build = request.owner.build.clone();
            let (entered, release) = request.handle.trace().hold(Role::Frontend, at);
            let mut task = Box::pin(request.prepare(SOURCE));
            tokio::select! {
                result = &mut task => panic!("missing public barrier at {at:?}: {result:?}"),
                ready = entered => ready?,
            }
            // Even the independent zero exit must not let the driver advance.
            let frontend = build.controls.borrow()[1].upgrade().unwrap();
            tokio::select! {
                result = &mut task => panic!("incomplete public transfer: {result:?}"),
                cleanup = frontend.cleanup() => assert_eq!(cleanup, Cleanup::Confirmed(0)),
            }
            assert_eq!(pool.count(Role::Assembler, Phase::Reserved), 1);
            assert!(build.decision.outcome.get().is_none());
            if cancel {
                build.stop(Cause::Cancelled);
                assert!(task.await.is_err());
                request.rejected(Cause::Cancelled);
                assert_eq!(request.handle.trace().exits().await?, [137, 0]);
                drop(release);
            } else {
                release.send(()).unwrap();
                task.await?;
                assert_eq!(request.handle.trace().exits().await?, [0, 0, 0]);
                assert!(request.publish());
                assert!(request.take().is_some());
            }
            assert_eq!(pool.available(), 5);
        }
    }
    Ok(())
}

enum Finish {
    Confirm,
    Cancel,
    Lose,
}

async fn private_completion(
    owner: &GenerationOwner,
    source: &Admitted<'_>,
    finish: Finish,
) -> Result<()> {
    let pool = &source.grant.generation.pool;
    let mut request = owner.start(source)?;
    let build = request.owner.build.clone();
    let (entered, release) = request
        .handle
        .trace()
        .hold(Role::Frontend, Boundary::PrivateWait);
    let mut task = Box::pin(request.prepare(SOURCE));
    let (_, transfers) = build.decision.evidence.get().unwrap();
    // Require positive evidence of all three public exits and byte equality
    // while the frontend private result is still withheld.
    tokio::select! {
        result = &mut task => panic!("missing private evidence: {result:?}"),
        (ready, ()) = async { tokio::join!(entered, transfers.sealed.notified()) } => ready?,
    }
    let observations: Vec<_> = build
        .controls
        .borrow()
        .iter()
        .map(|w| w.upgrade().unwrap())
        .collect();
    let [driver, frontend, assembler] = observations.as_slice() else {
        panic!("missing stage")
    };
    tokio::select! {
        result = &mut task => panic!("early preparation: {result:?}"),
        result = async { tokio::join!(driver.cleanup(), assembler.cleanup()) } => {
            assert_eq!(result, (Cleanup::Confirmed(0), Cleanup::Confirmed(0)));
        }
    }
    assert!(futures::poll!(&mut task).is_pending());
    assert_eq!(pool.available(), 4);
    assert_eq!(pool.count(Role::Frontend, Phase::WaitPending), 1);
    assert!(build.decision.outcome.get().is_none());
    match finish {
        Finish::Confirm => {
            release.send(()).unwrap();
            task.await?;
            assert!(request.publish());
            assert!(request.take().is_some());
            assert_eq!(pool.available(), 5);
        }
        Finish::Cancel => {
            build.stop(Cause::Cancelled);
            assert!(task.await.is_err());
            request.rejected(Cause::Cancelled);
            assert_eq!(pool.available(), 4);
            release.send(()).unwrap();
            assert_eq!(frontend.cleanup().await, Cleanup::Confirmed(0));
            request.rejected(Cause::Cancelled);
            assert_eq!(pool.available(), 5);
        }
        Finish::Lose => {
            drop(release);
            assert!(task.await.is_err());
            request.rejected(Cause::WaitLost);
            assert_eq!(frontend.cleanup().await, Cleanup::Unconfirmed);
            assert_eq!(pool.count(Role::Frontend, Phase::WaitLost), 1);
            assert_eq!(pool.available(), 4);
        }
    }
    Ok(())
}

async fn retire_before_assembly(owner: &GenerationOwner, source: &Admitted<'_>) -> Result<()> {
    let mut request = owner.start(source)?;
    let graft = request.handle.driver_graft()?;
    let (entered, release) = request
        .handle
        .trace()
        .hold(Role::Assembler, Boundary::BeforeDispatch);
    let mut task = Box::pin(request.prepare(SOURCE));
    tokio::select! {
        result = &mut task => panic!("no assembler preparation: {result:?}"),
        ready = entered => ready?,
    }
    owner.retire();
    assert!(task.await.is_err());
    request.rejected(Cause::Retired);
    assert_eq!(request.handle.trace().exits().await?, [137, 0]);
    assert!(graft.graft_request().send().promise.await.is_err());
    assert!(owner.start(source).is_err());
    drop(release);
    Ok(())
}
