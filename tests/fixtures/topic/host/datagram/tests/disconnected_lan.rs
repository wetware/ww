//! Multi-Host disconnected-LAN qualification over isolated Linux namespaces.
//!
//! Run only through tests/fixtures/topic/disconnected_lan_linux.py. Each Host
//! process composes the production `Net` swarm, Linux interface observer,
//! multicast Topic, InterfaceView, ConnectivityView, DiscoverySink and
//! production discovery Cell. The driver provides the private veth topology,
//! network partitions, address changes and packet counters.
//!
//! This is container/veth fixture evidence, not physical disconnected-LAN
//! acceptance for wetware/ww#1050. No Kubo daemon, external bootstrap or
//! stock activation/root delivery is involved.
use crate::{check_discovery, process, production::launch_with_peer};
use authority::{
    discovery_capnp::{candidate_sink, Transport},
    Epoch, EpochGuard,
};
use libp2p::{core::SignedEnvelope, identity::Keypair, multiaddr::Protocol, Multiaddr, PeerId};
use std::{
    cell::{Cell, RefCell},
    io::{self, BufRead, Write},
    net::{Ipv4Addr, SocketAddrV4},
    rc::Rc,
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, Notify};
use ww::{
    auth_capnp::{self, LoginStatus},
    host::{
        discovery::{DiscoveryDialer, DiscoverySink},
        interfaces::{Generation, InterfaceManager},
        Net,
    },
    routing_capnp::{announcer, finder, provider_sink},
    rpc::{
        discovery::ConnectivityView,
        local_tasks,
        routing::{AnnouncerImpl, FinderImpl},
        topic::{
            datagram::{DatagramLimits, InterfaceView},
            TopicLimits,
        },
        vat_dial,
        vat_listener::VatListenerImpl,
        SwarmCommand,
    },
    system_capnp::{membrane, vat_listener},
};

const PROTOCOL: &str = "challenge";
const DEFAULT_GROUP: &str = "228.8.8.8:8822";
const DEFAULT_TCP_PORT: u16 = 43144;
const DEFAULT_QUIC_PORT: u16 = 43145;
const MAX_CANDIDATE_BYTES: usize = 512;

fn emit(line: impl AsRef<str>) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{}", line.as_ref());
    let _ = out.flush();
}

fn transport_name(transport: Transport) -> &'static str {
    match transport {
        Transport::Tcp => "tcp",
        Transport::QuicV1 => "quic",
    }
}

fn limits() -> DatagramLimits {
    let messages = 8;
    DatagramLimits {
        ingress: TopicLimits {
            payload_bytes: MAX_CANDIDATE_BYTES,
            publications_per_second: 64,
            registrations: 4,
            queue_messages: messages,
            queue_bytes: messages * (6 + MAX_CANDIDATE_BYTES),
        },
        egress_per_second: 64,
        egress_messages: 4,
        egress_bytes: 4 * MAX_CANDIDATE_BYTES,
    }
}

#[derive(Default)]
struct SinkStats {
    attempted: u64,
    tcp: u64,
    quic: u64,
    failed: u64,
}

/// Production `DiscoverySink` plus fixture observation of the actual
/// nominated transport/destination. Admission and dialing stay in the
/// production sink; this wrapper only records boundary outcomes.
struct ObservingSink {
    inner: Rc<DiscoverySink>,
    stats: Rc<RefCell<SinkStats>>,
    started: Instant,
    host: String,
}

