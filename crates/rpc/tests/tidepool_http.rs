//! Reference-server qualification for the Tidepool bounded-fetch workload.
//!
//! These tests use the production `EpochGuardedHttpProxy` and a loopback HTTP
//! reference server. They do not boot an installed Wetware Host.

use authority::{http_capnp::http_client, Epoch, EpochGuard};
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork, RpcSystem};
use rpc::{
    http_client::{EpochGuardedHttpProxy, HttpDialGrant, HttpDialGrants},
    outbound::{with_origin, EffectLimits, OutboundRegistry},
};
use std::collections::{HashSet, VecDeque};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

const TOTAL_LIMIT: usize = 64 * 1024;

const INDEX: &[u8] = include_bytes!("../../../tests/fixtures/tidepool/index.html");
const ABOUT: &[u8] = include_bytes!("../../../tests/fixtures/tidepool/about.html");
const DOCS: &[u8] = include_bytes!("../../../tests/fixtures/tidepool/docs.html");
const CONTACT: &[u8] = include_bytes!("../../../tests/fixtures/tidepool/contact.html");
const MISSING: &[u8] = include_bytes!("../../../tests/fixtures/tidepool/missing.html");

fn fixture(path: &str) -> Option<(&'static [u8], u16)> {
    match path {
        "/" => Some((INDEX, 200)),
        "/about" => Some((ABOUT, 200)),
        "/docs" => Some((DOCS, 200)),
        "/contact" => Some((CONTACT, 200)),
        "/missing" => Some((MISSING, 404)),
        _ => None,
    }
}

fn response(path: &str) -> (&'static [u8], u16) {
    fixture(path).unwrap_or((MISSING, 404))
}

async fn serve_reference(listener: TcpListener, closed: std::sync::Arc<tokio::sync::Notify>) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let closed = std::sync::Arc::clone(&closed);
        tokio::spawn(async move {
            let mut reader = BufReader::new(&mut socket);
            let mut request = String::new();
            loop {
                let count = reader.read_line(&mut request).await.unwrap();
                if count == 0 || request.ends_with("\r\n\r\n") {
                    break;
                }
            }
            let raw_path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let path = raw_path
                .split_once('?')
                .map_or(raw_path, |(path, _)| path)
                .to_string();
            if path == "/chunked-over-limit" {
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                let chunk = vec![b'x'; TOTAL_LIMIT];
                let _ = socket
                    .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                    .await;
                let _ = socket.write_all(&chunk).await;
                let _ = socket.write_all(b"\r\n").await;
                let _ = socket.write_all(b"1\r\ny\r\n").await;
                let _ = closed.notified().await;
                let _ = socket.write_all(b"0\r\n\r\n").await;
                let _ = socket.shutdown().await;
                return;
            }
            let (body, status): (Vec<u8>, u16) = if path == "/at-limit" {
                (vec![b'x'; TOTAL_LIMIT], 200)
            } else if path == "/over-limit" {
                (vec![b'x'; TOTAL_LIMIT + 1], 200)
            } else {
                let (bytes, status) = response(&path);
                (bytes.to_vec(), status)
            };
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&body).await;
            let _ = socket.shutdown().await;
        });
    }
}

fn grants_for(urls: &[&str]) -> HttpDialGrants {
    let grants = urls
        .iter()
        .map(|url| {
            let parsed = reqwest::Url::parse(url).unwrap();
            let host = parsed.host_str().unwrap();
            let port = parsed.port_or_known_default().unwrap();
            format!("{host}:{port}").parse::<HttpDialGrant>().unwrap()
        })
        .collect::<Vec<_>>();
    HttpDialGrants::from(grants)
}

fn proxy_client_with_grants(
    urls: &[&str],
    registry: &OutboundRegistry,
) -> (http_client::Client, rpc::outbound::CellEffects) {
    let proxy = EpochGuardedHttpProxy::new(grants_for(urls), EpochGuard::fixed(Epoch::zero()))
        .with_outbound_registry(registry.clone());
    let owner = registry.register().unwrap();
    let client: http_client::Client = capnp_rpc::new_client(proxy);
    let (a, b) = tokio::io::duplex(64 * 1024);
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let server = VatNetwork::new(
        ar.compat(),
        aw.compat_write(),
        Side::Server,
        Default::default(),
    );
    let guest = VatNetwork::new(
        br.compat(),
        bw.compat_write(),
        Side::Client,
        Default::default(),
    );
    tokio::task::spawn_local(RpcSystem::new(
        with_origin(Box::new(server), owner.origin()),
        Some(client.client),
    ));
    let mut rpc = RpcSystem::new(Box::new(guest), None);
    let bootstrap = rpc.bootstrap(Side::Server);
    tokio::task::spawn_local(rpc);
    (bootstrap, owner)
}

