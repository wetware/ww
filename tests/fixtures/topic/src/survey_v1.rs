//! Ordinary P3 Survey v1 discovery Cell.
use crate::{
    survey_v1_engine::{Action, Config, ConfigError, Engine, OpResult, Timing, WarningKind},
    survey_v1_fixture_capnp::{
        command, config_server as config_capnp, connectivity, control, interfaces, survey_sink,
        Transport as FixtureTransport, WarningKind as FixtureWarningKind,
    },
    survey_v1_wire::{self, Transport},
};
use capnp::capability::FromClientHook;
use futures::{channel::mpsc, future::LocalBoxFuture, FutureExt, StreamExt};
use membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    rc::Rc,
    time::Instant,
};
use system::{
    discovery_capnp::{datagram, socket_address},
    system_capnp::membrane::Client as Membrane,
    topic_capnp::{consumer, publisher, subscriber, subscription, topic},
};

type Topic = topic::Client<datagram::Owned>;
type Subscriber = subscriber::Client<datagram::Owned>;
type Sink = survey_sink::Client;

const INBOX_CAPACITY: usize = 32;

/// Consecutive non-terminal watch/control failures tolerated before the Cell
/// shuts down cleanly. Transient failures (e.g. Overloaded) re-arm from the
/// last known revision and must not kill the Cell.
const WATCH_FAILURE_LIMIT: u32 = 4;

struct Inbound {
    generation: u64,
    bytes: Vec<u8>,
    source: SocketAddr,
}

enum Command {
    Advance(u64),
    Exit,
    ResetMetrics,
    ReportMetrics,
}

struct InterfaceRow {
    generation: u64,
    topic: Topic,
    sink: Sink,
    listen_suffixes: Vec<Vec<u8>>,
}

struct Snapshot {
    revision: u64,
    rows: Vec<InterfaceRow>,
}

struct InterfaceRuntime {
    handle: subscription::Client,
    publisher: publisher::Client,
    sink: Sink,
}

#[derive(Default)]
struct PhaseMetrics {
    decode_nanos: Cell<u64>,
    state_nanos: Cell<u64>,
    encode_nanos: Cell<u64>,
    publish_nanos: Cell<u64>,
    sink_nanos: Cell<u64>,
    callback_nanos: Cell<u64>,
    callbacks: Cell<u64>,
    inbound: Cell<u64>,
    inbox_drops: Cell<u64>,
    subscriptions_started: Cell<u64>,
    subscriptions_cancelled: Cell<u64>,
}

impl PhaseMetrics {
    fn reset(&self) {
        for slot in [
            &self.decode_nanos,
            &self.state_nanos,
            &self.encode_nanos,
            &self.publish_nanos,
            &self.sink_nanos,
            &self.callback_nanos,
            &self.callbacks,
            &self.inbound,
            &self.inbox_drops,
            &self.subscriptions_started,
            &self.subscriptions_cancelled,
        ] {
            slot.set(0);
        }
    }

    fn add(slot: &Cell<u64>, start: Option<Instant>) {
        if let Some(start) = start {
            slot.set(slot.get().saturating_add(start.elapsed().as_nanos() as u64));
        }
    }

    fn inc(slot: &Cell<u64>) {
        slot.set(slot.get().saturating_add(1));
    }
}

struct Receiver {
    generation: u64,
    inbox: RefCell<mpsc::Sender<Inbound>>,
    metrics: Rc<PhaseMetrics>,
    measure: bool,
}

impl consumer::Server<datagram::Owned> for Receiver {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<datagram::Owned>,
        _: consumer::ConsumeResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        let start = self.measure.then(Instant::now);
        let outcome = (|| -> capnp::Result<()> {
            let message = params.get()?.get_msg()?;
            let bytes = message.get_data()?.to_vec();
            let source = parse_source(&message)?;
            if self.measure {
                PhaseMetrics::inc(&self.metrics.callbacks);
            }
            let event = Inbound {
                generation: self.generation,
                bytes,
                source,
            };
            if self.inbox.borrow_mut().try_send(event).is_err() && self.measure {
                PhaseMetrics::inc(&self.metrics.inbox_drops);
            }
            Ok(())
        })();
        if self.measure {
            PhaseMetrics::add(&self.metrics.callback_nanos, start);
        }
        outcome
    }
}

