//! Exercise ordinary acknowledged delivery with the checkpoint 4 FIFO.
use super::*;
use authority::{Epoch, EpochGuard};
use enforcement::{membrane_with_guarded_handoff, GuardedPolicy, MethodProfile, RevocationGuard};
use futures::future::{LocalBoxFuture, Shared};
use std::rc::Weak;
use tokio::task::JoinHandle;
use topic_probe::lifecycle_capnp::{control, Command};

type Subscriber = ack_subscriber::Client<frame::Owned>;
type Observation = Shared<LocalBoxFuture<'static, capnp::Result<()>>>;

// One independently revocable subscriber grant. A worker owns no Process.
struct Grant {
    epoch: EpochGuard,
    revocation: Rc<RevocationGuard>,
    active: RefCell<Option<Rc<Registration>>>,
    worker: RefCell<Option<JoinHandle<()>>>,
    log: Rc<Log>,
}

#[derive(Default)]
struct Log {
    registration: RefCell<Weak<Registration>>,
    cancels: Cell<usize>,
    releases: Cell<usize>,
    closes: Cell<usize>,
    discarded: Cell<(usize, usize)>,
    dispatched_at_close: Cell<usize>,
    failure: RefCell<Option<capnp::Error>>,
    sent: RefCell<Vec<usize>>,
    acknowledged: Cell<usize>,
    in_flight: Rc<Cell<usize>>,
    idle: Notify,
    progress: Notify,
    // Optional independent observer for the late response and disconnect tests.
    observe: Cell<bool>,
    response: RefCell<Option<Observation>>,
}

// Own the byte charge inside the call future. A test observer can keep
// that future alive after the worker stops waiting for its response.
struct Flight(Rc<Cell<usize>>);

impl Drop for Flight {
    fn drop(&mut self) {
        assert_eq!(self.0.replace(0), 1024);
    }
}

struct Registration {
    grant: Weak<Grant>,
    log: Rc<Log>,
    callback: Callback,
    queue: RefCell<Queue>,
    work: Notify,
    closed: Cell<bool>,
    stop: Notify,
}

impl Registration {
    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.log.closes.update(|n| n + 1);
        self.log
            .dispatched_at_close
            .set(self.log.sent.borrow().len());
        let queued = self.queue.take();
        self.log
            .discarded
            .set((queued.messages.len(), queued.bytes));
        if let Some(grant) = self.grant.upgrade() {
            grant.active.take();
        }
        self.stop.notify_one();
    }

    async fn deliver(&self) {
        loop {
            let msg = self.queue.borrow_mut().pop();
            let Some(msg) = msg else {
                self.log.idle.notify_one();
                self.work.notified().await;
                continue;
            };
            let Some(grant) = self.grant.upgrade() else {
                return;
            };
            if self.closed.get() || !grant.valid() {
                return;
            }
            drop(grant);
            self.log.sent.borrow_mut().push(msg.sequence);
            assert_eq!(self.log.in_flight.replace(msg.data.len()), 0);
            let flight = Flight(self.log.in_flight.clone());
            let callback = self.callback.clone();
            let dispatch = async move {
                let _flight = flight;
                callback.dispatch(msg).await
            };
            let result = if self.log.observe.replace(false) {
                let call = dispatch.boxed_local().shared();
                self.log.response.replace(Some(call.clone()));
                call.await
            } else {
                dispatch.await
            };
            if let Err(error) = result {
                self.log.failure.replace(Some(error));
                return;
            }
            if self.closed.get() {
                return;
            }
            self.log.acknowledged.update(|n| n + 1);
            self.log.progress.notify_one();
        }
    }

    async fn run(self: Rc<Self>, mut epoch: EpochGuard) {
        // Dropping deliver releases the worker's outstanding RPC wait, even
        // if the remote callback never cooperates. Recheck before dispatch.
        tokio::select! {
            biased;
            _ = self.stop.notified() => {}
            _ = epoch.receiver.wait_for(|current| current.seq != epoch.issued_seq) => {}
            _ = self.deliver() => {}
        }
        self.close();
    }
}