fn proxy_client(
    url: &str,
    registry: &OutboundRegistry,
) -> (http_client::Client, rpc::outbound::CellEffects) {
    proxy_client_with_grants(&[url], registry)
}

async fn fetch_bounded(client: &http_client::Client, url: &str) -> capnp::Result<(u16, Vec<u8>)> {
    let mut request = client.get_request();
    request.get().set_url(url);
    request.get().init_headers(0);
    let response = request.send().promise.await?;
    let result = response.get()?;
    let status = result.get_status();
    let body = result.get_body()?;
    let mut bytes = Vec::new();
    loop {
        let mut read = body.read_request();
        read.get().set_max_bytes(TOTAL_LIMIT as u32);
        let chunk = read.send().promise.await?.get()?.get_data()?.to_vec();
        if chunk.is_empty() {
            break;
        }
        if bytes.len() + chunk.len() > TOTAL_LIMIT {
            let _ = body.close_request().send().promise.await;
            return Err(capnp::Error::failed(format!(
                "response exceeds {TOTAL_LIMIT} bytes"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    let _ = body.close_request().send().promise.await;
    Ok((status, bytes))
}

fn extract(html: &[u8]) -> Vec<String> {
    let text = std::str::from_utf8(html).unwrap();
    text.split("<a href='")
        .skip(1)
        .filter_map(|part| part.split_once('\'').map(|(href, _)| href.to_string()))
        .collect()
}

fn walk(mut fetch: impl FnMut(&str) -> Option<Vec<(u16, String)>>) -> (usize, usize, Vec<String>) {
    let mut seen = HashSet::from(["/".to_string()]);
    let mut waiting = VecDeque::from(["/".to_string()]);
    let mut successful = 0;
    let mut total = 0;
    let mut missing = Vec::new();
    while let Some(path) = waiting.pop_front() {
        successful += 1;
        let Some(links) = fetch(&path) else {
            break;
        };
        for (status, next) in links {
            total += 1;
            if status == 200 {
                if seen.insert(next.clone()) {
                    waiting.push_back(next);
                }
            } else {
                missing.push(next);
            }
        }
    }
    (successful, total, missing)
}

async fn registry(total: usize) -> OutboundRegistry {
    OutboundRegistry::new(EffectLimits {
        max_owners: 4,
        max_effects_per_cell: total,
        max_total_effects: total,
    })
}

#[tokio::test(flavor = "current_thread")]
async fn fixture_bodies_and_links_match_canonical_pages() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_reference(
        listener,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ));
    let base = format!("http://{addr}");
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = registry(8).await;
            let (client, owner) = proxy_client(&base, &registry);
            for path in ["/", "/about", "/docs", "/contact", "/missing"] {
                let (status, body) = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    fetch_bounded(&client, &format!("{base}{path}")),
                )
                .await
                .unwrap()
                .unwrap();
                let (expected, expected_status) = response(path);
                assert_eq!(status, expected_status, "{path}");
                assert_eq!(body, expected, "{path}");
            }
            owner.close();
        })
        .await;
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn bounded_reader_accepts_limit_and_rejects_one_extra_byte() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_reference(
        listener,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ));
    let base = format!("http://{addr}");
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = registry(2).await;
            let (client, owner) = proxy_client(&base, &registry);
            let (status, body) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                fetch_bounded(&client, &format!("{base}/at-limit")),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(status, 200);
            assert_eq!(body.len(), TOTAL_LIMIT);

            let error = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                fetch_bounded(&client, &format!("{base}/over-limit")),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(error
                .to_string()
                .contains(&format!("exceeds {TOTAL_LIMIT} bytes")));
            owner.close();
        })
        .await;
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn chunked_oversize_response_closes_before_final_chunk() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let closed = std::sync::Arc::new(tokio::sync::Notify::new());
    let server = tokio::spawn(serve_reference(listener, std::sync::Arc::clone(&closed)));
    let base = format!("http://{addr}");
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = registry(1).await;
            let (client, owner) = proxy_client(&base, &registry);
            let error = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                fetch_bounded(&client, &format!("{base}/chunked-over-limit")),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(error
                .to_string()
                .contains(&format!("exceeds {TOTAL_LIMIT} bytes")));
            closed.notify_one();
            owner.close();
        })
        .await;
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn disallowed_destination_is_denied() {
    let allowed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let allowed_addr = allowed.local_addr().unwrap();
    let allowed_server = tokio::spawn(serve_reference(
        allowed,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ));
    let denied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let denied_addr = denied.local_addr().unwrap();
    let denied_server = tokio::spawn(serve_reference(
        denied,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ));
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = registry(2).await;
            let (client, owner) = proxy_client(&format!("http://{allowed_addr}"), &registry);
            let error = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                fetch_bounded(&client, &format!("http://{denied_addr}/")),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(error.to_string().contains("not in allowlist"), "{error}");
            owner.close();
        })
        .await;
    allowed_server.abort();
    denied_server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn transport_failure_is_distinguishable_from_http_error() {
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unused_addr = unused.local_addr().unwrap();
    drop(unused);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_reference(
        listener,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ));
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = registry(2).await;
            let unused_url = format!("http://{unused_addr}/");
            let server_url = format!("http://{addr}/");
            let (client, owner) = proxy_client_with_grants(&[&unused_url, &server_url], &registry);
            let transport = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                fetch_bounded(&client, &unused_url),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(
                transport.to_string().contains("HTTP request failed"),
                "{transport}"
            );
            let (status, body) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                fetch_bounded(&client, &format!("{server_url}missing")),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(status, 404);
            assert_eq!(body, MISSING);
            owner.close();
        })
        .await;
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn traversal_counts_eight_links_and_upgrade_counts_nine() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_reference(
        listener,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ));
    let base = format!("http://{addr}");
    tokio::task::LocalSet::new()
        .run_until(async {
            let registry = registry(16).await;
            let (client, owner) = proxy_client(&base, &registry);
            let mut cache = std::collections::HashMap::new();
            for path in ["/", "/about", "/docs", "/contact", "/missing"] {
                let (status, body) = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    fetch_bounded(&client, &format!("{base}{path}")),
                )
                .await
                .unwrap()
                .unwrap();
                cache.insert(path, (status, body));
            }
            let baseline = walk(|path| {
                cache.get(path).map(|(_, body)| {
                    extract(body)
                        .into_iter()
                        .map(|next| {
                            let status =
                                cache.get(next.as_str()).map_or(404, |(status, _)| *status);
                            (status, next)
                        })
                        .collect()
                })
            });
            assert_eq!(baseline.0, 4);
            assert_eq!(baseline.1, 8);
            assert!(baseline.2.is_empty());

            let mut upgraded = cache.clone();
            let (_docs_status, docs_body) = upgraded.get_mut("/docs").unwrap();
            let mut docs = std::str::from_utf8(docs_body).unwrap().to_string();
            docs.push_str("<a href='/missing'>Missing</a>");
            *docs_body = docs.into_bytes();
            let upgrade = walk(|path| {
                upgraded.get(path).map(|(_, body)| {
                    extract(body)
                        .into_iter()
                        .map(|next| {
                            let status = upgraded
                                .get(next.as_str())
                                .map_or(404, |(status, _)| *status);
                            (status, next)
                        })
                        .collect()
                })
            });
            assert_eq!(upgrade.0, 4);
            assert_eq!(upgrade.1, 9);
            assert_eq!(upgrade.2, vec!["/missing".to_string()]);
            owner.close();
        })
        .await;
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn deterministic_replay_matches_first_run() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_reference(
        listener,
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ));
    let base = format!("http://{addr}");
    tokio::task::LocalSet::new()
        .run_until(async {
            async fn crawl(base: String) -> (usize, usize, Vec<String>) {
                let registry = registry(16).await;
                let (client, owner) = proxy_client(&base, &registry);
                let mut cache = std::collections::HashMap::new();
                for path in ["/", "/about", "/docs", "/contact", "/missing"] {
                    let (status, body) = fetch_bounded(&client, &format!("{base}{path}"))
                        .await
                        .unwrap();
                    cache.insert(path, (status, body));
                }
                let result = walk(|path| {
                    cache.get(path).map(|(_, body)| {
                        extract(body)
                            .into_iter()
                            .map(|next| {
                                let status =
                                    cache.get(next.as_str()).map_or(404, |(status, _)| *status);
                                (status, next)
                            })
                            .collect()
                    })
                });
                owner.close();
                result
            }
            let first = crawl(base.clone()).await;
            let second = crawl(base).await;
            assert_eq!(first, second);
            assert_eq!(first, (4, 8, Vec::new()));
        })
        .await;
    server.abort();
}