fn parse_source(message: &datagram::Reader<'_>) -> capnp::Result<SocketAddr> {
    let source = message.get_source()?;
    let port = source.get_port();
    match source.which()? {
        socket_address::Ipv4(ip) => Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port)),
        socket_address::Ipv6(bytes) => {
            let bytes = bytes?;
            if bytes.len() != 16 {
                return Err(capnp::Error::failed("invalid IPv6 source length".into()));
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(bytes);
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
    }
}

async fn load_config(client: config_capnp::Client) -> capnp::Result<(Config, bool, bool)> {
    let reply = client.get_request().send().promise.await?;
    let config = reply.get()?.get_config()?;
    let mut retry_offsets_ms = Vec::new();
    for offset in config.get_retry_offsets_ms()?.iter() {
        retry_offsets_ms.push(offset);
    }
    Ok((
        Config {
            local_peer: config.get_peer_id()?.to_vec(),
            local_origin: config.get_origin(),
            seed: config.get_seed(),
            timing: Timing {
                startup_jitter_min_ms: config.get_startup_jitter_min_ms(),
                startup_jitter_max_ms: config.get_startup_jitter_max_ms(),
                reply_delay_max_ms: config.get_reply_delay_max_ms(),
                refresh_min_ms: config.get_refresh_min_ms(),
                refresh_max_ms: config.get_refresh_max_ms(),
                suppression: usize::from(config.get_suppression()),
                retry_offsets_ms,
                warning_interval_ms: config.get_warning_interval_ms(),
            },
        },
        config.get_measure(),
        config.get_progress(),
    ))
}

fn config_error(error: ConfigError) -> capnp::Error {
    capnp::Error::failed(format!("invalid Survey config: {error:?}"))
}

fn terminal(error: &capnp::Error) -> bool {
    membrane::call_failure_code(error).is_some() || error.kind == capnp::ErrorKind::Disconnected
}

/// Cancel one subscription and await its settling. Terminal errors mean the
/// target is already gone. The counter records settled cancellations only.
async fn cancel_subscription(
    runtime: &InterfaceRuntime,
    metrics: &PhaseMetrics,
) -> capnp::Result<()> {
    let cancelled = runtime.handle.cancel_request().send().promise.await;
    let settled = match cancelled {
        Ok(_) => match runtime.handle.wait_request().send().promise.await {
            Ok(_) => true,
            Err(error) if terminal(&error) => true,
            Err(error) => return Err(error),
        },
        Err(error) if terminal(&error) => true,
        Err(error) => return Err(error),
    };
    if settled {
        PhaseMetrics::inc(&metrics.subscriptions_cancelled);
    }
    Ok(())
}

/// Best-effort cancellation of every live subscription on clean-exit paths.
async fn cancel_all(
    runtimes: &BTreeMap<u64, InterfaceRuntime>,
    metrics: &PhaseMetrics,
) {
    for runtime in runtimes.values() {
        let _ = cancel_subscription(runtime, metrics).await;
    }
}

fn classify_error(error: &capnp::Error) -> OpResult {
    if error.kind == capnp::ErrorKind::Overloaded {
        return OpResult::Saturated;
    }
    match membrane::call_failure_code(error) {
        Some(membrane::CallFailureCode::TargetRevoked)
        | Some(membrane::CallFailureCode::StaleEpoch) => OpResult::Revoked,
        _ if error.kind == capnp::ErrorKind::Failed => OpResult::Invalid,
        _ => OpResult::Failed,
    }
}

fn next_command(control: control::Client) -> LocalBoxFuture<'static, capnp::Result<Command>> {
    async move {
        let reply = control.next_request().send().promise.await?;
        let command = reply.get()?.get_command()?;
        Ok(match command.which()? {
            command::Advance(ms) => Command::Advance(ms),
            command::Exit(()) => Command::Exit,
            command::ResetMetrics(()) => Command::ResetMetrics,
            command::ReportMetrics(()) => Command::ReportMetrics,
        })
    }
    .boxed_local()
}

