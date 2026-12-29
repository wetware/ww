//! Native owner-session probe for stock-Host virtual LAN qualification.
//!
//! Driven by `tests/stock_lan_linux.py`; built only from the isolated
//! `tests/fixtures/topic/host` manifest, not the main workspace. It opens the stock user Terminal on loopback with a disposable owner
//! identity, then uses the issued owner session's Stat, routing and VatListener
//! capabilities. Authorized Vat calls use fresh libp2p streams with Host
//! signing keys, matching the fixture's production Terminal path.
#![cfg(unix)]

use capnp::traits::HasTypeId;
use libp2p::{core::SignedEnvelope, identity::Keypair, Multiaddr, PeerId};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use ww::auth_capnp::{self, LoginStatus};
use ww::routing_capnp::{announcer, finder, provider_sink};
use ww::rpc::{user_terminal, vat_dial, vat_protocol, NetworkState, SwarmCommand};
use ww::system_capnp::{membrane, stat, vat_client, vat_listener};

type Terminal = auth_capnp::terminal::Client<membrane::Owned>;
type OwnerConnection = vat_dial::VatDial<Terminal>;

const PROTOCOL: &str = "challenge";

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
        results.get().set_peer_id(&self.peer_id);
        Ok(())
    }
}

struct Challenge {
    calls: Rc<Cell<u64>>,
    _client: membrane::Client,
}

struct OwnerSession {
    _connection: OwnerConnection,
    _session: membrane::Client,
    peer: PeerId,
    peer_hex: String,
    seed: [u8; 32],
    public_key: Vec<u8>,
    stat: Option<stat::Client>,
    finder: Option<finder::Client>,
    announcer: Option<announcer::Client>,
    vat_listener: Option<vat_listener::Client>,
    vat_dialer: Option<vat_client::Client>,
}

struct Probe {
    commands: mpsc::Sender<SwarmCommand>,
    control: libp2p_stream::Control,
    session: Option<OwnerSession>,
    challenge: Option<Challenge>,
}

#[derive(Clone)]
enum Json {
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

impl Json {
    fn render(&self, out: &mut String) {
        match self {
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Num(value) => out.push_str(&value.to_string()),
            Self::Str(value) => render_string(value, out),
            Self::Arr(values) => {
                out.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    value.render(out);
                }
                out.push(']');
            }
            Self::Obj(fields) => {
                out.push('{');
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    render_string(key, out);
                    out.push(':');
                    value.render(out);
                }
                out.push('}');
            }
        }
    }
}

fn render_string(value: &str, out: &mut String) {
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character < ' ' => {
                out.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}
impl From<u32> for Json {
    fn from(value: u32) -> Self {
        Self::Num(u64::from(value))
    }
}
impl From<u64> for Json {
    fn from(value: u64) -> Self {
        Self::Num(value)
    }
}
impl From<usize> for Json {
    fn from(value: usize) -> Self {
        Self::Num(value as u64)
    }
}
impl From<u128> for Json {
    fn from(value: u128) -> Self {
        Self::Num(value as u64)
    }
}
impl From<String> for Json {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}
impl From<&str> for Json {
    fn from(value: &str) -> Self {
        Self::Str(value.to_string())
    }
}
impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(values: Vec<T>) -> Self {
        Self::Arr(values.into_iter().map(Into::into).collect())
    }
}
impl<T: Clone + Into<Json>> From<&T> for Json {
    fn from(value: &T) -> Self {
        value.clone().into()
    }
}

macro_rules! json {
    ({ $($key:literal : $value:expr),* $(,)? }) => {
        Json::Obj(vec![$(($key, Json::from(&$value))),*])
    };
    ([ $($value:expr),* $(,)? ]) => {
        Json::Arr(vec![$(Json::from(&$value)),*])
    };
    ($value:expr) => {
        Json::from(&$value)
    };
}

