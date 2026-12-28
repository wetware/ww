//! Production discovery Cell over the shared discovery capability contracts.
//!
//! The Cell receives `discovery.interfaces` and `discovery.connectivity`
//! through its bootstrap Membrane extras. It grants no authority, owns no
//! sockets and performs no dialing. Origin and timing randomness come from the
//! deployment-supplied [`Entropy`] and [`Clock`] implementations; production
//! uses WASI randomness and the WASI monotonic clock.

use crate::{
    engine::{Action, Config, ConfigError, Engine, OpResult, Timing, WarningKind},
    wire,
};
use capnp::capability::FromClientHook;
use futures::{
    channel::mpsc,
    future::{pending, LocalBoxFuture},
    FutureExt, StreamExt,
};
use membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    rc::Rc,
};
use system::{
    discovery_capnp::{candidate_sink, connectivity, datagram, interfaces, socket_address},
    topic_capnp::{consumer, publisher, subscriber, subscription, topic},
};

type Topic = topic::Client<datagram::Owned>;
type Subscriber = subscriber::Client<datagram::Owned>;
type Sink = candidate_sink::Client;

const INBOX_CAPACITY: usize = 32;
const WATCH_FAILURE_LIMIT: u32 = 4;

/// Monotonic millisecond clock and wait primitive for one Cell run.
pub trait Clock: Clone + 'static {
    /// Milliseconds elapsed since the Cell started.
    fn now_ms(&self) -> u64;
    /// Wait until the Cell-relative deadline in milliseconds has passed.
    fn wait_until_ms(&self, deadline_ms: u64) -> LocalBoxFuture<'static, ()>;
}

/// Runtime entropy source for the independent Survey origin and per-generation
/// timing seed.
pub trait Entropy {
    fn next_u64(&mut self) -> u64;
}

struct Inbound {
    generation: u64,
    bytes: Vec<u8>,
    source: SocketAddr,
}

