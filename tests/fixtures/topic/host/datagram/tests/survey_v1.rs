//! Controlled P3 qualification of revised Survey v1 protocol and Cell.
use super::*;
use crate::{check, check_exit, executor, process, production::launch};
use authority::{discovery_capnp::datagram, topic_capnp::topic, Epoch, EpochGuard};
use std::{
    cell::{Cell, RefCell},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    rc::Rc,
    time::Instant,
};
use tokio::sync::{mpsc, watch};
use topic_probe::{
    survey_v1_engine::{Config as EngineConfig, Timing},
    survey_v1_fixture_capnp::{
        address, config_server, connectivity, control, interfaces, metrics, survey_sink,
        Transport as FixtureTransport, WarningKind as FixtureWarningKind,
    },
    survey_v1_wire::{self, quic_v1_suffix, tcp_suffix, Advertisement, Packet},
};
use ww::rpc::topic::{
    datagram::{DatagramLimits, DatagramPort, DatagramTopic},
    Revoker, TopicLimits,
};

type Topic = topic::Client<datagram::Owned>;

fn peer_bytes(byte: u8) -> Vec<u8> {
    let mut bytes = vec![byte; 34];
    bytes[0] = 0x12;
    bytes[1] = 0x20;
    bytes
}

fn peer_id(byte: u8) -> PeerId {
    PeerId::from_bytes(&peer_bytes(byte)).unwrap()
}

fn v1_limits(egress_messages: usize) -> DatagramLimits {
    DatagramLimits {
        ingress: TopicLimits {
            payload_bytes: 256,
            publications_per_second: 10_000,
            registrations: 2,
            queue_messages: 16,
            queue_bytes: 16 * (6 + 256),
        },
        egress_per_second: 10_000,
        egress_messages,
        egress_bytes: egress_messages * 256,
    }
}

struct V1Candidate {
    generation: u64,
    peer_id: PeerId,
    transport: FixtureTransport,
    destination: SocketAddr,
}

struct V1Recorder {
    local_peer: PeerId,
    records: RefCell<Vec<V1Candidate>>,
    limit: Cell<usize>,
    times: RefCell<Vec<Instant>>,
    notify: tokio::sync::Notify,
}

impl V1Recorder {
    fn new(limit: usize) -> Rc<Self> {
        Rc::new(Self {
            local_peer: peer_id(0),
            records: RefCell::default(),
            limit: Cell::new(limit),
            times: RefCell::default(),
            notify: tokio::sync::Notify::new(),
        })
    }

    fn len(&self) -> usize {
        self.records.borrow().len()
    }

    fn set_limit(&self, limit: usize) {
        self.limit.set(limit);
    }
}

#[derive(Default)]
struct SubmitHold {
    armed: Cell<bool>,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct V1Sink {
    generation: u64,
    local: Ipv4Addr,
    port: DatagramPort,
    recorder: Rc<V1Recorder>,
    revoked: Rc<Cell<bool>>,
    hold: Rc<SubmitHold>,
}

impl survey_sink::Server for V1Sink {
    async fn submit(
        self: Rc<Self>,
        params: survey_sink::SubmitParams,
        _: survey_sink::SubmitResults,
    ) -> capnp::Result<()> {
        // Test-only suspension point: hold one submission in flight so a
        // retirement can land while it is suspended.
        if self.hold.armed.replace(false) {
            self.hold.entered.notify_one();
            self.hold.release.notified().await;
        }
        if self.revoked.get() {
            return Err(enforcement::revoked_error("fixture sink revoked"));
        }
        self.port.check()?;
        let proposal = params.get()?;
        let peer = PeerId::from_bytes(proposal.get_peer_id()?)
            .map_err(|_| capnp::Error::failed("invalid peer id".into()))?;
        if peer == self.recorder.local_peer {
            return Err(capnp::Error::failed("self nomination".into()));
        }
        let transport = proposal.get_transport()?;
        let destination = proposal.get_destination()?;
        let ip = match destination.which()? {
            address::Ipv4(ip) => Ipv4Addr::from(ip),
            address::Ipv6(_) => return Err(capnp::Error::failed("IPv6 unsupported".into())),
        };
        let port = destination.get_port();
        let eligible = ip.octets()[..3] == self.local.octets()[..3]
            && ip != self.local
            && !matches!(ip.octets()[3], 0 | 255);
        if !eligible || port == 0 {
            return Err(capnp::Error::failed("ineligible destination".into()));
        }
        {
            let mut records = self.recorder.records.borrow_mut();
            if records.len() >= self.recorder.limit.get() {
                return Err(capnp::Error::overloaded("fixture sink capacity".into()));
            }
            records.push(V1Candidate {
                generation: self.generation,
                peer_id: peer,
                transport,
                destination: SocketAddr::new(IpAddr::V4(ip), port),
            });
        }
        self.recorder.times.borrow_mut().push(Instant::now());
        self.recorder.notify.notify_one();
        Ok(())
    }
}

#[derive(Clone)]
struct InterfaceGrant {
    generation: u64,
    topic: Topic,
    sink: survey_sink::Client,
    listen_suffixes: Vec<Vec<u8>>,
}

struct V1Link {
    generation: u64,
    source: SocketAddrV4,
    port: DatagramPort,
    owner: DatagramTopic,
    topic_client: Topic,
    topic_revoker: Rc<Revoker>,
    sink_client: survey_sink::Client,
    sink_revoked: Rc<Cell<bool>>,
    recorder: Rc<V1Recorder>,
    listen_suffixes: Vec<Vec<u8>>,
    hold: Rc<SubmitHold>,
    _sink: Rc<V1Sink>,
}

impl V1Link {
    fn new(
        epoch: EpochGuard,
        generation: u64,
        local: Ipv4Addr,
        source: SocketAddrV4,
        listen_suffixes: Vec<Vec<u8>>,
        egress_messages: usize,
        record_limit: usize,
    ) -> capnp::Result<Self> {
        let owner = DatagramTopic::new("survey-v1", GROUP, epoch, v1_limits(egress_messages))?;
        let port = owner.port();
        let (topic_client, topic_revoker) = owner.combined();
        let recorder = V1Recorder::new(record_limit);
        let sink_revoked = Rc::new(Cell::new(false));
        let hold = Rc::new(SubmitHold::default());
        let sink = Rc::new(V1Sink {
            generation,
            local,
            port: port.clone(),
            recorder: recorder.clone(),
            revoked: sink_revoked.clone(),
            hold: hold.clone(),
        });
        let sink_client: survey_sink::Client = capnp_rpc::new_client_from_rc(sink.clone());
        Ok(Self {
            generation,
            source,
            port,
            owner,
            topic_client,
            topic_revoker,
            sink_client,
            sink_revoked,
            recorder,
            listen_suffixes,
            hold,
            _sink: sink,
        })
    }