fn emit(value: Json) {
    let mut rendered = String::new();
    value.render(&mut rendered);
    println!("PROBE {rendered}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

async fn connect_owner(
    commands: &mpsc::Sender<SwarmCommand>,
    control: &mut libp2p_stream::Control,
    multiaddr: &str,
    key_path: &str,
) -> Result<OwnerSession, String> {
    let address: Multiaddr = multiaddr
        .parse()
        .map_err(|error| format!("invalid multiaddr {multiaddr:?}: {error}"))?;
    let signing = ww::keys::load(key_path).map_err(|error| error.to_string())?;
    let seed = signing.to_bytes();
    let keypair = ww::keys::to_libp2p(&signing).map_err(|error| error.to_string())?;
    let peer = keypair.public().to_peer_id();
    let public_key = keypair
        .public()
        .try_into_ed25519()
        .map_err(|error| error.to_string())?
        .to_bytes()
        .to_vec();

    let (reply, ack) = oneshot::channel();
    commands
        .send(SwarmCommand::Connect {
            peer_id: peer,
            addrs: vec![address],
            reply,
        })
        .await
        .map_err(|error| format!("send connect: {error}"))?;
    tokio::time::timeout(Duration::from_secs(15), ack)
        .await
        .map_err(|_| "connect timed out".to_string())?
        .map_err(|error| format!("connect reply dropped: {error}"))?
        .map_err(|error| format!("connect failed: {error}"))?;

    let stream = tokio::time::timeout(Duration::from_secs(10), user_terminal::open(control, peer))
        .await
        .map_err(|_| "open user Terminal timed out".to_string())?
        .map_err(|error| format!("open user Terminal: {error}"))?;
    let connection = vat_dial::connect::<_, Terminal>(stream);
    let mut login = connection.bootstrap.login_request();
    login.get().set_signer(authority::user_terminal_signer(
        &peer,
        ww::keys::to_libp2p(&signing).map_err(|error| error.to_string())?,
    ));
    let response = tokio::time::timeout(Duration::from_secs(15), login.send().promise)
        .await
        .map_err(|_| "owner login timed out".to_string())?
        .map_err(|error| format!("owner login: {error}"))?;
    let result = response.get().map_err(|error| error.to_string())?;
    let status = result.get_status().map_err(|error| error.to_string())?;
    if status != LoginStatus::Granted {
        return Err(format!("owner login status {status:?}"));
    }
    let session = result.get_session().map_err(|error| error.to_string())?;
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        session.graft_request().send().promise,
    )
    .await
    .map_err(|_| "owner graft timed out".to_string())?
    .map_err(|error| format!("owner graft: {error}"))?;
    let grant = response.get().map_err(|error| error.to_string())?;
    let stat = grant
        .has_stat()
        .then(|| grant.get_stat())
        .transpose()
        .map_err(|error| error.to_string())?;
    let routing = grant.get_routing().map_err(|error| error.to_string())?;
    let finder = routing
        .has_finder()
        .then(|| routing.get_finder())
        .transpose()
        .map_err(|error| error.to_string())?;
    let announcer = routing
        .has_announcer()
        .then(|| routing.get_announcer())
        .transpose()
        .map_err(|error| error.to_string())?;
    let network = grant.get_network().map_err(|error| error.to_string())?;
    let vat = network.get_vat();
    let vat_listener = vat
        .has_listener()
        .then(|| vat.get_listener())
        .transpose()
        .map_err(|error| error.to_string())?;
    let vat_dialer = vat
        .has_dialer()
        .then(|| vat.get_dialer())
        .transpose()
        .map_err(|error| error.to_string())?;
    Ok(OwnerSession {
        _connection: connection,
        _session: session,
        peer,
        peer_hex: hex::encode(peer.to_bytes()),
        seed,
        public_key,
        stat,
        finder,
        announcer,
        vat_listener,
        vat_dialer,
    })
}

type ProviderRecords = Vec<(Vec<u8>, Vec<Vec<u8>>)>;

struct Collector {
    providers: Rc<RefCell<ProviderRecords>>,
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
        Ok(())
    }
}