fn watch_interfaces(
    client: interfaces::Client,
    after: u64,
) -> LocalBoxFuture<'static, capnp::Result<Snapshot>> {
    async move {
        let mut call = client.watch_request();
        call.get().set_after(after);
        let reply = call.send().promise.await?;
        let snapshot = reply.get()?;
        let mut rows = Vec::new();
        for row in snapshot.get_interfaces()? {
            let topic: Topic = row.get_topic().get_as_capability()?;
            let sink = row.get_sink()?;
            let mut listen_suffixes = Vec::new();
            for suffix in row.get_listen_suffixes()?.iter() {
                listen_suffixes.push(
                    suffix
                        .map_err(|_| capnp::Error::failed("suffix".into()))?
                        .to_vec(),
                );
            }
            rows.push(InterfaceRow {
                generation: row.get_generation(),
                topic,
                sink,
                listen_suffixes,
            });
        }
        Ok(Snapshot {
            revision: snapshot.get_revision(),
            rows,
        })
    }
    .boxed_local()
}

fn watch_connectivity(
    client: connectivity::Client,
    after: u64,
) -> LocalBoxFuture<'static, capnp::Result<(u64, bool)>> {
    async move {
        let mut call = client.watch_request();
        call.get().set_after(after);
        let reply = call.send().promise.await?;
        let snapshot = reply.get()?;
        Ok((snapshot.get_revision(), snapshot.get_connected()))
    }
    .boxed_local()
}

async fn report(
    control: &control::Client,
    tick: u64,
    next_deadline: Option<u64>,
) -> capnp::Result<()> {
    let mut call = control.progress_request();
    call.get().set_tick(tick);
    call.get()
        .set_next_deadline_ms(next_deadline.unwrap_or(u64::MAX));
    call.send().promise.await?;
    Ok(())
}

async fn report_metrics(
    control: &control::Client,
    metrics: &PhaseMetrics,
    engine: &Engine,
) -> capnp::Result<()> {
    let counters = engine.counters();
    let mut call = control.report_request();
    {
        let mut out = call.get().init_metrics();
        out.set_decode_nanos(metrics.decode_nanos.get());
        out.set_state_nanos(metrics.state_nanos.get());
        out.set_encode_nanos(metrics.encode_nanos.get());
        out.set_publish_nanos(metrics.publish_nanos.get());
        out.set_sink_nanos(metrics.sink_nanos.get());
        out.set_callback_nanos(metrics.callback_nanos.get());
        out.set_callbacks(metrics.callbacks.get());
        out.set_inbound(metrics.inbound.get());
        out.set_publishes(counters.publish_attempted);
        out.set_nominations(counters.sink_attempted);
        out.set_inbox_drops(metrics.inbox_drops.get());
        out.set_inbound_valid(counters.inbound_valid);
        out.set_inbound_malformed(counters.inbound_malformed);
        out.set_inbound_ineligible(counters.inbound_ineligible);
        out.set_inbound_self(counters.inbound_self);
        out.set_requests_scheduled(counters.requests_scheduled);
        out.set_replies_suppressed(counters.replies_suppressed);
        out.set_publish_attempted(counters.publish_attempted);
        out.set_publish_admitted(counters.publish_admitted);
        out.set_publish_saturated(counters.publish_saturated);
        out.set_publish_revoked(counters.publish_revoked);
        out.set_publish_invalid(counters.publish_invalid);
        out.set_publish_failed(counters.publish_failed);
        out.set_sink_attempted(counters.sink_attempted);
        out.set_sink_admitted(counters.sink_admitted);
        out.set_sink_saturated(counters.sink_saturated);
        out.set_sink_revoked(counters.sink_revoked);
        out.set_sink_invalid(counters.sink_invalid);
        out.set_sink_failed(counters.sink_failed);
        out.set_warnings_emitted(counters.warnings_emitted);
        out.set_subscriptions_started(metrics.subscriptions_started.get());
        out.set_subscriptions_cancelled(metrics.subscriptions_cancelled.get());
    }
    call.send().promise.await?;
    Ok(())
}

fn set_address(
    address: &mut crate::survey_v1_fixture_capnp::address::Builder<'_>,
    destination: SocketAddr,
) {
    match destination.ip() {
        IpAddr::V4(ip) => address.set_ipv4(ip.into()),
        IpAddr::V6(ip) => address.set_ipv6(&ip.octets()),
    }
    address.set_port(destination.port());
}

