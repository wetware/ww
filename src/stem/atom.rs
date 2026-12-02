//! Atom-backed [`super::Source`] implementation.
//!
//! The adapter reads `Atom.head()` at the configured node's finalized block hash. Contract events
//! are not part of the correctness path. Chain progress alone can therefore
//! make a head authoritative.

use std::{net::IpAddr, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;

use super::{Head, InvalidHead, Source as SourceContract, Update};

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
struct Snapshot {
    revision: u64,
    finalized_hash: String,
    update: Update,
}

/// Atom source configuration.
#[derive(Clone, Debug)]
pub struct Config {
    pub http_url: String,
    pub contract_address: [u8; 20],
    pub chain_id: u64,
    pub poll_interval: Duration,
}

impl Config {
    pub fn new(http_url: String, contract_address: [u8; 20], chain_id: u64) -> Self {
        Self {
            http_url,
            contract_address,
            chain_id,
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }

    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }
}

/// An authoritative Atom Stem source.
pub struct Source {
    config: Config,
    http: reqwest::Client,
    last_update: Option<Update>,
    last_revision: Option<u64>,
    last_finalized_hash: Option<String>,
}

impl Source {
    pub fn new(config: Config) -> Result<Self> {
        Self::with_http_client(config, reqwest::Client::builder())
    }

    fn with_http_client(config: Config, http: reqwest::ClientBuilder) -> Result<Self> {
        let url = reqwest::Url::parse(&config.http_url).context("invalid Atom RPC URL")?;
        let loopback = url
            .host_str()
            .and_then(|host| {
                host.trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<IpAddr>()
                    .ok()
            })
            .is_some_and(|ip| ip.is_loopback());
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && loopback),
            "Atom RPC requires HTTPS or an HTTP loopback IP address"
        );
        let http = http
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .context("building Atom source HTTP client")?;
        Ok(Self {
            config,
            http,
            last_update: None,
            last_revision: None,
            last_finalized_hash: None,
        })
    }

    async fn rpc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        let response = self
            .http
            .post(&self.config.http_url)
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params,
            }))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("Atom source {method} request failed"))?;
        ensure!(
            response.status().is_success(),
            "Atom source {method} returned HTTP {}",
            response.status()
        );
        let response: serde_json::Value = response
            .json()
            .await
            .with_context(|| format!("Atom source {method} response was malformed"))?;
        ensure!(
            response["jsonrpc"] == "2.0" && response["id"] == 1,
            "Atom source {method} returned an invalid RPC envelope"
        );
        if let Some(error) = response.get("error") {
            bail!("Atom source {method} RPC error: {error}");
        }
        response
            .get("result")
            .cloned()
            .with_context(|| format!("Atom source {method} response omitted result"))
    }

    async fn snapshot(&self) -> Result<Snapshot> {
        let chain = self.rpc("eth_chainId", serde_json::json!([])).await?;
        let chain_id = chain
            .as_str()
            .and_then(|id| id.strip_prefix("0x"))
            .filter(|id| {
                !id.is_empty()
                    && (id.len() == 1 || !id.starts_with('0'))
                    && id.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .and_then(|id| u64::from_str_radix(id, 16).ok())
            .context("Atom source returned an invalid chain ID")?;
        ensure!(
            chain_id == self.config.chain_id,
            "Atom source chain ID {chain_id} differs from expected {}",
            self.config.chain_id
        );
        let header = self
            .rpc(
                "eth_getBlockByNumber",
                serde_json::json!(["finalized", false]),
            )
            .await?;
        let finalized_hash = header["hash"]
            .as_str()
            .filter(|hash| {
                hash.strip_prefix("0x").is_some_and(|hex| {
                    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                })
            })
            .context("Atom source finalized block hash unavailable or malformed")?;
        let result = self
            .rpc(
                "eth_call",
                serde_json::json!([{
                    "to": format!("0x{}", hex::encode(self.config.contract_address)),
                    "data": format!("0x{}", hex::encode(::atom::abi::HEAD_SELECTOR)),
                }, {"blockHash": finalized_hash, "requireCanonical": true}]),
            )
            .await?;
        let encoded = result
            .as_str()
            .context("Atom source eth_call result was not a string")?;
        let encoded = hex::decode(encoded.strip_prefix("0x").unwrap_or(encoded))
            .context("Atom source eth_call result was not hex")?;
        let head = ::atom::abi::decode_head_return(&encoded)
            .context("Atom source could not decode Atom.head()")?;
        let update = match crate::ipfs::cid_identity::decode_cid(&head.cid) {
            Ok(cid) => Update::Head(Head { cid }),
            Err(error) => Update::InvalidHead(InvalidHead {
                selected: head.cid,
                reason: format!("Atom selected malformed CID bytes: {error}"),
            }),
        };
        Ok(Snapshot {
            revision: head.seq,
            finalized_hash: finalized_hash.to_owned(),
            update,
        })
    }

    fn accept(&mut self, snapshot: Snapshot) -> Update {
        tracing::debug!(
            atom_revision = snapshot.revision,
            finalized_hash = %snapshot.finalized_hash,
            "Atom source established authoritative state"
        );
        self.last_revision = Some(snapshot.revision);
        self.last_finalized_hash = Some(snapshot.finalized_hash);
        self.last_update = Some(snapshot.update.clone());
        snapshot.update
    }
}

#[async_trait]
impl SourceContract for Source {
    async fn current(&mut self) -> Result<Update> {
        let snapshot = self.snapshot().await?;
        Ok(self.accept(snapshot))
    }

    async fn next(&mut self) -> Result<Update> {
        loop {
            tokio::time::sleep(self.config.poll_interval).await;
            let snapshot = self.snapshot().await?;
            if self.last_update.as_ref() == Some(&snapshot.update) {
                self.last_revision = Some(snapshot.revision);
                self.last_finalized_hash = Some(snapshot.finalized_hash);
                continue;
            }
            // `accept` and the return have no cancellation point between them.
            // If this future is dropped earlier, the next call polls chain state
            // again and cannot strand the update.
            return Ok(self.accept(snapshot));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cid::Cid;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn encode_head(revision: u64, cid: &[u8]) -> String {
        let padded_len = cid.len().div_ceil(32) * 32;
        let mut encoded = vec![0; 96 + padded_len];
        encoded[24..32].copy_from_slice(&revision.to_be_bytes());
        encoded[63] = 64;
        encoded[88..96].copy_from_slice(&(cid.len() as u64).to_be_bytes());
        encoded[96..96 + cid.len()].copy_from_slice(cid);
        format!("0x{}", hex::encode(encoded))
    }

    async fn request(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> serde_json::Value {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut reader = BufReader::new(stream);
        let mut size = None;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    size = Some(value.trim().parse::<usize>().unwrap());
                }
            }
        }
        let mut body = vec![0; size.unwrap()];
        reader.read_exact(&mut body).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn respond(stream: &mut (impl tokio::io::AsyncWrite + Unpin), result: serde_json::Value) {
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": result}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    }

    const HASH: &str = "0x1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef";

    async fn exchange(
        listener: &tokio::net::TcpListener,
        method: &str,
        params: serde_json::Value,
        result: serde_json::Value,
    ) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let received = request(&mut stream).await;
        assert_eq!(received["method"], method);
        assert_eq!(received["params"], params);
        respond(&mut stream, result).await;
    }

    async fn chain_id(listener: &tokio::net::TcpListener, id: &str) {
        exchange(
            listener,
            "eth_chainId",
            serde_json::json!([]),
            serde_json::json!(id),
        )
        .await;
    }

    async fn finalized_header(listener: &tokio::net::TcpListener, header: serde_json::Value) {
        exchange(
            listener,
            "eth_getBlockByNumber",
            serde_json::json!(["finalized", false]),
            header,
        )
        .await;
    }

    async fn poll(listener: &tokio::net::TcpListener, encoded: String) {
        let hash = format!("0x{}", blake3::hash(encoded.as_bytes()).to_hex());
        chain_id(listener, "0x6").await;
        finalized_header(listener, serde_json::json!({"hash": hash})).await;
        let call = serde_json::json!([{
            "to": format!("0x{}", "00".repeat(20)),
            "data": format!("0x{}", hex::encode(::atom::abi::HEAD_SELECTOR))
        }, {"blockHash": hash, "requireCanonical": true}]);
        exchange(listener, "eth_call", call, serde_json::json!(encoded)).await;
    }

    #[tokio::test]
    async fn rpc_transport_requires_https_or_loopback_ip() {
        for url in [
            "https://rpc.example",
            "http://127.0.0.1:8545",
            "http://[::1]:8545",
        ] {
            Source::new(Config::new(url.into(), [0; 20], 6)).unwrap();
        }
        for url in [
            "http://rpc.example",
            "http://127.0.0.1.example",
            "http://0.0.0.0",
            "file:///tmp/rpc",
        ] {
            assert!(
                Source::new(Config::new(url.into(), [0; 20], 6)).is_err(),
                "{url}"
            );
        }
    }

    #[tokio::test]
    async fn untrusted_tls_certificate_retains_last_accepted_head() {
        use tokio_rustls::{rustls, TlsAcceptor};

        fn endpoint_certificate() -> (reqwest::Certificate, TlsAcceptor) {
            let pair = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
            let certificate = pair.cert.der();
            let root = reqwest::Certificate::from_der(certificate).unwrap();
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(pair.key_pair.serialize_der());
            let server = rustls::ServerConfig::builder_with_provider(
                rustls::crypto::ring::default_provider().into(),
            )
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key.into())
            .unwrap();
            (root, TlsAcceptor::from(std::sync::Arc::new(server)))
        }

        let cid: Cid = "bafkreibm6jg3ux5qugqkmfqt5uj5rxszb4sa4e3u7jj4c5ukv5s4xvcc7a"
            .parse()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (trusted_root, trusted) = endpoint_certificate();
        let (_, untrusted) = endpoint_certificate();
        let server = tokio::spawn(async move {
            for result in [
                serde_json::json!("0x6"),
                serde_json::json!({"hash": HASH}),
                serde_json::json!(encode_head(1, &cid.to_bytes())),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = trusted.accept(stream).await.unwrap();
                request(&mut stream).await;
                respond(&mut stream, result).await;
                stream.shutdown().await.unwrap();
            }
            let (stream, _) = listener.accept().await.unwrap();
            assert!(untrusted.accept(stream).await.is_err());
        });
        let config = Config::new(format!("https://{address}"), [0; 20], 6)
            .with_poll_interval(Duration::from_millis(1));
        let client = reqwest::Client::builder().add_root_certificate(trusted_root);
        let mut source = Source::with_http_client(config, client).unwrap();
        let head = source.current().await.unwrap();
        assert_eq!(head, Update::Head(Head { cid }));
        let error = source.next().await.unwrap_err();
        assert!(
            format!("{error:#}").contains("invalid peer certificate"),
            "{error:#}"
        );
        assert_eq!(source.last_update, Some(head));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn finalized_updates_retain_last_head_through_failed_checks() {
        let old: Cid = "bafkreibm6jg3ux5qugqkmfqt5uj5rxszb4sa4e3u7jj4c5ukv5s4xvcc7a"
            .parse()
            .unwrap();
        let new: Cid = "bafkreif2pall7dybz7vecqka3zo24nq2j4tztjwc5c3f4vmrf6sz4d3asa"
            .parse()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            poll(&listener, encode_head(1, &old.to_bytes())).await;
            chain_id(&listener, "0x7").await;
            for header in [serde_json::Value::Null, serde_json::json!({"hash":"0x01"})] {
                chain_id(&listener, "0x6").await;
                finalized_header(&listener, header).await;
            }
            poll(&listener, encode_head(2, &new.to_bytes())).await;
        });
        let config = Config::new(format!("http://{address}"), [0; 20], 6)
            .with_poll_interval(Duration::from_millis(1));
        let mut source = Source::new(config).unwrap();
        let accepted = source.current().await.unwrap();
        assert_eq!(accepted, Update::Head(Head { cid: old }));
        for message in [
            "differs from expected",
            "finalized block hash",
            "finalized block hash",
        ] {
            assert!(source
                .next()
                .await
                .unwrap_err()
                .to_string()
                .contains(message));
            assert_eq!(source.last_update.as_ref(), Some(&accepted));
            assert_eq!(source.last_revision, Some(1));
        }
        assert_eq!(
            source.next().await.unwrap(),
            Update::Head(Head { cid: new })
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn noncanonical_authoritative_cid_bytes_preserve_invalid_evidence() {
        let valid: Cid = "bafkreibm6jg3ux5qugqkmfqt5uj5rxszb4sa4e3u7jj4c5ukv5s4xvcc7a"
            .parse()
            .unwrap();
        let canonical = valid.to_bytes();
        let mut trailing = canonical.clone();
        trailing.push(0);
        let mut nonminimal = vec![0x81, 0];
        nonminimal.extend_from_slice(&canonical[1..]);
        let mut overflow = vec![0xff; 11];
        overflow.extend_from_slice(&canonical[1..]);
        for bytes in [
            trailing,
            nonminimal,
            canonical[..canonical.len() - 1].to_vec(),
            overflow,
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let selected = bytes.clone();
            let server = tokio::spawn(async move {
                poll(&listener, encode_head(1, &selected)).await;
            });
            let mut source =
                Source::new(Config::new(format!("http://{address}"), [0; 20], 6)).unwrap();
            let update = source.current().await.unwrap();
            match update {
                Update::InvalidHead(invalid) => assert_eq!(invalid.selected, bytes),
                other => panic!("accepted malformed authoritative bytes {bytes:?}: {other:?}"),
            }
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn malformed_authoritative_cid_is_an_invalid_head_update() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            poll(&listener, encode_head(9, b"not-a-cid")).await;
        });
        let mut source = Source::new(
            Config::new(format!("http://{address}"), [0; 20], 6)
                .with_poll_interval(Duration::from_millis(1)),
        )
        .unwrap();

        let update = source.current().await.unwrap();
        assert!(matches!(update, Update::InvalidHead(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_abi_is_a_retryable_error() {
        let cid: Cid = "bafkreibm6jg3ux5qugqkmfqt5uj5rxszb4sa4e3u7jj4c5ukv5s4xvcc7a"
            .parse()
            .unwrap();
        let mut malformed = vec![0; 96];
        malformed[63] = 64;
        malformed[88..96].copy_from_slice(&u64::MAX.to_be_bytes());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            poll(&listener, format!("0x{}", hex::encode(malformed))).await;
            poll(&listener, encode_head(8, &cid.to_bytes())).await;
        });
        let mut source = Source::new(Config::new(format!("http://{address}"), [0; 20], 6)).unwrap();

        assert!(source.current().await.is_err());
        assert_eq!(source.current().await.unwrap(), Update::Head(Head { cid }));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_next_does_not_strand_an_authoritative_change() {
        let old: Cid = "bafkreibm6jg3ux5qugqkmfqt5uj5rxszb4sa4e3u7jj4c5ukv5s4xvcc7a"
            .parse()
            .unwrap();
        let new: Cid = "bafkreif2pall7dybz7vecqka3zo24nq2j4tztjwc5c3f4vmrf6sz4d3asa"
            .parse()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let old_bytes = old.to_bytes();
        let new_bytes = new.to_bytes();
        let (response_ready_tx, response_ready_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            poll(&listener, encode_head(1, &old_bytes)).await;
            poll(&listener, encode_head(2, &new_bytes)).await;
            response_ready_tx.send(()).unwrap();
            poll(&listener, encode_head(2, &new_bytes)).await;
        });
        let mut source = Source::new(
            Config::new(format!("http://{address}"), [0; 20], 6)
                .with_poll_interval(Duration::from_millis(1)),
        )
        .unwrap();
        assert_eq!(
            source.current().await.unwrap(),
            Update::Head(Head { cid: old })
        );

        {
            let next = source.next();
            tokio::pin!(next);
            tokio::select! {
                biased;
                ready = response_ready_rx => ready.unwrap(),
                update = &mut next => panic!("next returned before the cancellation checkpoint: {update:?}"),
            }
        }

        assert_eq!(
            source.next().await.unwrap(),
            Update::Head(Head { cid: new })
        );
        server.await.unwrap();
    }
}
