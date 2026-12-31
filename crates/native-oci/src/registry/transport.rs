use crate::{bounded, layout::Descriptor, sha256, INDEX, JSON_LIMIT, MANIFEST};
use anyhow::{ensure, Context, Result};
use reqwest::{
    blocking::{Client, Response},
    header::{ACCEPT, CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE},
    redirect, StatusCode, Url,
};
use serde::Deserialize;
use std::time::Duration;

pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        // Another workspace dependency can enable content decoding in reqwest.
        // Distribution digests identify the bytes before any such transform.
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .user_agent("wetware-native-oci/0.1")
        .build()?)
}

fn is_loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        host.parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    })
}

pub(super) fn check_url(url: &Url, local_http: bool) -> Result<()> {
    ensure!(
        url.scheme() == "https" || (local_http && url.scheme() == "http" && is_loopback(url)),
        "expected HTTPS registry URL (HTTP is limited to loopback addresses)"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "unexpected URL credentials or fragment"
    );
    Ok(())
}

// Tokens live only for one repository and pull. Never read a credential store.
pub(super) struct Session<'a> {
    client: &'a Client,
    origin: Url,
    name: &'a str,
    token: Option<String>,
    local_http: bool,
}

#[derive(Deserialize)]
struct Token {
    token: Option<String>,
    access_token: Option<String>,
}

impl<'a> Session<'a> {
    pub fn new(client: &'a Client, origin: Url, name: &'a str) -> Self {
        let local_http = origin.scheme() == "http" && is_loopback(&origin);
        Self {
            client,
            origin,
            name,
            token: None,
            local_http,
        }
    }

    fn authenticate(&self, challenge: &Response) -> Result<String> {
        let header = challenge
            .headers()
            .get(WWW_AUTHENTICATE)
            .context("missing challenge")?
            .to_str()?;
        let bearer = http_auth::parse_challenges(header)
            .map_err(|_| anyhow::anyhow!("invalid registry challenge"))?
            .into_iter()
            .find(|c| c.scheme.eq_ignore_ascii_case("bearer"))
            .context("expected anonymous Bearer challenge")?;
        let param = |name: &str| {
            bearer
                .params
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.to_unescaped())
        };
        let mut realm = Url::parse(&param("realm").context("missing token realm")?)?;
        check_url(&realm, self.local_http)?;
        ensure!(realm.query().is_none(), "unsupported token realm query");
        if let Some(service) = param("service") {
            realm.query_pairs_mut().append_pair("service", &service);
        }
        let scope = format!("repository:{}:pull", self.name);
        realm.query_pairs_mut().append_pair("scope", &scope);
        let response = self
            .client
            .get(realm)
            .send()
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            response.status() == StatusCode::OK,
            "anonymous token request failed: {}",
            response.status()
        );
        let t: Token = serde_json::from_slice(&bounded(response, 65536)?)?;
        t.token
            .or(t.access_token)
            .filter(|s| !s.is_empty())
            .context("missing anonymous token")
    }

    fn get(&mut self, manifest: bool, key: &str) -> Result<Response> {
        let kind = if manifest { "manifests" } else { "blobs" };
        let mut url = self
            .origin
            .join(&format!("/v2/{}/{kind}/{key}", self.name))?;
        let mut challenged = false;
        for _ in 0..=6 {
            check_url(&url, self.local_http)?;
            let same_origin = url.origin() == self.origin.origin();
            let mut request = self.client.get(url.clone());
            if manifest {
                request = request.header(ACCEPT, format!("{INDEX}, {MANIFEST}"));
            }
            if same_origin {
                if let Some(token) = &self.token {
                    request = request.bearer_auth(token);
                }
            }
            let response = request.send().map_err(reqwest::Error::without_url)?;
            match response.status().as_u16() {
                200 => return Ok(response),
                401 if same_origin && !challenged => {
                    challenged = true;
                    self.token = Some(self.authenticate(&response)?);
                }
                301 | 302 | 303 | 307 | 308 => {
                    let location = response
                        .headers()
                        .get(LOCATION)
                        .context("missing redirect")?
                        .to_str()?;
                    url = url.join(location)?;
                }
                status => anyhow::bail!("registry {kind} returned HTTP {status}"),
            }
        }
        anyhow::bail!("registry redirect limit")
    }

    pub fn manifest(&mut self, target: &str) -> Result<(String, Vec<u8>)> {
        let response = self.get(true, target)?;
        let media = response
            .headers()
            .get(CONTENT_TYPE)
            .context("missing manifest type")?
            .to_str()?
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        ensure!(
            matches!(media.as_str(), INDEX | MANIFEST),
            "unsupported response media type"
        );
        let header = response.headers().get("docker-content-digest").cloned();
        let data = bounded(response, JSON_LIMIT)?;
        if let Some(header) = header {
            ensure!(
                header.to_str()? == sha256(&data),
                "manifest digest header mismatch"
            );
        }
        Ok((media, data))
    }

    pub fn object(&mut self, desc: &Descriptor) -> Result<Response> {
        let response = self.get(desc.media_type == MANIFEST, &desc.digest)?;
        if let Some(size) = response.content_length() {
            ensure!(size == desc.size as u64, "response size mismatch");
        }
        if let Some(digest) = response.headers().get("docker-content-digest") {
            ensure!(
                digest.to_str()? == desc.digest,
                "object digest header mismatch"
            );
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn check_url_allows_loopback_http_only_for_local_sessions() {
        let local = Url::parse("http://127.0.0.1:5000/").unwrap();
        assert!(check_url(&local, false).is_err());
        assert!(check_url(&local, true).is_ok());
        let remote = Url::parse("https://registry.test/").unwrap();
        assert!(check_url(&remote, false).is_ok());
        assert!(check_url(&remote, true).is_ok());
        assert!(check_url(&Url::parse("http://192.0.2.1/").unwrap(), true).is_err());
    }

    #[test]
    fn redirected_blob_request_leaves_registry_token_at_origin() {
        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}", origin.local_addr().unwrap())).unwrap();
        let redirect = format!("http://{}/content", other.local_addr().unwrap());
        let client = client().unwrap();
        let mut session = Session::new(&client, url, "test/image");
        session.token = Some("fixture".to_owned());
        let server = std::thread::spawn(move || {
            for (socket, response, authorized) in [
                (
                    origin,
                    format!("307 Temporary Redirect\r\nLocation: {redirect}"),
                    true,
                ),
                (other, "200 OK".to_string(), false),
            ] {
                let (mut stream, _) = socket.accept().unwrap();
                let headers = BufReader::new(&stream)
                    .lines()
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .collect::<Vec<_>>();
                assert_eq!(
                    headers
                        .iter()
                        .any(|h| h.to_ascii_lowercase().starts_with("authorization:")),
                    authorized
                );
                write!(
                    stream,
                    "HTTP/1.1 {response}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                )
                .unwrap();
            }
        });
        session.get(false, "digest").unwrap();
        server.join().unwrap();
    }
}
