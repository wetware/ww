//! Checkpoint 4. Only the harness sees telemetry. Each worker waits solely
//! for its own callback's generated send future.
mod lifecycle;
use super::*;
use std::{collections::VecDeque, time::Instant};
use tokio::sync::{mpsc, Notify};
use topic_probe::pressure_capnp::{ack_consumer, ack_subscriber, driver, meter};

const PAYLOAD: usize = 4096;
const SLOTS: usize = 8;
const BYTES: usize = 8192;
const RATE: usize = 129;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Overflow {
    Newest,
    Oldest,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Stream,
    Ack,
}

struct Message {
    sequence: usize,
    data: Box<[u8]>,
    accepted: Instant,
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<Message>,
    bytes: usize,
    dropped: usize,
    peak_count: usize,
    peak_bytes: usize,
}

impl Queue {
    fn pop(&mut self) -> Option<Message> {
        let msg = self.messages.pop_front()?;
        self.bytes -= msg.data.len();
        Some(msg)
    }

    fn offer(&mut self, policy: Overflow, sequence: usize, data: &[u8], accepted: Instant) {
        while self.messages.len() == SLOTS || self.bytes + data.len() > BYTES {
            self.dropped += 1;
            if policy == Overflow::Newest {
                return;
            }
            self.pop().unwrap();
        }
        self.bytes += data.len();
        self.messages.push_back(Message {
            sequence,
            data: data.into(),
            accepted,
        });
        self.peak_bytes = self.peak_bytes.max(self.bytes);
        self.peak_count = self.peak_count.max(self.messages.len());
    }
}

#[derive(Clone)]
enum Callback {
    Stream(consumer::Client<frame::Owned>),
    Ack(ack_consumer::Client<frame::Owned>),
}

impl Callback {
    async fn dispatch(&self, msg: Message) -> capnp::Result<()> {
        let fill = |mut builder: frame::Builder<'_>| {
            builder.set_sequence(msg.sequence as u64);
            builder.set_data(&msg.data);
        };
        match self {
            Self::Stream(client) => {
                let mut call = client.consume_request();
                fill(call.get().init_msg());
                drop(msg);
                call.send().await
            }
            Self::Ack(client) => {
                let mut call = client.consume_request();
                fill(call.get().init_msg());
                drop(msg);
                call.send().promise.await?;
                Ok(())
            }
        }
    }
}

// Bounded by the finite trial. Trace metadata is outside the delivery queue.
// Keep only lengths and timestamps, never a second copy of a payload.
#[derive(Default)]
struct Trace {
    sent: Vec<(usize, usize, Instant)>,
    latency: Vec<Duration>,
    completed: usize,
    pending_bytes: usize,
    peak_futures: usize,
    peak_pending: usize,
    peak_pending_bytes: usize,
    peak_retained: usize,
}

impl Trace {
    fn sample(&mut self, queued: usize) {
        self.peak_futures = self.peak_futures.max(self.sent.len() - self.completed);
        self.peak_pending = self.peak_pending.max(self.sent.len() - self.latency.len());
        self.peak_pending_bytes = self.peak_pending_bytes.max(self.pending_bytes);
        self.peak_retained = self.peak_retained.max(self.pending_bytes + queued);
    }
}

#[derive(Default)]
struct Lane {
    callback: RefCell<Option<Callback>>,
    queue: RefCell<Queue>,
    trace: RefCell<Trace>,
    work: Notify,
    ready: Notify,
    held: Notify,
    release: Notify,
    finish: Notify,
    changed: Notify,
    stopped: Cell<bool>,
    cancelled: Notify,
}

impl Lane {
    fn register(self: &Rc<Self>, callback: Callback) -> capnp::Result<subscription::Client> {
        let mut slot = self.callback.borrow_mut();
        if slot.is_some() {
            return Err(capnp::Error::overloaded("registration limit".into()));
        }
        *slot = Some(callback);
        Ok(capnp_rpc::new_client(End(self.clone())))
    }