struct InterfaceRow {
    generation: u64,
    topic: Topic,
    sink: Sink,
    // None marks invalid metadata. Existing generations keep their previous
    // suffixes and grants; fresh rows are dropped before subscribing.
    listen_suffixes: Option<Vec<Vec<u8>>>,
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

struct Receiver {
    generation: u64,
    inbox: RefCell<mpsc::Sender<Inbound>>,
}

impl consumer::Server<datagram::Owned> for Receiver {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<datagram::Owned>,
        _: consumer::ConsumeResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        let message = params.get()?.get_msg()?;
        let data = message.get_data()?;
        // Bound the Cell-owned copy. An oversized datagram is delivered as an
        // empty malformed frame so the engine counts and drops it without an
        // unbounded allocation.
        let bytes = if data.len() > wire::MAX_PACKET_BYTES {
            Vec::new()
        } else {
            data.to_vec()
        };
        let source = parse_source(&message)?;
        let _ = self.inbox.borrow_mut().try_send(Inbound {
            generation: self.generation,
            bytes,
            source,
        });
        Ok(())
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

fn config_error(error: ConfigError) -> capnp::Error {
    capnp::Error::failed(format!("invalid Survey config: {error:?}"))
}

fn terminal(error: &capnp::Error) -> bool {
    membrane::call_failure_code(error).is_some() || error.kind == capnp::ErrorKind::Disconnected
}

async fn cancel_subscription(runtime: &InterfaceRuntime) -> capnp::Result<()> {
    let cancelled = runtime.handle.cancel_request().send().promise.await;
    match cancelled {
        Ok(_) => match runtime.handle.wait_request().send().promise.await {
            Ok(_) => Ok(()),
            Err(error) if terminal(&error) => Ok(()),
            Err(error) => Err(error),
        },
        Err(error) if terminal(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

async fn cancel_all(runtimes: &BTreeMap<u64, InterfaceRuntime>) {
    for runtime in runtimes.values() {
        let _ = cancel_subscription(runtime).await;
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
            let topic = row.get_topic()?;
            let sink = row.get_sink()?;
            let list = row.get_listen_suffixes()?;
            let listen_suffixes = if list.len() as usize > wire::MAX_TRANSPORTS {
                None
            } else {
                let mut suffixes = Vec::with_capacity(list.len() as usize);
                let mut valid = true;
                for suffix in list.iter() {
                    let suffix = suffix.map_err(|_| capnp::Error::failed("suffix".into()))?;
                    if suffix.len() > wire::MAX_TRANSPORT_SUFFIX_BYTES {
                        valid = false;
                        break;
                    }
                    suffixes.push(suffix.to_vec());
                }
                valid.then_some(suffixes)
            };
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

fn set_address(destination: &mut socket_address::Builder<'_>, address: SocketAddr) {
    match address.ip() {
        IpAddr::V4(ip) => destination.set_ipv4(ip.into()),
        IpAddr::V6(ip) => destination.set_ipv6(&ip.octets()),
    }
    destination.set_port(address.port());
}

fn report_warning(kind: WarningKind, now_ms: u64, dropped: u64) {
    let operation = match kind {
        WarningKind::PublishSaturated => "publish",
        WarningKind::SinkSaturated => "submit",
    };
    eprintln!("[discovery] {operation} saturated: dropped {dropped} at {now_ms} ms");
}

async fn execute_actions(
    mut queue: std::collections::VecDeque<Action>,
    runtimes: &BTreeMap<u64, InterfaceRuntime>,
    engine: &mut Engine,
    now_ms: u64,
) -> capnp::Result<()> {
    while let Some(action) = queue.pop_front() {
        let mut follow = Vec::new();
        match action {
            Action::Publish { generation, packet } => {
                let Some(runtime) = runtimes.get(&generation) else {
                    continue;
                };
                let bytes = match wire::encode(&packet) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        engine.record_publish(generation, OpResult::Invalid, now_ms, &mut follow);
                        queue.extend(follow);
                        continue;
                    }
                };
                let mut call = runtime.publisher.publish_request();
                call.get().set_msg(&bytes);
                let result = call.send().promise.await;
                let outcome = result
                    .as_ref()
                    .map_or_else(classify_error, |_| OpResult::Admitted);
                engine.record_publish(generation, outcome, now_ms, &mut follow);
            }
            Action::Nominate {
                generation,
                peer_id,
                targets,
            } => {
                let Some(runtime) = runtimes.get(&generation) else {
                    continue;
                };
                let mut call = runtime.sink.submit_request();
                {
                    let mut request = call.get();
                    request.set_peer_id(&peer_id);
                    let mut candidates = request.reborrow().init_candidates(targets.len() as u32);
                    for (index, target) in targets.iter().enumerate() {
                        let mut candidate = candidates.reborrow().get(index as u32);
                        candidate.set_transport(target.transport);
                        let mut destination = candidate.init_destination();
                        set_address(&mut destination, target.destination);
                    }
                }
                let result = call.send().promise.await;
                let outcome = result
                    .as_ref()
                    .map_or_else(classify_error, |_| OpResult::Admitted);
                engine.record_sink(generation, outcome, now_ms, &mut follow);
            }
            Action::Warn {
                kind,
                now_ms,
                dropped,
            } => report_warning(kind, now_ms, dropped),
        }
        queue.extend(follow);
    }
    Ok(())
}

async fn reconcile(
    snapshot: Snapshot,
    runtimes: &mut BTreeMap<u64, InterfaceRuntime>,
    engine: &mut Engine,
    inbox: &mpsc::Sender<Inbound>,
    now_ms: u64,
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
            cancel_subscription(&runtime).await?;
        }
    }
    for row in snapshot.rows {
        if runtimes.contains_key(&row.generation) {
            if let Some(suffixes) = row.listen_suffixes {
                let _ = engine.listen_suffixes_changed(row.generation, suffixes);
            }
            continue;
        }
        let Some(suffixes) = row.listen_suffixes else {
            continue;
        };
        if !Engine::valid_listen_suffixes(&suffixes) {
            continue;
        }
        let policy = MethodProfile::new()
            .allow_method(consumer::Client::<datagram::Owned>::consume_request)
            .unwrap()
            .build();
        let callback: consumer::Client<datagram::Owned> = capnp_rpc::new_client(Receiver {
            generation: row.generation,
            inbox: RefCell::new(inbox.clone()),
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
                        .add_interface(row.generation, suffixes, now_ms)
                        .is_err()
                    {
                        cancel_subscription(&runtime).await?;
                        continue;
                    }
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

/// Run one production discovery Cell against the supplied capability clients.
pub async fn serve<C: Clock, E: Entropy>(
    interfaces: interfaces::Client,
    connectivity: connectivity::Client,
    peer_id: Vec<u8>,
    clock: C,
    mut entropy: E,
) -> capnp::Result<()> {
    let (mut connection_revision, connected) = watch_connectivity(connectivity.clone(), 0).await?;
    let config = Config {
        local_peer: peer_id,
        local_origin: entropy.next_u64() as u32,
        seed: entropy.next_u64(),
        timing: Timing::default(),
    };
    let mut engine = Engine::new(config, connected).map_err(config_error)?;
    let (sender, mut inbox) = mpsc::channel(INBOX_CAPACITY);
    let mut runtimes = BTreeMap::new();
    let initial = watch_interfaces(interfaces.clone(), 0).await?;
    let mut interface_revision = initial.revision;
    let mut now = clock.now_ms();
    reconcile(initial, &mut runtimes, &mut engine, &sender, now).await?;
    let _keepalive = sender.clone();
    let mut iface_watch = watch_interfaces(interfaces.clone(), interface_revision).fuse();
    let mut conn_watch = watch_connectivity(connectivity.clone(), connection_revision).fuse();
    let mut iface_watch_failures = 0u32;
    let mut conn_watch_failures = 0u32;

    loop {
        let next_deadline = engine.next_deadline();
        if let Some(deadline) = next_deadline {
            let now = clock.now_ms();
            if deadline <= now {
                let mut actions = Vec::new();
                engine.advance_to(now, &mut actions);
                execute_actions(actions.into(), &runtimes, &mut engine, now).await?;
                continue;
            }
        }
        let timer_clock = clock.clone();
        let mut timer = async move {
            match next_deadline {
                Some(deadline) => timer_clock.wait_until_ms(deadline).await,
                None => pending().await,
            }
        }
        .boxed_local()
        .fuse();
        let mut incoming = inbox.next().fuse();
        futures::select! {
            result = iface_watch => {
                match result {
                    Ok(snapshot) => {
                        now = clock.now_ms();
                        let revision = snapshot.revision;
                        reconcile(snapshot, &mut runtimes, &mut engine, &sender, now).await?;
                        interface_revision = revision;
                        iface_watch_failures = 0;
                        iface_watch = watch_interfaces(interfaces.clone(), revision).fuse();
                    }
                    Err(error) if terminal(&error) => {
                        cancel_all(&runtimes).await;
                        return Ok(());
                    }
                    Err(_) => {
                        iface_watch_failures += 1;
                        if iface_watch_failures >= WATCH_FAILURE_LIMIT {
                            cancel_all(&runtimes).await;
                            return Ok(());
                        }
                        iface_watch = watch_interfaces(interfaces.clone(), interface_revision).fuse();
                    }
                }
            }
            result = conn_watch => {
                match result {
                    Ok((revision, connected)) => {
                        now = clock.now_ms();
                        let mut actions = Vec::new();
                        engine.set_connected(now, connected, &mut actions);
                        execute_actions(actions.into(), &runtimes, &mut engine, now).await?;
                        connection_revision = revision;
                        conn_watch_failures = 0;
                        conn_watch = watch_connectivity(connectivity.clone(), revision).fuse();
                    }
                    Err(error) if terminal(&error) => {
                        cancel_all(&runtimes).await;
                        return Ok(());
                    }
                    Err(_) => {
                        conn_watch_failures += 1;
                        if conn_watch_failures >= WATCH_FAILURE_LIMIT {
                            cancel_all(&runtimes).await;
                            return Ok(());
                        }
                        conn_watch = watch_connectivity(connectivity.clone(), connection_revision).fuse();
                    }
                }
            }
            item = incoming => {
                if let Some(event) = item {
                    now = clock.now_ms();
                    let mut actions = Vec::new();
                    let _ = engine.receive(
                        now,
                        event.generation,
                        &event.bytes,
                        event.source,
                        &mut actions,
                    );
                    execute_actions(actions.into(), &runtimes, &mut engine, now).await?;
                }
            }
            () = timer => {
                if let Some(deadline) = next_deadline {
                    now = clock.now_ms().max(deadline);
                    let mut actions = Vec::new();
                    engine.advance_to(now, &mut actions);
                    execute_actions(actions.into(), &runtimes, &mut engine, now).await?;
                }
            }
        }
    }
}
