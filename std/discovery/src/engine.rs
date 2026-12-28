//! Pure deterministic Survey v1 protocol state for one Host Cell.
use crate::wire::{
    self, decode_incoming, eligible, parse_transport, Advertisement, Incoming, Packet, Transport,
    WireError, FULL_COVERAGE, MAX_TRANSPORTS, MAX_TRANSPORT_SUFFIX_BYTES,
};
use std::{collections::BTreeMap, net::SocketAddr};

pub const MAX_SUPPRESSION: usize = 16;
pub const MAX_RETRY_OFFSETS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timing {
    pub startup_jitter_min_ms: u64,
    pub startup_jitter_max_ms: u64,
    pub reply_delay_max_ms: u64,
    pub refresh_min_ms: u64,
    pub refresh_max_ms: u64,
    pub suppression: usize,
    pub retry_offsets_ms: Vec<u64>,
    pub warning_interval_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            // Ratified provisional default (2026-12-24, #1043). The 0-14 ms
            // and 5-20 ms variants remain measured comparison evidence.
            startup_jitter_min_ms: 0,
            startup_jitter_max_ms: 20,
            reply_delay_max_ms: 40,
            refresh_min_ms: 15_000,
            refresh_max_ms: 30_000,
            suppression: 3,
            retry_offsets_ms: vec![100, 250, 500, 1_000, 2_000, 4_000],
            warning_interval_ms: 1_000,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub local_peer: Vec<u8>,
    pub local_origin: u32,
    pub seed: u64,
    pub timing: Timing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    InvalidPeerId,
    InvalidOrigin,
    InvalidJitter,
    InvalidRefresh,
    InvalidSuppression,
    InvalidRetries,
    InvalidWarningInterval,
}