    fn offer(&self, policy: Overflow, sequence: usize, data: &[u8], now: Instant) {
        let mut q = self.queue.borrow_mut();
        q.offer(policy, sequence, data, now);
        self.trace.borrow_mut().sample(q.bytes);
        self.work.notify_one();
    }

    async fn worker(&self) -> capnp::Result<()> {
        loop {
            let msg = self.queue.borrow_mut().pop();
            if let Some(msg) = msg {
                {
                    let mut t = self.trace.borrow_mut();
                    t.sent.push((msg.sequence, msg.data.len(), msg.accepted));
                    t.pending_bytes += msg.data.len();
                    t.sample(self.queue.borrow().bytes);
                }
                let callback = self.callback.borrow().as_ref().unwrap().clone();
                callback.dispatch(msg).await?;
                self.trace.borrow_mut().completed += 1;
                self.changed.notify_one();
            } else if self.stopped.get() {
                return Ok(());
            } else {
                self.work.notified().await;
            }
        }
    }

    async fn drained(&self, accepted: usize) {
        loop {
            {
                let q = self.queue.borrow();
                let t = self.trace.borrow();
                if t.latency.len() + q.dropped == accepted && t.completed == t.latency.len() {
                    assert_eq!(t.sent.len(), t.completed);
                    assert_eq!(t.pending_bytes, 0);
                    assert!(q.messages.is_empty());
                    return;
                }
            }
            self.changed.notified().await;
        }
    }

    fn stop(&self) {
        self.stopped.set(true);
        self.work.notify_one();
        self.finish.notify_one();
    }
}

struct End(Rc<Lane>);

impl subscription::Server for End {
    async fn cancel(
        self: Rc<Self>,
        _: subscription::CancelParams,
        _: subscription::CancelResults,
    ) -> capnp::Result<()> {
        self.0.callback.take();
        self.0.cancelled.notify_one();
        Ok(())
    }
}

impl subscriber::Server<frame::Owned> for Lane {
    async fn subscribe(
        self: Rc<Self>,
        params: subscriber::SubscribeParams<frame::Owned>,
        mut results: subscriber::SubscribeResults<frame::Owned>,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_subscription(self.register(Callback::Stream(params.get()?.get_consumer()?))?);
        Ok(())
    }
}

impl ack_subscriber::Server<frame::Owned> for Lane {
    async fn subscribe(
        self: Rc<Self>,
        params: ack_subscriber::SubscribeParams<frame::Owned>,
        mut results: ack_subscriber::SubscribeResults<frame::Owned>,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_subscription(self.register(Callback::Ack(params.get()?.get_consumer()?))?);
        Ok(())
    }
}

// Use a distinct server identity for telemetry. RPC exports local
// capabilities by server pointer, even for different generated interfaces.
struct Meter(Rc<Lane>);

impl meter::Server for Meter {
    async fn ready(
        self: Rc<Self>,
        _: meter::ReadyParams,
        _: meter::ReadyResults,
    ) -> capnp::Result<()> {
        self.0.ready.notify_one();
        self.0.finish.notified().await;
        Ok(())
    }

    async fn hold(
        self: Rc<Self>,
        _: meter::HoldParams,
        _: meter::HoldResults,
    ) -> capnp::Result<()> {
        self.0.held.notify_one();
        self.0.release.notified().await;
        Ok(())
    }

    async fn observed(self: Rc<Self>, params: meter::ObservedParams) -> capnp::Result<()> {
        let report = params.get()?;
        let mut t = self.0.trace.borrow_mut();
        let (seq, size, accepted) = t.sent[t.latency.len()];
        assert_eq!(seq as u64, report.get_sequence());
        assert_eq!(size, report.get_size() as usize);
        t.pending_bytes -= size;
        t.latency.push(accepted.elapsed());
        self.0.changed.notify_one();
        Ok(())
    }
}

// A synthetic clock keeps admission identical across machines and callbacks.
#[derive(Default)]
struct Limit {
    second: u64,
    count: usize,
}

impl Limit {
    fn accept(&mut self, now: Duration, size: usize) -> bool {
        if size > PAYLOAD {
            return false;
        }
        if self.second != now.as_secs() {
            self.second = now.as_secs();
            self.count = 0;
        }
        if self.count == RATE {
            return false;
        }
        self.count += 1;
        true
    }
}

