//! Fixture-local Survey protocol state and wire formats.
//!
//! The Cell owns this state. The Host only supplies observed datagrams,
//! publication admission and candidate admission.
use crate::survey_capnp::packet;
use capnp::message::ReaderOptions;
use std::net::SocketAddr;

pub const PROTOCOL_VERSION: u8 = 1;
pub const MAX_PACKET_BYTES: usize = 192;
pub const MAX_NAMESPACE_BYTES: usize = 64;
pub const MAX_PEER_ID_BYTES: usize = 64;
pub const MIN_PEER_ID_BYTES: usize = 2;
pub const MAX_REQUEST_OFFSETS: usize = 16;
pub const MAX_SUPPRESSION: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    CapnpPacked,
    Compact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Request {
        namespace: Vec<u8>,
        origin: u32,
        peer_id: Vec<u8>,
    },
    Advertisement {
        namespace: Vec<u8>,
        origin: u32,
        peer_id: Vec<u8>,
        tcp_port: u16,
    },
}

impl Message {
    pub fn namespace(&self) -> &[u8] {
        match self {
            Self::Request { namespace, .. } | Self::Advertisement { namespace, .. } => namespace,
        }
    }

    pub fn peer_id(&self) -> &[u8] {
        match self {
            Self::Request { peer_id, .. } | Self::Advertisement { peer_id, .. } => peer_id,
        }
    }