impl Config {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !(wire::MIN_PEER_ID_BYTES..=wire::MAX_PEER_ID_BYTES).contains(&self.local_peer.len()) {
            return Err(ConfigError::InvalidPeerId);
        }
        let timing = &self.timing;
        if timing.startup_jitter_min_ms > timing.startup_jitter_max_ms {
            return Err(ConfigError::InvalidJitter);
        }
        if timing.refresh_min_ms == 0 || timing.refresh_min_ms > timing.refresh_max_ms {
            return Err(ConfigError::InvalidRefresh);
        }
        if timing.suppression == 0 || timing.suppression > MAX_SUPPRESSION {
            return Err(ConfigError::InvalidSuppression);
        }
        if timing.retry_offsets_ms.len() > MAX_RETRY_OFFSETS
            || timing
                .retry_offsets_ms
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(ConfigError::InvalidRetries);
        }
        if timing.warning_interval_ms == 0 {
            return Err(ConfigError::InvalidWarningInterval);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NominationTarget {
    pub transport: Transport,
    pub destination: SocketAddr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Publish {
        generation: u64,
        packet: Packet,
    },
    Nominate {
        generation: u64,
        peer_id: Vec<u8>,
        targets: Vec<NominationTarget>,
    },
    Warn {
        kind: WarningKind,
        now_ms: u64,
        dropped: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarningKind {
    PublishSaturated,
    SinkSaturated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpResult {
    Admitted,
    Saturated,
    Revoked,
    Invalid,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub inbound_valid: u64,
    pub inbound_malformed: u64,
    pub inbound_ineligible: u64,
    pub inbound_self: u64,
    pub requests_scheduled: u64,
    pub replies_suppressed: u64,
    pub publish_attempted: u64,
    pub publish_admitted: u64,
    pub publish_saturated: u64,
    pub publish_revoked: u64,
    pub publish_invalid: u64,
    pub publish_failed: u64,
    pub sink_attempted: u64,
    pub sink_admitted: u64,
    pub sink_saturated: u64,
    pub sink_revoked: u64,
    pub sink_invalid: u64,
    pub sink_failed: u64,
    pub warnings_emitted: u64,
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
        low + self.next_u64() % (high - low + 1)
    }
}

struct PendingReply {
    deadline: u64,
    suppressors: Vec<Vec<u8>>,
}

struct InterfaceState {
    generation: u64,
    listen_suffixes: Vec<Vec<u8>>,
    rng: Rng,
    startup_due: Option<u64>,
    started: bool,
    next_refresh: u64,
    pending_reply: Option<PendingReply>,
    retry_start: Option<u64>,
    next_retry: usize,
    topic_revoked: bool,
    sink_revoked: bool,
}

#[derive(Clone, Copy, Default)]
struct WarningState {
    next_ms: u64,
    pending_dropped: u64,
}

pub struct Engine {
    config: Config,
    connected: bool,
    interfaces: BTreeMap<u64, InterfaceState>,
    counters: Counters,
    warnings: [WarningState; 2],
}

impl Engine {
    pub fn new(config: Config, connected: bool) -> Result<Self, ConfigError> {
        config.validate()?;
        Ok(Self {
            config,
            connected,
            interfaces: BTreeMap::new(),
            counters: Counters::default(),
            warnings: [WarningState::default(); 2],
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn connected(&self) -> bool {
        self.connected
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    pub fn reset_counters(&mut self) {
        self.counters = Counters::default();
        self.warnings = [WarningState::default(); 2];
    }

    pub fn interface_count(&self) -> usize {
        self.interfaces.len()
    }

    pub fn listen_suffixes(&self, generation: u64) -> Option<&[Vec<u8>]> {
        self.interfaces
            .get(&generation)
            .map(|state| state.listen_suffixes.as_slice())
    }

    fn interface_seed(&self, generation: u64) -> u64 {
        self.config.seed
            ^ generation
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .rotate_left(17)
    }

    /// Public form of the suffix whitelist. The Cell wiring uses it to drop
    /// invalid rows before creating any subscription.
    pub fn valid_listen_suffixes(suffixes: &[Vec<u8>]) -> bool {
        Self::valid_suffixes(suffixes)
    }

    fn valid_suffixes(suffixes: &[Vec<u8>]) -> bool {
        suffixes.len() <= MAX_TRANSPORTS
            && suffixes.iter().all(|suffix| {
                suffix.len() <= MAX_TRANSPORT_SUFFIX_BYTES && parse_transport(suffix).is_some()
            })
    }

    pub fn add_interface(
        &mut self,
        generation: u64,
        listen_suffixes: Vec<Vec<u8>>,
        now_ms: u64,
    ) -> Result<(), WireError> {
        if !Self::valid_suffixes(&listen_suffixes) {
            return Err(WireError::InvalidTransportSuffix);
        }
        let mut rng = Rng::new(self.interface_seed(generation));
        let jitter = rng.range_inclusive(
            self.config.timing.startup_jitter_min_ms,
            self.config.timing.startup_jitter_max_ms,
        );
        let startup_due = now_ms.saturating_add(jitter);
        let first_refresh = rng.range_inclusive(
            self.config.timing.refresh_min_ms,
            self.config.timing.refresh_max_ms,
        );
        self.interfaces.insert(
            generation,
            InterfaceState {
                generation,
                listen_suffixes,
                rng,
                startup_due: Some(startup_due),
                started: false,
                next_refresh: startup_due.saturating_add(first_refresh),
                pending_reply: None,
                retry_start: None,
                next_retry: 0,
                topic_revoked: false,
                sink_revoked: false,
            },
        );
        Ok(())
    }

    pub fn remove_interface(&mut self, generation: u64) {
        self.interfaces.remove(&generation);
    }

    pub fn listen_suffixes_changed(
        &mut self,
        generation: u64,
        listen_suffixes: Vec<Vec<u8>>,
    ) -> Result<(), WireError> {
        if !Self::valid_suffixes(&listen_suffixes) {
            return Err(WireError::InvalidTransportSuffix);
        }
        if let Some(state) = self.interfaces.get_mut(&generation) {
            state.listen_suffixes = listen_suffixes;
        }
        Ok(())
    }

    fn local_advertisement(&self, state: &InterfaceState) -> Option<Advertisement> {
        (!state.listen_suffixes.is_empty()).then(|| Advertisement {
            peer_id: self.config.local_peer.clone(),
            transports: state.listen_suffixes.clone(),
        })
    }

    fn emit_publish(&mut self, state: &InterfaceState, packet: Packet, actions: &mut Vec<Action>) {
        if state.topic_revoked {
            return;
        }
        self.counters.publish_attempted += 1;
        actions.push(Action::Publish {
            generation: state.generation,
            packet,
        });
    }

    fn emit_nominate(
        &mut self,
        state: &InterfaceState,
        peer_id: &[u8],
        targets: Vec<NominationTarget>,
        actions: &mut Vec<Action>,
    ) {
        if state.sink_revoked || targets.is_empty() {
            return;
        }
        self.counters.sink_attempted += 1;
        actions.push(Action::Nominate {
            generation: state.generation,
            peer_id: peer_id.to_vec(),
            targets,
        });
    }

    fn emit_advertisement(&mut self, state: &InterfaceState, actions: &mut Vec<Action>) {
        if let Some(advertisement) = self.local_advertisement(state) {
            self.emit_publish(
                state,
                Packet {
                    request: false,
                    distance: FULL_COVERAGE,
                    origin: self.config.local_origin,
                    advertisement: Some(advertisement),
                },
                actions,
            );
        }
    }

    fn emit_active_solicitation(&mut self, state: &InterfaceState, actions: &mut Vec<Action>) {
        let advertisement = self.local_advertisement(state);
        let packet = Packet {
            request: true,
            distance: FULL_COVERAGE,
            origin: self.config.local_origin,
            advertisement,
        };
        self.counters.requests_scheduled += 1;
        self.emit_publish(state, packet, actions);
    }

    fn start_active(&mut self, state: &mut InterfaceState, now_ms: u64, actions: &mut Vec<Action>) {
        self.emit_active_solicitation(state, actions);
        if self.config.timing.retry_offsets_ms.is_empty() {
            state.retry_start = None;
            state.next_retry = 0;
        } else {
            state.retry_start = Some(now_ms);
            state.next_retry = 0;
        }
    }

    fn retry_deadline(&self, state: &InterfaceState) -> Option<u64> {
        if self.connected
            || state.retry_start.is_none()
            || state.next_retry >= self.config.timing.retry_offsets_ms.len()
        {
            return None;
        }
        state.retry_start.map(|start| {
            start.saturating_add(self.config.timing.retry_offsets_ms[state.next_retry])
        })
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.interfaces
            .values()
            .filter(|state| !state.topic_revoked)
            .flat_map(|state| {
                [
                    state.startup_due,
                    Some(state.next_refresh),
                    state.pending_reply.as_ref().map(|reply| reply.deadline),
                    self.retry_deadline(state),
                ]
            })
            .flatten()
            .min()
    }

    fn advance_state(
        &mut self,
        state: &mut InterfaceState,
        now_ms: u64,
        actions: &mut Vec<Action>,
    ) {
        if state.topic_revoked {
            return;
        }
        let mut advertisement_due = false;
        if state.startup_due.is_some_and(|deadline| deadline <= now_ms) {
            state.startup_due = None;
            state.started = true;
            if self.connected {
                if !state.listen_suffixes.is_empty() {
                    advertisement_due = true;
                }
            } else {
                self.start_active(state, now_ms, actions);
            }
        }
        if !self.connected {
            if let Some(retry_start) = state.retry_start {
                let mut request_due = false;
                while let Some(offset) = self.config.timing.retry_offsets_ms.get(state.next_retry) {
                    let deadline = retry_start.saturating_add(*offset);
                    if deadline > now_ms {
                        break;
                    }
                    state.next_retry += 1;
                    request_due = true;
                }
                if request_due {
                    self.emit_active_solicitation(state, actions);
                }
            }
        }
        if state
            .pending_reply
            .as_ref()
            .is_some_and(|reply| reply.deadline <= now_ms)
        {
            state.pending_reply = None;
            if !state.listen_suffixes.is_empty() {
                advertisement_due = true;
            }
        }
        if state.next_refresh <= now_ms {
            if !state.listen_suffixes.is_empty() {
                advertisement_due = true;
            }
            let interval = state.rng.range_inclusive(
                self.config.timing.refresh_min_ms,
                self.config.timing.refresh_max_ms,
            );
            state.next_refresh = now_ms.saturating_add(interval);
        }
        if advertisement_due {
            self.emit_advertisement(state, actions);
        }
    }

    pub fn advance_to(&mut self, now_ms: u64, actions: &mut Vec<Action>) {
        let generations: Vec<u64> = self.interfaces.keys().copied().collect();
        for generation in generations {
            let Some(mut state) = self.interfaces.remove(&generation) else {
                continue;
            };
            self.advance_state(&mut state, now_ms, actions);
            self.interfaces.insert(generation, state);
        }
    }

    pub fn set_connected(&mut self, now_ms: u64, connected: bool, actions: &mut Vec<Action>) {
        if self.connected == connected {
            return;
        }
        self.connected = connected;
        let generations: Vec<u64> = self.interfaces.keys().copied().collect();
        for generation in generations {
            let Some(mut state) = self.interfaces.remove(&generation) else {
                continue;
            };
            if connected {
                state.retry_start = None;
                state.next_retry = 0;
            } else if state.started && !state.topic_revoked {
                self.start_active(&mut state, now_ms, actions);
            }
            self.interfaces.insert(generation, state);
        }
    }

    pub fn receive(
        &mut self,
        now_ms: u64,
        generation: u64,
        bytes: &[u8],
        source: SocketAddr,
        actions: &mut Vec<Action>,
    ) -> Result<(), WireError> {
        self.advance_to(now_ms, actions);
        if !self.interfaces.contains_key(&generation) {
            return Ok(());
        }
        let incoming = match decode_incoming(bytes, self.config.local_origin) {
            Ok(incoming) => incoming,
            Err(error) => {
                self.counters.inbound_malformed += 1;
                return Err(error);
            }
        };
        let mut state = self.interfaces.remove(&generation).unwrap();
        let outcome = self.receive_packet(now_ms, &mut state, incoming, source, actions);
        self.interfaces.insert(generation, state);
        outcome
    }

    fn receive_packet(
        &mut self,
        now_ms: u64,
        state: &mut InterfaceState,
        incoming: Incoming,
        source: SocketAddr,
        actions: &mut Vec<Action>,
    ) -> Result<(), WireError> {
        let packet = match incoming {
            Incoming::RequestOnlyIneligible => {
                self.counters.inbound_valid += 1;
                self.counters.inbound_ineligible += 1;
                return Ok(());
            }
            Incoming::Packet(packet) => packet,
        };
        self.counters.inbound_valid += 1;
        let self_packet = packet.origin == self.config.local_origin
            || packet
                .advertisement
                .as_ref()
                .is_some_and(|ad| ad.peer_id == self.config.local_peer);
        if self_packet {
            self.counters.inbound_self += 1;
            return Ok(());
        }
        if let Some(advertisement) = &packet.advertisement {
            if let Some(reply) = &mut state.pending_reply {
                if !reply
                    .suppressors
                    .iter()
                    .any(|peer| peer == &advertisement.peer_id)
                {
                    reply.suppressors.push(advertisement.peer_id.clone());
                    if reply.suppressors.len() >= self.config.timing.suppression {
                        state.pending_reply = None;
                        self.counters.replies_suppressed += 1;
                    }
                }
            }
            let mut targets = Vec::with_capacity(advertisement.transports.len());
            for suffix in &advertisement.transports {
                let Some((transport, port)) = parse_transport(suffix) else {
                    continue;
                };
                targets.push(NominationTarget {
                    transport,
                    destination: SocketAddr::new(source.ip(), port),
                });
            }
            self.emit_nominate(state, &advertisement.peer_id, targets, actions);
        }
        if packet.request && state.started {
            if !eligible(self.config.local_origin, packet.origin, packet.distance) {
                self.counters.inbound_ineligible += 1;
                return Ok(());
            }
            if state.listen_suffixes.is_empty() || state.topic_revoked {
                return Ok(());
            }
            if state.pending_reply.is_none() {
                let delay = state
                    .rng
                    .range_inclusive(0, self.config.timing.reply_delay_max_ms);
                let deadline = now_ms.saturating_add(delay);
                state.pending_reply = Some(PendingReply {
                    deadline,
                    suppressors: Vec::new(),
                });
                if deadline <= now_ms {
                    state.pending_reply = None;
                    self.emit_advertisement(state, actions);
                }
            }
        }
        Ok(())
    }

    fn note_saturation(&mut self, kind: WarningKind, now_ms: u64, actions: &mut Vec<Action>) {
        let index = match kind {
            WarningKind::PublishSaturated => 0,
            WarningKind::SinkSaturated => 1,
        };
        let warning = &mut self.warnings[index];
        warning.pending_dropped = warning.pending_dropped.saturating_add(1);
        if now_ms >= warning.next_ms {
            let dropped = warning.pending_dropped;
            warning.pending_dropped = 0;
            warning.next_ms = now_ms.saturating_add(self.config.timing.warning_interval_ms);
            self.counters.warnings_emitted += 1;
            actions.push(Action::Warn {
                kind,
                now_ms,
                dropped,
            });
        }
    }

    pub fn record_publish(
        &mut self,
        generation: u64,
        result: OpResult,
        now_ms: u64,
        actions: &mut Vec<Action>,
    ) {
        match result {
            OpResult::Admitted => self.counters.publish_admitted += 1,
            OpResult::Saturated => {
                self.counters.publish_saturated += 1;
                self.note_saturation(WarningKind::PublishSaturated, now_ms, actions);
            }
            OpResult::Revoked => {
                self.counters.publish_revoked += 1;
                if let Some(state) = self.interfaces.get_mut(&generation) {
                    state.topic_revoked = true;
                    state.retry_start = None;
                    state.pending_reply = None;
                    state.startup_due = None;
                }
            }
            OpResult::Invalid => self.counters.publish_invalid += 1,
            OpResult::Failed => self.counters.publish_failed += 1,
        }
    }

    pub fn record_sink(
        &mut self,
        generation: u64,
        result: OpResult,
        now_ms: u64,
        actions: &mut Vec<Action>,
    ) {
        match result {
            OpResult::Admitted => self.counters.sink_admitted += 1,
            OpResult::Saturated => {
                self.counters.sink_saturated += 1;
                self.note_saturation(WarningKind::SinkSaturated, now_ms, actions);
            }
            OpResult::Revoked => {
                self.counters.sink_revoked += 1;
                if let Some(state) = self.interfaces.get_mut(&generation) {
                    state.sink_revoked = true;
                }
            }
            OpResult::Invalid => self.counters.sink_invalid += 1,
            OpResult::Failed => self.counters.sink_failed += 1,
        }
    }

    pub fn local_suffixes(&self, generation: u64) -> Option<Vec<Vec<u8>>> {
        self.interfaces
            .get(&generation)
            .map(|state| state.listen_suffixes.clone())
    }
}