impl Probe {
    async fn serve(&mut self, authorized_public_key: Vec<u8>) -> Result<(), String> {
        let session = self.session.as_ref().ok_or("no owner session")?;
        let listener = session
            .vat_listener
            .clone()
            .ok_or("owner session lacks VatListener")?;
        let calls = Rc::new(Cell::new(0));
        let service: membrane::Client = capnp_rpc::new_client_from_rc(Rc::new(ChallengeService {
            peer_id: session.peer.to_bytes(),
            calls: calls.clone(),
        }));
        let mut request = listener.serve_authenticated_request();
        {
            let mut params = request.get();
            params.set_protocol(PROTOCOL);
            let serve_service = service.clone();
            params
                .reborrow()
                .init_cap()
                .set_as_capability(serve_service.client.hook);
            let mut policy = params.init_policy();
            let mut profile = policy.reborrow().init_profiles(1).get(0);
            profile.set_name("graft");
            let mut methods = profile.init_methods(1);
            let mut method = methods.reborrow().get(0);
            method.set_interface_id(<membrane::Client as HasTypeId>::TYPE_ID);
            method.set_ordinal(0);
            let mut recipients = policy.init_recipients(1);
            let mut recipient = recipients.reborrow().get(0);
            recipient.set_profile("graft");
            recipient.set_verifying_key(&authorized_public_key);
        }
        tokio::time::timeout(Duration::from_secs(10), request.send().promise)
            .await
            .map_err(|_| "service publication timed out".to_string())?
            .map_err(|error| format!("service publication: {error}"))?;
        self.challenge = Some(Challenge {
            calls,
            _client: service,
        });
        Ok(())
    }

    async fn provide(&self, cid: &str) -> Result<(), String> {
        let session = self.session.as_ref().ok_or("no owner session")?;
        let announcer = session
            .announcer
            .clone()
            .ok_or("owner session lacks Announcer")?;
        let mut request = announcer.provide_request();
        request.get().set_key(cid);
        tokio::time::timeout(Duration::from_secs(10), request.send().promise)
            .await
            .map_err(|_| "provide timed out".to_string())?
            .map_err(|error| format!("provide: {error}"))?;
        Ok(())
    }

    async fn find(&self, cid: &str, count: u32) -> Result<ProviderRecords, String> {
        let session = self.session.as_ref().ok_or("no owner session")?;
        let finder = session.finder.clone().ok_or("owner session lacks Finder")?;
        let providers = Rc::new(RefCell::new(Vec::new()));
        let sink: provider_sink::Client = capnp_rpc::new_client_from_rc(Rc::new(Collector {
            providers: providers.clone(),
        }));
        let mut request = finder.find_providers_request();
        {
            let mut params = request.get();
            params.set_key(cid);
            params.set_count(count);
            params.set_sink(sink);
        }
        tokio::time::timeout(Duration::from_secs(15), request.send().promise)
            .await
            .map_err(|_| "find timed out".to_string())?
            .map_err(|error| format!("find: {error}"))?;
        let result = providers.borrow().clone();
        Ok(result)
    }