async fn execute_actions(
    mut queue: std::collections::VecDeque<Action>,
    runtimes: &BTreeMap<u64, InterfaceRuntime>,
    engine: &mut Engine,
    control: &control::Client,
    metrics: &PhaseMetrics,
    measure: bool,
    now_ms: u64,
) -> capnp::Result<()> {
    while let Some(action) = queue.pop_front() {
        let mut follow = Vec::new();
        match action {
            Action::Publish { generation, packet } => {
                let Some(runtime) = runtimes.get(&generation) else {
                    continue;
                };
                let start = measure.then(Instant::now);
                let bytes = match survey_v1_wire::encode(&packet) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        engine.record_publish(generation, OpResult::Invalid, now_ms, &mut follow);
                        for action in follow {
                            queue.push_back(action);
                        }
                        continue;
                    }
                };
                if measure {
                    PhaseMetrics::add(&metrics.encode_nanos, start);
                }
                let start = measure.then(Instant::now);
                let mut call = runtime.publisher.publish_request();
                call.get().set_msg(&bytes);
                let result = call.send().promise.await;
                if measure {
                    PhaseMetrics::add(&metrics.publish_nanos, start);
                }
                let outcome = result
                    .as_ref()
                    .map_or_else(classify_error, |_| OpResult::Admitted);
                engine.record_publish(generation, outcome, now_ms, &mut follow);
            }
            Action::Nominate {
                generation,
                peer_id,
                transport,
                destination,
            } => {
                let Some(runtime) = runtimes.get(&generation) else {
                    continue;
                };
                let start = measure.then(Instant::now);
                let mut call = runtime.sink.submit_request();
                {
                    let mut request = call.get();
                    request.set_peer_id(&peer_id);
                    request.set_transport(match transport {
                        Transport::Tcp => FixtureTransport::Tcp,
                        Transport::QuicV1 => FixtureTransport::QuicV1,
                    });
                    set_address(&mut request.reborrow().init_destination(), destination);
                }
                let result = call.send().promise.await;
                if measure {
                    PhaseMetrics::add(&metrics.sink_nanos, start);
                }
                let outcome = result
                    .as_ref()
                    .map_or_else(classify_error, |_| OpResult::Admitted);
                engine.record_sink(generation, outcome, now_ms, &mut follow);
            }
            Action::Warn {
                kind,
                now_ms,
                dropped,
            } => {
                let mut call = control.warn_request();
                {
                    let mut request = call.get();
                    request.set_kind(match kind {
                        WarningKind::PublishSaturated => FixtureWarningKind::PublishSaturated,
                        WarningKind::SinkSaturated => FixtureWarningKind::SinkSaturated,
                    });
                    request.set_now_ms(now_ms);
                    request.set_dropped(dropped);
                }
                let _ = call.send().promise.await;
            }
        }
        for action in follow {
            queue.push_back(action);
        }
    }
    Ok(())
}

