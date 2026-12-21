//! Synthetic Process replies use the real cleanup channel, worker, join
//! monitor and tickets. No synthetic exit is evidence of a real Cell exit.
use super::super::super::capacity::{Phase, Pool};
use super::*;
use ww::rpc::{cleanup_channel, CleanupObserver, CleanupPublisher};

struct FaultProcess {
    cleanup: CleanupObserver,
    kill: Cell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

impl process::Server for FaultProcess {
    async fn kill(
        self: Rc<Self>,
        _: process::KillParams,
        _: process::KillResults,
    ) -> capnp::Result<()> {
        let (entered, ack) = self.kill.take().expect("duplicate termination");
        entered.send(()).unwrap();
        ack.await
            .map_err(|_| capnp::Error::disconnected("lost acknowledgement".into()))
    }

    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut results: process::WaitResults,
    ) -> capnp::Result<()> {
        let cleanup = self.cleanup.clone();
        drop(self);
        let code = cleanup
            .wait()
            .await
            .map_err(|e| capnp::Error::failed(e.to_string()))?;
        results.get().set_exit_code(code);
        Ok(())
    }
}

struct Launch {
    entry: Rc<Observation>,
    reply: Option<oneshot::Sender<()>>,
    offer: oneshot::Receiver<capnp::Result<Weak<Owner>>>,
    accepted: Option<oneshot::Sender<()>>,
    killed: oneshot::Receiver<()>,
    acknowledge: oneshot::Sender<()>,
    exit: CleanupPublisher,
    monitor: tokio::task::AbortHandle,
}

impl Launch {
    fn pending(build: &Rc<Build>, role: Role) -> Self {
        let mut ticket = build.claim(role).unwrap();
        ticket.dispatch();
        let entry = Rc::new(Observation::new(build.clone()));
        let (exit, cleanup) = cleanup_channel();
        let (entered, killed) = oneshot::channel();
        let (acknowledge, ack) = oneshot::channel();
        let process = capnp_rpc::new_client(FaultProcess {
            cleanup,
            kill: Cell::new(Some((entered, ack))),
        });
        let (reply, release) = oneshot::channel();
        let (ready, offer) = oneshot::channel();
        let (accepted, received) = oneshot::channel();
        let worker = entry.clone();
        let monitor = entry.track(tokio::task::spawn_local(async move {
            let returned = async move {
                release.await.unwrap();
                Ok(process)
            };
            let cleanup = worker
                .reconcile(&mut ticket, returned, ready, received)
                .await;
            (ticket, cleanup)
        }));
        Self {
            entry,
            reply: Some(reply),
            offer,
            accepted: Some(accepted),
            killed,
            acknowledge,
            exit,
            monitor,
        }
    }

    async fn deliver(&mut self) -> Rc<Owner> {
        self.reply.take().unwrap().send(()).unwrap();
        let owner = (&mut self.offer).await.unwrap().unwrap().upgrade().unwrap();
        self.entry.handed_off.set(true);
        self.accepted.take().unwrap().send(()).unwrap();
        owner
    }
}

const SOURCE: &[Role] = &[Role::Driver, Role::Frontend, Role::Assembler];
const WAT: &[Role] = &[Role::Driver, Role::Assembler];

fn reserve(pool: &Pool, tx: &watch::Sender<Epoch>, roles: &[Role]) -> Rc<Build> {
    let build = Rc::new(Build::new(pool.reserve(tx.borrow().seq, roles).unwrap()));
    build.watch(tx.subscribe(), pool.operations());
    build
}

async fn saturation() {
    let (tx, _) = watch::channel(Epoch::zero());
    let pool = Pool::new(5);
    let a = reserve(&pool, &tx, SOURCE);
    let b = reserve(&pool, &tx, WAT);
    let mut driver = Launch::pending(&a, Role::Driver);
    let mut frontend = Launch::pending(&a, Role::Frontend);
    let mut assembler = Launch::pending(&a, Role::Assembler);
    let owners = (driver.deliver().await, frontend.deliver().await);
    assert_eq!(pool.available(), 0);
    assert!(pool.reserve(1, WAT).is_err());
    // Exhaust auxiliary RPC capacity too. Cleanup needs neither budget.
    let budget = pool.operations();
    let _full = budget
        .clone()
        .try_acquire_many_owned(budget.available_permits() as u32)
        .unwrap();
    a.stop(Cause::Cancelled);
    a.stop(Cause::Retired);
    assert_eq!(a.cause.get(), Some(Cause::Cancelled));
    tokio::try_join!(&mut driver.killed, &mut frontend.killed).unwrap();
    assert_eq!(pool.available(), 0);
    assembler.reply.take().unwrap().send(()).unwrap();
    assembler.killed.await.unwrap();
    assert!(!assembler.entry.handed_off.get());
    assert_eq!(pool.available(), 0);
    assert_eq!(b.cause.get(), None);

    // All three acknowledgements are still blocked. Report the deadline
    // first, then reconcile independent exit evidence one worker at a time.
    let report = driver.entry.observe_until(std::future::ready(())).await;
    assert_eq!(report, Cleanup::Unconfirmed);
    driver.exit.cleaned(137);
    driver.entry.settled.notified().await;
    assert_eq!(pool.available(), 1);
    assert!(pool.reserve(1, WAT).is_err());
    assert_eq!(driver.entry.cleanup().await, Cleanup::Confirmed(137));
    assert_eq!(driver.entry.termination.get(), Termination::Lost);
    assert_eq!(report, Cleanup::Unconfirmed);

    drop(frontend.acknowledge);
    frontend.exit.cleaned(137);
    assert_eq!(frontend.entry.cleanup().await, Cleanup::Confirmed(137));
    assert_eq!(frontend.entry.termination.get(), Termination::Lost);
    assert_eq!(pool.available(), 2);
    assert!(pool.reserve(1, SOURCE).is_err());
    let next = reserve(&pool, &tx, WAT);
    assert_eq!(driver.entry.cleanup().await, Cleanup::Confirmed(137));
    assert_eq!(pool.available(), 0);
    // Receiving the kill acknowledgement cannot compensate for a lost wait.
    assembler.acknowledge.send(()).unwrap();
    while assembler.entry.termination.get() == Termination::Sent {
        tokio::task::yield_now().await;
    }
    assert_eq!(assembler.entry.termination.get(), Termination::Acknowledged);
    assert_eq!(
        assembler.entry.observe_until(std::future::ready(())).await,
        Cleanup::Unconfirmed
    );
    assert_eq!(pool.count(Role::Assembler, Phase::WaitPending), 1);
    assert_eq!(pool.available(), 0);
    drop(assembler.exit);
    assert_eq!(assembler.entry.cleanup().await, Cleanup::Unconfirmed);
    assert_eq!(assembler.entry.termination.get(), Termination::Acknowledged);
    assert_eq!(pool.count(Role::Assembler, Phase::WaitLost), 1);
    assert_eq!(a.cause.get(), Some(Cause::Cancelled));
    assert_eq!(b.cause.get(), None);
    drop((next, owners, b));
    assert_eq!(pool.available(), 4);
}

