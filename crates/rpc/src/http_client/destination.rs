//! Each HTTP request owns its resolver through all redirect hops. An exact
//! port pin cannot affect another request to the same hostname.

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{ClientBuilder, Url};
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InternalGrant {
    host: String,
    port: u16,
    ip: IpAddr,
}

impl FromStr for InternalGrant {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, String> {
        let invalid = || format!("invalid internal grant {raw:?}, expected HOST:PORT=IP");
        let (endpoint, address) = raw.split_once('=').ok_or_else(invalid)?;
        let ip: IpAddr = address.parse().map_err(|_| invalid())?;
        let unicast = ip.to_canonical();
        if unicast.is_unspecified()
            || unicast.is_multicast()
            || matches!(unicast, IpAddr::V4(v4) if v4.is_broadcast())
        {
            return Err("an internal grant must pin a unicast service address".into());
        }
        let (name, port) = endpoint.rsplit_once(':').ok_or_else(invalid)?;
        let port = port.parse::<u16>().map_err(|_| invalid())?;
        if port == 0
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
        {
            return Err(invalid());
        }
        let url = Url::parse(&format!("http://{endpoint}/")).map_err(|_| invalid())?;
        let host = url.host_str().ok_or_else(invalid)?.to_owned();
        if literal(&host).is_some_and(|literal| literal != ip) {
            return Err("an IP-literal internal grant must pin that same IP".into());
        }
        Ok(Self { host, port, ip })
    }
}

impl fmt::Display for InternalGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}={}", self.host, self.port, self.ip)
    }
}

#[derive(Clone, Debug, Default)]
pub struct HttpDialGrants {
    external: Vec<String>,
    internal: Vec<InternalGrant>,
}

impl From<Vec<String>> for HttpDialGrants {
    fn from(external: Vec<String>) -> Self {
        Self {
            external,
            internal: vec![],
        }
    }
}

impl HttpDialGrants {
    pub fn new(external: Vec<String>, internal: Vec<InternalGrant>) -> Result<Self, String> {
        for (i, grant) in internal.iter().enumerate() {
            if internal[..i]
                .iter()
                .any(|g| g.host == grant.host && g.port == grant.port && g.ip != grant.ip)
            {
                return Err(format!(
                    "conflicting internal pins for {}:{}",
                    grant.host, grant.port
                ));
            }
        }
        Ok(Self { external, internal })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.external.is_empty() && self.internal.is_empty()
    }

    fn destination(&self, url: &Url) -> io::Result<Destination> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(denied(format!(
                "URL scheme {:?} is not allowed",
                url.scheme()
            )));
        }
        let host = url.host_str().ok_or_else(|| denied("URL has no host"))?;
        let pin = self
            .internal
            .iter()
            .find(|g| g.host == host && Some(g.port) == url.port_or_known_default());
        if let Some(grant) = pin {
            return Ok(Destination {
                host: host.into(),
                pin: Some(grant.ip),
            });
        }
        if !self
            .external
            .iter()
            .any(|pattern| match pattern.strip_prefix("*.") {
                Some(suffix) => {
                    host == suffix || host.strip_suffix(suffix).is_some_and(|p| p.ends_with('.'))
                }
                None => pattern == "*" || host == pattern,
            })
        {
            return Err(denied(format!("host {host:?} not in allowlist")));
        }
        // Hyper connects IP literals directly, bypassing its DNS resolver.
        if let Some(ip) = literal(host) {
            if !external_address(ip, &local_addresses()?) {
                return Err(denied(format!("external grant excludes {ip}")));
            }
        }
        Ok(Destination {
            host: host.into(),
            pin: None,
        })
    }

    pub(super) fn client(
        &self,
        url: &Url,
        builder: ClientBuilder,
    ) -> anyhow::Result<reqwest::Client> {
        let resolver = Arc::new(HopResolver(Mutex::new(self.destination(url)?)));
        let hops = resolver.clone();
        let grants = self.clone();
        Ok(builder
            .timeout(super::RESPONSE_TIMEOUT)
            .no_proxy()
            // A Cell can submit a new request to retry. Check the URL,
            // local interfaces and DNS results again for that submission.
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .dns_resolver(resolver)
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() > super::MAX_REDIRECTS {
                    return attempt.error(io::Error::other("too many redirects"));
                }
                match grants.destination(attempt.url()) {
                    Ok(next) => {
                        *hops.0.lock().unwrap() = next;
                        attempt.follow()
                    }
                    Err(error) => attempt.error(error),
                }
            }))
            .build()?)
    }
}

fn denied(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

fn literal(host: &str) -> Option<IpAddr> {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

struct Destination {
    host: String,
    pin: Option<IpAddr>,
}

struct HopResolver(Mutex<Destination>);

impl Resolve for HopResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let hop = self.0.lock().unwrap();
        if name.as_str() != hop.host {
            return Box::pin(async { Err(denied("unexpected connector hostname").into()) });
        }
        let pin = hop.pin;
        Box::pin(async move {
            if let Some(ip) = pin {
                return Ok(Box::new(std::iter::once(SocketAddr::new(ip, 0))) as Addrs);
            }
            let addresses = tokio::net::lookup_host((name.as_str(), 0)).await?;
            Ok(external_candidates(addresses, &local_addresses()?)?)
        })
    }
}

fn local_addresses() -> io::Result<Vec<IpAddr>> {
    Ok(if_addrs::get_if_addrs()?
        .iter()
        .map(|interface| interface.ip().to_canonical())
        .collect())
}

// Hyper may attempt several candidates. Apply the same rule to every address
// in the list passed to the connector, including alternate address families.
fn external_candidates(
    addresses: impl Iterator<Item = SocketAddr>,
    local: &[IpAddr],
) -> io::Result<Addrs> {
    let allowed: Vec<_> = addresses
        .filter(|addr| external_address(addr.ip(), local))
        .collect();
    if allowed.is_empty() {
        return Err(denied("no external address for destination"));
    }
    Ok(Box::new(allowed.into_iter()))
}

fn external_address(ip: IpAddr, local: &[IpAddr]) -> bool {
    let ip = ip.to_canonical();
    if local.contains(&ip) {
        return false;
    }
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            !(a == 0
                || a >= 224
                || ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && matches!(b, 18 | 19))
                || matches!(ip.octets(), [192, 0, 0, _] | [192, 88, 99, _]))
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            // Native global unicast only. Exclude transition mechanisms that
            // can encode a different IPv4 destination, plus documentation space.
            (0x2000..0x4000).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

#[cfg(test)]
mod tls_tests;

#[cfg(test)]
mod tests;
