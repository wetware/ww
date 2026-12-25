//! Packed Cap'n Proto Survey v1 wire contract and bounded validation.
use crate::survey_v1_fixture_capnp::{advertisement, packet};

use capnp::{message::ReaderOptions, traits::HasStructSize};

pub const MAX_PACKET_BYTES: usize = 512;
pub const MIN_PEER_ID_BYTES: usize = 2;
pub const MAX_PEER_ID_BYTES: usize = 64;
pub const MAX_TRANSPORTS: usize = 8;
pub const MAX_TRANSPORT_SUFFIX_BYTES: usize = 16;
pub const FULL_COVERAGE: u8 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Tcp,
    QuicV1,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advertisement {
    pub peer_id: Vec<u8>,
    pub transports: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub request: bool,
    pub distance: u8,
    pub origin: u32,
    pub advertisement: Option<Advertisement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    TooLarge,
    Truncated,
    Trailing,
    Malformed,
    InvalidDistance(u8),
    InvalidPeerIdLength(usize),
    InvalidTransports(usize),
    InvalidTransportSuffix,
    InvalidPacketShape,
}

pub fn eligible(local_origin: u32, requester_origin: u32, distance: u8) -> bool {
    distance <= FULL_COVERAGE
        && (distance >= FULL_COVERAGE || ((local_origin ^ requester_origin) >> distance) == 0)
}

pub fn tcp_suffix(port: u16) -> Vec<u8> {
    let mut bytes = vec![0x06];
    bytes.extend_from_slice(&port.to_be_bytes());
    bytes
}

pub fn quic_v1_suffix(port: u16) -> Vec<u8> {
    let mut bytes = vec![0x91, 0x02];
    bytes.extend_from_slice(&port.to_be_bytes());
    bytes.extend_from_slice(&[0xcd, 0x03]);
    bytes
}

pub fn parse_transport(suffix: &[u8]) -> Option<(Transport, u16)> {
    match suffix {
        [0x06, hi, lo] => {
            let port = u16::from_be_bytes([*hi, *lo]);
            (port != 0).then_some((Transport::Tcp, port))
        }
        [0x91, 0x02, hi, lo, 0xcd, 0x03] => {
            let port = u16::from_be_bytes([*hi, *lo]);
            (port != 0).then_some((Transport::QuicV1, port))
        }
        _ => None,
    }
}

fn validate_packet(packet: &Packet) -> Result<(), WireError> {
    if packet.distance > FULL_COVERAGE {
        return Err(WireError::InvalidDistance(packet.distance));
    }
    match &packet.advertisement {
        None if !packet.request => Err(WireError::InvalidPacketShape),
        None => Ok(()),
        Some(advertisement) => {
            if !(MIN_PEER_ID_BYTES..=MAX_PEER_ID_BYTES).contains(&advertisement.peer_id.len()) {
                return Err(WireError::InvalidPeerIdLength(advertisement.peer_id.len()));
            }
            if advertisement.transports.is_empty()
                || advertisement.transports.len() > MAX_TRANSPORTS
            {
                return Err(WireError::InvalidTransports(advertisement.transports.len()));
            }
            for suffix in &advertisement.transports {
                if suffix.len() > MAX_TRANSPORT_SUFFIX_BYTES || parse_transport(suffix).is_none() {
                    return Err(WireError::InvalidTransportSuffix);
                }
            }
            Ok(())
        }
    }
}