async fn lost_proof() {
    let (tx, _) = watch::channel(Epoch::zero());
    let pool = Pool::new(5);
    for roles in [SOURCE, WAT] {
        let build = reserve(&pool, &tx, roles);
        let mut launches = Vec::new();
        for &role in roles {
            let mut launch = Launch::pending(&build, role);
            let owner = launch.deliver().await;
            launches.push((launch, owner));
        }
        build.stop(Cause::Retired);
        for (launch, owner) in launches {
            launch.killed.await.unwrap();
            launch.acknowledge.send(()).unwrap();
            if roles == WAT && owner.role == Role::Driver {
                launch.monitor.abort();
                assert_eq!(launch.entry.cleanup().await, Cleanup::Unconfirmed);
                launch.exit.cleaned(0);
            } else {
                drop(launch.exit);
                assert_eq!(launch.entry.cleanup().await, Cleanup::Unconfirmed);
            }
        }
        assert_eq!(build.cause.get(), Some(Cause::Retired));
    }
    assert_eq!(pool.available(), 0);
    assert!(pool.reserve(2, WAT).is_err());
    assert_eq!(pool.count(Role::Assembler, Phase::WaitLost), 2);
}

async fn owner_races() {
    let (tx, _) = watch::channel(Epoch::zero());
    let pool = Pool::new(1);
    for release_first in [true, false] {
        let build = reserve(&pool, &tx, &[Role::Driver]);
        let mut launch = Launch::pending(&build, Role::Driver);
        let owner = launch.deliver().await;
        build.close();
        assert_eq!(build.cause.get(), None);
        assert!(!launch.entry.requested());
        if release_first {
            drop(owner);
            // The handoff worker must have released its own strong reference.
            while launch.entry.available() {
                tokio::task::yield_now().await;
            }
            build.stop(Cause::CallerLost);
            assert_eq!(launch.entry.termination.get(), Termination::Unavailable);
        } else {
            build.stop(Cause::Cancelled);
            drop(owner);
            launch.killed.await.unwrap();
            launch.acknowledge.send(()).unwrap();
        }
        assert_eq!(pool.available(), 0);
        launch.exit.cleaned(0);
        assert_eq!(launch.entry.cleanup().await, Cleanup::Confirmed(0));
        assert_eq!(pool.available(), 1);
    }
}

async fn failed_wait_first() {
    let (tx, _) = watch::channel(Epoch::zero());
    let pool = Pool::new(1);
    let build = reserve(&pool, &tx, &[Role::Driver]);
    let mut launch = Launch::pending(&build, Role::Driver);
    let owner = launch.deliver().await;
    drop(launch.exit);
    launch.killed.await.unwrap();
    assert_eq!(launch.entry.cleanup().await, Cleanup::Unconfirmed);
    assert_eq!(build.cause.get(), Some(Cause::WaitLost));
    assert_eq!(pool.count(Role::Driver, Phase::WaitLost), 1);
    drop(owner);
}

async fn orphaned_calls() {
    let (tx, _) = watch::channel(Epoch::zero());
    let pool = Pool::new(1);
    let budget = pool.operations();
    for _ in 0..budget.available_permits() {
        let build = reserve(&pool, &tx, &[Role::Driver]);
        let result = build
            .operation(Role::Driver, Boundary::Identity, || async {
                Err::<(), _>(capnp::Error::disconnected("no terminal evidence".into()))
            })
            .await;
        assert!(result.is_err());
        build.close();
    }
    assert_eq!(budget.available_permits(), 0);
    tx.send_modify(|e| e.seq += 1);
    let next = reserve(&pool, &tx, &[Role::Driver]);
    let result = next
        .operation(
            Role::Driver,
            Boundary::Identity,
            || -> std::future::Ready<capnp::Result<()>> {
                panic!("dispatched beyond operation limit")
            },
        )
        .await;
    assert_eq!(result.unwrap_err().kind, capnp::ErrorKind::Overloaded);
    assert_eq!(pool.available(), 1);
}

pub(in super::super) async fn cleanup_faults() {
    failed_wait_first().await;
    saturation().await;
    lost_proof().await;
    owner_races().await;
    orphaned_calls().await;
}
