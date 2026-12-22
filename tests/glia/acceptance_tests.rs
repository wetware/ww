use super::super::Boundary;
use super::*;
use crate::glia_installation::admission::{capacity::Phase, Generation, Mode, Pool};
use crate::glia_installation::admission_tests::grant;
use cid::Cid;
use release::descriptor::AuthenticatedRelease;
use std::sync::Barrier;
use std::thread;

#[path = "production_driver.rs"]
mod production_driver;

const COMPONENT: &[u8] = include_bytes!("../fixtures/counted-start-component.wat");
const CORE: &[u8] = include_bytes!("abi/alembic.wat");

impl Generation {
    pub(in crate::glia_installation) async fn acceptance_controls(
        pool: &Pool,
        epoch: Epoch,
        bind: impl Fn(&Pool, watch::Receiver<Epoch>) -> Result<Self>,
        release: &AuthenticatedRelease,
        read: impl AsyncFn(Cid, &'static str) -> Result<Vec<u8>>,
        source_case: Option<(&[u8], &[u8])>,
    ) -> Result<()> {
        let mut exhausted = epoch.clone();
        exhausted.seq = u64::MAX;
        assert!(GenerationOwner::new(exhausted).is_err());
        let (owner, rx) = GenerationOwner::new(epoch.clone())?;
        let generation = bind(pool, rx)?;
        let expected = wat::parse_bytes(COMPONENT)?;
        let (source, source_expected) = source_case.unwrap_or((COMPONENT, expected.as_ref()));
        for mode in [Mode::Source, Mode::CoreWat, Mode::ComponentWat] {
            let plan = grant(&generation, mode);
            let admitted = plan.admit(plan.recipient, mode, release, &read).await?;
            let input = match mode {
                Mode::CoreWat => CORE,
                Mode::Source => source,
                Mode::ComponentWat => COMPONENT,
            };
            let bytes = owner.start(&admitted)?.compile(input).await?;
            match mode {
                Mode::Source => assert_eq!(bytes, source_expected),
                Mode::ComponentWat => assert_eq!(bytes, expected.as_ref()),
                Mode::CoreWat => assert!(bytes.starts_with(b"\0asm\x0d\0\x01\0")),
            }
        }
        let plan = grant(&generation, Mode::ComponentWat);
        let admitted = plan
            .admit(plan.recipient, plan.mode, release, &read)
            .await?;
        decisions(&owner, &admitted, &expected).await?;
        substitution(&owner, &admitted).await?;
        late_spawn(&owner, &admitted, Role::Assembler, COMPONENT).await?;
        late_completion(&owner, &admitted).await?;
        for race in [
            Retire,
            Restore,
            Closed,
            DropFirst,
            AcceptFirst,
            CancelFirst,
            Concurrent,
            Compete,
        ] {
            let (prior, rx) = GenerationOwner::new(epoch.clone())?;
            let old = bind(pool, rx)?;
            let plan = grant(&old, Mode::ComponentWat);
            let set = plan
                .admit(plan.recipient, plan.mode, release, &read)
                .await?;
            // Equal roots, sequences and tools do not authorize a different watch.
            assert!(owner.start(&set).is_err());
            assert!(prior.start(&admitted).is_err());
            retirement(prior, &set, race, &expected).await?;
        }
        // Losing other generations never revokes this still-live one.
        assert_eq!(
            owner.start(&admitted)?.compile(COMPONENT).await?,
            expected.as_ref()
        );
        // This destructive control permanently loses proof. Keep it in its
        // own fixture, and retain the same pool across its replacement watch.
        let faults = Pool::new(5);
        let (old, rx) = GenerationOwner::new(epoch.clone())?;
        let fault = bind(&faults, rx)?;
        let plan = grant(&fault, Mode::ComponentWat);
        let set = plan
            .admit(plan.recipient, plan.mode, release, &read)
            .await?;
        lost_wait(&old, &set).await?;
        drop(old);
        let (new, rx) = GenerationOwner::new(epoch)?;
        let replacement = bind(&faults, rx)?;
        let plan = grant(&replacement, Mode::Source);
        let set = plan
            .admit(plan.recipient, plan.mode, release, &read)
            .await?;
        assert_eq!(new.start(&set)?.compile(source).await?, source_expected);
        assert_eq!(faults.count(Role::Driver, Phase::WaitLost), 1);
        assert_eq!(faults.available(), 4);
        Ok(())
    }
}

impl Request<'_> {
    fn rejected(&mut self, cause: Cause) {
        assert!(!self.publish());
        assert_eq!(self.owner.build.cause(), Some(cause));
        assert!(self.take().is_none());
    }
}