// Old handles cannot keep the worker alive or affect a new registration.
struct Handle(Weak<Registration>, Rc<Log>);

impl Handle {
    fn close(&self) {
        if let Some(registration) = self.0.upgrade() {
            registration.close();
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.1.releases.update(|n| n + 1);
        self.close();
        self.1.progress.notify_one();
    }
}

impl subscription::Server for Handle {
    async fn cancel(
        self: Rc<Self>,
        _: subscription::CancelParams,
        _: subscription::CancelResults,
    ) -> capnp::Result<()> {
        self.1.cancels.update(|n| n + 1);
        self.close();
        Ok(())
    }
}

impl ack_subscriber::Server<frame::Owned> for Grant {
    async fn subscribe(
        self: Rc<Self>,
        params: ack_subscriber::SubscribeParams<frame::Owned>,
        mut results: ack_subscriber::SubscribeResults<frame::Owned>,
    ) -> capnp::Result<()> {
        assert!(self.valid());
        // The harness can retain a completed JoinHandle. Admission depends
        // on actual registration and call ownership, not observation of exit.
        if self.log.registration.borrow().upgrade().is_some() || self.log.in_flight.get() != 0 {
            return Err(capnp::Error::overloaded("registration busy".into()));
        }
        let registration = Rc::new(Registration {
            grant: Rc::downgrade(&self),
            log: self.log.clone(),
            callback: Callback::Ack(params.get()?.get_consumer()?),
            queue: Default::default(),
            work: Notify::new(),
            closed: Cell::new(false),
            stop: Notify::new(),
        });
        let weak = Rc::downgrade(&registration);
        self.log.registration.replace(weak.clone());
        self.active.replace(Some(registration.clone()));
        let worker = tokio::task::spawn_local(registration.run(self.epoch.clone()));
        if let Some(previous) = self.worker.replace(Some(worker)) {
            previous
                .now_or_never()
                .expect("prior worker still running")
                .unwrap();
        }
        let handle: subscription::Client = capnp_rpc::new_client(Handle(weak, self.log.clone()));
        let policy = MethodProfile::new()
            .allow_method(subscription::Client::cancel_request)
            .unwrap()
            .build();
        results
            .get()
            .set_subscription(membrane_with_guarded_handoff(handle, Rc::new(policy)));
        Ok(())
    }
}

impl Grant {
    fn client(self: &Rc<Self>) -> Client {
        let subscriber: Subscriber = capnp_rpc::new_client_from_rc(self.clone());
        let methods = enforcement::Allowlist::new();
        let methods = [
            topic_probe::confinement::key(Subscriber::subscribe_request),
            topic_probe::confinement::key(subscription::Client::cancel_request),
        ]
        .into_iter()
        .fold(methods, |m, k| m.allow(k.interface_id, k.method_id));
        let policy = GuardedPolicy::new(Box::new(methods))
            .with_guard(self.revocation.clone())
            .with_guard(Rc::new(self.epoch.clone()));
        membrane_with_guarded_handoff(subscriber, Rc::new(policy)).client
    }

    fn valid(&self) -> bool {
        !self.revocation.is_revoked() && self.epoch.check().is_ok()
    }

    fn revoke(&self) {
        // RevocationGuard rejects calls. The issuing owner must also wake
        // an idle worker or interrupt a blocked one.
        self.revocation.revoke();
        let active = self.active.borrow().clone();
        if let Some(entry) = active {
            entry.close();
        }
    }

    fn offer(&self, sequence: usize) {
        if !self.valid() {
            return;
        }
        if let Some(entry) = self.active.borrow().as_ref() {
            entry.queue.borrow_mut().offer(
                Overflow::Oldest,
                sequence,
                &[sequence as u8; 1024],
                Instant::now(),
            );
            entry.work.notify_one();
        }
    }

