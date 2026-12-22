use crate::discovery_capnp::socket_address::{self, Which};
use std::net::{IpAddr, Ipv4Addr};

impl socket_address::Reader<'_> {
    /// Decode the address only. The capability supplies interface scope.
    pub fn ip(self) -> capnp::Result<IpAddr> {
        match self.which()? {
            Which::Ipv4(bits) => Ok(Ipv4Addr::from(bits).into()),
            Which::Ipv6(data) => {
                let octets: [u8; 16] = data?
                    .try_into()
                    .map_err(|_| capnp::Error::failed("IPv6 requires exactly 16 octets".into()))?;
                Ok(IpAddr::from(octets))
            }
        }
    }

    /// Reject even IPv4-mapped IPv6 on an IPv4-only path.
    pub fn require_ipv4(self) -> capnp::Result<Ipv4Addr> {
        match self.ip()? {
            IpAddr::V4(ip) => Ok(ip),
            IpAddr::V6(_) => Err(capnp::Error::unimplemented("IPv4 required".into())),
        }
    }
}

impl socket_address::Builder<'_> {
    /// Encode the IP without a port, flow label or interface identifier.
    pub fn set_ip(&mut self, ip: IpAddr) {
        match ip {
            IpAddr::V4(ip) => self.set_ipv4(ip.into()),
            IpAddr::V6(ip) => self.set_ipv6(&ip.octets()),
        }
    }
}