impl candidate_sink::Server for ObservingSink {
    async fn submit(
        self: Rc<Self>,
        params: candidate_sink::SubmitParams,
        results: candidate_sink::SubmitResults,
    ) -> capnp::Result<()> {
        let (peer, targets) = {
            let proposal = params.get()?;
            let peer = PeerId::from_bytes(proposal.get_peer_id()?)
                .map(|id| id.to_string())
                .unwrap_or_else(|_| "invalid".into());
            let mut targets = Vec::new();
            for candidate in proposal.get_candidates()?.iter() {
                let transport = candidate.require_transport()?;
                let address = candidate.get_destination()?;
                let ip = address.require_ipv4()?;
                let port = address.get_port();
                targets.push((transport, SocketAddrV4::new(ip, port)));
            }
            (peer, targets)
        };
        {
            let mut stats = self.stats.borrow_mut();
            stats.attempted += 1;
            for (transport, _) in &targets {
                match transport {
                    Transport::Tcp => stats.tcp += 1,
                    Transport::QuicV1 => stats.quic += 1,
                }
            }
        }
        let rendered = targets
            .iter()
            .map(|(transport, destination)| {
                format!("{}@{}", transport_name(*transport), destination)
            })
            .collect::<Vec<_>>()
            .join(",");
        emit(format!(
            "SUBMIT host={} peer={} count={} candidates={} elapsed_ms={}",
            self.host,
            peer,
            targets.len(),
            rendered,
            self.started.elapsed().as_millis()
        ));
        let result = candidate_sink::Server::submit(self.inner.clone(), params, results).await;
        match &result {
            Ok(()) => emit(format!(
                "SUBMIT_RESULT host={} outcome=ok count={} elapsed_ms={}",
                self.host,
                targets.len(),
                self.started.elapsed().as_millis()
            )),
            Err(error) => {
                self.stats.borrow_mut().failed += 1;
                emit(format!(
                    "SUBMIT_RESULT host={} outcome=error:{} count={} elapsed_ms={}",
                    self.host,
                    error.kind,
                    targets.len(),
                    self.started.elapsed().as_millis()
                ));
            }
        }
        result
    }
}

/// Authorized service reached only after production Terminal login and
/// `VatListener.serveAuthenticated` method policy admission.
struct ChallengeService {
    peer_id: Vec<u8>,
    calls: Rc<Cell<u64>>,
}

impl membrane::Server for ChallengeService {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        self.calls.set(self.calls.get() + 1);
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        Ok(())
    }
}

/// Terminal-domain signer using the Host identity keypair. This reproduces
/// `auth::SigningDomain::terminal_membrane()` for the application Vat
/// listener (`ww-terminal-membrane` / `/ww-terminal-membrane/challenge`).
struct TerminalSigner {
    key: Cell<Option<Keypair>>,
}

impl auth_capnp::signer::Server for TerminalSigner {
    async fn sign(
        self: capnp::capability::Rc<Self>,
        params: auth_capnp::signer::SignParams,
        mut results: auth_capnp::signer::SignResults,
    ) -> capnp::Result<()> {
        let key = self
            .key
            .take()
            .ok_or_else(|| capnp::Error::failed("terminal signer reused".into()))?;
        let params = params.get()?;
        let payload = [
            params.get_nonce().to_be_bytes(),
            params.get_epoch_seq().to_be_bytes(),
        ]
        .concat();
        let envelope = SignedEnvelope::new(
            &key,
            "ww-terminal-membrane".into(),
            b"/ww-terminal-membrane/challenge".to_vec(),
            payload,
        )
        .map_err(|error| capnp::Error::failed(error.to_string()))?;
        results.get().set_sig(&envelope.into_protobuf_encoding());
        Ok(())
    }
}

async fn publish_service(
    listener: vat_listener::Client,
    session: membrane::Client,
    authorized: &[Vec<u8>],
) -> capnp::Result<()> {
    if authorized.is_empty() {
        return Err(capnp::Error::failed(
            "at least one authorized key is required".into(),
        ));
    }
    let mut request = listener.serve_authenticated_request();
    {
        let mut params = request.get();
        params.set_protocol(PROTOCOL);
        params
            .reborrow()
            .init_cap()
            .set_as_capability(session.client.hook);
        let mut policy = params.init_policy();
        let mut profile = policy.reborrow().init_profiles(1).get(0);
        profile.set_name("graft");
        let mut methods = profile.init_methods(1);
        let mut method = methods.reborrow().get(0);
        method.set_interface_id(<membrane::Client as capnp::traits::HasTypeId>::TYPE_ID);
        method.set_ordinal(0);
        let mut recipients = policy.init_recipients(authorized.len() as u32);
        for (index, key) in authorized.iter().enumerate() {
            let mut recipient = recipients.reborrow().get(index as u32);
            recipient.set_profile("graft");
            recipient.set_verifying_key(key);
        }
    }
    request.send().promise.await?;
    Ok(())
}