    async fn call(
        &mut self,
        target_hex: &str,
        target_address: &str,
        protocol: &str,
        mode: &str,
    ) -> Result<Json, String> {
        let session = self.session.as_ref().ok_or("no owner session")?;
        let seed = session.seed;
        let target = PeerId::from_bytes(
            &hex::decode(target_hex).map_err(|error| format!("target hex: {error}"))?,
        )
        .map_err(|error| format!("target peer id: {error}"))?;
        let address: Multiaddr = target_address
            .parse()
            .map_err(|error| format!("invalid target multiaddr: {error}"))?;
        let started = Instant::now();
        let (reply, ack) = oneshot::channel();
        if let Err(error) = self
            .commands
            .send(SwarmCommand::Connect {
                peer_id: target,
                addrs: vec![address],
                reply,
            })
            .await
        {
            return Ok(json!({
                "event": "call",
                "mode": mode,
                "outcome": "error",
                "error": format!("send connect: {error}"),
                "elapsed_ms": started.elapsed().as_millis(),
            }));
        }
        let connected = tokio::time::timeout(Duration::from_secs(15), ack).await;
        let connect_error = match connected {
            Ok(Ok(Ok(()))) => None,
            Ok(Ok(Err(error))) => Some(format!("target connect failed: {error}")),
            Ok(Err(error)) => Some(format!("target connect reply dropped: {error}")),
            Err(_) => Some("target connect timed out".to_string()),
        };
        if let Some(error) = connect_error {
            return Ok(json!({
                "event": "call",
                "mode": mode,
                "outcome": "error",
                "error": error,
                "elapsed_ms": started.elapsed().as_millis(),
            }));
        }
        let stream_protocol = match vat_protocol(protocol) {
            Ok(protocol) => protocol,
            Err(error) => {
                return Ok(json!({
                    "event": "call",
                    "mode": mode,
                    "outcome": "error",
                    "error": format!("vat protocol: {error}"),
                    "elapsed_ms": started.elapsed().as_millis(),
                }));
            }
        };
        let stream = match tokio::time::timeout(
            Duration::from_secs(10),
            self.control.open_stream(target, stream_protocol),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                return Ok(json!({
                    "event": "call",
                    "mode": mode,
                    "outcome": "error",
                    "error": format!("open vat stream: {error}"),
                    "elapsed_ms": started.elapsed().as_millis(),
                }));
            }
            Err(_) => {
                return Ok(json!({
                    "event": "call",
                    "mode": mode,
                    "outcome": "error",
                    "error": "open vat stream timed out",
                    "elapsed_ms": started.elapsed().as_millis(),
                }));
            }
        };
        let dial = vat_dial::connect::<_, Terminal>(stream);
        let keypair = if mode == "authorized" {
            let mut seed = seed;
            Keypair::ed25519_from_bytes(&mut seed[..]).map_err(|error| error.to_string())?
        } else {
            Keypair::generate_ed25519()
        };
        let mut login = dial.bootstrap.login_request();
        login
            .get()
            .set_signer(capnp_rpc::new_client(TerminalSigner {
                key: Cell::new(Some(keypair)),
            }));
        let response =
            match tokio::time::timeout(Duration::from_secs(15), login.send().promise).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    return Ok(json!({
                        "event": "call",
                        "mode": mode,
                        "outcome": "error",
                        "error": format!("login: {error}"),
                        "elapsed_ms": started.elapsed().as_millis(),
                    }));
                }
                Err(_) => {
                    return Ok(json!({
                        "event": "call",
                        "mode": mode,
                        "outcome": "error",
                        "error": "login timed out",
                        "elapsed_ms": started.elapsed().as_millis(),
                    }));
                }
            };
        let result = response.get().map_err(|error| error.to_string())?;
        let status = result.get_status().map_err(|error| error.to_string())?;
        let value = if status == LoginStatus::Granted {
            let issued = result.get_session().map_err(|error| error.to_string())?;
            let response = tokio::time::timeout(
                Duration::from_secs(15),
                issued.graft_request().send().promise,
            )
            .await
            .map_err(|_| "graft timed out".to_string())?
            .map_err(|error| format!("graft: {error}"))?;
            let grant = response.get().map_err(|error| error.to_string())?;
            let peer = hex::encode(grant.get_peer_id().map_err(|error| error.to_string())?);
            json!({
                "event": "call",
                "mode": mode,
                "outcome": "granted",
                "status": "granted",
                "peer_hex": peer,
                "elapsed_ms": started.elapsed().as_millis(),
            })
        } else {
            json!({
                "event": "call",
                "mode": mode,
                "outcome": "denied",
                "status": format!("{status:?}"),
                "elapsed_ms": started.elapsed().as_millis(),
            })
        };
        drop(dial);
        Ok(value)
    }

    async fn deny_terminal(&mut self, wrong_key_path: &str) -> Result<Json, String> {
        let session = self.session.as_ref().ok_or("no owner session")?;
        let target = session.peer;
        let wrong = ww::keys::load(wrong_key_path).map_err(|error| error.to_string())?;
        let wrong_keypair = ww::keys::to_libp2p(&wrong).map_err(|error| error.to_string())?;
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            user_terminal::open(&mut self.control, target),
        )
        .await
        .map_err(|_| "open denied Terminal timed out".to_string())?
        .map_err(|error| format!("open denied Terminal: {error}"))?;
        let connection = vat_dial::connect::<_, Terminal>(stream);
        let mut login = connection.bootstrap.login_request();
        login
            .get()
            .set_signer(authority::user_terminal_signer(&target, wrong_keypair));
        let response = tokio::time::timeout(Duration::from_secs(15), login.send().promise)
            .await
            .map_err(|_| "denied login timed out".to_string())?
            .map_err(|error| format!("denied login: {error}"))?;
        let result = response.get().map_err(|error| error.to_string())?;
        let status = result.get_status().map_err(|error| error.to_string())?;
        let has_session = result.has_session();
        let value = json!({
            "event": "terminal_denied",
            "status": format!("{status:?}"),
            "has_session": has_session,
        });
        drop(connection);
        Ok(value)
    }

    async fn stat(&self) -> Result<Json, String> {
        let session = self.session.as_ref().ok_or("no owner session")?;
        let stat = session.stat.clone().ok_or("owner session lacks Stat")?;
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            stat.snapshot_request().send().promise,
        )
        .await
        .map_err(|_| "stat timed out".to_string())?
        .map_err(|error| format!("stat: {error}"))?;
        let snapshot = response
            .get()
            .map_err(|error| error.to_string())?
            .get_stat()
            .map_err(|error| error.to_string())?;
        let mut addrs = Vec::new();
        for addr in snapshot
            .get_listen_addrs()
            .map_err(|error| error.to_string())?
            .iter()
        {
            let bytes = addr.map_err(|error| error.to_string())?.to_vec();
            addrs.push(
                Multiaddr::try_from(bytes)
                    .map(|value| value.to_string())
                    .unwrap_or_else(|_| "<invalid>".into()),
            );
        }
        Ok(json!({
            "event": "stat",
            "peer_id": session.peer.to_string(),
            "peer_hex": session.peer_hex,
            "connected_peer_count": snapshot.get_connected_peer_count(),
            "listen_addrs": addrs,
            "has_finder": session.finder.is_some(),
            "has_announcer": session.announcer.is_some(),
            "has_vat_listener": session.vat_listener.is_some(),
            "has_vat_dialer": session.vat_dialer.is_some(),
            "has_stat": session.stat.is_some(),
        }))
    }
}