pub fn encode(packet: &Packet) -> Result<Vec<u8>, WireError> {
    validate_packet(packet)?;
    let mut builder = capnp::message::Builder::new_default();
    {
        let mut root = builder.init_root::<packet::Builder>();
        root.set_request(packet.request);
        root.set_distance(packet.distance);
        root.set_origin(packet.origin);
        if let Some(advertisement) = &packet.advertisement {
            let mut out = root.init_advertisement();
            out.set_peer_id(&advertisement.peer_id);
            let mut list = out
                .reborrow()
                .init_transports(advertisement.transports.len() as u32);
            for (index, suffix) in advertisement.transports.iter().enumerate() {
                list.set(index as u32, suffix);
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

fn read_message(
    bytes: &[u8],
) -> Result<capnp::message::Reader<capnp::serialize::OwnedSegments>, WireError> {
    if bytes.len() > MAX_PACKET_BYTES {
        return Err(WireError::TooLarge);
    }
    if bytes.is_empty() {
        return Err(WireError::Truncated);
    }
    let mut input = bytes;
    let mut options = ReaderOptions::new();
    options.traversal_limit_in_words(Some(128));
    options.nesting_limit(4);
    let message = capnp::serialize_packed::read_message(&mut input, options)
        .map_err(|_| WireError::Malformed)?;
    if !input.is_empty() {
        return Err(WireError::Trailing);
    }
    Ok(message)
}

fn read_advertisement(
    advertisement: &advertisement::Reader<'_>,
) -> Result<Advertisement, WireError> {
    let peer_id = advertisement
        .get_peer_id()
        .map_err(|_| WireError::Malformed)?
        .to_vec();
    if !(MIN_PEER_ID_BYTES..=MAX_PEER_ID_BYTES).contains(&peer_id.len()) {
        return Err(WireError::InvalidPeerIdLength(peer_id.len()));
    }
    let list = advertisement
        .get_transports()
        .map_err(|_| WireError::Malformed)?;
    let len = list.len() as usize;
    if len == 0 || len > MAX_TRANSPORTS {
        return Err(WireError::InvalidTransports(len));
    }
    let mut transports = Vec::with_capacity(len);
    for suffix in list.iter() {
        let suffix = suffix.map_err(|_| WireError::Malformed)?.to_vec();
        if suffix.len() > MAX_TRANSPORT_SUFFIX_BYTES || parse_transport(&suffix).is_none() {
            return Err(WireError::InvalidTransportSuffix);
        }
        transports.push(suffix);
    }
    Ok(Advertisement {
        peer_id,
        transports,
    })
}

#[derive(Debug)]
pub enum Incoming {
    RequestOnlyIneligible,
    Packet(Packet),
}

/// Decode a datagram with standard packed decoding. Request-only ineligible
/// packets return before traversing the advertisement pointer.
pub fn decode_incoming(bytes: &[u8], local_origin: u32) -> Result<Incoming, WireError> {
    let message = read_message(bytes)?;
    let root = message
        .get_root::<packet::Reader>()
        .map_err(|_| WireError::Malformed)?;
    let request = root.get_request();
    let distance = root.get_distance();
    let origin = root.get_origin();
    if distance > FULL_COVERAGE {
        return Err(WireError::InvalidDistance(distance));
    }
    let has_advertisement = root.has_advertisement();
    if !has_advertisement {
        if !request {
            return Err(WireError::InvalidPacketShape);
        }
        if !eligible(local_origin, origin, distance) {
            return Ok(Incoming::RequestOnlyIneligible);
        }
        return Ok(Incoming::Packet(Packet {
            request,
            distance,
            origin,
            advertisement: None,
        }));
    }
    let advertisement =
        read_advertisement(&root.get_advertisement().map_err(|_| WireError::Malformed)?)?;
    Ok(Incoming::Packet(Packet {
        request,
        distance,
        origin,
        advertisement: Some(advertisement),
    }))
}

pub fn decode(bytes: &[u8]) -> Result<Packet, WireError> {
    let message = read_message(bytes)?;
    let root = message
        .get_root::<packet::Reader>()
        .map_err(|_| WireError::Malformed)?;
    let request = root.get_request();
    let distance = root.get_distance();
    let origin = root.get_origin();
    if distance > FULL_COVERAGE {
        return Err(WireError::InvalidDistance(distance));
    }
    let advertisement = if root.has_advertisement() {
        Some(read_advertisement(
            &root.get_advertisement().map_err(|_| WireError::Malformed)?,
        )?)
    } else {
        None
    };
    let packet = Packet {
        request,
        distance,
        origin,
        advertisement,
    };
    validate_packet(&packet)?;
    Ok(packet)
}

/// The first data-word layout required for future prefix eligibility work.
pub fn root_layout() -> (u16, u16) {
    // Data and pointer word counts from the generated root struct.
    (
        packet::Builder::STRUCT_SIZE.data,
        packet::Builder::STRUCT_SIZE.pointers,
    )
}