struct Load {
    lanes: [Rc<Lane>; 2],
    policy: Overflow,
    limit: RefCell<Limit>,
    clock: Cell<Duration>,
    attempts: Cell<usize>,
    accepted: Cell<usize>,
    progress: Notify,
}

impl publisher::Server for Load {
    async fn publish(self: Rc<Self>, params: publisher::PublishParams) -> capnp::Result<()> {
        let bytes = params.get()?.get_msg()?;
        let sequence = self.attempts.get();
        self.attempts.set(sequence + 1);
        if self
            .limit
            .borrow_mut()
            .accept(self.clock.get(), bytes.len())
        {
            self.accepted.update(|n| n + 1);
            let accepted = Instant::now();
            for lane in &self.lanes {
                lane.offer(self.policy, sequence, bytes, accepted);
            }
        }
        self.progress.notify_one();
        Ok(())
    }
}

struct Driver {
    batches: tokio::sync::Mutex<mpsc::Receiver<(usize, usize)>>,
    ready: Notify,
}

impl driver::Server for Driver {
    async fn next(
        self: Rc<Self>,
        _: driver::NextParams,
        mut results: driver::NextResults,
    ) -> capnp::Result<()> {
        self.ready.notify_one();
        let (count, size) = self.batches.lock().await.recv().await.unwrap_or_default();
        results.get().set_count(count as u32);
        results.get().set_size(size as u32);
        Ok(())
    }
}

