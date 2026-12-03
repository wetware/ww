use super::*;
use authority::http_capnp::{header, http_client, response_body};
use authority::Epoch;
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork, RpcSystem};
use std::time::Duration;
use tokio::io::{self, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, LocalSet};
use tokio::time::timeout;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::outbound::{with_origin, CellEffects, EffectLimits, OutboundRegistry};

pub(super) fn registry(max_total_effects: usize) -> OutboundRegistry {
    OutboundRegistry::new(EffectLimits {
        max_effects_per_cell: 1,
        max_total_effects,
        ..Default::default()
    })
}

pub(super) fn guest(
    registry: &OutboundRegistry,
    urls: &[&str],
) -> (http_client::Client, CellEffects) {
    let (_, receiver) = watch::channel(Epoch {
        seq: 1,
        head: vec![],
        root: None,
    });
    let proxy = EpochGuardedHttpProxy::new(
        fixture_grants(urls),
        EpochGuard {
            issued_seq: 1,
            receiver,
        },
    );
    proxy_client(proxy, registry)
}

pub(super) fn proxy_client(
    proxy: EpochGuardedHttpProxy,
    registry: &OutboundRegistry,
) -> (http_client::Client, CellEffects) {
    let proxy = proxy.with_outbound_registry(registry.clone());
    let owner = registry.register().unwrap();
    let proxy: http_client::Client = capnp_rpc::new_client(proxy);
    let (a, b) = io::duplex(64 * 1024);
    let (ar, aw) = io::split(a);
    let (br, bw) = io::split(b);
    let server = VatNetwork::new(
        ar.compat(),
        aw.compat_write(),
        Side::Server,
        Default::default(),
    );
    let client = VatNetwork::new(
        br.compat(),
        bw.compat_write(),
        Side::Client,
        Default::default(),
    );
    tokio::task::spawn_local(RpcSystem::new(
        with_origin(Box::new(server), owner.origin()),
        Some(proxy.client),
    ));
    let mut rpc = RpcSystem::new(Box::new(client), None);
    let cap = rpc.bootstrap(Side::Server);
    tokio::task::spawn_local(rpc);
    (cap, owner)
}

struct Gated {
    url: String,
    release: oneshot::Sender<()>,
    peer: JoinHandle<io::Result<()>>,
}

impl Gated {
    async fn start(post: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (release, gate) = oneshot::channel();
        let peer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            consume_request(&mut socket, post).await?;
            socket.write_all(b"HTTP/1.1 206 Partial Content\r\nX-Source: gated\r\nContent-Length: 6\r\nConnection: close\r\n\r\none").await?;
            let mut probe = [0];
            tokio::select! {
                result = gate => {
                    // Dropping the gate simulates a truncated upstream body.
                    if result.is_ok() { socket.write_all(b"two").await?; }
                }
                read = socket.read(&mut probe) => { assert_eq!(read?, 0); }
            }
            Ok(())
        });
        Self { url, release, peer }
    }
}

async fn consume_request(socket: &mut TcpStream, post: bool) -> io::Result<()> {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    assert_eq!(
        line,
        if post {
            "POST / HTTP/1.1\r\n"
        } else {
            "GET / HTTP/1.1\r\n"
        }
    );
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        assert!(n > 0);
        if line == "\r\n" {
            break;
        }
    }
    if post {
        let mut bytes = Vec::new();
        while let Some(chunk) = super::upload_tests::read_chunk(&mut reader).await? {
            bytes.extend(chunk);
        }
        assert_eq!(bytes, b"abc");
    }
    Ok(())
}

fn check_headers(status: u16, headers: capnp::struct_list::Reader<'_, header::Owned>) {
    assert_eq!(status, 206);
    assert!(headers
        .iter()
        .any(|h| h.get_name().unwrap() == "x-source" && h.get_value().unwrap() == "gated"));
}

async fn open(
    client: &http_client::Client,
    url: &str,
    post: bool,
) -> capnp::Result<response_body::Client> {
    if post {
        let mut request = client.post_request();
        request.get().set_url(url);
        request.get().set_body(super::upload_tests::once(b"abc"));
        let response = request.send().promise.await?;
        let result = response.get()?;
        check_headers(result.get_status(), result.get_headers()?);
        result.get_body()
    } else {
        let mut request = client.get_request();
        request.get().set_url(url);
        let response = request.send().promise.await?;
        let result = response.get()?;
        check_headers(result.get_status(), result.get_headers()?);
        result.get_body()
    }
}