async fn decisions(owner: &GenerationOwner, set: &Admitted<'_>, expected: &[u8]) -> Result<()> {
    let pool = &set.grant.generation.pool;
    let mut before = owner.start(set)?;
    let mut after = owner.start(set)?;
    before.prepare(COMPONENT).await?;
    // The sibling still owns its two roles. Acceptance uses no global drain.
    assert_eq!(pool.available(), 3);
    let build = before.owner.build.clone();
    assert!(build.decision.reject(Cause::Cancelled));
    // Stop at the source, without notifying even the local listeners yet.
    assert!(!build.stopped.is_cancelled());
    before.rejected(Cause::Cancelled);
    build.interrupt();
    after.prepare(COMPONENT).await?;
    assert_eq!(pool.available(), 5);
    let address = after.candidate.as_ref().unwrap().as_ptr();
    assert!(after.publish());
    let build = after.owner.build.clone();
    build.stop(Cause::Cancelled);
    assert!(!build.stopped.is_cancelled());
    // Retry both at the request boundary and below it with a different value.
    assert!(!after.publish());
    assert!(!build
        .decision
        .decide(Outcome::Accepted(Cell::new(Some(vec![0])))));
    let delivered = after.take().unwrap();
    assert_eq!(address, delivered.as_ptr());
    assert_eq!(delivered, expected);
    assert!(!build
        .decision
        .decide(Outcome::Accepted(Cell::new(Some(vec![1])))));
    assert!(!after.publish());
    assert!(after.take().is_none());
    assert_eq!(build.cause(), None);

    handoff(owner, set, COMPONENT).await
}

async fn handoff(owner: &GenerationOwner, set: &Admitted<'_>, input: &[u8]) -> Result<()> {
    for commit in [false, true] {
        let mut request = owner.start(set)?;
        let graft = request.handle.driver_graft()?;
        request.prepare(input).await?;
        let build = request.owner.build.clone();
        if commit {
            assert!(request.publish());
        }
        drop(request);
        assert!(graft.graft_request().send().promise.await.is_err());
        assert_eq!(build.cause(), (!commit).then_some(Cause::CallerLost));
        assert_eq!(
            matches!(build.decision.outcome.get(), Some(Outcome::Accepted(_))),
            commit
        );
        assert!(build.decision.take().is_none());
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Race {
    Retire,
    Restore,
    Closed,
    DropFirst,
    AcceptFirst,
    CancelFirst,
    Concurrent,
    Compete,
}
use Race::*;

// Keep the local watcher unpolled from the sealed candidate to the decision.
// A real OS thread can destroy the last sender while this LocalSet is busy.
async fn retirement(
    owner: GenerationOwner,
    set: &Admitted<'_>,
    race: Race,
    expected: &[u8],
) -> Result<()> {
    let mut request = owner.start(set)?;
    request.prepare(COMPONENT).await?;
    let build = request.owner.build.clone();
    let receiver = &set.grant.generation.binding.guard.receiver;
    match race {
        Retire | Restore => {
            let root = receiver.borrow().root;
            owner.retire();
            assert!(receiver.borrow().root.is_none());
            if matches!(race, Restore) {
                owner.tx.send_modify(|e| e.root = root);
            }
            assert_eq!(receiver.has_changed().ok(), Some(true));
            assert!(!build.stopped.is_cancelled());
            request.rejected(Cause::Retired);
        }
        Closed | DropFirst => {
            thread::spawn(move || drop(owner)).join().unwrap();
            assert!(receiver.has_changed().is_err());
            assert!(!build.stopped.is_cancelled());
            if matches!(race, DropFirst) {
                build.stop(Cause::Cancelled);
            }
            request.rejected(Cause::Retired);
        }
        CancelFirst => {
            build.stop(Cause::Cancelled);
            thread::spawn(move || drop(owner)).join().unwrap();
            request.rejected(Cause::Cancelled);
        }
        AcceptFirst => {
            assert!(request.publish());
            thread::spawn(move || drop(owner)).join().unwrap();
            build.stop(Cause::Cancelled);
            assert_eq!(request.take().unwrap(), expected);
            assert_eq!(build.cause(), None);
        }
        Concurrent | Compete => {
            let barrier = Barrier::new(2);
            thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    drop(owner);
                });
                barrier.wait();
                if matches!(race, Concurrent) {
                    build.stop(Cause::Cancelled);
                    assert!(matches!(
                        build.cause(),
                        Some(Cause::Cancelled | Cause::Retired)
                    ));
                    request.rejected(build.cause().unwrap());
                } else if request.publish() {
                    assert_eq!(request.take().unwrap(), expected);
                } else {
                    request.rejected(Cause::Retired);
                }
            });
            assert!(receiver.has_changed().is_err());
        }
    }
    assert!(request.take().is_none());
    assert!(!request.publish());
    assert!(set.begin().is_err());
    Ok(())
}

