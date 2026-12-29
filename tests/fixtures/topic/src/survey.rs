//! Ordinary P3 discovery Cell for the fixture-local Survey experiment.
use crate::{
    survey_engine::{self, Action, Config, Engine, Timing},
    survey_fixture_capnp::{command, config as config_capnp, control},
};
use capnp::capability::FromClientHook;
use futures::{
    channel::mpsc,
    future::{select, Either},
    StreamExt,
};
use membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::{
    cell::{Cell, RefCell},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    rc::Rc,
    time::Instant,
};
use system::{
    discovery_capnp::{candidate_sink, datagram, socket_address},
    system_capnp::membrane::Client as Membrane,
    topic_capnp::{consumer, publisher, subscriber, subscription, topic},
};

type Topic = topic::Client<datagram::Owned>;
type Subscriber = subscriber::Client<datagram::Owned>;
type CommandFuture = Pin<Box<dyn std::future::Future<Output = capnp::Result<Command>>>>;

const INBOX_CAPACITY: usize = 8;

struct Inbound {
    bytes: Vec<u8>,
    source: SocketAddr,
}

enum Command {
    Advance(u64),
    Contact,
    Exit,
    ResetMetrics,
    ReportMetrics,
}

#[derive(Default)]
struct Metrics {
    decode_nanos: Cell<u64>,
    state_nanos: Cell<u64>,
    encode_nanos: Cell<u64>,
    publish_nanos: Cell<u64>,
    sink_nanos: Cell<u64>,
    callback_nanos: Cell<u64>,
    callbacks: Cell<u64>,
    inbound: Cell<u64>,
    publishes: Cell<u64>,
    nominations: Cell<u64>,
    inbox_drops: Cell<u64>,
}

impl Metrics {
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
            &self.publishes,
            &self.nominations,
            &self.inbox_drops,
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
    inbox: RefCell<mpsc::Sender<Inbound>>,
    metrics: Rc<Metrics>,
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
                Metrics::inc(&self.metrics.callbacks);
            }
            // Acknowledge promptly. The bounded Topic queue is upstream; an
            // overflowing fixture inbox drops this copy instead of waiting.
            if self
                .inbox
                .borrow_mut()
                .try_send(Inbound { bytes, source })
                .is_err()
                && self.measure
            {
                Metrics::inc(&self.metrics.inbox_drops);
            }
            Ok(())
        })();
        if self.measure {
            Metrics::add(&self.metrics.callback_nanos, start);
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
    let codec = match config.get_codec()? {
        crate::survey_fixture_capnp::Codec::CapnpPacked => survey_engine::Codec::CapnpPacked,
        crate::survey_fixture_capnp::Codec::Compact => survey_engine::Codec::Compact,
    };
    let mut request_offsets_ms = Vec::new();
    for offset in config.get_request_offsets_ms()?.iter() {
        request_offsets_ms.push(offset);
    }
    Ok((
        Config {
            namespace: config.get_namespace()?.to_vec(),
            local_peer: config.get_peer_id()?.to_vec(),
            local_origin: config.get_origin(),
            tcp_port: config.get_tcp_port(),
            seed: config.get_seed(),
            codec,
            timing: Timing {
                startup_jitter_max_ms: config.get_startup_jitter_max_ms(),
                reply_delay_max_ms: config.get_reply_delay_max_ms(),
                refresh_min_ms: config.get_refresh_min_ms(),
                refresh_max_ms: config.get_refresh_max_ms(),
                suppression: usize::from(config.get_suppression()),
                request_offsets_ms,
            },
        },
        config.get_measure(),
        config.get_progress(),
    ))
}

fn next_command(control: control::Client) -> CommandFuture {
    Box::pin(async move {
        let reply = control.next_request().send().promise.await?;
        let command = reply.get()?.get_command()?;
        Ok(match command.which()? {
            command::Advance(ms) => Command::Advance(ms),
            command::Contact(()) => Command::Contact,
            command::Exit(()) => Command::Exit,
            command::ResetMetrics(()) => Command::ResetMetrics,
            command::ReportMetrics(()) => Command::ReportMetrics,
        })
    })
}

