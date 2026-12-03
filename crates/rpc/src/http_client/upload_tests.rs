use super::stream_tests::{guest, registry};
use authority::http_capnp::{http_client, request_body};
use capnp::capability::Promise;
use capnp_rpc::pry;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{self, AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::oneshot;
use tokio::task::LocalSet;
use tokio::time::timeout;

const CHUNK: usize = 64 * 1024;
const LIMIT: usize = 16 * 1024 * 1024;

struct Source<F>(F);

#[allow(refining_impl_trait)]
impl<F: Fn(usize) -> Promise<Vec<u8>, capnp::Error> + 'static> request_body::Server for Source<F> {
    fn read(
        self: Rc<Self>,
        params: request_body::ReadParams,
        mut results: request_body::ReadResults,
    ) -> Promise<(), capnp::Error> {
        let max = pry!(params.get()).get_max_bytes() as usize;
        assert!((1..=CHUNK).contains(&max));
        let next = (self.0)(max);
        Promise::from_future(async move {
            results.get().set_data(&next.await?);
            Ok(())
        })
    }
}

pub(super) fn once(bytes: &'static [u8]) -> request_body::Client {
    let remaining = Cell::new(bytes);
    capnp_rpc::new_client(Source(move |max| {
        let rest = remaining.get();
        let (chunk, tail) = rest.split_at(usize::min(max, rest.len()));
        remaining.set(tail);
        Promise::ok(chunk.to_vec())
    }))
}

pub(super) async fn read_chunk(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<Option<Vec<u8>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let size = usize::from_str_radix(line.trim_end(), 16).unwrap();
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).await?;
    let mut crlf = [0u8; 2];
    reader.read_exact(&mut crlf).await?;
    assert_eq!(&crlf, b"\r\n");
    Ok((size > 0).then_some(bytes))
}

async fn read_head(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<()> {
    let mut line = String::new();
    loop {
        if reader.read_line(&mut line).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line == "\r\n" {
            return Ok(());
        }
        line.clear();
    }
}

async fn post(
    client: &http_client::Client,
    url: &str,
    body: request_body::Client,
) -> capnp::Result<u16> {
    let mut post = client.post_request();
    post.get().set_url(url);
    post.get().set_body(body);
    let response = post.send().promise.await?;
    let response = response.get()?;
    response.get_body()?.close_request().send().promise.await?;
    Ok(response.get_status())
}

#[tokio::test]
async fn paused_peer_backpressures_upload_then_receives_exact_limit() {
    LocalSet::new()
        .run_until(async {
            let socket = TcpSocket::new_v4().unwrap();
            socket.set_recv_buffer_size(64 * 1024).unwrap();
            socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let listener = socket.listen(1).unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let (client, _owner) = guest(&limits, &[&url]);
            let (started_tx, started_rx) = oneshot::channel();
            let (release, gate) = oneshot::channel();
            let peer = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                read_head(&mut reader).await.unwrap();
                let mut count = read_chunk(&mut reader).await.unwrap().unwrap().len();
                started_tx.send(()).unwrap();
                gate.await.unwrap();
                while let Some(bytes) = read_chunk(&mut reader).await.unwrap() {
                    count += bytes.len();
                }
                assert_eq!(count, LIMIT);
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .unwrap();
            });
            let limits = registry(1);
            let produced = Rc::new(Cell::new(0));
            let observed = produced.clone();
            let source = capnp_rpc::new_client(Source(move |max| {
                let count = usize::min(max, LIMIT - produced.get());
                produced.set(produced.get() + count);
                Promise::ok(vec![b'x'; count])
            }));
            let upload = tokio::task::spawn_local(async move { post(&client, &url, source).await });
            started_rx.await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                observed.get() < LIMIT / 2,
                "paused peer allowed guest to produce {} bytes",
                observed.get()
            );
            assert_eq!(limits.total_active(), 1);
            release.send(()).unwrap();
            assert_eq!(upload.await.unwrap().unwrap(), 200);
            peer.await.unwrap();
            assert_eq!(limits.total_active(), 0);
        })
        .await;
}

#[tokio::test]
async fn oversized_chunk_and_extra_byte_reject_post_and_release_capacity() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            for oversized_chunk in [true, false] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}/", listener.local_addr().unwrap());
                let (client, _owner) = guest(&limits, &[&url]);
                let peer = tokio::spawn(async move {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(socket);
                    let mut total = 0;
                    if read_head(&mut reader).await.is_ok() {
                        while let Ok(chunk) = read_chunk(&mut reader).await {
                            total += chunk.expect("failed upload sent a clean EOF").len();
                        }
                    }
                    total
                });
                let remaining = Cell::new(LIMIT + 1);
                let source = capnp_rpc::new_client(Source(move |max: usize| {
                    let count = if oversized_chunk {
                        max + 1
                    } else {
                        max.min(remaining.get())
                    };
                    remaining.set(remaining.get().saturating_sub(count));
                    Promise::ok(vec![1; count])
                }));
                let error = post(&client, &url, source).await.unwrap_err();
                let expected = if oversized_chunk {
                    "exceeded maxBytes"
                } else {
                    "exceeds byte limit"
                };
                assert!(error.to_string().contains(expected), "{error}");
                let sent = timeout(Duration::from_secs(2), peer)
                    .await
                    .unwrap()
                    .unwrap();
                if oversized_chunk {
                    assert_eq!(sent, 0);
                } else {
                    assert!(sent > 0 && sent <= LIMIT);
                }
                assert_eq!(limits.total_active(), 0);
            }
        })
        .await;
}