async fn call_service(
    control: &mut libp2p_stream::Control,
    keypair: Keypair,
    peer: PeerId,
    protocol: &str,
    authorized_call: bool,
    started: Instant,
) -> capnp::Result<()> {
    let label = if authorized_call {
        "authorized"
    } else {
        "unauthorized"
    };
    let protocol = match ww::rpc::vat_protocol(protocol) {
        Ok(protocol) => protocol,
        Err(error) => {
            emit(format!("CALL {label} error=protocol:{error}"));
            return Ok(());
        }
    };
    let stream = match control.open_stream(peer, protocol).await {
        Ok(stream) => stream,
        Err(error) => {
            emit(format!(
                "CALL {label} error=open:{error} elapsed_ms={}",
                started.elapsed().as_millis()
            ));
            return Ok(());
        }
    };
    let dial = vat_dial::connect::<_, auth_capnp::terminal::Client<membrane::Owned>>(stream);
    let mut login = dial.bootstrap.login_request();
    login
        .get()
        .set_signer(capnp_rpc::new_client(TerminalSigner {
            key: Cell::new(Some(keypair)),
        }));
    let response = match login.send().promise.await {
        Ok(response) => response,
        Err(error) => {
            emit(format!(
                "CALL {label} error=login:{error} elapsed_ms={}",
                started.elapsed().as_millis()
            ));
            return Ok(());
        }
    };
    let result = response.get()?;
    let status = result.get_status()?;
    match status {
        LoginStatus::Granted => {
            let session = result.get_session()?;
            let response = session.graft_request().send().promise.await?;
            let grant = response.get()?;
            let echoed = grant.get_peer_id()?;
            emit(format!(
                "CALL {label} granted peer={} elapsed_ms={}",
                hex::encode(echoed),
                started.elapsed().as_millis()
            ));
        }
        other => emit(format!(
            "CALL {label} status={other:?} elapsed_ms={}",
            started.elapsed().as_millis()
        )),
    }
    drop(dial);
    Ok(())
}

struct Collector {
    providers: Rc<RefCell<Vec<(Vec<u8>, Vec<Vec<u8>>)>>>,
    done: Rc<Notify>,
}

impl provider_sink::Server for Collector {
    async fn provider(
        self: capnp::capability::Rc<Self>,
        params: provider_sink::ProviderParams,
        _: provider_sink::ProviderResults,
    ) -> capnp::Result<()> {
        let info = params.get()?.get_info()?;
        let peer = info.get_peer_id()?.to_vec();
        let mut addrs = Vec::new();
        for addr in info.get_addrs()?.iter() {
            addrs.push(addr?.to_vec());
        }
        self.providers.borrow_mut().push((peer, addrs));
        Ok(())
    }

    async fn done(
        self: capnp::capability::Rc<Self>,
        _: provider_sink::DoneParams,
        _: provider_sink::DoneResults,
    ) -> capnp::Result<()> {
        self.done.notify_one();
        Ok(())
    }
}

fn parse_identity_keys(text: &str) -> capnp::Result<Vec<Vec<u8>>> {
    let mut keys = Vec::new();
    for raw in text.split(',').filter(|raw| !raw.is_empty()) {
        let key = hex::decode(raw)
            .map_err(|error| capnp::Error::failed(format!("invalid key hex: {error}")))?;
        if key.len() != 32 {
            return Err(capnp::Error::failed("key must be 32 bytes".into()));
        }
        keys.push(key);
    }
    Ok(keys)
}

async fn provide(
    cmd_tx: &mpsc::Sender<SwarmCommand>,
    epoch: &EpochGuard,
    cid: &str,
    keep: &mut Vec<announcer::Client>,
) -> capnp::Result<()> {
    let client: announcer::Client =
        capnp_rpc::new_client(AnnouncerImpl::new(cmd_tx.clone(), epoch.clone()));
    let mut request = client.provide_request();
    request.get().set_key(cid);
    request.send().promise.await?;
    keep.push(client);
    Ok(())
}

