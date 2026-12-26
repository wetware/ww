//! Output policy for the Host's existing tracing subscriber.
//!
//! Values are untrusted, including `message`, Display/Debug, and span updates.
//! Listener events also expose the transport-reported local endpoint.
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt,
    net::{IpAddr, SocketAddr},
};

use libp2p::{core::transport::ListenerId, Multiaddr};
use libp2p_stream::InboundStats;
use rpc::observability::EventCode;

use nu_ansi_term::{Color, Style};
use serde_json::{json, Map, Value};
use tracing::{
    field::{Field, Visit},
    span, Event, Subscriber,
};
use tracing_subscriber::{
    field::RecordFields,
    fmt::{
        format::{FormatEvent, FormatFields, Writer},
        FmtContext, FormattedFields,
    },
    registry::LookupSpan,
};

pub(crate) const LISTENER_TARGET: &str = "ww::listener";

pub(crate) enum BoundListener {
    Admin(SocketAddr),
    Wagi(SocketAddr),
}

impl BoundListener {
    pub(crate) fn log(self) {
        let (listener, address) = match self {
            Self::Admin(addr) => ("admin", addr),
            Self::Wagi(addr) => ("wagi", addr),
        };
        tracing::info!(target: LISTENER_TARGET,
            event_code = EventCode::HostListening as u16,
            listener, local_addr = address.to_string().as_str(), "listening");
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum SwarmTransport {
    Tcp,
    Quic,
}

// A transport may also announce relay reservations. Only direct sockets have
// a local endpoint to disclose. Never render paths, names, or peer IDs.
fn direct_endpoint(addr: &Multiaddr) -> Option<(SocketAddr, SwarmTransport)> {
    use libp2p::multiaddr::Protocol::*;
    let mut parts = addr.iter();
    let ip = match parts.next()? {
        Ip4(ip) => IpAddr::V4(ip),
        Ip6(ip) => IpAddr::V6(ip),
        _ => return None,
    };
    let (port, transport) = match (parts.next(), parts.next(), parts.next()) {
        (Some(Tcp(port)), None, None) => (port, SwarmTransport::Tcp),
        (Some(Udp(port)), Some(QuicV1), None) => (port, SwarmTransport::Quic),
        _ => return None,
    };
    Some((SocketAddr::new(ip, port), transport))
}

/// Log-only state owned by the swarm. Expiry never clears an INFO summary.
#[derive(Default)]
pub(crate) struct SwarmListeners {
    wildcard: HashSet<ListenerId>,
    announced: HashSet<(SwarmTransport, u16)>,
}

impl SwarmListeners {
    pub(crate) fn registered(&mut self, id: ListenerId, requested: &Multiaddr) {
        if direct_endpoint(requested).is_some_and(|(addr, _)| addr.ip().is_unspecified()) {
            self.wildcard.insert(id);
        }
    }

    pub(crate) fn added(&mut self, id: ListenerId, address: &Multiaddr, is_new: bool) {
        swarm_address_event(EventCode::SwarmAddressAdded, id, address);
        if !is_new {
            return;
        }
        let Some((mut socket, transport)) = direct_endpoint(address) else {
            return;
        };
        let summary_addr = self.announced.insert((transport, socket.port())).then(|| {
            if self.wildcard.contains(&id) {
                socket.set_ip(match socket.ip() {
                    IpAddr::V4(_) => std::net::Ipv4Addr::UNSPECIFIED.into(),
                    IpAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
                });
            }
            socket.to_string()
        });
        // Keep the original per-address event. Only compact output uses summary_addr.
        tracing::info!(target: LISTENER_TARGET,
            event_code = EventCode::HostListening as u16,
            listener = "swarm", local_addr = address.to_string().as_str(),
            summary_addr = summary_addr.as_deref(), "listening");
    }

    pub(crate) fn expired(&self, id: ListenerId, address: &Multiaddr) {
        swarm_address_event(EventCode::SwarmAddressExpired, id, address);
    }
}

fn swarm_address_event(code: EventCode, id: ListenerId, address: &Multiaddr) {
    tracing::debug!(target: LISTENER_TARGET,
        event_code = code as u16, listener_id = id.to_string().as_str(),
        local_addr = address.to_string().as_str());
}

/// One snapshot per Host. Coalesce bursts outside the stream registry lock.
pub(crate) struct InboundAdmission {
    control: libp2p_stream::Control,
    previous: InboundStats,
    // Keys come only from the Host's configured libp2p connection limits.
    connection_rejections: HashMap<u32, u64>,
}

impl InboundAdmission {
    pub(crate) fn new(control: libp2p_stream::Control) -> Self {
        Self {
            control,
            previous: InboundStats::default(),
            connection_rejections: HashMap::new(),
        }
    }

    pub(crate) fn connection_rejected(&mut self, capacity: u32) {
        *self.connection_rejections.entry(capacity).or_default() += 1;
    }

    pub(crate) fn flush(&mut self) {
        for (capacity, count) in self.connection_rejections.drain() {
            tracing::warn!(target: "ww::host",
                event_code = EventCode::InboundConnectionLimited as u16,
                capacity, count);
        }
        let current = self.control.inbound_stats();
        let previous = std::mem::replace(&mut self.previous, current);
        report_admission(previous, current);
    }
}

impl Drop for InboundAdmission {
    fn drop(&mut self) {
        self.flush();
    }
}

fn report_admission(previous: InboundStats, current: InboundStats) {
    use EventCode::*;
    for (code, count) in [
        (
            StreamRegistrationFull,
            current.registration_full - previous.registration_full,
        ),
        (
            StreamAggregateFull,
            current.aggregate_full - previous.aggregate_full,
        ),
        (StreamExpired, current.expired - previous.expired),
        (StreamClosed, current.closed - previous.closed),
        (StreamStale, current.stale - previous.stale),
        (StreamEvicted, current.evicted - previous.evicted),
        (
            StreamReservedFull,
            current.reserved_full - previous.reserved_full,
        ),
    ] {
        if count > 0 {
            tracing::warn!(target: "ww::host", event_code = code as u16, count);
        }
    }
    if current.accepted != previous.accepted || current.pending != previous.pending {
        tracing::debug!(target: "ww::host",
            event_code = StreamActivity as u16,
            pending = current.pending,
            terminal_pending = current.reserved_pending,
            high_water = current.high_water,
            max_wait_us = current.max_wait.as_micros() as u64,
            accepted = current.accepted - previous.accepted,
            delivered = current.delivered - previous.delivered,
        );
    }
}

const MAX_FIELDS: usize = 32;
const MAX_CHAIN: usize = 8;
const MAX_RECORD_BYTES: usize = 16_384;
const REDACTED: &str = "[redacted]";

#[derive(Default)]
pub(crate) struct Fields {
    values: Map<String, Value>,
    truncated: bool,
    bound_listener: bool,
    summary_addr: Option<SocketAddr>,
}

impl Fields {
    fn insert(&mut self, name: &str, value: Value) {
        // Field names come from callsite metadata, but still have a size cap.
        if name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
            || (self.values.len() >= MAX_FIELDS && !self.values.contains_key(name))
        {
            self.truncated = true;
        } else {
            self.values.insert(name.to_owned(), value);
        }
    }

    pub(crate) fn finish(mut self) -> Map<String, Value> {
        if self.truncated {
            self.values
                .insert("fields_truncated".into(), Value::Bool(true));
        }
        self.values
    }
}

fn numeric(name: &str) -> bool {
    matches!(
        name,
        "event_code"
            | "connection_id"
            | "registration_id"
            | "issued_epoch"
            | "seq"
            | "retry_ms"
            | "capacity"
            | "active"
            | "application_active"
            | "application_capacity"
            | "terminal_pending"
            | "owner_id"
            | "cell_id"
            | "rpc_id"
            | "epoch"
            | "count"
            | "pending"
            | "high_water"
            | "max_wait_us"
            | "accepted"
            | "delivered"
            | "bytes"
            | "exit_code"
            | "elapsed_ms"
            | "timeout_ms"
            | "workers"
            | "worker"
            | "code"
            | "old_epoch"
            | "new_epoch"
            | "intended_seq"
            | "live_seq"
            | "teardown_ms"
            | "grant"
            | "current_epoch"
            | "generation"
            | "duration_us"
    )
}

impl Visit for Fields {
    fn record_u128(&mut self, field: &Field, value: u128) {
        if numeric(field.name()) {
            let bounded = u64::try_from(value).unwrap_or(u64::MAX);
            if u128::from(bounded) != value {
                self.truncated = true;
            }
            self.record_u64(field, bounded);
        } else {
            self.insert(field.name(), REDACTED.into());
        }
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        if numeric(field.name()) {
            let bounded = value.clamp(i64::MIN.into(), i64::MAX.into()) as i64;
            if i128::from(bounded) != value {
                self.truncated = true;
            }
            self.record_i64(field, bounded);
        } else {
            self.insert(field.name(), REDACTED.into());
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(
            field.name(),
            if numeric(field.name()) {
                value.into()
            } else {
                REDACTED.into()
            },
        );
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(
            field.name(),
            if numeric(field.name()) {
                value.into()
            } else {
                REDACTED.into()
            },
        );
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(
            field.name(),
            if matches!(field.name(), "active" | "completed") {
                value.into()
            } else {
                REDACTED.into()
            },
        );
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if self.bound_listener {
            match field.name() {
                "summary_addr" => {
                    self.summary_addr = value.parse().ok();
                    return;
                }
                "listener_id" => {
                    if let Ok(id) = value.parse::<u64>() {
                        self.insert(field.name(), id.into());
                        return;
                    }
                }
                _ => {}
            }
        }
        let approved = self.bound_listener
            && match field.name() {
                "listener" => matches!(value, "admin" | "wagi" | "swarm"),
                // Bound parser input even if another producer imitates our metadata.
                "local_addr" if value.len() <= 80 => {
                    value.parse::<std::net::SocketAddr>().is_ok()
                        || value.parse::<libp2p::Multiaddr>().is_ok_and(|addr| {
                            direct_endpoint(&addr).is_some() && addr.to_string() == value
                        })
                }
                _ => false,
            };
        self.insert(field.name(), if approved { value } else { REDACTED }.into());
    }

    fn record_debug(&mut self, field: &Field, _: &dyn fmt::Debug) {
        // In particular, never render fmt::Arguments in the message field.
        self.insert(field.name(), REDACTED.into());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn Error + 'static)) {
        let mut chain = Vec::with_capacity(MAX_CHAIN);
        let mut current = Some(value);
        while let Some(error) = current {
            if chain.len() == MAX_CHAIN {
                break;
            }
            let depth = chain.len();
            let source = error.source();
            let mut node = json!({
                "depth": depth,
                "source": if source.is_some() && depth + 1 < MAX_CHAIN { Some(depth + 1) } else { None },
                "category": if error.is::<std::io::Error>() { "io" } else { "error" },
                "message": REDACTED,
            });
            if let Some(error) = error.downcast_ref::<std::io::Error>() {
                node["kind"] = io_kind(error.kind()).into();
            }
            chain.push(node);
            current = source;
        }
        self.insert(
            field.name(),
            json!({"chain": chain, "truncated": current.is_some(), "messages_redacted": true}),
        );
    }
}

fn io_kind(kind: std::io::ErrorKind) -> &'static str {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::NotFound => "not_found",
        ErrorKind::PermissionDenied => "permission_denied",
        ErrorKind::ConnectionRefused => "connection_refused",
        ErrorKind::ConnectionReset => "connection_reset",
        ErrorKind::ConnectionAborted => "connection_aborted",
        ErrorKind::NotConnected => "not_connected",
        ErrorKind::AddrInUse => "address_in_use",
        ErrorKind::AddrNotAvailable => "address_unavailable",
        ErrorKind::BrokenPipe => "broken_pipe",
        ErrorKind::AlreadyExists => "already_exists",
        ErrorKind::WouldBlock => "would_block",
        ErrorKind::InvalidInput => "invalid_input",
        ErrorKind::InvalidData => "invalid_data",
        ErrorKind::TimedOut => "timed_out",
        ErrorKind::WriteZero => "write_zero",
        ErrorKind::Interrupted => "interrupted",
        ErrorKind::UnexpectedEof => "unexpected_eof",
        ErrorKind::OutOfMemory => "out_of_memory",
        _ => "other",
    }
}

#[derive(Default)]
pub(crate) struct SafeFields;

impl<'writer> FormatFields<'writer> for SafeFields {
    fn format_fields<R: RecordFields>(
        &self,
        mut writer: Writer<'writer>,
        fields: R,
    ) -> fmt::Result {
        let mut safe = Fields::default();
        fields.record(&mut safe);
        write!(writer, "{}", Value::Object(safe.finish()))
    }