    fn grant(&self) -> InterfaceGrant {
        self.grant_with_suffixes(self.listen_suffixes.clone())
    }

    fn grant_with_suffixes(&self, listen_suffixes: Vec<Vec<u8>>) -> InterfaceGrant {
        InterfaceGrant {
            generation: self.generation,
            topic: self.topic_client.clone(),
            sink: self.sink_client.clone(),
            listen_suffixes,
        }
    }

    async fn observe(&self, bytes: &[u8], source: SocketAddrV4) -> capnp::Result<()> {
        self.port.observe(source, bytes).await
    }

    fn drain_packets(&self) -> Vec<Packet> {
        let mut packets = Vec::new();
        while let Some((_, bytes)) = self.port.try_recv().unwrap() {
            packets.push(survey_v1_wire::decode(&bytes).unwrap());
        }
        packets
    }

    fn revoke_topic(&self) {
        self.topic_revoker.revoke();
    }

    fn revoke_sink(&self) {
        self.sink_revoked.set(true);
    }

    /// Suspend the next submission at the sink boundary.
    fn arm_submit_hold(&self) {
        self.hold.armed.set(true);
    }

    /// Wait until the held submission has entered the suspension point.
    async fn wait_submit_held(&self) {
        self.hold.entered.notified().await;
    }

    /// Release the held submission.
    fn release_submit_hold(&self) {
        self.hold.release.notify_one();
    }

    async fn shutdown(self) {
        self.owner.shutdown().await;
    }
}

struct PendingFlag<'a>(&'a Cell<bool>);

impl Drop for PendingFlag<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

struct InterfacesState {
    revision: Cell<u64>,
    sender: watch::Sender<u64>,
    entries: RefCell<Vec<InterfaceGrant>>,
    pending: Cell<bool>,
    fail_next_wake: Cell<bool>,
}

impl InterfacesState {
    fn new(entries: Vec<InterfaceGrant>) -> Rc<Self> {
        let (sender, _) = watch::channel(1);
        Rc::new(Self {
            revision: Cell::new(1),
            sender,
            entries: RefCell::new(entries),
            pending: Cell::new(false),
            fail_next_wake: Cell::new(false),
        })
    }

    fn client(self: &Rc<Self>) -> interfaces::Client {
        capnp_rpc::new_client_from_rc(self.clone())
    }

    fn set(&self, entries: Vec<InterfaceGrant>) {
        let next = self.revision.get() + 1;
        *self.entries.borrow_mut() = entries;
        self.revision.set(next);
        self.sender.send_replace(next);
    }

    /// Fail the next pending watch wake once with a transient Overloaded.
    fn arm_watch_failure(&self) {
        self.fail_next_wake.set(true);
    }
}

impl interfaces::Server for InterfacesState {
    async fn watch(
        self: Rc<Self>,
        params: interfaces::WatchParams,
        mut results: interfaces::WatchResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after();
        let current = self.revision.get();
        if after > current {
            return Err(capnp::Error::failed("future revision".into()));
        }
        if after == current {
            if self.pending.replace(true) {
                return Err(capnp::Error::overloaded("watch already pending".into()));
            }
            let _guard = PendingFlag(&self.pending);
            let mut rx = self.sender.subscribe();
            rx.wait_for(|revision| *revision > after)
                .await
                .map_err(|_| capnp::Error::disconnected("interfaces view closed".into()))?;
            if self.fail_next_wake.replace(false) {
                return Err(capnp::Error::overloaded("transient watch failure".into()));
            }
        }
        let revision = self.revision.get();
        let entries = self.entries.borrow().clone();
        let mut out = results.get();
        out.set_revision(revision);
        let mut list = out.init_interfaces(entries.len() as u32);
        for (index, entry) in entries.iter().enumerate() {
            let mut row = list.reborrow().get(index as u32);
            row.set_generation(entry.generation);
            {
                let mut topic = row.reborrow().init_topic();
                topic.set_as_capability(entry.topic.client.hook.clone());
            }
            row.set_sink(entry.sink.clone());
            let mut suffixes = row.init_listen_suffixes(entry.listen_suffixes.len() as u32);
            for (suffix_index, suffix) in entry.listen_suffixes.iter().enumerate() {
                suffixes.set(suffix_index as u32, suffix);
            }
        }
        Ok(())
    }
}

struct ConnectivityState {
    revision: Cell<u64>,
    sender: watch::Sender<u64>,
    connected: RefCell<bool>,
    pending: Cell<bool>,
}

impl ConnectivityState {
    fn new(connected: bool) -> Rc<Self> {
        let (sender, _) = watch::channel(1);
        Rc::new(Self {
            revision: Cell::new(1),
            sender,
            connected: RefCell::new(connected),
            pending: Cell::new(false),
        })
    }

    fn client(self: &Rc<Self>) -> connectivity::Client {
        capnp_rpc::new_client_from_rc(self.clone())
    }

    fn set(&self, connected: bool) -> bool {
        if *self.connected.borrow() == connected {
            return false;
        }
        *self.connected.borrow_mut() = connected;
        let next = self.revision.get() + 1;
        self.revision.set(next);
        self.sender.send_replace(next);
        true
    }
}

