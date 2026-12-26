//! Experimental Gradual Survey wire extensions and early eligibility checks.
use crate::{
    survey_engine::{self, Codec, Message, WireError},
    survey_gradual_capnp::packet,
};
use capnp::message::ReaderOptions;

pub const PROTOCOL_VERSION: u8 = 1;
pub const COMPACT_V2_VERSION: u8 = 2;
pub const FULL_COVERAGE: u8 = 32;
const NO_DISTANCE: u8 = 0xff;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GradualMessage {
    pub namespace: Vec<u8>,
    pub origin: u32,
    pub peer_id: Vec<u8>,
    pub advertisement_port: Option<u16>,
    pub request_distance: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EarlyDecision {
    /// A v1 compact frame must use the complete v1 decoder.
    Legacy,
    /// Request-only message for another distance scope; no advertisement
    /// and no reply action. The remaining bytes need not be interpreted.
    Skip,
    /// The message may contain an advertisement and/or an eligible request.
    Decode {
        has_advertisement: bool,
        request_eligible: bool,
    },
}

pub fn eligible(local_origin: u32, requester_origin: u32, distance: u8) -> bool {
    distance >= FULL_COVERAGE || ((local_origin ^ requester_origin) >> distance) == 0
}

fn validate_parts(
    namespace: &[u8],
    peer_id: &[u8],
    advertisement_port: Option<u16>,
    request_distance: Option<u8>,
) -> Result<(), WireError> {
    if namespace.is_empty() || namespace.len() > survey_engine::MAX_NAMESPACE_BYTES {
        return Err(WireError::InvalidNamespaceLength(namespace.len()));
    }
    if peer_id.len() < survey_engine::MIN_PEER_ID_BYTES
        || peer_id.len() > survey_engine::MAX_PEER_ID_BYTES
    {
        return Err(WireError::InvalidPeerIdLength(peer_id.len()));
    }
    if advertisement_port == Some(0) {
        return Err(WireError::InvalidPort);
    }
    if advertisement_port.is_none() && request_distance.is_none() {
        return Err(WireError::Malformed);
    }
    if request_distance.is_some_and(|distance| distance > FULL_COVERAGE) {
        return Err(WireError::Malformed);
    }
    Ok(())
}

fn encode_distance_code(distance: u8) -> u8 {
    if distance == FULL_COVERAGE {
        0
    } else {
        distance + 1
    }
}

fn decode_distance_code(code: u8) -> Result<u8, WireError> {
    match code {
        0 => Ok(FULL_COVERAGE),
        1..=33 => Ok(code - 1),
        _ => Err(WireError::Malformed),
    }
}

fn encode_request_distance_code(distance: Option<u8>) -> u8 {
    match distance {
        None => 0,
        Some(distance) => distance + 1,
    }
}

fn decode_request_distance_code(code: u8) -> Result<Option<u8>, WireError> {
    match code {
        0 => Ok(None),
        1..=33 => Ok(Some(code - 1)),
        _ => Err(WireError::Malformed),
    }
}

pub fn encode_capnp(message: &GradualMessage) -> Result<Vec<u8>, WireError> {
    validate_parts(
        &message.namespace,
        &message.peer_id,
        message.advertisement_port,
        message.request_distance,
    )?;
    let mut builder = capnp::message::Builder::new_default();
    {
        let mut root = builder.init_root::<packet::Builder>();
        root.set_version(PROTOCOL_VERSION);
        root.set_namespace(&message.namespace);
        root.set_origin(message.origin);
        if let Some(port) = message.advertisement_port {
            let mut advertisement = root.init_advertisement();
            advertisement.set_peer_id(&message.peer_id);
            advertisement.set_tcp_port(port);
            advertisement
                .set_request_distance_code(encode_request_distance_code(message.request_distance));
        } else {
            let mut request = root.init_request();
            request.set_peer_id(&message.peer_id);
            request.set_distance_code(encode_distance_code(message.request_distance.unwrap()));
        }
    }
    let mut bytes = Vec::new();
    capnp::serialize_packed::write_message(&mut bytes, &builder)
        .map_err(|_| WireError::Malformed)?;
    if bytes.len() > survey_engine::MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    Ok(bytes)
}

fn read_capnp(
    bytes: &[u8],
) -> Result<capnp::message::Reader<capnp::serialize::OwnedSegments>, WireError> {
    if bytes.len() > survey_engine::MAX_PACKET_BYTES {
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
    Ok(message)
}

pub fn decode_capnp(bytes: &[u8]) -> Result<GradualMessage, WireError> {
    let message = read_capnp(bytes)?;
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
    let result = match root.which().map_err(|_| WireError::Malformed)? {
        packet::Request(request) => {
            let request = request.map_err(|_| WireError::Malformed)?;
            let peer_id = request
                .get_peer_id()
                .map_err(|_| WireError::Malformed)?
                .to_vec();
            let distance = decode_distance_code(request.get_distance_code())?;
            GradualMessage {
                namespace,
                origin,
                peer_id,
                advertisement_port: None,
                request_distance: Some(distance),
            }
        }
        packet::Advertisement(advertisement) => {
            let advertisement = advertisement.map_err(|_| WireError::Malformed)?;
            let peer_id = advertisement
                .get_peer_id()
                .map_err(|_| WireError::Malformed)?
                .to_vec();
            let port = advertisement.get_tcp_port();
            let request_distance =
                decode_request_distance_code(advertisement.get_request_distance_code())?;
            GradualMessage {
                namespace,
                origin,
                peer_id,
                advertisement_port: Some(port),
                request_distance,
            }
        }
    };
    validate_parts(
        &result.namespace,
        &result.peer_id,
        result.advertisement_port,
        result.request_distance,
    )?;
    Ok(result)
}

pub fn encode_compact(message: &GradualMessage) -> Result<Vec<u8>, WireError> {
    validate_parts(
        &message.namespace,
        &message.peer_id,
        message.advertisement_port,
        message.request_distance,
    )?;
    let flags = u8::from(message.advertisement_port.is_some())
        | (u8::from(message.request_distance.is_some()) << 1);
    let mut bytes =
        Vec::with_capacity(7 + 1 + message.namespace.len() + 1 + message.peer_id.len() + 2);
    bytes.push(COMPACT_V2_VERSION);
    bytes.push(flags);
    bytes.push(message.request_distance.unwrap_or(NO_DISTANCE));
    bytes.extend_from_slice(&message.origin.to_be_bytes());
    bytes.push(message.namespace.len() as u8);
    bytes.extend_from_slice(&message.namespace);
    bytes.push(message.peer_id.len() as u8);
    bytes.extend_from_slice(&message.peer_id);
    if let Some(port) = message.advertisement_port {
        bytes.extend_from_slice(&port.to_be_bytes());
    }
    if bytes.len() > survey_engine::MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    Ok(bytes)
}

fn from_legacy(message: Message) -> GradualMessage {
    match message {
        Message::Request {
            namespace,
            origin,
            peer_id,
        } => GradualMessage {
            namespace,
            origin,
            peer_id,
            advertisement_port: None,
            request_distance: Some(FULL_COVERAGE),
        },
        Message::Advertisement {
            namespace,
            origin,
            peer_id,
            tcp_port,
        } => GradualMessage {
            namespace,
            origin,
            peer_id,
            advertisement_port: Some(tcp_port),
            request_distance: None,
        },
    }
}

pub fn decode_compact(bytes: &[u8]) -> Result<GradualMessage, WireError> {
    match bytes.first().copied() {
        Some(1) => survey_engine::decode(Codec::Compact, bytes).map(from_legacy),
        Some(COMPACT_V2_VERSION) => decode_compact_v2(bytes),
        Some(version) => Err(WireError::UnsupportedVersion(version)),
        None => Err(WireError::Truncated),
    }
}

fn decode_compact_v2(bytes: &[u8]) -> Result<GradualMessage, WireError> {
    if bytes.len() > survey_engine::MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    if bytes.len() < 7 {
        return Err(WireError::Truncated);
    }
    let flags = bytes[1];
    let distance_byte = bytes[2];
    let origin = u32::from_be_bytes([bytes[3], bytes[4], bytes[5], bytes[6]]);
    if !(1..=3).contains(&flags) {
        return Err(WireError::InvalidKind(flags));
    }
    let has_advertisement = flags & 1 != 0;
    let has_request = flags & 2 != 0;
    let request_distance = if has_request {
        if distance_byte > FULL_COVERAGE {
            return Err(WireError::Malformed);
        }
        Some(distance_byte)
    } else {
        if distance_byte != NO_DISTANCE {
            return Err(WireError::Malformed);
        }
        None
    };
    let mut offset = 7;
    let namespace_len = bytes.get(offset).copied().ok_or(WireError::Truncated)? as usize;
    offset += 1;
    if namespace_len == 0 || namespace_len > survey_engine::MAX_NAMESPACE_BYTES {
        return Err(WireError::InvalidNamespaceLength(namespace_len));
    }
    let namespace_end = offset
        .checked_add(namespace_len)
        .filter(|end| *end <= bytes.len())
        .ok_or(WireError::Truncated)?;
    let namespace = bytes[offset..namespace_end].to_vec();
    offset = namespace_end;
    let peer_len = bytes.get(offset).copied().ok_or(WireError::Truncated)? as usize;
    offset += 1;
    if !(survey_engine::MIN_PEER_ID_BYTES..=survey_engine::MAX_PEER_ID_BYTES).contains(&peer_len) {
        return Err(WireError::InvalidPeerIdLength(peer_len));
    }
    let peer_end = offset
        .checked_add(peer_len)
        .filter(|end| *end <= bytes.len())
        .ok_or(WireError::Truncated)?;
    let peer_id = bytes[offset..peer_end].to_vec();
    offset = peer_end;
    let advertisement_port = if has_advertisement {
        let port_end = offset.checked_add(2).ok_or(WireError::Truncated)?;
        if port_end > bytes.len() {
            return Err(WireError::Truncated);
        }
        let port = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]);
        offset = port_end;
        Some(port)
    } else {
        None
    };
    if offset != bytes.len() {
        return Err(WireError::Trailing);
    }
    let message = GradualMessage {
        namespace,
        origin,
        peer_id,
        advertisement_port,
        request_distance,
    };
    validate_parts(
        &message.namespace,
        &message.peer_id,
        message.advertisement_port,
        message.request_distance,
    )?;
    Ok(message)
}