async fn late_completion(owner: &GenerationOwner, set: &Admitted<'_>) -> Result<()> {
    let pool = &set.grant.generation.pool;
    for at in [Boundary::OutputEof, Boundary::Wait, Boundary::PrivateWait] {
        let mut request = owner.start(set)?;
        let trace = request.handle.trace();
        let build = trace.build.clone();
        let (entered, release) = trace.hold(Role::Driver, at);
        let mut task = Box::pin(request.prepare(COMPONENT));
        tokio::select! {
            result = &mut task => panic!("early result at {at:?}: {result:?}"),
            ready = entered => ready?,
        }
        let driver = build.controls.borrow()[0].upgrade().unwrap();
        assert!(build.decision.outcome.get().is_none());
        if at == Boundary::PrivateWait {
            let (_, transfers) = build.decision.evidence.get().unwrap();
            tokio::select! {
                result = &mut task => panic!("missing cleanup proof: {result:?}"),
                _ = transfers.sealed.notified() => (),
            }
            assert_eq!(pool.count(Role::Driver, Phase::WaitPending), 1);
            build.stop(Cause::Cancelled);
            assert!(task.await.is_err());
            assert!(!release.is_closed());
            assert!(pool.available() < 5);
            release.send(()).unwrap();
            assert_eq!(driver.cleanup().await, Cleanup::Confirmed(0));
        } else {
            // Complete the private wait first. Neither zero exit nor valid
            // stdout suffices without both the public wait and final EOF.
            tokio::select! {
                result = &mut task => panic!("missing evidence: {result:?}"),
                result = driver.cleanup() => assert_eq!(result, Cleanup::Confirmed(0)),
            }
            if at == Boundary::OutputEof {
                build.stop(Cause::Cancelled);
                release.send(()).unwrap();
            } else {
                drop(release);
            }
            assert!(task.await.is_err());
        }
        assert_eq!(request.handle.trace().exits().await?, [0, 0]);
        request.rejected(if at == Boundary::Wait {
            Cause::OperationFailed
        } else {
            Cause::Cancelled
        });
        assert_eq!(pool.available(), 5);
    }
    let mut request = owner.start(set)?;
    assert!(request.prepare(b"(component)").await.is_err());
    assert!(!request.publish());
    assert!(request.take().is_none());
    let codes = request.handle.trace().exits().await?;
    assert!(codes.contains(&1));
    Ok(())
}

// Observe the real assembler capture. Even a same-length substitution after
// successful transfer and independent zero exits must fail the seal.
async fn substitution(owner: &GenerationOwner, set: &Admitted<'_>) -> Result<()> {
    let mut request = owner.start(set)?;
    let (status, mut bytes, _) = request.handle.invoke(COMPONENT, false).await?;
    let trace = request.handle.trace();
    assert_eq!(status, 0);
    assert_eq!(trace.exits().await?, [0, 0]);
    bytes[0] ^= 1;
    let (_, transfers) = trace.build.decision.evidence.get().unwrap();
    let error = transfers
        .seal(&trace.launches.borrow(), &bytes)
        .unwrap_err();
    assert!(error.to_string().contains("assembler output mismatch"));
    assert!(!request.publish());
    assert!(request.take().is_none());
    Ok(())
}

async fn late_spawn(
    owner: &GenerationOwner,
    set: &Admitted<'_>,
    role: Role,
    input: &[u8],
) -> Result<()> {
    let mut request = owner.start(set)?;
    let (entered, release) = request.handle.trace().hold(role, Boundary::BeforeReply);
    let build = request.owner.build.clone();
    let mut task = Box::pin(request.prepare(input));
    tokio::select! {
        result = &mut task => panic!("missing late reply: {result:?}"),
        ready = entered => ready?,
    }
    build.stop(Cause::Cancelled);
    assert!(task.await.is_err());
    request.rejected(Cause::Cancelled);
    let child = request.handle.trace().latest(role);
    let pool = &set.grant.generation.pool;
    assert_eq!(pool.count(role, Phase::ReplyPending), 1);
    release.send(()).unwrap();
    child.assert_late().await;
    assert_eq!(request.handle.trace().exits().await?, [137, 137]);
    request.rejected(Cause::Cancelled);
    assert_eq!(pool.available(), 5);
    Ok(())
}

async fn lost_wait(owner: &GenerationOwner, set: &Admitted<'_>) -> Result<()> {
    let mut request = owner.start(set)?;
    let build = request.owner.build.clone();
    let (entered, lose) = request
        .handle
        .trace()
        .hold(Role::Driver, Boundary::PrivateWait);
    let mut task = Box::pin(request.prepare(COMPONENT));
    tokio::select! {
        result = &mut task => panic!("missing private wait: {result:?}"),
        ready = entered => ready?,
    }
    let (_, transfers) = build.decision.evidence.get().unwrap();
    tokio::select! {
        result = &mut task => panic!("accepted before private proof: {result:?}"),
        _ = transfers.sealed.notified() => (),
    }
    drop(lose);
    assert!(task.await.is_err());
    request.rejected(Cause::WaitLost);
    let launches = request.handle.trace().observations.borrow().clone();
    assert_eq!(launches[0].cleanup().await, Cleanup::Unconfirmed);
    assert_eq!(launches[1].cleanup().await, Cleanup::Confirmed(0));
    assert_eq!(set.grant.generation.pool.available(), 4);
    Ok(())
}