impl connectivity::Server for ConnectivityState {
    async fn watch(
        self: Rc<Self>,
        params: connectivity::WatchParams,
        mut results: connectivity::WatchResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after();
        let current = self.revision.get();
        if after > current {
            return Err(capnp::Error::failed("future revision".into()));
        }
        if after == current {
            if self.pending.replace(true) {
                return Err(capnp::Error::overloaded("watch already pending".into()));
            }
            let _guard = PendingFlag(&self.pending);
            let mut rx = self.sender.subscribe();
            rx.wait_for(|revision| *revision > after)
                .await
                .map_err(|_| capnp::Error::disconnected("connectivity view closed".into()))?;
        }
        let mut out = results.get();
        out.set_revision(self.revision.get());
        out.set_connected(*self.connected.borrow());
        Ok(())
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
struct MetricsSnapshot {
    decode_nanos: u64,
    state_nanos: u64,
    encode_nanos: u64,
    publish_nanos: u64,
    sink_nanos: u64,
    callback_nanos: u64,
    callbacks: u64,
    inbound: u64,
    inbox_drops: u64,
    inbound_valid: u64,
    inbound_malformed: u64,
    inbound_ineligible: u64,
    inbound_self: u64,
    requests_scheduled: u64,
    replies_suppressed: u64,
    publish_attempted: u64,
    publish_admitted: u64,
    publish_saturated: u64,
    publish_revoked: u64,
    publish_invalid: u64,
    publish_failed: u64,
    sink_attempted: u64,
    sink_admitted: u64,
    sink_saturated: u64,
    sink_revoked: u64,
    sink_invalid: u64,
    sink_failed: u64,
    warnings_emitted: u64,
    subscriptions_started: u64,
    subscriptions_cancelled: u64,
}

impl MetricsSnapshot {
    fn from_reader(reader: metrics::Reader<'_>) -> capnp::Result<Self> {
        Ok(Self {
            decode_nanos: reader.get_decode_nanos(),
            state_nanos: reader.get_state_nanos(),
            encode_nanos: reader.get_encode_nanos(),
            publish_nanos: reader.get_publish_nanos(),
            sink_nanos: reader.get_sink_nanos(),
            callback_nanos: reader.get_callback_nanos(),
            callbacks: reader.get_callbacks(),
            inbound: reader.get_inbound(),
            inbox_drops: reader.get_inbox_drops(),
            inbound_valid: reader.get_inbound_valid(),
            inbound_malformed: reader.get_inbound_malformed(),
            inbound_ineligible: reader.get_inbound_ineligible(),
            inbound_self: reader.get_inbound_self(),
            requests_scheduled: reader.get_requests_scheduled(),
            replies_suppressed: reader.get_replies_suppressed(),
            publish_attempted: reader.get_publish_attempted(),
            publish_admitted: reader.get_publish_admitted(),
            publish_saturated: reader.get_publish_saturated(),
            publish_revoked: reader.get_publish_revoked(),
            publish_invalid: reader.get_publish_invalid(),
            publish_failed: reader.get_publish_failed(),
            sink_attempted: reader.get_sink_attempted(),
            sink_admitted: reader.get_sink_admitted(),
            sink_saturated: reader.get_sink_saturated(),
            sink_revoked: reader.get_sink_revoked(),
            sink_invalid: reader.get_sink_invalid(),
            sink_failed: reader.get_sink_failed(),
            warnings_emitted: reader.get_warnings_emitted(),
            subscriptions_started: reader.get_subscriptions_started(),
            subscriptions_cancelled: reader.get_subscriptions_cancelled(),
        })
    }
}

enum HostCommand {
    Advance(u64),
    Exit,
    ResetMetrics,
    ReportMetrics,
}

struct ControlServer {
    commands: tokio::sync::Mutex<mpsc::Receiver<HostCommand>>,
    progress: RefCell<Vec<(u64, u64)>>,
    measurement: RefCell<Option<MetricsSnapshot>>,
    warnings: RefCell<Vec<(FixtureWarningKind, u64, u64)>>,
    started: tokio::sync::Notify,
}

impl ControlServer {
    fn new() -> (Rc<Self>, mpsc::Sender<HostCommand>) {
        let (sender, receiver) = mpsc::channel(1);
        (
            Rc::new(Self {
                commands: tokio::sync::Mutex::new(receiver),
                progress: RefCell::default(),
                measurement: RefCell::default(),
                warnings: RefCell::default(),
                started: tokio::sync::Notify::new(),
            }),
            sender,
        )
    }
}

impl control::Server for ControlServer {
    async fn next(
        self: Rc<Self>,
        _: control::NextParams,
        mut results: control::NextResults,
    ) -> capnp::Result<()> {
        let command = self.commands.lock().await.recv().await.unwrap();
        let out = results.get();
        match command {
            HostCommand::Advance(ms) => out.init_command().set_advance(ms),
            HostCommand::Exit => out.init_command().set_exit(()),
            HostCommand::ResetMetrics => out.init_command().set_reset_metrics(()),
            HostCommand::ReportMetrics => out.init_command().set_report_metrics(()),
        }
        Ok(())
    }

    async fn progress(
        self: Rc<Self>,
        params: control::ProgressParams,
        _: control::ProgressResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        self.progress
            .borrow_mut()
            .push((params.get_tick(), params.get_next_deadline_ms()));
        self.started.notify_one();
        Ok(())
    }

    async fn report(
        self: Rc<Self>,
        params: control::ReportParams,
        _: control::ReportResults,
    ) -> capnp::Result<()> {
        *self.measurement.borrow_mut() =
            Some(MetricsSnapshot::from_reader(params.get()?.get_metrics()?)?);
        Ok(())
    }

    async fn warn(
        self: Rc<Self>,
        params: control::WarnParams,
        _: control::WarnResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        self.warnings.borrow_mut().push((
            params.get_kind()?,
            params.get_now_ms(),
            params.get_dropped(),
        ));
        Ok(())
    }
}

struct ConfigServer {
    config: EngineConfig,
    measure: bool,
    progress: bool,
}

impl config_server::Server for ConfigServer {
    async fn get(
        self: Rc<Self>,
        _: config_server::GetParams,
        mut results: config_server::GetResults,
    ) -> capnp::Result<()> {
        let config = &self.config;
        let timing = &config.timing;
        let mut out = results.get().init_config();
        out.set_peer_id(&config.local_peer);
        out.set_origin(config.local_origin);
        out.set_seed(config.seed);
        out.set_startup_jitter_min_ms(timing.startup_jitter_min_ms);
        out.set_startup_jitter_max_ms(timing.startup_jitter_max_ms);
        out.set_reply_delay_max_ms(timing.reply_delay_max_ms);
        out.set_refresh_min_ms(timing.refresh_min_ms);
        out.set_refresh_max_ms(timing.refresh_max_ms);
        out.set_suppression(timing.suppression as u16);
        out.set_warning_interval_ms(timing.warning_interval_ms);
        out.set_measure(self.measure);
        out.set_progress(self.progress);
        let mut list = out
            .reborrow()
            .init_retry_offsets_ms(timing.retry_offsets_ms.len() as u32);
        for (index, offset) in timing.retry_offsets_ms.iter().enumerate() {
            list.set(index as u32, *offset);
        }
        Ok(())
    }
}

struct CellHarness {
    process: process::Client,
    control: Rc<ControlServer>,
    commands: mpsc::Sender<HostCommand>,
    interfaces: Rc<InterfacesState>,
    connectivity: Rc<ConnectivityState>,
    progress_enabled: bool,
    now: u64,
}

impl CellHarness {
    fn progress_len(&self) -> usize {
        self.control.progress.borrow().len()
    }

    fn next_deadline(&self) -> Option<u64> {
        let (_, deadline) = *self.control.progress.borrow().last().unwrap();
        (deadline != u64::MAX).then_some(deadline)
    }

    async fn wait_progress(&self, target: usize) {
        while self.progress_len() < target {
            let notified = self.control.started.notified();
            tokio::select! {
                _ = notified => {}
                wait = self.process.wait_request().send().promise => {
                    let code = wait.and_then(|reply| Ok(reply.get()?.get_exit_code()));
                    panic!("Survey v1 Cell exited before progress {target}: {code:?}");
                }
            }
        }
    }

    async fn advance(&mut self, delta: u64) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        self.commands
            .send(HostCommand::Advance(delta))
            .await
            .unwrap();
        self.now += delta;
        self.wait_progress(target).await;
        Ok(())
    }

    async fn set_interfaces(&mut self, entries: Vec<InterfaceGrant>) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        self.interfaces.set(entries);
        self.wait_progress(target).await;
        Ok(())
    }