pub fn classify_compact_header(
    bytes: &[u8],
    local_origin: u32,
) -> Result<EarlyDecision, WireError> {
    if bytes.is_empty() {
        return Err(WireError::Truncated);
    }
    match bytes[0] {
        1 => Ok(EarlyDecision::Legacy),
        COMPACT_V2_VERSION => {
            if bytes.len() < 7 {
                return Err(WireError::Truncated);
            }
            let flags = bytes[1];
            let distance_byte = bytes[2];
            let origin = u32::from_be_bytes([bytes[3], bytes[4], bytes[5], bytes[6]]);
            if !(1..=3).contains(&flags) {
                return Err(WireError::InvalidKind(flags));
            }
            let has_advertisement = flags & 1 != 0;
            let has_request = flags & 2 != 0;
            let request_eligible = if has_request {
                if distance_byte > FULL_COVERAGE {
                    return Err(WireError::Malformed);
                }
                eligible(local_origin, origin, distance_byte)
            } else {
                if distance_byte != NO_DISTANCE {
                    return Err(WireError::Malformed);
                }
                false
            };
            if has_request && !has_advertisement && !request_eligible {
                Ok(EarlyDecision::Skip)
            } else {
                Ok(EarlyDecision::Decode {
                    has_advertisement,
                    request_eligible,
                })
            }
        }
        version => Err(WireError::UnsupportedVersion(version)),
    }
}