fn stalled_after_prefix() -> (
    request_body::Client,
    oneshot::Receiver<()>,
    oneshot::Receiver<()>,
) {
    let (stalled_tx, stalled_rx) = oneshot::channel();
    let (drop_tx, drop_rx) = oneshot::channel::<()>();
    let stalled = Cell::new(Some((stalled_tx, drop_tx)));
    let first = Cell::new(true);
    let source = capnp_rpc::new_client(Source(move |_| {
        if first.replace(false) {
            return Promise::ok(b"prefix".to_vec());
        }
        let (started, drop_tx) = stalled.take().unwrap();
        started.send(()).unwrap();
        Promise::from_future(async move {
            let _until_cancelled = drop_tx;
            std::future::pending().await
        })
    }));
    (source, stalled_rx, drop_rx)
}

enum Stop {
    Timeout,
    CellExit,
    CancelPost,
}

#[tokio::test]
async fn stalled_read_ends_on_deadline_cell_exit_and_post_cancellation() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            for stop in [Stop::Timeout, Stop::CellExit, Stop::CancelPost] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}/", listener.local_addr().unwrap());
                let (client, owner) = guest(&limits, &[&url]);
                let (prefix_tx, prefix_rx) = oneshot::channel();
                let peer = tokio::spawn(async move {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(socket);
                    read_head(&mut reader).await.unwrap();
                    assert_eq!(read_chunk(&mut reader).await.unwrap().unwrap(), b"prefix");
                    prefix_tx.send(()).unwrap();
                    assert!(
                        read_chunk(&mut reader).await.is_err(),
                        "cancelled upload sent a clean EOF"
                    );
                });
                let (source, stalled_rx, drop_rx) = stalled_after_prefix();
                let mut upload = Box::pin(post(&client, &url, source));
                tokio::select! {
                    _ = async { prefix_rx.await.unwrap(); stalled_rx.await.unwrap(); } => {}
                    result = &mut upload => panic!("upload ended before cancellation: {result:?}"),
                }
                assert_eq!(limits.total_active(), 1);
                match stop {
                    Stop::Timeout => {
                        let error = timeout(Duration::from_secs(7), upload)
                            .await
                            .unwrap()
                            .unwrap_err();
                        assert!(error.to_string().contains("timed out"), "{error}");
                    }
                    Stop::CellExit => {
                        owner.close();
                        assert!(upload.await.is_err());
                    }
                    Stop::CancelPost => drop(upload),
                }
                timeout(Duration::from_secs(2), peer)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(timeout(Duration::from_secs(2), drop_rx)
                    .await
                    .unwrap()
                    .is_err());
                assert_eq!(limits.total_active(), 0);
            }
        })
        .await;
}

#[tokio::test]
async fn replay_redirect_returns_original_status_without_contacting_target() {
    LocalSet::new().run_until(async {
        let limits = registry(1);
        for status in [307, 308] {
            let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let target_url = format!("http://{}/", target.local_addr().unwrap());
            let (client, _owner) = guest(&limits, &[&url, &target_url]);
            let response = format!("HTTP/1.1 {status} Redirect\r\nLocation: {target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let peer = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                read_head(&mut reader).await.unwrap();
                let mut body = Vec::new();
                while let Some(chunk) = read_chunk(&mut reader).await.unwrap() { body.extend(chunk); }
                assert_eq!(body, b"only once");
                reader.get_mut().write_all(response.as_bytes()).await.unwrap();
            });
            tokio::select! {
                result = post(&client, &url, once(b"only once")) => assert_eq!(result.unwrap(), status),
                _ = target.accept() => panic!("proxy contacted replay target"),
            }
            peer.await.unwrap();
            assert_eq!(limits.total_active(), 0);
        }
    }).await;
}

#[tokio::test]
async fn guest_framing_headers_reject_post_before_reading_source() {
    LocalSet::new()
        .run_until(async {
            let limits = registry(1);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let (client, _owner) = guest(&limits, &[&url]);
            for (name, value) in [("Content-LENGTH", "0"), ("Transfer-EncoDing", "chunked")] {
                let mut post = client.post_request();
                post.get().set_url(&url);
                post.get().set_body(capnp_rpc::new_client(Source(|_| {
                    panic!("read source with invalid framing")
                })));
                let mut header = post.get().init_headers(1).get(0);
                header.set_name(name);
                header.set_value(value);
                tokio::select! {
                    result = post.send().promise => {
                        let error = result.err().expect("accepted guest framing header");
                        assert!(error.to_string().contains("framing"), "{error}");
                    }
                    _ = listener.accept() => panic!("connected with invalid framing"),
                }
                assert_eq!(limits.total_active(), 0);
            }
        })
        .await;
}

#[tokio::test]
async fn early_success_fails_incomplete_upload_but_early_rejection_returns_status() {
    LocalSet::new().run_until(async {
        let limits = registry(1);
        for status in [200, 413] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let (client, _owner) = guest(&limits, &[&url]);
            let (source, stalled, released) = stalled_after_prefix();
            let peer = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                read_head(&mut reader).await.unwrap();
                assert_eq!(read_chunk(&mut reader).await.unwrap().unwrap(), b"prefix");
                stalled.await.unwrap();
                let head = format!("HTTP/1.1 {status} Early Response\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                reader.get_mut().write_all(head.as_bytes()).await.unwrap();
            });
            let result = timeout(Duration::from_secs(2), post(&client, &url, source)).await.unwrap();
            if status == 413 {
                assert_eq!(result.unwrap(), status);
            } else {
                let error = result.unwrap_err();
                assert!(error.to_string().contains("EOF"), "{error}");
            }
            peer.await.unwrap();
            assert!(timeout(Duration::from_secs(2), released).await.unwrap().is_err());
            assert_eq!(limits.total_active(), 0);
        }
    }).await;
}