    async fn set_connected(&mut self, connected: bool) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        if self.connectivity.set(connected) {
            self.wait_progress(target).await;
        }
        Ok(())
    }

    async fn reset_metrics(&mut self) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        self.commands.send(HostCommand::ResetMetrics).await.unwrap();
        self.wait_progress(target).await;
        Ok(())
    }

    async fn report_metrics(&mut self) -> capnp::Result<MetricsSnapshot> {
        let target = self.progress_len() + 1;
        self.commands
            .send(HostCommand::ReportMetrics)
            .await
            .unwrap();
        self.wait_progress(target).await;
        (*self.control.measurement.borrow())
            .ok_or_else(|| capnp::Error::failed("no metrics report".into()))
    }

    async fn inject(
        &mut self,
        link: &V1Link,
        bytes: &[u8],
        source: SocketAddrV4,
    ) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        link.observe(bytes, source).await?;
        if self.progress_enabled {
            self.wait_progress(target).await;
        }
        Ok(())
    }

    fn warnings(&self) -> Vec<(FixtureWarningKind, u64, u64)> {
        self.control.warnings.borrow().clone()
    }

    async fn exit(&self) -> capnp::Result<()> {
        self.commands.send(HostCommand::Exit).await.unwrap();
        check_exit("survey-v1", &self.process).await
    }
}

async fn launch_cell(
    executor: &executor::Client,
    epoch: &EpochGuard,
    config: EngineConfig,
    entries: Vec<InterfaceGrant>,
    connected: bool,
    measure: bool,
    progress: bool,
) -> capnp::Result<CellHarness> {
    let interfaces = InterfacesState::new(entries);
    let connectivity = ConnectivityState::new(connected);
    let interfaces_client = interfaces.client();
    let connectivity_client = connectivity.client();
    let config_client: config_server::Client = capnp_rpc::new_client(ConfigServer {
        config,
        measure,
        progress,
    });
    let (control, commands) = ControlServer::new();
    let control_client: control::Client = capnp_rpc::new_client_from_rc(control.clone());
    let process = launch(
        executor,
        epoch,
        "survey-v1",
        [
            ("interfaces", interfaces_client.client.clone()),
            ("connectivity", connectivity_client.client.clone()),
            ("config", config_client.client.clone()),
            ("control", control_client.client.clone()),
        ],
    )
    .await?;
    let harness = CellHarness {
        process,
        control,
        commands,
        interfaces,
        connectivity,
        progress_enabled: progress,
        now: 0,
    };
    harness.wait_progress(1).await;
    Ok(harness)
}

fn config(peer_byte: u8, seed: u64) -> EngineConfig {
    EngineConfig {
        local_peer: peer_bytes(peer_byte),
        local_origin: 0x1122_3300 ^ seed as u32,
        seed,
        timing: Timing::default(),
    }
}

fn wire(packet: &Packet) -> capnp::Result<Vec<u8>> {
    survey_v1_wire::encode(packet)
        .map_err(|error| capnp::Error::failed(format!("wire encode: {error:?}")))
}