// Keep the same three ordinary Cells across trials. Each graft installs
// fresh references. An empty graft ends the experiment.
type Extras = [(&'static str, Client); 2];
struct Assignments(tokio::sync::Mutex<mpsc::Receiver<Extras>>);

impl membrane::Server for Assignments {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let assignment = self.0.lock().await.recv().await;
        let mut grant = results.get();
        grant.set_peer_id(b"topic-probe");
        if let Some(clients) = assignment {
            let mut extras = grant.init_extras(2);
            for (i, (name, client)) in clients.into_iter().enumerate() {
                let mut extra = extras.reborrow().get(i as u32);
                extra.set_name(name);
                extra.init_cap().set_as_capability(client.hook);
            }
        }
        Ok(())
    }
}

async fn participant(
    executor: &executor::Client,
    role: &str,
) -> capnp::Result<(process::Client, mpsc::Sender<Extras>)> {
    let (tx, rx) = mpsc::channel(1);
    let grant = capnp_rpc::new_client(Assignments(tokio::sync::Mutex::new(rx)));
    Ok((spawn_cell(executor, role, grant).await?, tx))
}

fn receiver(lane: &Rc<Lane>, mode: Mode, held: bool) -> Extras {
    let (role, grant) = match mode {
        Mode::Stream => {
            let client: subscriber::Client<frame::Owned> =
                capnp_rpc::new_client_from_rc(lane.clone());
            (if held { "stream-held" } else { "stream" }, client.client)
        }
        Mode::Ack => {
            let client: ack_subscriber::Client<frame::Owned> =
                capnp_rpc::new_client_from_rc(lane.clone());
            (if held { "ack-held" } else { "ack" }, client.client)
        }
    };
    let meter: meter::Client = capnp_rpc::new_client(Meter(lane.clone()));
    [("topic", grant), (role, meter.client)]
}

impl Load {
    async fn batch(&self, tx: &mpsc::Sender<(usize, usize)>, count: usize, size: usize) {
        let target = self.attempts.get() + count;
        tx.send((count, size)).await.unwrap();
        while self.attempts.get() < target {
            self.progress.notified().await;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scenario {
    Paced,
    Held,
    Burst,
}

#[derive(Clone, Copy)]
struct Case {
    mode: Mode,
    policy: Overflow,
    scenario: Scenario,
    size: usize,
}

impl Case {
    fn capacity(self) -> usize {
        SLOTS.min(BYTES / self.size)
    }

    fn check_and_report(
        self,
        lane: &Lane,
        index: usize,
        held: (usize, usize),
        healthy: Duration,
        elapsed: Duration,
    ) {
        let Self {
            mode,
            policy,
            scenario,
            size,
        } = self;
        let t = lane.trace.borrow();
        let q = lane.queue.borrow();
        let (sent_held, completed_held) = held;
        assert_eq!(t.peak_futures, 1);
        assert!(q.peak_bytes <= BYTES && q.peak_count <= SLOTS);
        assert!(t.sent.iter().all(|(_, len, _)| *len == size));
        let ids: Vec<_> = t.sent.iter().map(|m| m.0).collect();
        assert_eq!(ids.len() + q.dropped, RATE);
        // No eviction can recall a dispatched callback. Only the waiting
        // suffix is eligible, even if the Cell has consumed nothing yet.
        let protected = match (scenario, index) {
            (Scenario::Burst, _) => 0,
            (Scenario::Held, 1) => sent_held,
            _ => RATE,
        };
        let kept = self.capacity().min(RATE - protected);
        let first = match policy {
            Overflow::Newest => protected,
            Overflow::Oldest => RATE - kept,
        };
        let expected = (0..protected)
            .chain(first..first + kept)
            .collect::<Vec<_>>();
        assert_eq!(ids, expected);
        if mode == Mode::Ack {
            assert_eq!(t.peak_pending, 1);
            assert!(t.peak_retained <= BYTES + size);
        }

        let mut times = t.latency.clone();
        times.sort_unstable();
        let percentile = |p: usize| times[(p * times.len()).div_ceil(100) - 1].as_micros();
        let ack = match mode {
            Mode::Ack => t.completed.to_string(),
            Mode::Stream => "-".into(),
        };
        println!(
            "pressure {mode:?} {scenario:?} {policy:?} {size} {index} {RATE} {} {} {} {ack} {} {} {} {} {} {} {} {} {} {} {sent_held} {completed_held} {} {:.1}",
            ids.len(), times.len(), t.completed, q.dropped, q.peak_count, q.peak_bytes,
            t.peak_pending, t.peak_pending_bytes, t.peak_retained, percentile(50),
            percentile(95), healthy.as_micros(), elapsed.as_micros(),
            t.peak_futures, times.len() as f64 / elapsed.as_secs_f64()
        );
    }
}

async fn trial(
    participants: &[mpsc::Sender<Extras>; 3],
    mode: Mode,
    policy: Overflow,
    scenario: Scenario,
    size: usize,
) -> capnp::Result<()> {
    let case = Case {
        mode,
        policy,
        scenario,
        size,
    };
    let load = Rc::new(Load {
        lanes: Default::default(),
        policy,
        limit: Default::default(),
        clock: Cell::default(),
        attempts: Cell::new(0),
        accepted: Cell::new(0),
        progress: Notify::new(),
    });
    let [a, b] = &load.lanes;
    let (tx, rx) = mpsc::channel(1);
    let driver = Rc::new(Driver {
        batches: tokio::sync::Mutex::new(rx),
        ready: Notify::new(),
    });
    let control: driver::Client = capnp_rpc::new_client_from_rc(driver.clone());
    let publisher: publisher::Client = capnp_rpc::new_client_from_rc(load.clone());
    let [source, left, right] = participants;
    source
        .send([("topic", publisher.client), ("driver", control.client)])
        .await
        .unwrap();
    left.send(receiver(a, mode, false)).await.unwrap();
    right
        .send(receiver(b, mode, scenario == Scenario::Held))
        .await
        .unwrap();
    tokio::join!(
        driver.ready.notified(),
        a.ready.notified(),
        b.ready.notified()
    );
    let capacity = case.capacity();
    let start = Instant::now();
    if scenario == Scenario::Burst {
        // Deliberately offer the entire batch before polling either worker.
        load.batch(&tx, RATE, size).await;
    }
    let drive = async {
        if scenario != Scenario::Burst {
            load.batch(&tx, 1, size).await;
            a.drained(1).await;
            if scenario == Scenario::Held {
                b.held.notified().await;
            } else {
                b.drained(1).await;
            }
            for n in (1..RATE).step_by(capacity) {
                let count = capacity.min(RATE - n);
                load.batch(&tx, count, size).await;
                a.drained(n + count).await;
                if scenario == Scenario::Paced {
                    b.drained(n + count).await;
                }
            }
        }
        assert_eq!(load.accepted.get(), RATE);
        a.drained(RATE).await;
        let healthy = start.elapsed();
        let held = if scenario == Scenario::Held {
            let t = b.trace.borrow();
            assert!(t.latency.is_empty());
            assert_eq!(a.trace.borrow().latency.len(), RATE);
            assert_eq!(
                t.sent.len() + b.queue.borrow().messages.len() + b.queue.borrow().dropped,
                RATE
            );
            if mode == Mode::Ack {
                assert_eq!((t.sent.len(), t.completed), (1, 0));
            } else {
                // Capacity, not remote completion. Avoid assuming a particular
                // RPC window size, wire overhead or transport implementation.
                assert!(t.completed > 0);
                assert!(t.pending_bytes > BYTES);
            }
            b.release.notify_one();
            (t.sent.len(), t.completed)
        } else {
            (0, 0)
        };
        b.drained(RATE).await;
        let elapsed = start.elapsed();
        // After timing, reject attempt 130, then reject an
        // oversized message even after advancing to a fresh rate window.
        load.batch(&tx, 1, size).await;
        assert_eq!(load.accepted.get(), RATE);
        load.clock.set(Duration::from_secs(1));
        load.batch(&tx, 1, PAYLOAD + 1).await;
        assert_eq!(load.accepted.get(), RATE);
        assert_eq!(load.attempts.get(), RATE + 2);
        drop(tx);
        for (index, lane) in load.lanes.iter().enumerate() {
            lane.stop();
            let snapshot = if index == 1 { held } else { (0, 0) };
            case.check_and_report(lane, index, snapshot, healthy, elapsed);
        }
        Ok(())
    };
    tokio::try_join!(drive, a.worker(), b.worker())?;
    tokio::join!(a.cancelled.notified(), b.cancelled.notified());
    assert!(a.callback.borrow().is_none() && b.callback.borrow().is_none());
    Ok(())
}

#[test]
fn admission_boundaries() {
    let mut limit = Limit::default();
    assert!(!limit.accept(Duration::ZERO, PAYLOAD + 1));
    for _ in 0..RATE {
        assert!(limit.accept(Duration::ZERO, PAYLOAD));
    }
    assert!(!limit.accept(Duration::from_millis(999), 1));
    assert!(limit.accept(Duration::from_secs(1), 1));
}

#[tokio::test(flavor = "current_thread")]
async fn bounded_fanout() {
    check(async |executor| {
        let (source, tx) = participant(&executor, "pressure").await?;
        let (left, a) = participant(&executor, "pressure").await?;
        let (right, b) = participant(&executor, "pressure").await?;
        let participants = [tx, a, b];
        let run = async move {
            println!("\npressure mode scenario drop size lane accepted dispatched consumed completed ack dropped peak_slots queue_bytes pending pending_bytes retained_bytes p50_us p95_us healthy_us elapsed_us held_sent held_completed peak_futures consumed_per_s");
            let mut modes = [Mode::Stream, Mode::Ack];
            if std::env::var_os("TOPIC_ACK_FIRST").is_some() {
                modes.reverse();
            }
            for mode in modes {
                trial(&participants, mode, Overflow::Newest, Scenario::Paced, 1024).await?;
                for policy in [Overflow::Newest, Overflow::Oldest] {
                    for size in [256, 1024, 4096] {
                        trial(&participants, mode, policy, Scenario::Held, size).await?;
                        trial(&participants, mode, policy, Scenario::Burst, size).await?;
                    }
                }
            }
            drop(participants);
            Ok(())
        };
        tokio::try_join!(
            run,
            check_exit("load", &source),
            check_exit("left", &left),
            check_exit("right", &right)
        )?;
        Ok(())
    })
    .await;
}
