//! Reproduce local close followed by readiness, without timing sleeps.
use super::*;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::task::{Context, Waker};
use std::{future::Future, pin::Pin};
use system_capnp::byte_stream::Client;

fn pending<F: Future + Unpin>(future: &mut F) {
    let mut cx = Context::from_waker(Waker::noop());
    assert!(Pin::new(future).poll(&mut cx).is_pending());
}

fn read(client: &Client) -> impl Future<Output = Vec<u8>> + Unpin {
    let mut req = client.read_request();
    req.get().set_max_bytes(1);
    let response = req.send().promise;
    Box::pin(async move {
        response
            .await
            .unwrap()
            .get()
            .unwrap()
            .get_data()
            .unwrap()
            .to_vec()
    })
}

fn write(client: &Client, data: &[u8]) -> impl Future<Output = bool> + Unpin {
    let mut req = client.write_request();
    req.get().set_data(data);
    let response = req.send().promise;
    Box::pin(async move { response.await.is_ok() })
}

async fn close_twice(client: &Client) {
    for _ in 0..2 {
        client.close_request().send().promise.await.unwrap();
    }
}

fn run(test: impl Future<Output = ()>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async {
        tokio::time::timeout(std::time::Duration::from_secs(3), test)
            .await
            .unwrap();
    });
}

#[test]
fn close_beats_late_readability_and_queued_read() {
    run(async {
        let (a, mut peer) = UnixStream::pair().unwrap();
        let server = ByteStreamImpl::new(AsyncPipe::new(a.into()).unwrap(), StreamMode::ReadOnly);
        let state = server.state.clone();
        let client: Client = capnp_rpc::new_client(server);
        let mut first = read(&client);
        let mut second = read(&client);
        pending(&mut first);
        assert!(state.read_gate.try_lock().is_err());
        pending(&mut second);
        close_twice(&client).await;
        peer.write_all(b"X").unwrap();
        tokio::task::yield_now().await;
        assert!(first.await.is_empty());
        assert!(second.await.is_empty());
        assert!(read(&client).await.is_empty());
    });
}

#[test]
fn close_beats_late_writability_and_queued_writes() {
    run(async {
        let (mut a, mut peer) = UnixStream::pair().unwrap();
        a.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut filled = 0;
        loop {
            match a.write(&[0; 8192]) {
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                other => panic!("fill failed: {other:?}"),
            }
        }
        let server = ByteStreamImpl::new(AsyncPipe::new(a.into()).unwrap(), StreamMode::WriteOnly);
        let state = server.state.clone();
        let client: Client = capnp_rpc::new_client(server);
        let mut first = write(&client, b"Y");
        let mut second = write(&client, b"Z");
        let mut empty = write(&client, b"");
        pending(&mut first);
        assert!(state.write_gate.try_lock().is_err());
        pending(&mut second);
        pending(&mut empty);
        close_twice(&client).await;
        peer.read_exact(&mut vec![0; filled]).unwrap();
        tokio::task::yield_now().await;
        assert!(!first.await);
        assert!(!second.await);
        assert!(!empty.await);
        assert!(!write(&client, b"").await);
        assert!(!write(&client, b"W").await);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    });
}

#[test]
fn queued_reads_preserve_order_while_stdin_progresses() {
    run(async {
        let (output, mut send) = UnixStream::pair().unwrap();
        let (input, mut receive) = UnixStream::pair().unwrap();
        let stdout: Client = capnp_rpc::new_client(ByteStreamImpl::new(
            AsyncPipe::new(output.into()).unwrap(),
            StreamMode::ReadOnly,
        ));
        let stdin: Client = capnp_rpc::new_client(ByteStreamImpl::new(
            AsyncPipe::new(input.into()).unwrap(),
            StreamMode::WriteOnly,
        ));
        let mut first = read(&stdout);
        let mut second = read(&stdout);
        pending(&mut first);
        pending(&mut second);
        assert!(write(&stdin, b"").await);
        assert!(write(&stdin, b"X").await);
        receive.set_nonblocking(true).unwrap();
        let mut byte = [0];
        receive.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"X");
        send.write_all(b"AB").unwrap();
        let (a, b) = tokio::join!(first, second);
        assert_eq!(a, b"A");
        assert_eq!(b, b"B");
    });
}