async fn find(
    cmd_tx: &mpsc::Sender<SwarmCommand>,
    epoch: &EpochGuard,
    cid: &str,
    count: u32,
) -> capnp::Result<Vec<(Vec<u8>, Vec<Vec<u8>>)>> {
    let client: finder::Client =
        capnp_rpc::new_client(FinderImpl::new(cmd_tx.clone(), epoch.clone()));
    let providers = Rc::new(RefCell::new(Vec::new()));
    let done = Rc::new(Notify::new());
    let collector = Rc::new(Collector {
        providers: providers.clone(),
        done: done.clone(),
    });
    let sink: provider_sink::Client = capnp_rpc::new_client_from_rc(collector);
    let mut request = client.find_providers_request();
    {
        let mut params = request.get();
        params.set_key(cid);
        params.set_count(count);
        params.set_sink(sink);
    }
    tokio::time::timeout(Duration::from_secs(10), request.send().promise)
        .await
        .map_err(|_| capnp::Error::failed("provider query timed out".into()))??;
    let found = providers.borrow().clone();
    Ok(found)
}

fn resource_stats(stats: &SinkStats, started: Instant) -> String {
    let (mut rss, mut hwm, mut threads) = (0u64, 0u64, 0u64);
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            let mut fields = line.split_whitespace();
            let Some(name) = fields.next() else { continue };
            let value = fields.next().and_then(|value| value.parse::<u64>().ok());
            match (name, value) {
                ("VmRSS:", Some(value)) => rss = value,
                ("VmHWM:", Some(value)) => hwm = value,
                ("Threads:", Some(value)) => threads = value,
                _ => {}
            }
        }
    }
    let fds = std::fs::read_dir("/proc/self/fd")
        .map(|entries| entries.count() as u64)
        .unwrap_or(0);
    format!(
        "STATS elapsed_ms={} rss_kb={} hwm_kb={} threads={} fds={} submit_attempted={} submit_tcp={} submit_quic={} submit_failed={}",
        started.elapsed().as_millis(),
        rss,
        hwm,
        threads,
        fds,
        stats.attempted,
        stats.tcp,
        stats.quic,
        stats.failed
    )
}