    async fn join_worker(&self) {
        let worker = self.worker.take().unwrap();
        worker.await.unwrap();
        assert!(self.active.borrow().is_none());
        assert!(self.log.registration.borrow().upgrade().is_none());
        if self.log.response.borrow().is_none() {
            assert_eq!(self.log.in_flight.get(), 0);
        }
    }
}

// Separate control capability for deterministic guest-side barriers.
struct Control {
    commands: tokio::sync::Mutex<mpsc::Receiver<Command>>,
    waiting: Notify,
    entered: RefCell<Vec<u64>>,
    started: Notify,
    block: bool,
    pending: Cell<bool>,
    settled: Notify,
    release: Notify,
    fail: Cell<bool>,
}

// Independent of the native worker. Count the callback's nested RPC
// until it returns or the connection drops the server future.
struct Pending<'a>(&'a Control);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        assert!(self.0.pending.replace(false));
        self.0.settled.notify_one();
    }
}

impl control::Server for Control {
    async fn next(
        self: Rc<Self>,
        _: control::NextParams,
        mut results: control::NextResults,
    ) -> capnp::Result<()> {
        self.waiting.notify_one();
        let command = self.commands.lock().await.recv().await.unwrap();
        results.get().set_command(command);
        Ok(())
    }

    async fn entered(
        self: Rc<Self>,
        params: control::EnteredParams,
        _: control::EnteredResults,
    ) -> capnp::Result<()> {
        assert!(!self.pending.replace(true));
        let _pending = Pending(&self);
        self.entered.borrow_mut().push(params.get()?.get_sequence());
        self.started.notify_one();
        if self.block {
            self.release.notified().await;
        }
        if self.fail.get() {
            return Err(capnp::Error::failed("fixture callback failed".into()));
        }
        Ok(())
    }
}

struct Session {
    grant: Rc<Grant>,
    epoch: watch::Sender<Epoch>,
    commands: mpsc::Sender<Command>,
    control: Rc<Control>,
}

impl Session {
    async fn start(cell: &mpsc::Sender<Extras>, block: bool) -> Self {
        let (epoch, receiver) = watch::channel(Epoch::zero());
        let grant = Rc::new(Grant {
            epoch: EpochGuard {
                issued_seq: 0,
                receiver,
            },
            revocation: RevocationGuard::new(),
            active: Default::default(),
            worker: Default::default(),
            log: Default::default(),
        });
        let (commands, rx) = mpsc::channel(1);
        let control = Rc::new(Control {
            commands: tokio::sync::Mutex::new(rx),
            waiting: Notify::new(),
            entered: Default::default(),
            started: Notify::new(),
            block,
            pending: Cell::new(false),
            settled: Notify::new(),
            release: Notify::new(),
            fail: Cell::new(false),
        });
        let driver: control::Client = capnp_rpc::new_client_from_rc(control.clone());
        cell.send([("topic", grant.client()), ("control", driver.client)])
            .await
            .unwrap();
        control.waiting.notified().await;
        // The current-thread worker signals and then polls its empty queue
        // wait before this task resumes. Revocation must wake that wait.
        grant.log.idle.notified().await;
        assert!(grant.active.borrow().is_some());
        Self {
            grant,
            epoch,
            commands,
            control,
        }
    }

    async fn command(&self, command: Command) {
        self.commands.send(command).await.unwrap();
        self.control.waiting.notified().await;
    }

    async fn released(&self) {
        let log = &self.grant.log;
        while log.releases.get() < log.closes.get().max(1) {
            log.progress.notified().await;
        }
        assert_eq!(log.releases.get(), log.closes.get());
    }

    async fn finish(&self) {
        self.command(Command::CheckReleased).await;
        self.commands.send(Command::Finish).await.unwrap();
        self.released().await;
    }

    // One publication offers the same sequence and bytes to both grants.
    // Only the independent healthy subscriber paces the test publisher.
    async fn publish(&self, subject: &Grant, sequence: usize) {
        subject.offer(sequence);
        self.deliver(sequence).await;
    }