async fn handle(probe: &mut Probe, line: &str) -> Result<bool, String> {
    let started = Instant::now();
    let mut fields = line.split_whitespace();
    let Some(command) = fields.next() else {
        return Ok(false);
    };
    match command {
        "CONNECT" => {
            let address = fields.next().ok_or("CONNECT requires address")?;
            let key_path = fields.next().ok_or("CONNECT requires key path")?;
            let session =
                connect_owner(&probe.commands, &mut probe.control, address, key_path).await?;
            emit(json!({
                "event": "connected",
                "peer_id": session.peer.to_string(),
                "peer_hex": session.peer_hex,
                "public_key": hex::encode(&session.public_key),
                "has_finder": session.finder.is_some(),
                "has_announcer": session.announcer.is_some(),
                "has_vat_listener": session.vat_listener.is_some(),
                "has_vat_dialer": session.vat_dialer.is_some(),
                "has_stat": session.stat.is_some(),
                "elapsed_ms": started.elapsed().as_millis(),
            }));
            probe.session = Some(session);
        }
        "STAT" => {
            let value = probe.stat().await?;
            emit(value);
        }
        "PROVIDE" => {
            let cid = fields.next().ok_or("PROVIDE requires CID")?;
            probe.provide(cid).await?;
            emit(json!({
                "event": "provided",
                "cid": cid,
                "elapsed_ms": started.elapsed().as_millis(),
            }));
        }
        "FIND" => {
            let cid = fields.next().ok_or("FIND requires CID")?;
            let count: u32 = fields
                .next()
                .unwrap_or("4")
                .parse()
                .map_err(|error| format!("invalid count: {error}"))?;
            let found = probe.find(cid, count).await?;
            let records: Vec<Json> = found
                .iter()
                .map(|(peer, addrs)| {
                    let peer = PeerId::from_bytes(peer)
                        .map(|id| id.to_string())
                        .unwrap_or_else(|_| hex::encode(peer));
                    let addrs: Vec<String> = addrs
                        .iter()
                        .map(|addr| {
                            Multiaddr::try_from(addr.clone())
                                .map(|value| value.to_string())
                                .unwrap_or_else(|_| hex::encode(addr))
                        })
                        .collect();
                    json!({"peer_id": peer, "addrs": addrs})
                })
                .collect();
            emit(json!({
                "event": "found",
                "cid": cid,
                "count": records.len(),
                "records": records,
                "elapsed_ms": started.elapsed().as_millis(),
            }));
        }
        "SERVE" => {
            let key_hex = fields.next().ok_or("SERVE requires public key hex")?;
            let public_key =
                hex::decode(key_hex).map_err(|error| format!("public key hex: {error}"))?;
            if public_key.len() != 32 {
                return Err(format!(
                    "expected 32-byte public key, got {}",
                    public_key.len()
                ));
            }
            probe.serve(public_key).await?;
            emit(json!({
                "event": "service_ready",
                "protocol": PROTOCOL,
                "elapsed_ms": started.elapsed().as_millis(),
            }));
        }
        "COUNT" => {
            let calls = probe
                .challenge
                .as_ref()
                .map(|challenge| challenge.calls.get())
                .unwrap_or(0);
            emit(json!({"event": "count", "calls": calls}));
        }
        "CALL" => {
            let target = fields.next().ok_or("CALL requires target peer hex")?;
            let address = fields.next().ok_or("CALL requires target multiaddr")?;
            let protocol = fields.next().ok_or("CALL requires protocol")?;
            let mode = fields.next().unwrap_or("authorized");
            let value = probe.call(target, address, protocol, mode).await?;
            emit(value);
        }
        "TERMINAL_DENY" => {
            let key_path = fields.next().ok_or("TERMINAL_DENY requires key path")?;
            let value = probe.deny_terminal(key_path).await?;
            emit(value);
        }
        "EXIT" => return Ok(true),
        other => return Err(format!("unknown command {other:?}")),
    }
    Ok(false)
}

#[test]
#[ignore = "driven by tests/stock_lan_linux.py"]
fn stock_probe_host() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(tokio::task::LocalSet::new().run_until(async {
        let keypair = Keypair::generate_ed25519();
        let transport_peer_id = keypair.public().to_peer_id();
        let net =
            ww::host::Net::new(vec![], keypair, None, vec![]).map_err(|error| error.to_string())?;
        let control = net.stream_control();
        let state = NetworkState::from_peer_id(net.local_peer_id().to_bytes());
        let (commands, rx) = mpsc::channel(16);
        let network = tokio::task::spawn_local(net.run(state, rx));
        let mut probe = Probe {
            commands,
            control,
            session: None,
            challenge: None,
        };
        emit(json!({
            "event": "probe_ready",
            "transport_peer_id": transport_peer_id.to_string(),
        }));
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Some(line) = lines.next_line().await.map_err(|error| error.to_string())? {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match handle(&mut probe, line).await {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => emit(json!({"event": "error", "command": line, "error": error})),
            }
        }
        drop(probe);
        network.abort();
        Ok::<(), String>(())
    }));
    result.unwrap();
}