async fn host(executor: crate::executor::Client) -> capnp::Result<()> {
    let started = Instant::now();
    let host = std::env::var("WW_LAN_NAME").unwrap_or_else(|_| "host".into());
    let seed_hex = std::env::var("WW_LAN_SEED").expect("WW_LAN_SEED required");
    let mut seed = [0u8; 32];
    let decoded = hex::decode(seed_hex.trim()).expect("valid WW_LAN_SEED");
    assert_eq!(decoded.len(), 32, "WW_LAN_SEED must be 32 bytes");
    seed.copy_from_slice(&decoded);
    let keypair = Keypair::ed25519_from_bytes(&mut seed[..]).expect("valid ed25519 seed");
    let peer_id = keypair.public().to_peer_id();
    let public_key = keypair
        .public()
        .try_into_ed25519()
        .expect("ed25519 public key")
        .to_bytes();
    let group = std::env::var("WW_LAN_GROUP")
        .unwrap_or_else(|_| DEFAULT_GROUP.into())
        .parse::<SocketAddrV4>()
        .expect("valid multicast group");
    let transports = std::env::var("WW_LAN_TRANSPORTS").unwrap_or_else(|_| "dual".into());
    let tcp_port = std::env::var("WW_LAN_TCP_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_TCP_PORT);
    let quic_port = std::env::var("WW_LAN_QUIC_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_QUIC_PORT);

    let mut listen = Vec::new();
    if matches!(transports.as_str(), "tcp" | "dual") {
        listen.push(Multiaddr::from_str(&format!("/ip4/0.0.0.0/tcp/{tcp_port}")).unwrap());
    }
    if matches!(transports.as_str(), "quic" | "dual") {
        listen.push(Multiaddr::from_str(&format!("/ip4/0.0.0.0/udp/{quic_port}/quic-v1")).unwrap());
    }
    assert!(
        !listen.is_empty(),
        "WW_LAN_TRANSPORTS must be tcp, quic or dual"
    );
    let expected_listeners = listen.len();

    let net = Net::new(listen, keypair.clone(), None, vec![])
        .map_err(|error| capnp::Error::failed(error.to_string()))?;
    let dialer: DiscoveryDialer = net.discovery_dialer();
    let mut stream_control = net.stream_control();
    let state = ww::rpc::NetworkState::from_peer_id(peer_id.to_bytes());
    let (cmd_tx, cmd_rx) = mpsc::channel::<SwarmCommand>(16);
    let _net_task = tokio::task::spawn_local(net.run(state.clone(), cmd_rx));

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = state.snapshot().await;
        let concrete = snapshot
            .listen_addrs
            .iter()
            .filter(|bytes| {
                Multiaddr::try_from((*bytes).clone())
                    .ok()
                    .is_some_and(|address| {
                        matches!(
                            address.iter().next(),
                            Some(Protocol::Ip4(ip)) if !ip.is_loopback()
                        )
                    })
            })
            .count();
        if concrete >= expected_listeners {
            for address in &snapshot.listen_addrs {
                let rendered = Multiaddr::try_from(address.clone())
                    .map(|address| address.to_string())
                    .unwrap_or_else(|_| hex::encode(address));
                emit(format!("LISTEN host={} address={}", host, rendered));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err(capnp::Error::failed("Host listeners did not start".into()));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if std::env::var_os("WW_LAN_FAKE_QUIC").is_some() {
        let advertised = Multiaddr::from(Ipv4Addr::UNSPECIFIED)
            .with(Protocol::Udp(quic_port))
            .with(Protocol::QuicV1);
        assert!(state.add_listen_addr(advertised.to_vec()).await);
        emit(format!("ADVERTISE host={} address={}", host, advertised));
    }
    emit(format!(
        "IDENTITY host={} peer_id={} peer_hex={} public_key={}",
        host,
        peer_id,
        hex::encode(peer_id.to_bytes()),
        hex::encode(public_key)
    ));

    let (_epochs, epoch_rx) = tokio::sync::watch::channel(Epoch::zero());
    let epoch = EpochGuard {
        issued_seq: 0,
        receiver: epoch_rx,
    };
    let view = InterfaceView::new(epoch.clone(), 8.try_into().unwrap());
    let connectivity = ConnectivityView::new(epoch.clone());
    let connectivity_driver = tokio::task::spawn_local(ConnectivityView::drive(
        Rc::downgrade(&connectivity),
        state.clone(),
    ));
    let manager =
        InterfaceManager::new(epoch.clone(), 8.try_into().unwrap(), 2.try_into().unwrap());
    let stop = local_tasks::shutdown_token();
    // Subscribe before the watcher or Cell can connect, and publish the
    // current snapshot immediately. Otherwise a connection during startup
    // could leave the driver waiting for a duplicate transition.
    let mut connectivity_changes = state.subscribe_connectivity();
    let initial_connected = *connectivity_changes.borrow_and_update();
    emit(format!(
        "EVENT CONNECTED host={} value={} elapsed_ms={}",
        host,
        initial_connected,
        started.elapsed().as_millis()
    ));
    let connected_host = host.clone();
    tokio::task::spawn_local(async move {
        loop {
            if connectivity_changes.changed().await.is_err() {
                break;
            }
            let connected = *connectivity_changes.borrow_and_update();
            emit(format!(
                "EVENT CONNECTED host={} value={} elapsed_ms={}",
                connected_host,
                connected,
                started.elapsed().as_millis()
            ));
        }
    });

    let stats = Rc::new(RefCell::new(SinkStats::default()));
    let sink_stats = stats.clone();
    let generation_host = host.clone();
    let sink_dialer = dialer.clone();
    let controller_dialer = dialer.clone();
    let local_peer = peer_id;
    let watcher_stop = stop.child_token();
    let watch_stop = watcher_stop.clone();
    let current_generation: Rc<RefCell<Option<Arc<Generation>>>> = Rc::new(RefCell::new(None));
    let generation_slot = current_generation.clone();
    let watcher = manager.watch_multicast(
        watch_stop,
        view.clone(),
        state.clone(),
        group,
        limits(),
        move |generation| {
            *generation_slot.borrow_mut() = Some(generation.clone());
            emit(format!(
                "EVENT GENERATION host={} elapsed_ms={}",
                generation_host,
                started.elapsed().as_millis()
            ));
            let inner = Rc::new(DiscoverySink::new(
                generation.clone(),
                local_peer,
                sink_dialer.clone(),
            ));
            Rc::new(ObservingSink {
                inner,
                stats: sink_stats.clone(),
                started,
                host: generation_host.clone(),
            })
        },
    );
    let mut watcher_task = Some(tokio::task::spawn_local(async move {
        if let Err(error) = watcher.await {
            emit(format!("ERROR watcher error={error}"));
        }
    }));

    let _cell: process::Client = launch_with_peer(
        &executor,
        &epoch,
        "discovery",
        &peer_id.to_bytes(),
        [
            ("discovery.interfaces", view.client().client),
            ("discovery.connectivity", connectivity.client().client),
        ],
    )
    .await?;

    emit(format!(
        "EVENT CELL_STARTED host={} elapsed_ms={}",
        host,
        started.elapsed().as_millis()
    ));

    emit(format!(
        "READY host={} elapsed_ms={}",
        host,
        started.elapsed().as_millis()
    ));

    let challenge_calls = Rc::new(Cell::new(0u64));
    let mut service_listener: Option<vat_listener::Client> = None;
    let mut provider_announcers = Vec::new();
    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    while let Some(line) = line_rx.recv().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let command = parts.next().unwrap_or("");
        match command {
            "SERVICE" => {
                let keys = parse_identity_keys(parts.next().unwrap_or(""))?;
                if service_listener.is_none() {
                    let listener: vat_listener::Client = capnp_rpc::new_client(
                        VatListenerImpl::new(stream_control.clone(), epoch.clone()),
                    );
                    let service = Rc::new(ChallengeService {
                        peer_id: peer_id.to_bytes(),
                        calls: challenge_calls.clone(),
                    });
                    let session: membrane::Client = capnp_rpc::new_client_from_rc(service);
                    publish_service(listener.clone(), session, &keys).await?;
                    service_listener = Some(listener);
                }
                emit(format!(
                    "SERVICE_READY host={} authorized={} elapsed_ms={}",
                    host,
                    keys.len(),
                    started.elapsed().as_millis()
                ));
            }
            "PROVIDE" => {
                let cid = parts.next().unwrap_or("");
                provide(&cmd_tx, &epoch, cid, &mut provider_announcers).await?;
                emit(format!(
                    "PROVIDED host={} cid={} elapsed_ms={}",
                    host,
                    cid,
                    started.elapsed().as_millis()
                ));
            }
            "FIND" => {
                let cid = parts.next().unwrap_or("");
                let count = parts
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(4);
                let providers = find(&cmd_tx, &epoch, cid, count).await?;
                let mut records = Vec::new();
                for (peer, addrs) in &providers {
                    let id = PeerId::from_bytes(peer)
                        .map(|id| id.to_string())
                        .unwrap_or_else(|_| hex::encode(peer));
                    let addresses = addrs
                        .iter()
                        .map(|addr| {
                            Multiaddr::try_from(addr.clone())
                                .map(|address| address.to_string())
                                .unwrap_or_else(|_| hex::encode(addr))
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    records.push(format!("{id}|{addresses}"));
                }
                emit(format!(
                    "FOUND host={} cid={} count={} records={} elapsed_ms={}",
                    host,
                    cid,
                    providers.len(),
                    if records.is_empty() {
                        "-".into()
                    } else {
                        records.join(";")
                    },
                    started.elapsed().as_millis()
                ));
            }
            "CALL" | "UNAUTHORIZED_CALL" => {
                let peer = parts
                    .next()
                    .unwrap_or("")
                    .parse::<PeerId>()
                    .map_err(|error| capnp::Error::failed(format!("invalid peer: {error}")))?;
                let protocol = parts.next().unwrap_or(PROTOCOL);
                let authorized_call = command == "CALL";
                let key = if authorized_call {
                    keypair.clone()
                } else {
                    Keypair::generate_ed25519()
                };
                call_service(
                    &mut stream_control,
                    key,
                    peer,
                    protocol,
                    authorized_call,
                    started,
                )
                .await?;
            }
            "CHALLENGE_COUNT" => {
                emit(format!(
                    "CHALLENGE_COUNT host={} count={}",
                    host,
                    challenge_calls.get()
                ));
            }
            "SUBMIT" => {
                let peer = parts
                    .next()
                    .unwrap_or("")
                    .parse::<PeerId>()
                    .map_err(|error| capnp::Error::failed(format!("invalid peer: {error}")))?;
                let spec = parts.next().unwrap_or("");
                let mut candidates = Vec::new();
                for item in spec.split(',').filter(|item| !item.is_empty()) {
                    let (name, destination) = item
                        .split_once('@')
                        .ok_or_else(|| capnp::Error::failed(format!("invalid candidate {item}")))?;
                    let transport = match name {
                        "tcp" => Transport::Tcp,
                        "quic" => Transport::QuicV1,
                        other => {
                            return Err(capnp::Error::failed(format!("unknown transport {other}")));
                        }
                    };
                    let destination = destination.parse::<SocketAddrV4>().map_err(|error| {
                        capnp::Error::failed(format!("invalid destination {destination}: {error}"))
                    })?;
                    candidates.push((transport, destination));
                }
                let generation = current_generation
                    .borrow()
                    .clone()
                    .ok_or_else(|| capnp::Error::failed("no current generation".into()))?;
                let inner = Rc::new(DiscoverySink::new(
                    generation,
                    local_peer,
                    controller_dialer.clone(),
                ));
                let sink = Rc::new(ObservingSink {
                    inner,
                    stats: stats.clone(),
                    started,
                    host: host.clone(),
                });
                let client: candidate_sink::Client = capnp_rpc::new_client_from_rc(sink);
                let mut request = client.submit_request();
                {
                    let mut proposal = request.get();
                    let peer_bytes = peer.to_bytes();
                    proposal.set_peer_id(&peer_bytes);
                    let mut list = proposal.reborrow().init_candidates(candidates.len() as u32);
                    for (index, (transport, destination)) in candidates.iter().enumerate() {
                        let mut candidate = list.reborrow().get(index as u32);
                        candidate.set_transport(*transport);
                        let mut address = candidate.init_destination();
                        address.set_ipv4((*destination.ip()).into());
                        address.set_port(destination.port());
                    }
                }
                let outcome = match request.send().promise.await {
                    Ok(_) => "ok".to_string(),
                    Err(error) => format!("error:{}", error.kind),
                };
                emit(format!(
                    "DIRECT host={} peer={} count={} outcome={} elapsed_ms={}",
                    host,
                    peer,
                    candidates.len(),
                    outcome,
                    started.elapsed().as_millis()
                ));
            }
            "RANDOM_PEER" => {
                let peer = Keypair::generate_ed25519().public().to_peer_id();
                emit(format!("RANDOM_PEER host={} id={}", host, peer));
            }
            "RETIRE" => {
                watcher_stop.cancel();
                if let Some(task) = watcher_task.take() {
                    let joined = tokio::time::timeout(Duration::from_secs(5), task)
                        .await
                        .map_err(|_| capnp::Error::failed("watcher retire timed out".into()))?;
                    joined.map_err(|error| {
                        capnp::Error::failed(format!("watcher join failed: {error}"))
                    })?;
                }
                emit(format!(
                    "RETIRED host={} elapsed_ms={}",
                    host,
                    started.elapsed().as_millis()
                ));
            }
            "STATS" => {
                emit(resource_stats(&stats.borrow(), started));
            }
            "EXIT" => {
                emit(format!("EXITING host={}", host));
                break;
            }
            other => emit(format!("ERROR host={} unknown={}", host, other)),
        }
    }

    stop.cancel();
    if let Some(task) = watcher_task.take() {
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    }
    let _ = connectivity_driver;
    let _ = service_listener;
    let _ = provider_announcers;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires tests/fixtures/topic/disconnected_lan_linux.py on Linux"]
async fn disconnected_lan_host() {
    if std::env::var_os("WW_LAN_NAME").is_none() {
        panic!("run only through tests/fixtures/topic/disconnected_lan_linux.py");
    }
    check_discovery(host).await;
}