async fn reconcile(
    snapshot: Snapshot,
    runtimes: &mut BTreeMap<u64, InterfaceRuntime>,
    engine: &mut Engine,
    inbox: &mpsc::Sender<Inbound>,
    metrics: &Rc<PhaseMetrics>,
    measure: bool,
    now_ms: u64,
    _actions: &mut Vec<Action>,
) -> capnp::Result<()> {
    let keep: std::collections::BTreeSet<u64> =
        snapshot.rows.iter().map(|row| row.generation).collect();
    let removed: Vec<u64> = runtimes
        .keys()
        .copied()
        .filter(|generation| !keep.contains(generation))
        .collect();
    for generation in removed {
        engine.remove_interface(generation);
        if let Some(runtime) = runtimes.remove(&generation) {
            cancel_subscription(&runtime, metrics).await?;
        }
    }
    for row in snapshot.rows {
        if runtimes.contains_key(&row.generation) {
            // Listener metadata is data only. An invalid update drops the
            // affected work and preserves the previous suffixes and grants;
            // it must not kill the Cell.
            if engine
                .listen_suffixes_changed(row.generation, row.listen_suffixes)
                .is_err()
            {
                continue;
            }
            continue;
        }
        // A replacement gets a fresh generation (ratified 2026-12-24).
        // Validate the suffix whitelist before subscribing so an invalid row
        // is dropped without creating or leaking a subscription.
        if !Engine::valid_listen_suffixes(&row.listen_suffixes) {
            continue;
        }
        let policy = MethodProfile::new()
            .allow_method(consumer::Client::<datagram::Owned>::consume_request)
            .unwrap()
            .build();
        let callback: consumer::Client<datagram::Owned> = capnp_rpc::new_client(Receiver {
            generation: row.generation,
            inbox: RefCell::new(inbox.clone()),
            metrics: metrics.clone(),
            measure,
        });
        let mut subscribe = row
            .topic
            .clone()
            .cast_to::<Subscriber>()
            .subscribe_request();
        subscribe
            .get()
            .set_consumer(membrane_with_guarded_handoff(callback, Rc::new(policy)));
        match subscribe.send().promise.await {
            Ok(reply) => match reply.get()?.get_subscription() {
                Ok(handle) => {
                    let runtime = InterfaceRuntime {
                        handle,
                        publisher: row.topic.cast_to(),
                        sink: row.sink,
                    };
                    if engine
                        .add_interface(row.generation, row.listen_suffixes, now_ms)
                        .is_err()
                    {
                        // Unreachable after pre-validation; keep the no-leak
                        // invariant if the contract ever changes.
                        cancel_subscription(&runtime, metrics).await?;
                        continue;
                    }
                    PhaseMetrics::inc(&metrics.subscriptions_started);
                    runtimes.insert(row.generation, runtime);
                }
                Err(error) if terminal(&error) => {}
                Err(error) => return Err(error),
            },
            Err(error) if terminal(&error) => {}
            Err(error) if error.kind == capnp::ErrorKind::Overloaded => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) async fn run(membrane: Membrane) -> capnp::Result<()> {
    let reply = membrane.graft_request().send().promise.await?;
    let graft = reply.get()?;
    assert!(!graft.has_network() && !graft.has_routing() && !graft.has_runtime());
    assert!(!graft.has_authority() && !graft.has_identity() && !graft.has_stat());
    let extras = graft.get_extras()?;
    let interfaces: interfaces::Client = system::get_extra(&extras, "interfaces")?;
    let connectivity: connectivity::Client = system::get_extra(&extras, "connectivity")?;
    let config_client: config_capnp::Client = system::get_extra(&extras, "config")?;
    let control: control::Client = system::get_extra(&extras, "control")?;
    let (config, measure, progress) = load_config(config_client).await?;
    let (mut connection_revision, connected) =
        watch_connectivity(connectivity.clone(), 0).await?;
    let mut engine = Engine::new(config, connected).map_err(config_error)?;
    let metrics = Rc::new(PhaseMetrics::default());
    let (sender, mut inbox) = mpsc::channel(INBOX_CAPACITY);
    let mut runtimes = BTreeMap::new();
    let initial = watch_interfaces(interfaces.clone(), 0).await?;
    let mut interface_revision = initial.revision;
    let mut iface_watch_failures = 0u32;
    let mut conn_watch_failures = 0u32;
    let mut command_failures = 0u32;
    let mut actions = Vec::new();
    reconcile(
        initial,
        &mut runtimes,
        &mut engine,
        &sender,
        &metrics,
        measure,
        0,
        &mut actions,
    )
    .await?;
    execute_actions(
        actions.into(),
        &runtimes,
        &mut engine,
        &control,
        &metrics,
        measure,
        0,
    )
    .await?;
    let _keepalive = sender.clone();
    let mut iface_watch = watch_interfaces(interfaces.clone(), interface_revision).fuse();
    let mut conn_watch = watch_connectivity(connectivity.clone(), connection_revision).fuse();
    let mut command = next_command(control.clone()).fuse();
    let mut now = 0u64;
    let mut tick = 0u64;
    report(&control, tick, engine.next_deadline()).await?;

    loop {
        let mut incoming = inbox.next().fuse();
        futures::select! {
            result = iface_watch => {
                match result {
                    Ok(snapshot) => {
                        let revision = snapshot.revision;
                        let mut actions = Vec::new();
                        reconcile(snapshot, &mut runtimes, &mut engine, &sender, &metrics, measure, now, &mut actions).await?;
                        execute_actions(actions.into(), &runtimes, &mut engine, &control, &metrics, measure, now).await?;
                        tick += 1;
                        report(&control, tick, engine.next_deadline()).await?;
                        interface_revision = revision;
                        iface_watch_failures = 0;
                        iface_watch = watch_interfaces(interfaces.clone(), revision).fuse();
                    }
                    Err(error) if terminal(&error) => {
                        // Clean shutdown: cancel live subscriptions first.
                        cancel_all(&runtimes, &metrics).await;
                        return Ok(());
                    }
                    Err(_) => {
                        // Transient watch failures (e.g. Overloaded) must not
                        // kill the Cell. Re-arm from the last known revision;
                        // the server answers immediately for stale revisions,
                        // so no update is lost. Persistent failure shuts down
                        // cleanly after a bound.
                        iface_watch_failures += 1;
                        if iface_watch_failures >= WATCH_FAILURE_LIMIT {
                            cancel_all(&runtimes, &metrics).await;
                            return Ok(());
                        }
                        iface_watch =
                            watch_interfaces(interfaces.clone(), interface_revision).fuse();
                    }
                }
            }
            result = conn_watch => {
                match result {
                    Ok((revision, connected)) => {
                        let mut actions = Vec::new();
                        let start = measure.then(Instant::now);
                        engine.set_connected(now, connected, &mut actions);
                        if measure {
                            PhaseMetrics::add(&metrics.state_nanos, start);
                        }
                        execute_actions(actions.into(), &runtimes, &mut engine, &control, &metrics, measure, now).await?;
                        tick += 1;
                        report(&control, tick, engine.next_deadline()).await?;
                        connection_revision = revision;
                        conn_watch_failures = 0;
                        conn_watch = watch_connectivity(connectivity.clone(), revision).fuse();
                    }
                    Err(error) if terminal(&error) => {
                        cancel_all(&runtimes, &metrics).await;
                        return Ok(());
                    }
                    Err(_) => {
                        conn_watch_failures += 1;
                        if conn_watch_failures >= WATCH_FAILURE_LIMIT {
                            cancel_all(&runtimes, &metrics).await;
                            return Ok(());
                        }
                        conn_watch =
                            watch_connectivity(connectivity.clone(), connection_revision).fuse();
                    }
                }
            }
            result = command => {
                let cmd = match result {
                    Ok(command) => {
                        command_failures = 0;
                        command
                    }
                    Err(error) if terminal(&error) => {
                        // Clean shutdown: cancel live subscriptions first.
                        cancel_all(&runtimes, &metrics).await;
                        return Ok(());
                    }
                    Err(_) => {
                        command_failures += 1;
                        if command_failures >= WATCH_FAILURE_LIMIT {
                            cancel_all(&runtimes, &metrics).await;
                            return Ok(());
                        }
                        command = next_command(control.clone()).fuse();
                        continue;
                    }
                };
                match cmd {
                    Command::Advance(delta) => {
                        now = now.saturating_add(delta);
                        let mut actions = Vec::new();
                        let start = measure.then(Instant::now);
                        engine.advance_to(now, &mut actions);
                        if measure {
                            PhaseMetrics::add(&metrics.state_nanos, start);
                        }
                        execute_actions(actions.into(), &runtimes, &mut engine, &control, &metrics, measure, now).await?;
                        tick += 1;
                        report(&control, tick, engine.next_deadline()).await?;
                        command = next_command(control.clone()).fuse();
                    }
                    Command::Exit => {
                        for runtime in runtimes.values() {
                            cancel_subscription(runtime, &metrics).await?;
                        }
                        if measure {
                            let _ = report_metrics(&control, &metrics, &engine).await;
                        }
                        return Ok(());
                    }
                    Command::ResetMetrics => {
                        metrics.reset();
                        engine.reset_counters();
                        tick += 1;
                        report(&control, tick, engine.next_deadline()).await?;
                        command = next_command(control.clone()).fuse();
                    }
                    Command::ReportMetrics => {
                        if measure {
                            let _ = report_metrics(&control, &metrics, &engine).await;
                        }
                        tick += 1;
                        report(&control, tick, engine.next_deadline()).await?;
                        command = next_command(control.clone()).fuse();
                    }
                }
            }
            item = incoming => {
                if let Some(event) = item {
                    if measure {
                        PhaseMetrics::inc(&metrics.inbound);
                    }
                    let mut actions = Vec::new();
                    let start = measure.then(Instant::now);
                    let _ = engine.receive(now, event.generation, &event.bytes, event.source, &mut actions);
                    if measure {
                        PhaseMetrics::add(&metrics.state_nanos, start);
                    }
                    execute_actions(actions.into(), &runtimes, &mut engine, &control, &metrics, measure, now).await?;
                    tick += 1;
                    if progress {
                        report(&control, tick, engine.next_deadline()).await?;
                    }
                }
            }
        }
    }
}