    async fn deliver(&self, sequence: usize) {
        let log = &self.grant.log;
        let before = log.acknowledged.get();
        self.grant.offer(sequence);
        while log.acknowledged.get() == before {
            log.progress.notified().await;
        }
        assert_eq!(
            self.control.entered.borrow().last(),
            Some(&(sequence as u64))
        );
        assert_eq!(log.acknowledged.get(), before + 1);
        assert_eq!(log.in_flight.get(), 0);
        let active = self.grant.active.borrow();
        let queue = active.as_ref().unwrap().queue.borrow();
        assert_eq!(
            (queue.messages.len(), queue.bytes, queue.dropped),
            (0, 0, 0)
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    Cancel,
    LastReference,
    IdleRevocation,
    Revocation,
    RevocationRace,
    Epoch,
    CallbackFailure,
    LateResponse,
    CompletionFirst,
    Race,
    Exit,
    Disconnect,
}

async fn exercise(
    healthy: &Session,
    cell: &mpsc::Sender<Extras>,
    process: &process::Client,
    stop: Stop,
) -> capnp::Result<()> {
    eprintln!("lifecycle {stop:?}");
    let blocked = stop != Stop::IdleRevocation;
    let subject = Session::start(cell, blocked).await;
    let grant = &subject.grant;
    let log = &grant.log;
    if stop == Stop::LastReference {
        subject.command(Command::DropOne).await;
        assert_eq!(log.releases.get(), 0);
    }
    let observe = matches!(
        stop,
        Stop::LateResponse | Stop::RevocationRace | Stop::Disconnect
    );
    if blocked {
        log.observe.set(observe);
        healthy.publish(grant, 0).await;
        subject.control.started.notified().await;
        for seq in 1..=12 {
            healthy.publish(grant, seq).await;
        }
        let active = grant.active.borrow();
        let q = active.as_ref().unwrap().queue.borrow();
        assert_eq!((q.messages.len(), q.bytes, q.dropped), (8, 8192, 4));
        assert_eq!(log.in_flight.get(), 1024);
        assert_eq!(*log.sent.borrow(), [0]);
    }
    match stop {
        Stop::Cancel | Stop::LateResponse => {
            subject.command(Command::Cancel).await;
            subject.command(Command::Cancel).await;
        }
        Stop::LastReference => {
            subject.command(Command::DropLast).await;
            subject.released().await;
        }
        Stop::IdleRevocation | Stop::Revocation => {
            grant.revoke();
        }
        Stop::RevocationRace => {
            // Make the callback runnable and revoke before yielding. The
            // observer must see success without the worker draining frame 5.
            subject.control.release.notify_one();
            grant.revoke();
        }
        Stop::Epoch => {
            subject.epoch.send_modify(|current| current.seq += 1);
        }
        Stop::CallbackFailure => {
            subject.control.fail.set(true);
            subject.control.release.notify_one();
        }
        Stop::CompletionFirst | Stop::Race => {
            subject.control.release.notify_one();
            if stop == Stop::CompletionFirst {
                // Force the other legal order too. The first acknowledgment
                // advances to the oldest survivor before cancellation.
                subject.control.started.notified().await;
                assert_eq!(log.acknowledged.get(), 1);
            }
            subject.command(Command::Cancel).await;
        }
        Stop::Exit => {
            subject.commands.send(Command::Exit).await.unwrap();
            check_exit("exit", process).await?;
        }
        Stop::Disconnect => {
            process.kill_request().send().promise.await?;
            let result = process.wait_request().send().promise.await?;
            assert_ne!(result.get()?.get_exit_code(), 0);
        }
    }
    // Cleanup must not rely on a subsequent call through the invalid grant.
    grant.join_worker().await;
    match stop {
        Stop::IdleRevocation | Stop::Revocation | Stop::RevocationRace => {
            subject.command(Command::CheckRevoked).await
        }
        Stop::Epoch => subject.command(Command::CheckStale).await,
        _ => {}
    }
    assert_eq!(log.closes.get(), 1);
    let sent = log.sent.borrow().clone();
    assert_eq!(sent.len(), log.dispatched_at_close.get());
    if blocked {
        let advanced = log.acknowledged.get();
        if matches!(stop, Stop::CompletionFirst | Stop::Race) && advanced == 1 {
            assert_eq!(sent, [0, 5]);
            assert_eq!(log.discarded.get(), (7, 7168));
        } else {
            assert_eq!(advanced, 0);
            assert_eq!(sent, [0]);
            assert_eq!(log.discarded.get(), (8, 8192));
        }
    } else {
        assert!(sent.is_empty());
        assert_eq!(log.discarded.get(), (0, 0));
    }
    if stop == Stop::CallbackFailure {
        let error = log.failure.take().unwrap();
        assert!(
            error.to_string().contains("fixture callback failed"),
            "{error}"
        );
    }
    assert_eq!(
        log.cancels.get(),
        match stop {
            Stop::Cancel | Stop::LateResponse => 2,
            Stop::Race | Stop::CompletionFirst => 1,
            _ => 0,
        }
    );
    healthy.publish(grant, 13).await;
    if observe {
        let result = log.response.take().expect("missing callback observer");
        if stop != Stop::Disconnect {
            assert_eq!(log.in_flight.get(), 1024);
            if stop == Stop::LateResponse {
                assert!(subject.control.pending.get());
                subject.control.release.notify_one();
            }
            result.await?;
            assert_eq!(log.acknowledged.get(), 0);
        } else {
            let error = result.await.unwrap_err();
            assert_eq!(error.kind, capnp::ErrorKind::Disconnected, "{error}");
        }
    }
    if matches!(stop, Stop::Exit | Stop::Disconnect) {
        subject.released().await;
    } else {
        subject.finish().await;
    }
    healthy.publish(grant, 14).await;
    assert_eq!(*log.sent.borrow(), sent);
    while subject.control.pending.get() {
        subject.control.settled.notified().await;
    }
    assert!(log.response.borrow().is_none());
    let entered = subject.control.entered.borrow();
    // In the unforced race cancellation can overtake an issued second
    // request before dispatch in the Cell.
    assert!(entered.len() == sent.len() || (stop == Stop::Race && entered.len() == 1));
    assert!(entered
        .iter()
        .zip(&sent)
        .all(|(&actual, &expected)| actual == expected as u64));
    assert!(grant.active.borrow().is_none());
    assert_eq!(log.in_flight.get(), 0);
    eprintln!(
        "closed {stop:?} dispatched={sent:?} discarded={:?} healthy_acks={}",
        log.discarded.get(),
        healthy.grant.log.acknowledged.get()
    );
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn lifecycle() {
    check(async |executor| {
        let (peer, peer_tx) = participant(&executor, "lifecycle").await?;
        let (process, tx) = participant(&executor, "lifecycle").await?;
        let healthy = Session::start(&peer_tx, false).await;
        for stop in [
            Stop::Cancel,
            Stop::LastReference,
            Stop::IdleRevocation,
            Stop::Revocation,
            Stop::RevocationRace,
            Stop::Epoch,
            Stop::CallbackFailure,
            Stop::LateResponse,
            Stop::CompletionFirst,
            Stop::Race,
            Stop::Exit,
        ] {
            exercise(&healthy, &tx, &process, stop).await?;
        }
        let (process, tx) = participant(&executor, "lifecycle").await?;
        exercise(&healthy, &tx, &process, Stop::Disconnect).await?;
        assert_eq!(healthy.grant.log.acknowledged.get(), 11 * 15 + 2);
        healthy.command(Command::Cancel).await;
        healthy.command(Command::CheckReleased).await;
        // The old worker has exited but the harness has not joined it.
        assert!(healthy
            .grant
            .worker
            .borrow()
            .as_ref()
            .unwrap()
            .is_finished());
        healthy.command(Command::Replace).await;
        healthy.released().await;
        assert_eq!(healthy.grant.log.closes.get(), 1);
        healthy.deliver(15).await;
        healthy.command(Command::Cancel).await;
        healthy.grant.join_worker().await;
        assert_eq!(healthy.grant.log.closes.get(), 2);
        assert_eq!(healthy.grant.log.cancels.get(), 3);
        healthy.finish().await;
        drop(peer_tx);
        check_exit("healthy", &peer).await?;
        Ok(())
    })
    .await;
}