fn terminal(error: &capnp::Error) -> bool {
    membrane::call_failure_code(error).is_some() || error.kind == capnp::ErrorKind::Disconnected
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

async fn report_or_shutdown(
    control: &control::Client,
    tick: u64,
    next_deadline: Option<u64>,
) -> capnp::Result<bool> {
    match report(control, tick, next_deadline).await {
        Ok(()) => Ok(true),
        Err(error) if terminal(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn report_metrics(control: &control::Client, metrics: &Metrics) -> capnp::Result<()> {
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
        out.set_publishes(metrics.publishes.get());
        out.set_nominations(metrics.nominations.get());
        out.set_inbox_drops(metrics.inbox_drops.get());
    }
    call.send().promise.await?;
    Ok(())
}

async fn execute(
    codec: survey_engine::Codec,
    publisher: &publisher::Client,
    sink: &candidate_sink::Client,
    actions: Vec<Action>,
    metrics: &Metrics,
    measure: bool,
) -> capnp::Result<()> {
    for action in actions {
        match action {
            Action::Publish(message) => {
                let start = measure.then(Instant::now);
                let bytes = survey_engine::encode(codec, &message)
                    .map_err(|e| capnp::Error::failed(format!("encode Survey packet: {e:?}")))?;
                if measure {
                    Metrics::add(&metrics.encode_nanos, start);
                }
                let start = measure.then(Instant::now);
                let mut call = publisher.publish_request();
                call.get().set_msg(&bytes);
                // Admission only. Do not retry any failure automatically; the
                // next protocol deadline is the only retry opportunity.
                let _ = call.send().promise.await;
                if measure {
                    Metrics::add(&metrics.publish_nanos, start);
                    Metrics::inc(&metrics.publishes);
                }
            }
            Action::Nominate {
                peer_id,
                destination,
            } => {
                let start = measure.then(Instant::now);
                let mut call = sink.submit_request();
                {
                    let mut request = call.get();
                    request.set_peer_id(&peer_id);
                    let mut candidates = request.init_candidates(1);
                    let mut candidate = candidates.reborrow().get(0);
                    candidate.set_transport(system::discovery_capnp::Transport::Tcp);
                    let mut address = candidate.init_destination();
                    match destination.ip() {
                        IpAddr::V4(ip) => address.set_ipv4(ip.into()),
                        IpAddr::V6(ip) => address.set_ipv6(&ip.octets()),
                    }
                    address.set_port(destination.port());
                }
                let _ = call.send().promise.await;
                if measure {
                    Metrics::add(&metrics.sink_nanos, start);
                    Metrics::inc(&metrics.nominations);
                }
            }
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
    let topic: Topic = system::get_extra(&extras, "topic")?;
    let sink: candidate_sink::Client = system::get_extra(&extras, "sink")?;
    let config_client: config_capnp::Client = system::get_extra(&extras, "config")?;
    let control: control::Client = system::get_extra(&extras, "control")?;
    let (config, measure, progress) = load_config(config_client).await?;
    let codec = config.codec;
    let metrics = Rc::new(Metrics::default());
    let mut engine = Engine::new(config)
        .map_err(|e| capnp::Error::failed(format!("invalid Survey config: {e:?}")))?;

    let (sender, mut inbox) = mpsc::channel(INBOX_CAPACITY);
    let receiver: consumer::Client<datagram::Owned> = capnp_rpc::new_client(Receiver {
        inbox: RefCell::new(sender),
        metrics: metrics.clone(),
        measure,
    });
    let policy = MethodProfile::new()
        .allow_method(consumer::Client::<datagram::Owned>::consume_request)
        .unwrap()
        .build();
    let mut subscribe = topic.clone().cast_to::<Subscriber>().subscribe_request();
    subscribe
        .get()
        .set_consumer(membrane_with_guarded_handoff(receiver, Rc::new(policy)));
    let handle: subscription::Client = subscribe.send().promise.await?.get()?.get_subscription()?;
    let publisher: publisher::Client = topic.cast_to();

    let mut now = 0u64;
    let mut tick = 0u64;
    if !report_or_shutdown(&control, tick, engine.next_deadline()).await? {
        return Ok(());
    }
    let mut pending_command = next_command(control.clone());
    let mut inbox_open = true;

    loop {
        enum Event {
            Command(capnp::Result<Command>),
            Datagram(Option<Inbound>),
        }
        let event = if inbox_open {
            let incoming = Box::pin(inbox.next());
            match select(&mut pending_command, incoming).await {
                Either::Left((command, _incoming)) => Event::Command(command),
                Either::Right((item, _command)) => Event::Datagram(item),
            }
        } else {
            Event::Command((&mut pending_command).await)
        };
        let mut actions = Vec::new();
        match event {
            Event::Command(Ok(command)) => match command {
                Command::Advance(delta) => {
                    now = now.saturating_add(delta);
                    let start = measure.then(Instant::now);
                    engine.advance_to(now, &mut actions);
                    if measure {
                        Metrics::add(&metrics.state_nanos, start);
                    }
                    execute(codec, &publisher, &sink, actions, &metrics, measure).await?;
                    tick += 1;
                    if !report_or_shutdown(&control, tick, engine.next_deadline()).await? {
                        return Ok(());
                    }
                    pending_command = next_command(control.clone());
                }
                Command::Contact => {
                    let start = measure.then(Instant::now);
                    engine.on_contact(now, &mut actions);
                    if measure {
                        Metrics::add(&metrics.state_nanos, start);
                    }
                    execute(codec, &publisher, &sink, actions, &metrics, measure).await?;
                    tick += 1;
                    if !report_or_shutdown(&control, tick, engine.next_deadline()).await? {
                        return Ok(());
                    }
                    pending_command = next_command(control.clone());
                }
                Command::ResetMetrics => {
                    metrics.reset();
                    tick += 1;
                    if !report_or_shutdown(&control, tick, engine.next_deadline()).await? {
                        return Ok(());
                    }
                    pending_command = next_command(control.clone());
                }
                Command::ReportMetrics => {
                    if measure {
                        let _ = report_metrics(&control, &metrics).await;
                    }
                    tick += 1;
                    if !report_or_shutdown(&control, tick, engine.next_deadline()).await? {
                        return Ok(());
                    }
                    pending_command = next_command(control.clone());
                }
                Command::Exit => {
                    if measure {
                        let _ = report_metrics(&control, &metrics).await;
                    }
                    let cancelled = handle.cancel_request().send().promise.await;
                    match cancelled {
                        Ok(_) => match handle.wait_request().send().promise.await {
                            Ok(_) => {}
                            Err(error) if terminal(&error) => {}
                            Err(error) => return Err(error),
                        },
                        Err(error) if terminal(&error) => {
                            // Revocation or epoch retirement already ended it.
                        }
                        Err(error) => return Err(error),
                    }
                    return Ok(());
                }
            },
            Event::Command(Err(error)) if terminal(&error) => return Ok(()),
            Event::Command(Err(error)) => return Err(error),
            Event::Datagram(Some(inbound)) => {
                if measure {
                    Metrics::inc(&metrics.inbound);
                }
                let start = measure.then(Instant::now);
                engine.advance_to(now, &mut actions);
                if measure {
                    Metrics::add(&metrics.state_nanos, start);
                }
                let start = measure.then(Instant::now);
                let decoded = survey_engine::decode(codec, &inbound.bytes);
                if measure {
                    Metrics::add(&metrics.decode_nanos, start);
                }
                match decoded {
                    Ok(message) => {
                        let start = measure.then(Instant::now);
                        engine.handle_message(now, message, inbound.source, &mut actions);
                        if measure {
                            Metrics::add(&metrics.state_nanos, start);
                        }
                    }
                    Err(_) => engine.note_malformed(),
                }
                execute(codec, &publisher, &sink, actions, &metrics, measure).await?;
                tick += 1;
                if progress && !report_or_shutdown(&control, tick, engine.next_deadline()).await? {
                    return Ok(());
                }
            }
            Event::Datagram(None) => {
                inbox_open = false;
            }
        }
    }
}