    fn add_fields(
        &self,
        current: &'writer mut FormattedFields<Self>,
        fields: &span::Record<'_>,
    ) -> fmt::Result {
        let mut safe = Fields {
            values: serde_json::from_str(&current.fields).map_err(|_| fmt::Error)?,
            ..Fields::default()
        };
        fields.record(&mut safe);
        current.fields = Value::Object(safe.finish()).to_string();
        Ok(())
    }
}

pub(crate) struct SafeEvent {
    pub json: bool,
    pub ansi: bool,
}

impl<S> FormatEvent<S, SafeFields> for SafeEvent
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, SafeFields>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        // Only the typed listener callsites may expose endpoints and listener IDs.
        // Keep identically named span fields and other event fields redacted.
        let mut safe = Fields {
            bound_listener: event.metadata().target() == LISTENER_TARGET
                && event.metadata().module_path() == Some(module_path!()),
            ..Fields::default()
        };
        event.record(&mut safe);
        let summary_addr = safe.summary_addr;
        let mut fields = safe.finish();
        if !self.json && fields.get("listener").and_then(Value::as_str) == Some("swarm") {
            let Some(addr) = summary_addr else {
                return Ok(());
            };
            let kind = if fields["local_addr"]
                .as_str()
                .is_some_and(|addr| addr.ends_with("/quic-v1"))
            {
                "swarm QUIC"
            } else {
                "swarm TCP"
            };
            let addr = if addr.ip().is_unspecified() {
                format!(":{}", addr.port())
            } else {
                addr.to_string()
            };
            fields.insert("local_addr".into(), addr.into());
            fields.insert("listener".into(), kind.into());
        }
        let contract = fields
            .get("event_code")
            .and_then(Value::as_u64)
            .and_then(rpc::observability::contract);
        fields.insert(
            "message".into(),
            contract
                .as_ref()
                .map_or("unclassified event (text redacted)", |c| c.message)
                .into(),
        );
        if let Some(contract) = contract {
            fields.insert(
                "contract_version".into(),
                rpc::observability::CONTRACT_VERSION.into(),
            );
            for (key, value) in [
                ("category", contract.category),
                ("operation", contract.operation),
                ("outcome", contract.outcome),
                ("reason", contract.reason),
            ] {
                fields.insert(key.into(), value.into());
            }
        }
        // Scope honors an explicit event parent, including parent: None.
        let span = ctx
            .event_scope()
            .and_then(|mut scope| scope.next())
            .map(|span| {
                let extensions = span.extensions();
                let mut values: Map<String, Value> = extensions
                    .get::<FormattedFields<SafeFields>>()
                    .and_then(|fields| serde_json::from_str(&fields.fields).ok())
                    .unwrap_or_default();
                values.insert("name".into(), bounded_metadata(span.name()).into());
                Value::Object(values)
            });
        let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let level = event.metadata().level().as_str();
        let target = bounded_metadata(event.metadata().target());
        let mut record = json!({"timestamp": timestamp, "level": level, "target": target,
            "line": event.metadata().line(), "fields": fields});
        if let Some(scope) = ctx.event_scope() {
            if let Some(span) = scope.into_iter().next() {
                if let Some(context) = span.extensions().get::<crate::telemetry::TraceContext>() {
                    record["trace_id"] = context.trace_id.clone().into();
                    record["span_id"] = context.span_id.clone().into();
                }
            }
        }
        if let Some(span) = span {
            record["span"] = span;
        }
        // No asynchronous queue: output is synchronous. Oversize records become
        // a bounded marker; never emit a partial JSON object or secret fallback.
        let mut output = if self.json {
            record.to_string()
        } else {
            compact_within_limit(&record, self.ansi)
        };
        if output.len() > MAX_RECORD_BYTES - 1 {
            record["fields"] =
                json!({"message": "event exceeded output limit", "record_truncated": true});
            record.as_object_mut().unwrap().remove("span");
            output = if self.json {
                record.to_string()
            } else {
                compact(&record, self.ansi)
            };
        }
        writeln!(writer, "{output}")
    }
}