fn advertisement_packet(peer_byte: u8, origin: u32, suffixes: Vec<Vec<u8>>) -> Packet {
    Packet {
        request: false,
        distance: 32,
        origin,
        advertisement: Some(Advertisement {
            peer_id: peer_bytes(peer_byte),
            transports: suffixes,
        }),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn v1_multi_interface_modes_transports_and_listener_changes() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link_a = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let link_b = V1Link::new(
            epoch.clone(),
            2,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 45), 49_002),
            vec![quic_v1_suffix(2026)],
            16,
            16,
        )?;
        let mut harness = launch_cell(
            &executor,
            &epoch,
            config(99, 7),
            vec![link_a.grant(), link_b.grant()],
            true,
            true,
            true,
        )
        .await?;
        harness.advance(20).await?;
        let packets_a = link_a.drain_packets();
        let packets_b = link_b.drain_packets();
        assert_eq!(packets_a.len(), 1);
        assert_eq!(packets_b.len(), 1);
        for (packet, suffix) in [
            (&packets_a[0], tcp_suffix(2025)),
            (&packets_b[0], quic_v1_suffix(2026)),
        ] {
            assert!(!packet.request);
            assert_eq!(packet.distance, 32);
            let advertisement = packet.advertisement.as_ref().unwrap();
            assert_eq!(advertisement.peer_id, peer_bytes(99));
            assert_eq!(advertisement.transports, vec![suffix]);
        }
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.requests_scheduled, 0);
        assert_eq!(metrics.subscriptions_started, 2);

        // Remote advertisement on interface A nominates both transports to A's
        // sink using the observed source IP. Interface B sees nothing.
        let remote = wire(&advertisement_packet(
            2,
            0x2222_2222,
            vec![tcp_suffix(4040), quic_v1_suffix(4041)],
        ))?;
        harness.inject(&link_a, &remote, link_a.source).await?;
        {
            let records = link_a.recorder.records.borrow();
            assert_eq!(records.len(), 2);
            assert_eq!(records[0].generation, 1);
            assert_eq!(records[0].peer_id, peer_id(2));
            assert_eq!(records[0].transport, FixtureTransport::Tcp);
            assert_eq!(
                records[0].destination,
                SocketAddr::new(IpAddr::V4(*link_a.source.ip()), 4040)
            );
            assert_eq!(records[1].transport, FixtureTransport::QuicV1);
            assert_eq!(
                records[1].destination,
                SocketAddr::new(IpAddr::V4(*link_a.source.ip()), 4041)
            );
        }
        assert_eq!(link_b.recorder.len(), 0);

        // Losing connectivity makes both interfaces active and sends combined
        // solicitations with each interface's own listen suffixes.
        harness.set_connected(false).await?;
        let packets_a = link_a.drain_packets();
        let packets_b = link_b.drain_packets();
        assert_eq!(packets_a.len(), 1);
        assert_eq!(packets_b.len(), 1);
        assert!(packets_a[0].request && packets_a[0].advertisement.is_some());
        assert!(packets_b[0].request && packets_b[0].advertisement.is_some());
        assert_eq!(
            packets_a[0].advertisement.as_ref().unwrap().transports,
            vec![tcp_suffix(2025)]
        );
        assert_eq!(
            packets_b[0].advertisement.as_ref().unwrap().transports,
            vec![quic_v1_suffix(2026)]
        );
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.requests_scheduled, 2);

        // Reconnecting cancels pending retries.
        harness.set_connected(true).await?;
        harness.advance(1_000).await?;
        assert!(link_a.drain_packets().is_empty());
        assert!(link_b.drain_packets().is_empty());
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.requests_scheduled, 2);

        // Listener-only change updates advertisement inputs without churning
        // subscriptions or grants.
        let new_a = link_a.grant_with_suffixes(vec![tcp_suffix(2025), quic_v1_suffix(2026)]);
        harness.set_interfaces(vec![new_a, link_b.grant()]).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.subscriptions_started, 2);
        assert_eq!(metrics.subscriptions_cancelled, 0);
        let request = wire(&Packet {
            request: true,
            distance: 32,
            origin: 0x3333_3333,
            advertisement: None,
        })?;
        harness.inject(&link_a, &request, link_a.source).await?;
        harness.advance(40).await?;
        let replies = link_a.drain_packets();
        assert_eq!(replies.len(), 1);
        assert!(!replies[0].request);
        assert_eq!(
            replies[0].advertisement.as_ref().unwrap().transports,
            vec![tcp_suffix(2025), quic_v1_suffix(2026)]
        );
        assert!(link_b.drain_packets().is_empty());

        // Empty listener list makes an active interface request-only and
        // suppresses advertisement replies while it keeps listening.
        let empty_b = link_b.grant_with_suffixes(vec![]);
        harness
            .set_interfaces(vec![
                link_a.grant_with_suffixes(vec![tcp_suffix(2025), quic_v1_suffix(2026)]),
                empty_b,
            ])
            .await?;
        harness.set_connected(false).await?;
        let packets_a = link_a.drain_packets();
        let packets_b = link_b.drain_packets();
        assert_eq!(packets_a.len(), 1);
        assert!(packets_a[0].request && packets_a[0].advertisement.is_some());
        assert_eq!(packets_b.len(), 1);
        assert!(packets_b[0].request && packets_b[0].advertisement.is_none());
        harness.set_connected(true).await?;
        harness.inject(&link_b, &request, link_b.source).await?;
        harness.advance(40).await?;
        assert!(link_b.drain_packets().is_empty());

        // Removing a generation cancels its subscription; the healthy one
        // keeps delivering and nominating.
        harness
            .set_interfaces(vec![link_b.grant_with_suffixes(vec![])])
            .await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.subscriptions_cancelled, 1);
        let before = link_a.recorder.len();
        let _ = link_a.observe(&remote, link_a.source).await;
        tokio::task::yield_now().await;
        assert_eq!(link_a.recorder.len(), before);
        let remote_b = wire(&advertisement_packet(
            3,
            0x4444_4444,
            vec![tcp_suffix(5050)],
        ))?;
        harness.inject(&link_b, &remote_b, link_b.source).await?;
        assert_eq!(link_b.recorder.len(), 1);
        harness.exit().await?;
        assert_eq!(
            harness
                .control
                .measurement
                .borrow()
                .unwrap()
                .subscriptions_cancelled,
            2
        );
        link_a.shutdown().await;
        link_b.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_overload_warnings_revocation_and_recovery() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            1,
            1,
        )?;
        let mut cfg = config(99, 9);
        cfg.timing.startup_jitter_min_ms = 0;
        cfg.timing.startup_jitter_max_ms = 0;
        cfg.timing.reply_delay_max_ms = 0;
        cfg.timing.refresh_min_ms = 100;
        cfg.timing.refresh_max_ms = 100;
        cfg.timing.retry_offsets_ms = vec![10, 20, 30, 40];
        cfg.timing.warning_interval_ms = 25;
        let mut harness = launch_cell(
            &executor,
            &epoch,
            cfg,
            vec![link.grant()],
            false,
            true,
            true,
        )
        .await?;
        harness.advance(0).await?;
        // Egress queue holds one frame. Four scheduled retries saturate it.
        for _ in 0..4 {
            harness.advance(10).await?;
        }
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.publish_attempted, 5);
        assert_eq!(metrics.publish_admitted, 1);
        assert_eq!(metrics.publish_saturated, 4);
        assert_eq!(metrics.publish_revoked, 0);
        assert_eq!(metrics.warnings_emitted, 2);
        let warnings = harness.warnings();
        assert_eq!(warnings.len(), 2);
        assert_eq!(warnings[0], (FixtureWarningKind::PublishSaturated, 10, 1));
        assert_eq!(warnings[1], (FixtureWarningKind::PublishSaturated, 40, 3));
        let packets = link.drain_packets();
        assert_eq!(packets.len(), 1);
        assert!(packets[0].request && packets[0].advertisement.is_some());
        // Capacity returns; the periodic refresh admits without an immediate retry.
        harness.advance(60).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.publish_attempted, 6);
        assert_eq!(metrics.publish_admitted, 2);
        let packets = link.drain_packets();
        assert_eq!(packets.len(), 1);
        assert!(!packets[0].request);

        // Sink capacity exhaustion rejects immediately and is counted separately.
        let two = wire(&advertisement_packet(
            2,
            0x2222_0002,
            vec![tcp_suffix(4040), quic_v1_suffix(4041)],
        ))?;
        harness.inject(&link, &two, link.source).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.sink_attempted, 2);
        assert_eq!(metrics.sink_admitted, 1);
        assert_eq!(metrics.sink_saturated, 1);
        assert_eq!(link.recorder.len(), 1);
        assert!(harness.warnings().iter().any(|(kind, now, dropped)| {
            *kind == FixtureWarningKind::SinkSaturated && *now == 100 && *dropped == 1
        }));

        // Recover sink capacity and admit new candidates.
        link.recorder.set_limit(4);
        let next = wire(&advertisement_packet(
            3,
            0x2222_0003,
            vec![tcp_suffix(4040), quic_v1_suffix(4041)],
        ))?;
        harness.inject(&link, &next, link.source).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.sink_attempted, 4);
        assert_eq!(metrics.sink_admitted, 3);
        assert_eq!(link.recorder.len(), 3);

        // Invalid destination and revoked grants are distinguished.
        let invalid_source = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 9), 49_001);
        let invalid = wire(&advertisement_packet(
            4,
            0x2222_0004,
            vec![tcp_suffix(4040)],
        ))?;
        harness.inject(&link, &invalid, invalid_source).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.sink_invalid, 1);
        assert_eq!(metrics.sink_admitted, 3);
        assert_eq!(link.recorder.len(), 3);

        link.revoke_sink();
        let revoked = wire(&advertisement_packet(
            5,
            0x2222_0005,
            vec![tcp_suffix(4040)],
        ))?;
        harness.inject(&link, &revoked, link.source).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.sink_revoked, 1);
        assert_eq!(metrics.sink_attempted, 6);
        let attempted = metrics.sink_attempted;
        harness.inject(&link, &two, link.source).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.sink_attempted, attempted);
        assert!(metrics.inbound_valid >= 5);

        // Topic revocation rejects further publications without retry loops.
        link.revoke_topic();
        harness.advance(100).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.publish_revoked, 1);
        let attempted = metrics.publish_attempted;
        harness.advance(500).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.publish_attempted, attempted);
        harness.exit().await?;
        link.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_partition_healing_between_passive_groups() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link_a = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let link_b = V1Link::new(
            epoch.clone(),
            2,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 45), 49_002),
            vec![quic_v1_suffix(2026)],
            16,
            16,
        )?;
        let mut cfg_a = config(11, 11);
        let mut cfg_b = config(22, 22);
        for cfg in [&mut cfg_a, &mut cfg_b] {
            cfg.timing.startup_jitter_min_ms = 0;
            cfg.timing.startup_jitter_max_ms = 0;
            cfg.timing.refresh_min_ms = 15_000;
            cfg.timing.refresh_max_ms = 15_000;
        }
        let mut a = launch_cell(
            &executor,
            &epoch,
            cfg_a,
            vec![link_a.grant()],
            true,
            true,
            true,
        )
        .await?;
        let mut b = launch_cell(
            &executor,
            &epoch,
            cfg_b,
            vec![link_b.grant()],
            true,
            true,
            true,
        )
        .await?;
        a.advance(0).await?;
        b.advance(0).await?;
        let _ = link_a.drain_packets();
        let _ = link_b.drain_packets();
        a.reset_metrics().await?;
        b.reset_metrics().await?;

        // Partition for 40 virtual seconds: every periodic advertisement is
        // lost. Both groups remain internally connected, so both stay passive.
        let partition_end = 40_000;
        let mut dropped = 0;
        while a.now < partition_end {
            let next = a
                .next_deadline()
                .unwrap()
                .min(b.next_deadline().unwrap())
                .min(partition_end);
            a.advance(next - a.now).await?;
            b.advance(next - b.now).await?;
            dropped += link_a.drain_packets().len() + link_b.drain_packets().len();
        }
        assert!(dropped >= 2);

        let restore_records_a = link_a.recorder.len();
        let restore_records_b = link_b.recorder.len();
        let restore_virtual = a.now;
        while link_a.recorder.len() == restore_records_a || link_b.recorder.len() == restore_records_b {
            let next = a
                .next_deadline()
                .unwrap()
                .min(b.next_deadline().unwrap());
            a.advance(next - a.now).await?;
            b.advance(next - b.now).await?;
            for packet in link_a.drain_packets() {
                assert!(!packet.request);
                let bytes = wire(&packet)?;
                b.inject(&link_b, &bytes, link_a.source).await?;
            }
            for packet in link_b.drain_packets() {
                assert!(!packet.request);
                let bytes = wire(&packet)?;
                a.inject(&link_a, &bytes, link_b.source).await?;
            }
        }
        let heal_virtual = a.now - restore_virtual;
        assert!(heal_virtual <= 15_000);
        {
            let a_records = link_a.recorder.records.borrow();
            assert_eq!(a_records.len(), 1);
            assert_eq!(a_records[0].peer_id, peer_id(22));
            assert_eq!(a_records[0].transport, FixtureTransport::QuicV1);
            assert_eq!(
                a_records[0].destination,
                SocketAddr::new(IpAddr::V4(*link_b.source.ip()), 2026)
            );
        }
        {
            let b_records = link_b.recorder.records.borrow();
            assert_eq!(b_records.len(), 1);
            assert_eq!(b_records[0].peer_id, peer_id(11));
            assert_eq!(b_records[0].transport, FixtureTransport::Tcp);
            assert_eq!(
                b_records[0].destination,
                SocketAddr::new(IpAddr::V4(*link_a.source.ip()), 2025)
            );
        }
        let metrics_a = a.report_metrics().await?;
        let metrics_b = b.report_metrics().await?;
        assert_eq!(metrics_a.requests_scheduled, 0);
        assert_eq!(metrics_b.requests_scheduled, 0);
        assert_eq!(metrics_a.replies_suppressed, 0);
        assert_eq!(metrics_b.replies_suppressed, 0);
        println!(
            "V1_PARTITION dropped_frames={dropped} heal_virtual_ms={heal_virtual} a_ads={} b_ads={}",
            metrics_a.publish_attempted, metrics_b.publish_attempted
        );
        a.exit().await?;
        b.exit().await?;
        link_a.shutdown().await;
        link_b.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_reply_suppression_and_duplicate_advertisements() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let mut cfg = config(99, 13);
        cfg.timing.startup_jitter_min_ms = 0;
        cfg.timing.startup_jitter_max_ms = 0;
        cfg.timing.refresh_min_ms = 15_000;
        cfg.timing.refresh_max_ms = 15_000;
        let mut harness =
            launch_cell(&executor, &epoch, cfg, vec![link.grant()], true, true, true).await?;
        harness.advance(0).await?;
        let _ = link.drain_packets();
        let request = wire(&Packet {
            request: true,
            distance: 32,
            origin: 0x5555_0001,
            advertisement: None,
        })?;
        harness.inject(&link, &request, link.source).await?;
        assert!(link.drain_packets().is_empty());
        for byte in [3, 4, 5] {
            let ad = wire(&advertisement_packet(
                byte,
                0x5555_0000 + u32::from(byte),
                vec![tcp_suffix(4040)],
            ))?;
            harness.inject(&link, &ad, link.source).await?;
        }
        harness.advance(40).await?;
        assert!(link.drain_packets().is_empty());
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.replies_suppressed, 1);

        let second = wire(&Packet {
            request: true,
            distance: 32,
            origin: 0x5555_0002,
            advertisement: None,
        })?;
        harness.inject(&link, &second, link.source).await?;
        let duplicate = wire(&advertisement_packet(
            6,
            0x5555_0006,
            vec![tcp_suffix(4040)],
        ))?;
        harness.inject(&link, &duplicate, link.source).await?;
        harness.inject(&link, &duplicate, link.source).await?;
        harness.advance(40).await?;
        let replies = link.drain_packets();
        assert_eq!(replies.len(), 1);
        assert!(!replies[0].request);
        assert_eq!(
            replies[0].advertisement.as_ref().unwrap().transports,
            vec![tcp_suffix(2025)]
        );
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.replies_suppressed, 1);
        harness.exit().await?;
        link.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_epoch_retirement_stops_publication_and_exits_cleanly() {
    check(async |executor| {
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let link = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let mut cfg = config(99, 14);
        cfg.timing.startup_jitter_min_ms = 0;
        cfg.timing.startup_jitter_max_ms = 0;
        cfg.timing.refresh_min_ms = 100;
        cfg.timing.refresh_max_ms = 100;
        let mut harness =
            launch_cell(&executor, &epoch, cfg, vec![link.grant()], true, true, true).await?;
        harness.advance(0).await?;
        assert_eq!(link.drain_packets().len(), 1);
        epochs.send_modify(|epoch| epoch.seq += 1);
        harness.advance(100).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.publish_attempted, 2);
        assert_eq!(metrics.publish_admitted, 1);
        assert_eq!(metrics.publish_revoked, 1);
        harness.advance(500).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.publish_attempted, 2);
        harness.exit().await?;
        link.shutdown().await;
        Ok(())
    })
    .await;
}