async fn read(body: &response_body::Client, limit: u32) -> capnp::Result<Vec<u8>> {
    let mut request = body.read_request();
    request.get().set_max_bytes(limit);
    Ok(request.send().promise.await?.get()?.get_data()?.to_vec())
}

async fn read_prefix(body: &response_body::Client, count: usize) -> Vec<u8> {
    let mut prefix = Vec::new();
    while prefix.len() < count {
        let data = read(body, (count - prefix.len()) as u32).await.unwrap();
        assert!(!data.is_empty());
        prefix.extend(data);
    }
    prefix
}

#[tokio::test]
async fn guest_reads_get_and_post_before_upstream_releases_remainder() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            for post in [false, true] {
                let fixture = Gated::start(post).await;
                let (client, _owner) = guest(&limits, &[&fixture.url]);
                let body = timeout(Duration::from_secs(2), open(&client, &fixture.url, post))
                    .await
                    .unwrap()
                    .unwrap();
                // The producer cannot send the remainder until the guest sees all three bytes.
                let mut first = Vec::new();
                while first.len() < 3 {
                    let chunk = timeout(Duration::from_secs(2), read(&body, 2))
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(!chunk.is_empty() && chunk.len() <= 2);
                    first.extend(chunk);
                }
                assert_eq!(first, b"one");
                assert_eq!(limits.total_active(), 1);
                fixture.release.send(()).unwrap();
                let mut rest = Vec::new();
                loop {
                    let chunk = read(&body, 2).await.unwrap();
                    if chunk.is_empty() {
                        break;
                    }
                    assert!(chunk.len() <= 2);
                    rest.extend(chunk);
                }
                assert_eq!(rest, b"two");
                assert_eq!(limits.total_active(), 0);
                fixture.peer.await.unwrap().unwrap();
            }
        })
        .await;
}

async fn peer_closed(peer: JoinHandle<io::Result<()>>) {
    timeout(Duration::from_secs(2), peer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn closing_or_dropping_body_releases_upstream_and_both_limits() {
    LocalSet::new().run_until(async {
        let limits = registry(2);
        let first = Gated::start(false).await;
        let second = Gated::start(false).await;
        let third = Gated::start(false).await;
        let (a, _owner_a) = guest(&limits, &[&first.url, &third.url]);
        let (b, _owner_b) = guest(&limits, &[&second.url]);
        let (c, _owner_c) = guest(&limits, &[&second.url]);
        let x = open(&a, &first.url, false).await.unwrap();
        // One aggregate slot is free. The first Cell already owns its only slot.
        assert!(matches!(open(&a, &first.url, false).await, Err(e) if e.kind == capnp::ErrorKind::Overloaded));
        let y = open(&b, &second.url, false).await.unwrap();
        assert_eq!(limits.total_active(), 2);
        assert!(matches!(open(&c, &second.url, false).await, Err(e) if e.kind == capnp::ErrorKind::Overloaded));
        x.close_request().send().promise.await.unwrap();
        peer_closed(first.peer).await;
        assert_eq!(limits.total_active(), 1);
        let z = open(&a, &third.url, false).await.unwrap();
        drop(y);
        drop(z);
        peer_closed(second.peer).await;
        peer_closed(third.peer).await;
        assert_eq!(limits.total_active(), 0);
    }).await;
}

#[tokio::test]
async fn truncated_body_reports_read_error_and_releases_capacity() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            let fixture = Gated::start(false).await;
            let (client, _owner) = guest(&limits, &[&fixture.url]);
            let body = open(&client, &fixture.url, false).await.unwrap();
            assert_eq!(read_prefix(&body, 3).await, b"one");
            drop(fixture.release);
            fixture.peer.await.unwrap().unwrap();
            assert!(read(&body, 3).await.is_err());
            assert_eq!(limits.total_active(), 0);
        })
        .await;
}