pub(crate) fn bounded_metadata(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect()
}

// Render operator summaries from validated listener fields.
fn compact_summary(fields: &Value) -> Option<(&str, &'static str)> {
    if fields["event_code"].as_u64()? != rpc::observability::EventCode::HostListening as u64 {
        return None;
    }
    let addr = fields["local_addr"].as_str()?;
    if addr == REDACTED {
        return None;
    }
    let kind = match fields["listener"].as_str()? {
        "admin" => "admin",
        "wagi" => "WAGI",
        "swarm QUIC" => "swarm QUIC",
        "swarm TCP" => "swarm TCP",
        _ => return None,
    };
    Some((addr, kind))
}

fn compact_within_limit(record: &Value, ansi: bool) -> String {
    let output = compact(record, ansi);
    // Keep the byte limit and the same visible content as plain compact output.
    if ansi && output.len() >= MAX_RECORD_BYTES {
        return compact(record, false);
    }
    output
}

fn compact(record: &Value, ansi: bool) -> String {
    use fmt::Write;

    let plain = Style::default();
    let faint = if ansi { plain.dimmed() } else { plain };
    let (dim, reset) = (faint.prefix(), faint.suffix());
    let level = record["level"].as_str().unwrap();
    let level_style = if ansi {
        match level {
            "ERROR" => Color::LightRed.normal(),
            "WARN" => Color::LightYellow.normal(),
            "INFO" => Color::LightGreen.normal(),
            "TRACE" => faint,
            _ => plain,
        }
    } else {
        plain
    };
    let level = level_style.paint(level);
    let fields = &record["fields"];
    if let Some((addr, kind)) = compact_summary(fields) {
        let category = fields["category"].as_str().unwrap();
        return format!("{dim}[{category}][{reset}{level}{dim}]{reset} listening on {addr} {dim}({kind}){reset}");
    }
    let timestamp = record["timestamp"].as_str().unwrap();
    let target = record["target"].as_str().unwrap();
    let line = &record["line"];
    let mut text = format!("{dim}{timestamp}{reset} {level} {dim}{target}:{line}:{reset} ");
    if let Some(span) = record.get("span") {
        let _ = write!(text, "{}{{", span["name"].as_str().unwrap());
        for (name, value) in span.as_object().unwrap() {
            if name != "name" {
                write_compact_attribute(&mut text, faint, ansi, name, value);
                text.push(' ');
            }
        }
        text.push_str("} ");
    }
    text.push_str(fields["message"].as_str().unwrap());
    for (name, value) in fields.as_object().unwrap() {
        if name != "message" {
            text.push(' ');
            write_compact_attribute(&mut text, faint, ansi, name, value);
        }
    }
    text
}

