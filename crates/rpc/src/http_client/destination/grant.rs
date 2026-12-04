use ipnet::IpNet;
use reqwest::Url;
use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

/// An operator-selected URL host or network, optionally restricted to one port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpDialGrant {
    target: Target,
    port: Option<u16>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Target {
    Any,
    WildcardDns(String),
    ExactDns(String),
    Ip(IpAddr),
    Network(IpNet),
}

impl FromStr for HttpDialGrant {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, String> {
        let invalid = || format!("invalid HTTP dial grant {raw:?}");
        let (target, port, bracketed) = if let Some(after_open) = raw.strip_prefix('[') {
            let (target, rest) = after_open.split_once(']').ok_or_else(invalid)?;
            let port = if rest.is_empty() {
                None
            } else {
                Some(rest.strip_prefix(':').ok_or_else(invalid)?)
            };
            (target, port, true)
        } else if raw.matches(':').count() > 1 {
            // Bare IPv6 has no port. Brackets distinguish a port from the
            // last segment of the address.
            (raw, None, false)
        } else if let Some((target, port)) = raw.split_once(':') {
            (target, Some(port), false)
        } else {
            (raw, None, false)
        };

        let port = port
            .map(|p| {
                if !p.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid());
                }
                p.parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or_else(invalid)
            })
            .transpose()?;
        let target = if let Ok(ip) = target.parse::<IpAddr>() {
            Target::Ip(ip)
        } else if target.contains('/') {
            Target::Network(target.parse::<IpNet>().map_err(|_| invalid())?.trunc())
        } else if target == "*" {
            Target::Any
        } else {
            let (wildcard, name) = match target.strip_prefix("*.") {
                Some(name) => (true, name),
                None => (false, target),
            };
            // Parse the same hostname representation used by the request URL,
            // without admitting URL paths, credentials, or non-DNS wildcards.
            if name.is_empty()
                || name.chars().any(|c| {
                    c.is_ascii() && !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                })
            {
                return Err(invalid());
            }
            let url = Url::parse(&format!("http://{name}/")).map_err(|_| invalid())?;
            let host = url.host_str().ok_or_else(invalid)?;
            let domain = host.strip_suffix('.').unwrap_or(host);
            if domain.len() > 253
                || domain.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                })
                || super::literal(host).is_some()
            {
                return Err(invalid());
            }
            if wildcard {
                Target::WildcardDns(host.into())
            } else {
                Target::ExactDns(host.into())
            }
        };
        if bracketed && !target.is_ipv6() {
            return Err(invalid());
        }
        Ok(Self { target, port })
    }
}

impl Target {
    fn is_ipv6(&self) -> bool {
        matches!(self, Self::Ip(IpAddr::V6(_)) | Self::Network(IpNet::V6(_)))
    }
}

impl fmt::Display for HttpDialGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bracketed = self.port.is_some() && self.target.is_ipv6();
        if bracketed {
            f.write_str("[")?;
        }
        match &self.target {
            Target::Any => f.write_str("*")?,
            Target::WildcardDns(name) => write!(f, "*.{name}")?,
            Target::ExactDns(name) => f.write_str(name)?,
            Target::Ip(ip) => ip.fmt(f)?,
            Target::Network(net) => net.fmt(f)?,
        }
        if bracketed {
            f.write_str("]")?;
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

// Grants are additive. An explicit matching grant permits the destination
// even when a wildcard also matches it.
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Access {
    Public,
    Explicit,
}

impl HttpDialGrant {
    pub(super) fn access(&self, host: &str, ip: Option<IpAddr>, port: u16) -> Option<Access> {
        if self.port.is_some_and(|p| p != port) {
            return None;
        }
        match (&self.target, ip) {
            (Target::Any, _) => Some(Access::Public),
            (Target::WildcardDns(domain), None)
                if host == domain
                    || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.')) =>
            {
                Some(Access::Public)
            }
            (Target::ExactDns(name), None) if host == name => Some(Access::Explicit),
            (Target::Ip(granted), Some(ip)) if *granted == ip => Some(Access::Explicit),
            (Target::Network(network), Some(ip)) if network.contains(&ip) => Some(Access::Explicit),
            _ => None,
        }
    }
}