    pub fn origin(&self) -> u32 {
        match self {
            Self::Request { origin, .. } | Self::Advertisement { origin, .. } => *origin,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    TooLarge,
    UnsupportedVersion(u8),
    InvalidKind(u8),
    Truncated,
    Trailing,
    InvalidNamespaceLength(usize),
    InvalidPeerIdLength(usize),
    InvalidPort,
    Malformed,
}

fn validate_parts(
    namespace: &[u8],
    peer_id: &[u8],
    tcp_port: Option<u16>,
) -> Result<(), WireError> {
    if namespace.is_empty() || namespace.len() > MAX_NAMESPACE_BYTES {
        return Err(WireError::InvalidNamespaceLength(namespace.len()));
    }
    if peer_id.len() < MIN_PEER_ID_BYTES || peer_id.len() > MAX_PEER_ID_BYTES {
        return Err(WireError::InvalidPeerIdLength(peer_id.len()));
    }
    if tcp_port == Some(0) {
        return Err(WireError::InvalidPort);
    }
    Ok(())
}

pub fn encode(codec: Codec, message: &Message) -> Result<Vec<u8>, WireError> {
    match codec {
        Codec::CapnpPacked => encode_capnp(message),
        Codec::Compact => encode_compact(message),
    }
}

pub fn decode(codec: Codec, bytes: &[u8]) -> Result<Message, WireError> {
    match codec {
        Codec::CapnpPacked => decode_capnp(bytes),
        Codec::Compact => decode_compact(bytes),
    }
}

fn encode_capnp(message: &Message) -> Result<Vec<u8>, WireError> {
    let (namespace, origin, peer_id, port) = match message {
        Message::Request {
            namespace,
            origin,
            peer_id,
        } => (namespace, *origin, peer_id, None),
        Message::Advertisement {
            namespace,
            origin,
            peer_id,
            tcp_port,
        } => (namespace, *origin, peer_id, Some(*tcp_port)),
    };
    validate_parts(namespace, peer_id, port)?;
    let mut builder = capnp::message::Builder::new_default();
    {
        let mut root = builder.init_root::<packet::Builder>();
        root.set_version(PROTOCOL_VERSION);
        root.set_namespace(namespace);
        root.set_origin(origin);
        match port {
            None => root.init_request().set_peer_id(peer_id),
            Some(port) => {
                let mut advertisement = root.init_advertisement();
                advertisement.set_peer_id(peer_id);
                advertisement.set_tcp_port(port);
            }
        }
    }
    let mut bytes = Vec::new();
    capnp::serialize_packed::write_message(&mut bytes, &builder)
        .map_err(|_| WireError::Malformed)?;
    if bytes.len() > MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    Ok(bytes)
}

fn decode_capnp(bytes: &[u8]) -> Result<Message, WireError> {
    if bytes.len() > MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    let mut input = bytes;
    let mut options = ReaderOptions::new();
    options.traversal_limit_in_words(Some(64));
    options.nesting_limit(4);
    let message = capnp::serialize_packed::read_message(&mut input, options)
        .map_err(|_| WireError::Malformed)?;
    if !input.is_empty() {
        return Err(WireError::Trailing);
    }
    let root = message
        .get_root::<packet::Reader>()
        .map_err(|_| WireError::Malformed)?;
    if root.get_version() != PROTOCOL_VERSION {
        return Err(WireError::UnsupportedVersion(root.get_version()));
    }
    let namespace = root
        .get_namespace()
        .map_err(|_| WireError::Malformed)?
        .to_vec();
    let origin = root.get_origin();
    let message = match root.which().map_err(|_| WireError::Malformed)? {
        packet::Request(request) => {
            let request = request.map_err(|_| WireError::Malformed)?;
            let peer_id = request
                .get_peer_id()
                .map_err(|_| WireError::Malformed)?
                .to_vec();
            validate_parts(&namespace, &peer_id, None)?;
            Message::Request {
                namespace,
                origin,
                peer_id,
            }
        }
        packet::Advertisement(advertisement) => {
            let advertisement = advertisement.map_err(|_| WireError::Malformed)?;
            let peer_id = advertisement
                .get_peer_id()
                .map_err(|_| WireError::Malformed)?
                .to_vec();
            let tcp_port = advertisement.get_tcp_port();
            validate_parts(&namespace, &peer_id, Some(tcp_port))?;
            Message::Advertisement {
                namespace,
                origin,
                peer_id,
                tcp_port,
            }
        }
    };
    Ok(message)
}

fn encode_compact(message: &Message) -> Result<Vec<u8>, WireError> {
    let (kind, namespace, origin, peer_id, port) = match message {
        Message::Request {
            namespace,
            origin,
            peer_id,
        } => (0u8, namespace, *origin, peer_id, None),
        Message::Advertisement {
            namespace,
            origin,
            peer_id,
            tcp_port,
        } => (1u8, namespace, *origin, peer_id, Some(*tcp_port)),
    };
    validate_parts(namespace, peer_id, port)?;
    let mut bytes = Vec::with_capacity(2 + 4 + 1 + namespace.len() + 1 + peer_id.len() + 2);
    bytes.push(PROTOCOL_VERSION);
    bytes.push(kind);
    bytes.extend_from_slice(&origin.to_be_bytes());
    bytes.push(namespace.len() as u8);
    bytes.extend_from_slice(namespace);
    bytes.push(peer_id.len() as u8);
    bytes.extend_from_slice(peer_id);
    if let Some(port) = port {
        bytes.extend_from_slice(&port.to_be_bytes());
    }
    if bytes.len() > MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    Ok(bytes)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], WireError> {
        let end = self.offset.checked_add(count).ok_or(WireError::Truncated)?;
        if end > self.bytes.len() {
            return Err(WireError::Truncated);
        }
        let value = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, WireError> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

fn decode_compact(bytes: &[u8]) -> Result<Message, WireError> {
    if bytes.len() > MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    let mut input = Cursor { bytes, offset: 0 };
    let version = input.byte()?;
    if version != PROTOCOL_VERSION {
        return Err(WireError::UnsupportedVersion(version));
    }
    let kind = input.byte()?;
    let origin = input.u32()?;
    let namespace_len = input.byte()? as usize;
    if namespace_len == 0 || namespace_len > MAX_NAMESPACE_BYTES {
        return Err(WireError::InvalidNamespaceLength(namespace_len));
    }
    let namespace = input.take(namespace_len)?.to_vec();
    let peer_len = input.byte()? as usize;
    if !(MIN_PEER_ID_BYTES..=MAX_PEER_ID_BYTES).contains(&peer_len) {
        return Err(WireError::InvalidPeerIdLength(peer_len));
    }
    let peer_id = input.take(peer_len)?.to_vec();
    let message = match kind {
        0 => {
            validate_parts(&namespace, &peer_id, None)?;
            Message::Request {
                namespace,
                origin,
                peer_id,
            }
        }
        1 => {
            let tcp_port = input.u16()?;
            validate_parts(&namespace, &peer_id, Some(tcp_port))?;
            Message::Advertisement {
                namespace,
                origin,
                peer_id,
                tcp_port,
            }
        }
        other => return Err(WireError::InvalidKind(other)),
    };
    if input.offset != bytes.len() {
        return Err(WireError::Trailing);
    }
    Ok(message)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timing {
    pub startup_jitter_max_ms: u64,
    pub reply_delay_max_ms: u64,
    pub refresh_min_ms: u64,
    pub refresh_max_ms: u64,
    pub suppression: usize,
    pub request_offsets_ms: Vec<u64>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            startup_jitter_max_ms: 14,
            reply_delay_max_ms: 40,
            refresh_min_ms: 15_000,
            refresh_max_ms: 30_000,
            suppression: 3,
            request_offsets_ms: vec![0, 100, 250, 500, 1_000, 2_000, 4_000],
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub namespace: Vec<u8>,
    pub local_peer: Vec<u8>,
    pub local_origin: u32,
    pub tcp_port: u16,
    pub seed: u64,
    pub codec: Codec,
    pub timing: Timing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    InvalidNamespace,
    InvalidPeer,
    InvalidPort,
    InvalidRefresh,
    InvalidSuppression,
    InvalidRequestOffsets,
}

impl Config {
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_parts(&self.namespace, &self.local_peer, Some(self.tcp_port)).map_err(
            |error| match error {
                WireError::InvalidNamespaceLength(_) => ConfigError::InvalidNamespace,
                WireError::InvalidPeerIdLength(_) => ConfigError::InvalidPeer,
                _ => ConfigError::InvalidPort,
            },
        )?;
        let timing = &self.timing;
        if timing.refresh_min_ms == 0 || timing.refresh_min_ms > timing.refresh_max_ms {
            return Err(ConfigError::InvalidRefresh);
        }
        if timing.suppression == 0 || timing.suppression > MAX_SUPPRESSION {
            return Err(ConfigError::InvalidSuppression);
        }
        if timing.request_offsets_ms.len() > MAX_REQUEST_OFFSETS
            || timing
                .request_offsets_ms
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(ConfigError::InvalidRequestOffsets);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Publish(Message),
    Nominate {
        peer_id: Vec<u8>,
        destination: SocketAddr,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub requests: u64,
    pub advertisements: u64,
    pub nominations: u64,
    pub malformed: u64,
    pub ignored_namespace: u64,
    pub ignored_self: u64,
    pub suppressed_replies: u64,
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn range_inclusive(&mut self, low: u64, high: u64) -> u64 {
        debug_assert!(low <= high);
        let span = high - low + 1;
        low + self.next_u64() % span
    }
}

struct PendingReply {
    deadline: u64,
    suppressors: Vec<Vec<u8>>,
}

pub struct Engine {
    config: Config,
    rng: Rng,
    startup_ms: u64,
    startup_pending: bool,
    next_request_index: usize,
    contacted: bool,
    next_refresh: u64,
    pending_reply: Option<PendingReply>,
    now: u64,
    counters: Counters,
}

impl Engine {
    pub fn new(config: Config) -> Result<Self, ConfigError> {
        config.validate()?;
        let mut rng = Rng::new(config.seed);
        let startup_ms = rng.range_inclusive(0, config.timing.startup_jitter_max_ms);
        let first_refresh =
            rng.range_inclusive(config.timing.refresh_min_ms, config.timing.refresh_max_ms);
        let next_refresh = startup_ms.saturating_add(first_refresh);
        Ok(Self {
            config,
            rng,
            startup_ms,
            startup_pending: true,
            next_request_index: 0,
            contacted: false,
            next_refresh,
            pending_reply: None,
            now: 0,
            counters: Counters::default(),
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    pub fn contacted(&self) -> bool {
        self.contacted
    }

    pub fn startup_deadline(&self) -> Option<u64> {
        self.startup_pending.then_some(self.startup_ms)
    }

    fn next_request_deadline(&self) -> Option<u64> {
        if self.contacted {
            return None;
        }
        self.config
            .timing
            .request_offsets_ms
            .get(self.next_request_index)
            .map(|offset| self.startup_ms.saturating_add(*offset))
    }

    pub fn next_deadline(&self) -> Option<u64> {
        [
            self.startup_deadline(),
            self.next_request_deadline(),
            self.pending_reply.as_ref().map(|reply| reply.deadline),
            Some(self.next_refresh),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn request(&self) -> Message {
        Message::Request {
            namespace: self.config.namespace.clone(),
            origin: self.config.local_origin,
            peer_id: self.config.local_peer.clone(),
        }
    }

    fn advertisement(&self) -> Message {
        Message::Advertisement {
            namespace: self.config.namespace.clone(),
            origin: self.config.local_origin,
            peer_id: self.config.local_peer.clone(),
            tcp_port: self.config.tcp_port,
        }
    }

    /// Process every deadline at or before `now_ms`. A late clock emits at most
    /// one request and one advertisement instead of replaying missed intervals.
    pub fn advance_to(&mut self, now_ms: u64, actions: &mut Vec<Action>) {
        if now_ms < self.now {
            return;
        }
        self.now = now_ms;
        let mut announce = false;
        if self.startup_pending && self.startup_ms <= now_ms {
            self.startup_pending = false;
            announce = true;
        }
        if !self.contacted {
            let mut request_due = false;
            while let Some(offset) = self
                .config
                .timing
                .request_offsets_ms
                .get(self.next_request_index)
            {
                let deadline = self.startup_ms.saturating_add(*offset);
                if deadline > now_ms {
                    break;
                }
                self.next_request_index += 1;
                request_due = true;
            }
            if request_due {
                actions.push(Action::Publish(self.request()));
                self.counters.requests += 1;
            }
        }
        if self
            .pending_reply
            .as_ref()
            .is_some_and(|reply| reply.deadline <= now_ms)
        {
            self.pending_reply = None;
            announce = true;
        }
        if self.next_refresh <= now_ms {
            announce = true;
            let interval = self.rng.range_inclusive(
                self.config.timing.refresh_min_ms,
                self.config.timing.refresh_max_ms,
            );
            self.next_refresh = now_ms.saturating_add(interval);
        }
        if announce {
            actions.push(Action::Publish(self.advertisement()));
            self.counters.advertisements += 1;
        }
    }

    /// Decode and process one received datagram. Timers due at `now_ms` run
    /// before the datagram. Malformed input changes only the malformed counter.
    pub fn receive(
        &mut self,
        now_ms: u64,
        bytes: &[u8],
        source: SocketAddr,
        actions: &mut Vec<Action>,
    ) -> Result<(), WireError> {
        self.advance_to(now_ms, actions);
        match decode(self.config.codec, bytes) {
            Ok(message) => {
                self.handle_message(now_ms, message, source, actions);
                Ok(())
            }
            Err(error) => {
                self.note_malformed();
                Err(error)
            }
        }
    }

    /// Account for a datagram that failed decoding.
    pub fn note_malformed(&mut self) {
        self.counters.malformed += 1;
    }

    /// Apply one already-decoded message at `now_ms`. The caller must run
    /// `advance_to` first, as `receive` does.
    pub fn handle_message(
        &mut self,
        now_ms: u64,
        message: Message,
        source: SocketAddr,
        actions: &mut Vec<Action>,
    ) {
        if message.namespace() != self.config.namespace.as_slice() {
            self.counters.ignored_namespace += 1;
            return;
        }
        if message.peer_id() == self.config.local_peer.as_slice() {
            self.counters.ignored_self += 1;
            return;
        }
        match message {
            Message::Request { .. } => {
                if self.pending_reply.is_none() {
                    let delay = self
                        .rng
                        .range_inclusive(0, self.config.timing.reply_delay_max_ms);
                    let deadline = now_ms.saturating_add(delay);
                    self.pending_reply = Some(PendingReply {
                        deadline,
                        suppressors: Vec::new(),
                    });
                    if deadline <= now_ms {
                        self.advance_to(now_ms, actions);
                    }
                }
            }
            Message::Advertisement {
                peer_id, tcp_port, ..
            } => {
                let threshold = self.config.timing.suppression;
                let mut suppress = false;
                if let Some(reply) = &mut self.pending_reply {
                    if !reply.suppressors.iter().any(|seen| seen == &peer_id) {
                        reply.suppressors.push(peer_id.clone());
                        if reply.suppressors.len() >= threshold {
                            suppress = true;
                        }
                    }
                }
                if suppress {
                    self.pending_reply = None;
                    self.counters.suppressed_replies += 1;
                }
                let destination = SocketAddr::new(source.ip(), tcp_port);
                actions.push(Action::Nominate {
                    peer_id,
                    destination,
                });
                self.counters.nominations += 1;
            }
        }
    }

    /// A compatible authenticated contact stops remaining fast retries.
    /// Advertisements, pending replies and listening continue independently.
    pub fn on_contact(&mut self, now_ms: u64, actions: &mut Vec<Action>) {
        if !self.contacted {
            self.contacted = true;
            self.next_request_index = self.config.timing.request_offsets_ms.len();
        }
        self.advance_to(now_ms, actions);
    }
}