fn write_compact_attribute(text: &mut String, faint: Style, ansi: bool, name: &str, value: &Value) {
    use fmt::Write;

    // Fields::record_error is the only visitor that inserts object values.
    let style = if ansi && value.is_object() {
        Color::Red.normal()
    } else {
        Style::default()
    };
    let (dim, reset) = (faint.prefix(), faint.suffix());
    let (value_prefix, value_suffix) = (style.prefix(), style.suffix());
    let _ = write!(
        text,
        "{dim}{name}={reset}{value_prefix}{value}{value_suffix}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_uses_plain_text_when_ansi_would_exceed_the_record_limit() {
        let mut record = json!({
            "timestamp": "2026-01-01T00:00:00Z", "level": "INFO", "target": "ww", "line": 1,
            "fields": {"message": "Host started", "count": 42}
        });
        let plain_len = compact(&record, false).len();
        let padding = MAX_RECORD_BYTES - 1 - plain_len;
        record["fields"]["message"] = format!("Host started{}", "x".repeat(padding)).into();
        let plain = compact(&record, false);
        assert_eq!(plain.len() + 1, MAX_RECORD_BYTES);
        assert!(compact(&record, true).len() >= MAX_RECORD_BYTES);
        assert_eq!(compact_within_limit(&record, true), plain);
    }

    fn capture(json: bool) -> (tempfile::NamedTempFile, tracing::subscriber::DefaultGuard) {
        use tracing_subscriber::prelude::*;

        let output = tempfile::NamedTempFile::new().unwrap();
        let layer = tracing_subscriber::fmt::layer()
            .fmt_fields(SafeFields)
            .event_format(SafeEvent { json, ansi: false })
            .with_writer(std::sync::Mutex::new(output.reopen().unwrap()));
        let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
        (output, guard)
    }

    #[test]
    fn admission_reports_nonzero_deltas_and_distinct_reasons_after_redaction() {
        let (output, _guard) = capture(true);
        let streams = crate::host::application_streams();
        let mut admission = InboundAdmission::new(streams.new_control());
        admission.connection_rejected(16);
        admission.connection_rejected(16);
        admission.flush();
        admission.flush();
        admission.connection_rejected(64);
        drop(admission);

        let previous = InboundStats {
            accepted: 20,
            delivered: 18,
            expired: 2,
            registration_full: 20,
            ..Default::default()
        };
        let current = InboundStats {
            pending: 2,
            high_water: 10,
            max_wait: std::time::Duration::from_micros(450),
            accepted: 30,
            delivered: 19,
            expired: 5,
            closed: 3,
            evicted: 1,
            registration_full: 21,
            reserved_full: 4,
            reserved_pending: 1,
            aggregate_full: 2,
            stale: 5,
        };
        report_admission(previous, current);
        report_admission(current, current);
        tracing::warn!(event_code = EventCode::RpcRejected as u16);
        tracing::warn!(event_code = EventCode::RpcProofOverloaded as u16);
        tracing::warn!(
            event_code = EventCode::RpcApplicationFull as u16,
            application_active = 62,
            application_capacity = 62,
            active = 63,
            capacity = 64
        );

        let events: Vec<Value> = std::fs::read_to_string(output.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].take())
            .collect();
        assert_eq!(events.len(), 13, "{events:?}");
        assert_eq!(events[0]["capacity"], 16);
        assert_eq!(events[1]["capacity"], 64);
        for (event, (reason, count)) in events.iter().zip([
            ("inbound_connection_limit", 2),
            ("inbound_connection_limit", 1),
            ("registration_full", 1),
            ("aggregate_full", 2),
            ("pending_expired", 3),
            ("pending_closed", 3),
            ("registration_closed", 5),
            ("pending_evicted", 1),
            ("application_pending_full", 4),
        ]) {
            assert_eq!(event["reason"], reason);
            assert_eq!(event["count"], count);
        }
        assert_eq!(events[9]["reason"], "queue_activity");
        assert_eq!(events[9]["pending"], 2);
        assert_eq!(events[9]["terminal_pending"], 1);
        assert_eq!(events[9]["high_water"], 10);
        assert_eq!(events[9]["max_wait_us"], 450);
        assert_eq!(events[9]["accepted"], 10);
        assert_eq!(events[9]["delivered"], 1);
        assert_eq!(events[10]["reason"], "connection_budget_exhausted");
        assert_eq!(events[11]["reason"], "proof_capacity_exhausted");
        assert_eq!(events[12]["reason"], "application_vat_full");
        assert_eq!(events[12]["application_active"], 62);
        assert_eq!(events[12]["application_capacity"], 62);
        assert_eq!(events[12]["active"], 63);
        assert_eq!(events[12]["capacity"], 64);
    }

    #[test]
    fn swarm_summaries_follow_confirmed_transport_ports() {
        let (output, _guard) = capture(false);
        let read = || std::fs::read_to_string(output.path()).unwrap();

        let mut listeners = SwarmListeners::default();
        let tcp = ListenerId::next();
        let quic = ListenerId::next();
        let ipv6 = ListenerId::next();
        let pending = ListenerId::next();
        let loopback = "/ip4/127.0.0.1/tcp/41001".parse().unwrap();
        listeners.registered(tcp, &"/ip4/0.0.0.0/tcp/0".parse().unwrap());
        listeners.registered(quic, &"/ip4/0.0.0.0/udp/41001/quic-v1".parse().unwrap());
        listeners.registered(pending, &"/ip4/0.0.0.0/udp/41003/quic-v1".parse().unwrap());
        assert!(read().is_empty());

        listeners.added(tcp, &loopback, true);
        let partial = read();
        assert_eq!(
            partial
                .lines()
                .filter(|line| line.starts_with("[host][INFO]"))
                .collect::<Vec<_>>(),
            ["[host][INFO] listening on :41001 (swarm TCP)"]
        );

        listeners.added(tcp, &"/ip4/192.0.2.1/tcp/41001".parse().unwrap(), true);
        listeners.added(tcp, &loopback, false);
        for _ in 0..3 {
            listeners.expired(tcp, &loopback);
            listeners.added(tcp, &loopback, true);
        }
        listeners.added(
            quic,
            &"/ip4/127.0.0.1/udp/41001/quic-v1".parse().unwrap(),
            true,
        );
        listeners.added(ipv6, &"/ip6/::1/tcp/41002".parse().unwrap(), true);
        listeners.added(ipv6, &"/ip6/::1/tcp/41001".parse().unwrap(), true);

        let all = read();
        assert_eq!(
            all.lines()
                .filter(|line| line.starts_with("[host][INFO]"))
                .collect::<Vec<_>>(),
            [
                "[host][INFO] listening on :41001 (swarm TCP)",
                "[host][INFO] listening on :41001 (swarm QUIC)",
                "[host][INFO] listening on [::1]:41002 (swarm TCP)",
            ]
        );
        for (message, count) in [("swarm address added", 5), ("swarm address expired", 3)] {
            assert_eq!(
                all.lines()
                    .filter(|line| {
                        line.contains("DEBUG")
                            && line.contains(message)
                            && line.contains(&format!("listener_id={tcp}"))
                            && line.contains(r#"local_addr="/ip4/127.0.0.1/tcp/41001""#)
                    })
                    .count(),
                count
            );
        }
    }

    #[test]
    fn only_direct_ip_transport_endpoints_can_be_announced() {
        for (addr, expected) in [
            ("/ip4/127.0.0.1/tcp/2025", true),
            ("/ip6/::1/udp/2025/quic-v1", true),
            ("/unix/private", false),
            ("/dns4/private.example/tcp/2025", false),
            ("/ip4/127.0.0.1/tcp/2025/p2p-circuit", false),
            ("/ip6/::1/udp/2025/quic-v1/webtransport", false),
        ] {
            assert_eq!(
                direct_endpoint(&addr.parse().unwrap()).is_some(),
                expected,
                "{addr}"
            );
        }
    }
}
