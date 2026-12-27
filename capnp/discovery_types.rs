//! Shared validation for discovery bindings in Host and guest crates.
//! These helpers never confer authority. They only decode bounded data.
use crate::discovery_capnp::{candidate_sink, interface, Transport};
use std::net::SocketAddrV4;

pub const MAX_LISTEN_SUFFIXES: usize = 8;
pub const MAX_LISTEN_SUFFIX_BYTES: usize = 16;
pub const DEFAULT_DISCOVERY_ENDPOINT: &str = "228.8.8.8:8822";

/// Resolved IPv4 multicast endpoint or explicit operator opt-out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryEndpoint {
    Disabled,
    Multicast(SocketAddrV4),
}

/// Parse an explicit `off` sentinel (ASCII case-insensitive) or one IPv4
/// multicast endpoint with a nonzero port. Surrounding whitespace is ignored.
pub fn parse_discovery_endpoint(value: &str) -> Option<DiscoveryEndpoint> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("off") {
        return Some(DiscoveryEndpoint::Disabled);
    }
    let endpoint: SocketAddrV4 = value.parse().ok()?;
    (endpoint.ip().is_multicast() && endpoint.port() != 0)
        .then_some(DiscoveryEndpoint::Multicast(endpoint))
}

/// Decode exactly `/tcp/<nonzero port>` or `/udp/<nonzero port>/quic-v1`.
/// A suffix cannot supply a host, zone identifier or peer identity.
pub fn parse_listen_suffix(suffix: &[u8]) -> Option<(Transport, u16)> {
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

/// Encode the canonical suffix for one transport and nonzero port.
pub fn encode_listen_suffix(transport: Transport, port: u16) -> Option<Vec<u8>> {
    if port == 0 {
        return None;
    }
    let [hi, lo] = port.to_be_bytes();
    Some(match transport {
        Transport::Tcp => vec![0x06, hi, lo],
        Transport::QuicV1 => vec![0x91, 0x02, hi, lo, 0xcd, 0x03],
    })
}

fn validate_suffix(suffix: &[u8]) -> capnp::Result<()> {
    if suffix.len() > MAX_LISTEN_SUFFIX_BYTES || parse_listen_suffix(suffix).is_none() {
        return Err(capnp::Error::failed("invalid listen suffix".into()));
    }
    Ok(())
}

/// Reject an oversized list or a suffix that is not an eligible transport.
pub fn validate_listen_suffixes(suffixes: &[Vec<u8>]) -> capnp::Result<()> {
    if suffixes.len() > MAX_LISTEN_SUFFIXES {
        return Err(capnp::Error::failed("too many listen suffixes".into()));
    }
    for suffix in suffixes {
        validate_suffix(suffix)?;
    }
    Ok(())
}

impl candidate_sink::submit_params::Reader<'_> {
    /// Reject unknown transport ordinals instead of treating them as TCP.
    /// An absent field from an older TCP caller reads as `Tcp`.
    pub fn require_transport(self) -> capnp::Result<Transport> {
        self.get_transport()
            .map_err(|_| capnp::Error::failed("unknown candidate transport".into()))
    }
}

impl interface::Reader<'_> {
    /// Read and validate the bounded list of eligible listener suffixes.
    pub fn validated_listen_suffixes(self) -> capnp::Result<Vec<Vec<u8>>> {
        let list = self.get_listen_suffixes()?;
        if list.len() as usize > MAX_LISTEN_SUFFIXES {
            return Err(capnp::Error::failed("too many listen suffixes".into()));
        }
        let mut suffixes = Vec::with_capacity(list.len() as usize);
        for suffix in list.iter() {
            let suffix = suffix?;
            if suffix.len() > MAX_LISTEN_SUFFIX_BYTES {
                return Err(capnp::Error::failed("invalid listen suffix".into()));
            }
            validate_suffix(suffix)?;
            suffixes.push(suffix.to_vec());
        }
        Ok(suffixes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_endpoint_accepts_multicast_and_explicit_opt_out() {
        assert_eq!(
            parse_discovery_endpoint(DEFAULT_DISCOVERY_ENDPOINT),
            Some(DiscoveryEndpoint::Multicast(
                DEFAULT_DISCOVERY_ENDPOINT.parse().unwrap()
            ))
        );
        assert_eq!(
            parse_discovery_endpoint(" 239.1.2.3:1234 "),
            Some(DiscoveryEndpoint::Multicast(
                "239.1.2.3:1234".parse().unwrap()
            ))
        );
        for off in ["off", "OFF", " off "] {
            assert_eq!(
                parse_discovery_endpoint(off),
                Some(DiscoveryEndpoint::Disabled)
            );
        }
        for invalid in [
            "",
            "   ",
            "228.8.8.8",
            "192.0.2.1:8822",
            "127.0.0.1:8822",
            "228.8.8.8:0",
            "[ff02::1]:8822",
            "228.8.8.8:8822 extra",
        ] {
            assert_eq!(parse_discovery_endpoint(invalid), None, "{invalid:?}");
        }
    }
}