#[tokio::test]
async fn idle_reader_deadline_releases_upstream_and_capacity() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            let fixture = Gated::start(false).await;
            let (client, _owner) = guest(&limits, &[&fixture.url]);
            let body = open(&client, &fixture.url, false).await.unwrap();
            assert_eq!(read_prefix(&body, 3).await, b"one");
            timeout(RESPONSE_TIMEOUT + Duration::from_secs(2), fixture.peer)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(limits.total_active(), 0);
            assert!(read(&body, 3).await.is_err());
        })
        .await;
}

#[tokio::test]
async fn cell_cancellation_interrupts_pending_read_and_releases_upstream() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            let fixture = Gated::start(false).await;
            let (client, owner) = guest(&limits, &[&fixture.url]);
            let body = open(&client, &fixture.url, false).await.unwrap();
            assert_eq!(read_prefix(&body, 3).await, b"one");
            let mut pending = Box::pin(read(&body, 3));
            assert!(futures::poll!(&mut pending).is_pending());
            owner.close();
            peer_closed(fixture.peer).await;
            assert!(pending.await.is_err());
            assert_eq!(limits.total_active(), 0);
        })
        .await;
}

// A small socket send buffer makes application read-ahead observable at the peer.
// Use chunked encoding so the byte limit must hold without a Content-Length.
#[tokio::test]
async fn paused_guest_backpressures_upstream_and_stream_enforces_byte_limit() {
    LocalSet::new().run_until(async {
        use super::response_body::{MAX_READ_BYTES, MAX_RESPONSE_BYTES};
        const FRAME: usize = 32 * 1024;
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_send_buffer_size(64 * 1024).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(1).unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (writing, started) = oneshot::channel();
        let (advanced, mut read_ahead) = oneshot::channel();
        let writer = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            socket.set_nodelay(true)?;
            consume_request(&mut socket, false).await?;
            socket.write_all(b"HTTP/1.1 206 Partial Content\r\nX-Source: gated\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await?;
            let frame = [b'.'; FRAME];
            let header = format!("{FRAME:x}\r\n");
            let mut advanced = Some(advanced);
            writing.send(()).unwrap();
            for offset in (0..=MAX_RESPONSE_BYTES).step_by(FRAME) {
                socket.write_all(header.as_bytes()).await?;
                socket.write_all(&frame).await?;
                socket.write_all(b"\r\n").await?;
                if offset == MAX_RESPONSE_BYTES / 2 {
                    advanced.take().unwrap().send(()).unwrap();
                }
            }
            socket.write_all(b"0\r\n\r\n").await
        });
        let limits = registry(1);
        let (client, _owner) = guest(&limits, &[&url]);
        let body = open(&client, &url, false).await.unwrap();
        started.await.unwrap();
        let first = read(&body, 1).await.unwrap();
        assert_eq!(first, b".");
        assert!(timeout(Duration::from_millis(200), &mut read_ahead).await.is_err(),
                "upstream sent half the response while the guest held the first byte");
        let mut received = 1;
        loop {
            match read(&body, u32::MAX).await {
                Ok(data) => {
                    assert!(!data.is_empty(), "expected an explicit limit error");
                    assert!(data.len() <= MAX_READ_BYTES);
                    received += data.len();
                    assert!(received <= MAX_RESPONSE_BYTES);
                }
                Err(error) => {
                    assert!(error.to_string().contains("exceeds byte limit"), "{error}");
                    break;
                }
            }
        }
        read_ahead.await.unwrap();
        assert!(received >= MAX_RESPONSE_BYTES / 2);
        assert_eq!(limits.total_active(), 0);
        // The proxy can close before the producer finishes writing its final marker.
        let _ = writer.await.unwrap();
    }).await;
}

#[tokio::test]
async fn cancelling_guest_read_releases_pending_upstream() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            let fixture = Gated::start(false).await;
            let (client, _owner) = guest(&limits, &[&fixture.url]);
            let body = open(&client, &fixture.url, false).await.unwrap();
            assert_eq!(read_prefix(&body, 3).await, b"one");
            let mut pending = Box::pin(read(&body, 3));
            assert!(futures::poll!(&mut pending).is_pending());
            // E-order and the overloaded reply establish that the Host started the first read.
            assert!(
                matches!(read(&body, 3).await, Err(e) if e.kind == capnp::ErrorKind::Overloaded)
            );
            drop(pending);
            peer_closed(fixture.peer).await;
            assert_eq!(limits.total_active(), 0);
            assert!(read(&body, 3).await.is_err());
        })
        .await;
}