pub fn classify_capnp_header(bytes: &[u8], local_origin: u32) -> Result<EarlyDecision, WireError> {
    // Packed Cap'n Proto must unpack the complete frame before field access.
    let message = read_capnp(bytes)?;
    let root = message
        .get_root::<packet::Reader>()
        .map_err(|_| WireError::Malformed)?;
    if root.get_version() != PROTOCOL_VERSION {
        return Err(WireError::UnsupportedVersion(root.get_version()));
    }
    let origin = root.get_origin();
    match root.which().map_err(|_| WireError::Malformed)? {
        packet::Request(request) => {
            let request = request.map_err(|_| WireError::Malformed)?;
            let distance = decode_distance_code(request.get_distance_code())?;
            if eligible(local_origin, origin, distance) {
                Ok(EarlyDecision::Decode {
                    has_advertisement: false,
                    request_eligible: true,
                })
            } else {
                Ok(EarlyDecision::Skip)
            }
        }
        packet::Advertisement(advertisement) => {
            let advertisement = advertisement.map_err(|_| WireError::Malformed)?;
            let distance = decode_request_distance_code(advertisement.get_request_distance_code())?;
            let request_eligible = distance
                .map(|distance| eligible(local_origin, origin, distance))
                .unwrap_or(false);
            Ok(EarlyDecision::Decode {
                has_advertisement: true,
                request_eligible,
            })
        }
    }
}
