//! Each request owns its resolver through all redirect hops. Recompute
//! destination authority for the URL and effective port of each hop.

mod grant;
use grant::Access;
pub use grant::HttpDialGrant;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{ClientBuilder, Url};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default)]
pub struct HttpDialGrants(Vec<HttpDialGrant>);

impl From<Vec<HttpDialGrant>> for HttpDialGrants {
    fn from(grants: Vec<HttpDialGrant>) -> Self {
        Self(grants)
    }
}

impl HttpDialGrants {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn destination(&self, url: &Url) -> io::Result<Destination> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(denied(format!(
                "URL scheme {:?} is not allowed",
                url.scheme()
            )));
        }
        let host = url.host_str().ok_or_else(|| denied("URL has no host"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| denied("URL has no effective port"))?;
        let ip = literal(host);
        let access = self
            .0
            .iter()
            .filter_map(|grant| grant.access(host, ip, port))
            .max()
            .ok_or_else(|| denied(format!("host {host:?} port {port} not in allowlist")))?;
        // Hyper connects IP literals directly, bypassing its DNS resolver.
        if let Some(ip) = ip {
            if access == Access::Public && !external_address(ip, &local_addresses()?) {
                return Err(denied(format!("external grant excludes {ip}")));
            }
        }
        Ok(Destination {
            host: host.into(),
            access,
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
    access: Access,
}

struct HopResolver(Mutex<Destination>);

impl Resolve for HopResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let hop = self.0.lock().unwrap();
        if name.as_str() != hop.host {
            return Box::pin(async { Err(denied("unexpected connector hostname").into()) });
        }
        let access = hop.access;
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str().to_owned(), 0)).await?;
            match access {
                Access::Explicit => Ok(Box::new(addresses) as Addrs),
                Access::Public => Ok(external_candidates(addresses, &local_addresses()?)?),
            }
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