fn percentile(values: &mut [u64], p: usize) -> u64 {
    values.sort_unstable();
    values[(values.len() - 1) * p / 100]
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "fixture-local Survey v1 scheduler timing measurement"]
async fn v1_p3_scheduler_timing_measurement() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        for (label, jitter) in [("0_20", (0, 20)), ("0_14", (0, 14)), ("5_20", (5, 20))] {
            let link = V1Link::new(
                epoch.clone(),
                1,
                Ipv4Addr::new(192, 0, 2, 1),
                SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
                vec![tcp_suffix(2025)],
                16,
                16,
            )?;
            let mut cfg = config(99, 71);
            cfg.timing.startup_jitter_min_ms = jitter.0;
            cfg.timing.startup_jitter_max_ms = jitter.1;
            cfg.timing.refresh_min_ms = 15_000;
            cfg.timing.refresh_max_ms = 15_000;
            let mut harness = launch_cell(
                &executor,
                &epoch,
                cfg,
                vec![link.grant()],
                true,
                true,
                true,
            )
            .await?;
            harness.reset_metrics().await?;
            let mut jitters = Vec::new();
            let mut advance_wall = Vec::new();
            for generation in 1..=32u64 {
                harness
                    .set_interfaces(vec![InterfaceGrant {
                        generation,
                        ..link.grant()
                    }])
                    .await?;
                let deadline = harness.next_deadline().unwrap();
                let delta = deadline - harness.now;
                assert!(delta >= jitter.0 && delta <= jitter.1);
                jitters.push(delta);
                let started = Instant::now();
                harness.advance(delta).await?;
                advance_wall.push(started.elapsed().as_nanos() as u64);
                let _ = link.drain_packets();
            }
            let metrics = harness.report_metrics().await?;
            println!(
                "V1_P3_SCHEDULER variant={label} samples=32 jitter_p50_ms={} jitter_p95_ms={} jitter_max_ms={} advance_wall_p50_us={:.1} advance_wall_p95_us={:.1} state_us={:.1} encode_us={:.1} publish_us={:.1}",
                percentile(&mut jitters.clone(), 50),
                percentile(&mut jitters.clone(), 95),
                jitters.iter().max().unwrap(),
                percentile(&mut advance_wall.clone(), 50) as f64 / 1_000.0,
                percentile(&mut advance_wall.clone(), 95) as f64 / 1_000.0,
                metrics.state_nanos as f64 / 1_000.0,
                metrics.encode_nanos as f64 / 1_000.0,
                metrics.publish_nanos as f64 / 1_000.0,
            );
            harness.exit().await?;
            link.shutdown().await;
        }
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_transient_watch_failure_does_not_kill_the_cell() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let mut harness = launch_cell(
            &executor,
            &epoch,
            config(99, 7),
            vec![link.grant()],
            true,
            true,
            true,
        )
        .await?;
        harness.advance(20).await?;
        assert_eq!(link.drain_packets().len(), 1);

        // The next watch wake fails once with a transient Overloaded.
        harness.interfaces.arm_watch_failure();
        harness
            .set_interfaces(vec![
                link.grant_with_suffixes(vec![tcp_suffix(2025), quic_v1_suffix(2026)])
            ])
            .await?;

        // The Cell re-armed from the last known revision, applied the update
        // without losing it, and kept its single subscription.
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.subscriptions_started, 1);
        assert_eq!(metrics.subscriptions_cancelled, 0);
        let request = wire(&Packet {
            request: true,
            distance: 32,
            origin: 0xBBBB_0001,
            advertisement: None,
        })?;
        harness.inject(&link, &request, link.source).await?;
        harness.advance(40).await?;
        let replies = link.drain_packets();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0].advertisement.as_ref().unwrap().transports,
            vec![tcp_suffix(2025), quic_v1_suffix(2026)]
        );
        harness.exit().await?;
        link.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_epoch_retirement_rejects_suspended_nomination_and_preserves_admissions() {
    check(async |executor| {
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let link = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let mut cfg = config(99, 15);
        cfg.timing.startup_jitter_min_ms = 0;
        cfg.timing.startup_jitter_max_ms = 0;
        cfg.timing.refresh_min_ms = 15_000;
        cfg.timing.refresh_max_ms = 15_000;
        cfg.timing.retry_offsets_ms = vec![];
        let mut harness = launch_cell(
            &executor,
            &epoch,
            cfg,
            vec![link.grant()],
            false,
            true,
            true,
        )
        .await?;
        harness.advance(0).await?;
        // The startup combined request is admitted before retirement.
        assert_eq!(link.drain_packets().len(), 1);

        // A completed admission stays final.
        let first = wire(&advertisement_packet(
            2,
            0x7777_0002,
            vec![tcp_suffix(4040)],
        ))?;
        harness.inject(&link, &first, link.source).await?;
        assert_eq!(link.recorder.len(), 1);

        // Suspend the next nomination at the sink boundary, then retire the
        // epoch while the submission is suspended.
        link.arm_submit_hold();
        let second = wire(&advertisement_packet(
            3,
            0x7777_0003,
            vec![tcp_suffix(4040)],
        ))?;
        link.observe(&second, link.source).await?;
        link.wait_submit_held().await;
        epochs.send_modify(|epoch| epoch.seq += 1);
        link.release_submit_hold();

        // The settled submission is rejected by the retired scope; the Cell
        // keeps receiving and does not retry.
        harness.wait_progress(harness.progress_len() + 1).await;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.sink_revoked, 1);
        assert_eq!(metrics.sink_attempted, 2);
        assert_eq!(metrics.sink_admitted, 1);
        {
            let records = link.recorder.records.borrow();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].peer_id, peer_id(2));
            assert_eq!(records[0].generation, 1);
        }
        assert!(metrics.inbound_valid >= 2);
        harness.exit().await?;
        link.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_snapshot_replacement_with_fresh_generation_cancels_old_and_adopts_new() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link_a = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let link_c = V1Link::new(
            epoch.clone(),
            3,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 46), 49_003),
            vec![quic_v1_suffix(3030)],
            16,
            16,
        )?;
        let mut harness = launch_cell(
            &executor,
            &epoch,
            config(99, 7),
            vec![link_a.grant()],
            true,
            true,
            true,
        )
        .await?;
        harness.advance(20).await?;
        assert_eq!(link_a.drain_packets().len(), 1);

        // Replacement = remove the old generation and add a fresh generation
        // with fresh capabilities in one revision (the publish(Some(k))
        // shape). The Cell cancels the old subscription and adopts the new
        // generation without a restart.
        harness.set_interfaces(vec![link_c.grant()]).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.subscriptions_cancelled, 1);
        assert_eq!(metrics.subscriptions_started, 2);

        // The old generation's inbound is dead: its subscription was
        // cancelled, so nominations never reach the Cell again.
        let remote_a = wire(&advertisement_packet(
            2,
            0x8888_0002,
            vec![tcp_suffix(4040)],
        ))?;
        let _ = link_a.observe(&remote_a, link_a.source).await;
        tokio::task::yield_now().await;
        assert_eq!(link_a.recorder.len(), 0);

        // The fresh generation adopts nominations without a Cell restart.
        let remote_c = wire(&advertisement_packet(
            4,
            0x8888_0004,
            vec![tcp_suffix(5050)],
        ))?;
        harness.inject(&link_c, &remote_c, link_c.source).await?;
        {
            let records = link_c.recorder.records.borrow();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].generation, 3);
            assert_eq!(records[0].peer_id, peer_id(4));
            assert_eq!(records[0].transport, FixtureTransport::Tcp);
            assert_eq!(
                records[0].destination,
                SocketAddr::new(IpAddr::V4(*link_c.source.ip()), 5050)
            );
        }
        harness.exit().await?;
        assert_eq!(
            harness
                .control
                .measurement
                .borrow()
                .unwrap()
                .subscriptions_cancelled,
            2
        );
        link_a.shutdown().await;
        link_c.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_invalid_listen_suffix_is_isolated_without_killing_the_cell() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link_a = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let link_b = V1Link::new(
            epoch.clone(),
            2,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 45), 49_002),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let mut harness = launch_cell(
            &executor,
            &epoch,
            config(99, 7),
            vec![link_a.grant()],
            true,
            true,
            true,
        )
        .await?;
        harness.advance(20).await?;
        let _ = link_a.drain_packets();

        // A fresh generation with an invalid suffix (zero port) is dropped
        // before subscribing: no subscription churn and no Cell death.
        let invalid = link_b.grant_with_suffixes(vec![vec![0x06, 0x00, 0x00]]);
        harness
            .set_interfaces(vec![link_a.grant(), invalid])
            .await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.subscriptions_started, 1);
        assert_eq!(metrics.subscriptions_cancelled, 0);

        // The healthy interface keeps serving replies with its suffixes.
        let request = wire(&Packet {
            request: true,
            distance: 32,
            origin: 0x9999_0001,
            advertisement: None,
        })?;
        harness.inject(&link_a, &request, link_a.source).await?;
        harness.advance(40).await?;
        let replies = link_a.drain_packets();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0].advertisement.as_ref().unwrap().transports,
            vec![tcp_suffix(2025)]
        );

        // An invalid listener-only update preserves the previous suffixes.
        harness
            .set_interfaces(vec![
                link_a.grant_with_suffixes(vec![vec![0x06, 0x00, 0x00]])
            ])
            .await?;
        harness.inject(&link_a, &request, link_a.source).await?;
        harness.advance(40).await?;
        let replies = link_a.drain_packets();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0].advertisement.as_ref().unwrap().transports,
            vec![tcp_suffix(2025)]
        );

        // A later valid update for the same generation applies.
        harness
            .set_interfaces(vec![link_a.grant_with_suffixes(vec![quic_v1_suffix(2026)])])
            .await?;
        harness.inject(&link_a, &request, link_a.source).await?;
        harness.advance(40).await?;
        let replies = link_a.drain_packets();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0].advertisement.as_ref().unwrap().transports,
            vec![quic_v1_suffix(2026)]
        );
        harness.exit().await?;
        link_a.shutdown().await;
        link_b.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_retirement_under_load_drops_pending_work_and_preserves_peer() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let link_a = V1Link::new(
            epoch.clone(),
            1,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 44), 49_001),
            vec![tcp_suffix(2025)],
            16,
            16,
        )?;
        let link_b = V1Link::new(
            epoch.clone(),
            2,
            Ipv4Addr::new(192, 0, 2, 1),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 45), 49_002),
            vec![quic_v1_suffix(2026)],
            16,
            16,
        )?;
        let mut cfg = config(99, 7);
        cfg.timing.refresh_min_ms = 15_000;
        cfg.timing.refresh_max_ms = 15_000;
        let mut harness = launch_cell(
            &executor,
            &epoch,
            cfg,
            vec![link_a.grant(), link_b.grant()],
            false,
            true,
            true,
        )
        .await?;
        harness.advance(20).await?;
        // Active startup solicitations on both interfaces.
        assert_eq!(link_a.drain_packets().len(), 1);
        assert_eq!(link_b.drain_packets().len(), 1);

        // Load on A: a pending reply and an admitted nomination.
        let request = wire(&Packet {
            request: true,
            distance: 32,
            origin: 0xAAAA_0001,
            advertisement: None,
        })?;
        harness.inject(&link_a, &request, link_a.source).await?;
        let ad = wire(&advertisement_packet(
            2,
            0xAAAA_0002,
            vec![tcp_suffix(4040)],
        ))?;
        harness.inject(&link_a, &ad, link_a.source).await?;
        assert_eq!(link_a.recorder.len(), 1);

        // Retire A under load: the pending reply and retry sequence are
        // dropped with the generation; B is untouched.
        harness.set_interfaces(vec![link_b.grant()]).await?;
        let metrics = harness.report_metrics().await?;
        assert_eq!(metrics.subscriptions_cancelled, 1);

        // Past the reply deadline and the first retry offset: A is silent.
        harness.advance(60).await?;
        assert!(link_a.drain_packets().is_empty());
        assert!(link_b.drain_packets().is_empty());

        // B keeps its own schedule: its retry plus the reply to a new
        // request (a zero-delay reply may land during injection).
        harness.inject(&link_b, &request, link_b.source).await?;
        let mut packets = link_b.drain_packets();
        harness.advance(40).await?;
        packets.extend(link_b.drain_packets());
        assert_eq!(packets.len(), 2);
        assert_eq!(packets.iter().filter(|p| p.request).count(), 1);
        let reply = packets.iter().find(|p| !p.request).unwrap();
        assert_eq!(
            reply.advertisement.as_ref().unwrap().transports,
            vec![quic_v1_suffix(2026)]
        );
        harness.exit().await?;
        link_a.shutdown().await;
        link_b.shutdown().await;
        Ok(())
    })
    .await;
}
