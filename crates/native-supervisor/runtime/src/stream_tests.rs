//! Reproduce local close followed by readiness, without timing sleeps.
use super::*;
use crate::managed::{rpc_system, ManagedRpc};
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
    run_for(3, test);
}

fn run_for(seconds: u64, test: impl Future<Output = ()>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async {
        tokio::time::timeout(std::time::Duration::from_secs(seconds), test)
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

/// Exercise the real two-party transport. A canceled call need not deliver
/// a response to the application. Check the operation and endpoint owners.
#[test]
fn fresh_connections_release_pending_and_completed_io() {
    run(async {
        for _ in 0..4 {
            for mode in [StreamMode::ReadOnly, StreamMode::WriteOnly] {
                for cancel in [true, false] {
                    stream_transaction(mode, cancel).await;
                }
            }
        }
    });
}

async fn stream_transaction(mode: StreamMode, cancel: bool) {
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork, RpcSystem};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    let (a, _peer) = UnixStream::pair().unwrap();
    // Fill the output socket before dispatch so the write cannot complete.
    if mode == StreamMode::WriteOnly {
        a.set_nonblocking(true).unwrap();
        let mut writer = &a;
        loop {
            match writer.write(&[0; 8192]) {
                Ok(n) if n > 0 => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                other => panic!("fill failed: {other:?}"),
            }
        }
    }
    let stream = ByteStreamImpl::new(AsyncPipe::new(a.into()).unwrap(), mode);
    let state = Rc::downgrade(&stream.state);
    let pipe = Rc::downgrade(stream.state.pipe.borrow().as_ref().unwrap());
    let bootstrap: Client = capnp_rpc::new_client(stream);
    let (host, backend) = tokio::net::UnixStream::pair().unwrap();
    let network = |socket: tokio::net::UnixStream, side| {
        let (r, w) = socket.into_split();
        VatNetwork::new(r.compat(), w.compat_write(), side, Default::default())
    };
    let server = RpcSystem::new(
        Box::new(network(backend, Side::Server)),
        Some(bootstrap.client),
    );
    let mut rpc = RpcSystem::new(Box::new(network(host, Side::Client)), None);
    let client: Client = rpc.bootstrap(Side::Server);
    let disconnect = rpc.get_disconnector();
    let serving = tokio::task::spawn_local(server);
    let driving = tokio::task::spawn_local(rpc);

    let operation = async {
        if mode == StreamMode::ReadOnly {
            assert!(read(&client).await.is_empty());
        } else {
            assert!(!write(&client, &vec![7; 512 * 1024]).await);
        }
    };
    let mut operation = Box::pin(operation);
    // The operation holds its gate and a second reference only after it
    // starts polling the actual pipe. Neither check retains the pipe.
    tokio::select! {
        _ = &mut operation => panic!("operation completed before close"),
        _ = async { while pipe.strong_count() < 2 { tokio::task::yield_now().await; } } => {}
    }
    if cancel {
        drop(operation);
        // Keep the endpoint open. Only a dropped operation can release its
        // reference here. A timeout is a failure, never a success criterion.
        while pipe.strong_count() != 1 {
            tokio::task::yield_now().await;
        }
        let owner = state.upgrade().unwrap();
        assert!(owner.read_gate.try_lock().is_ok());
        assert!(owner.write_gate.try_lock().is_ok());
        drop(owner);
        close_twice(&client).await;
    } else {
        close_twice(&client).await;
        operation.await;
    }
    assert!(pipe.upgrade().is_none());
    drop(client);
    disconnect.await.unwrap();
    driving.await.unwrap().unwrap();
    serving.await.unwrap().unwrap();
    assert!(state.upgrade().is_none());
    eprintln!("retired {mode:?} cancel={cancel}");
}

/// Repeated cancellation on one live connection must release each pending
/// operation and its endpoint ownership without closing the connection.
#[test]
fn repeated_abandonment_on_one_live_connection_releases_operations() {
    run_for(15, async {
        for mode in [StreamMode::ReadOnly, StreamMode::WriteOnly] {
            repeated_abandonment(mode).await;
        }
    });
}

async fn repeated_abandonment(mode: StreamMode) {
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    const ROUNDS: usize = 16;
    let (a, _peer) = UnixStream::pair().unwrap();
    if mode == StreamMode::WriteOnly {
        a.set_nonblocking(true).unwrap();
        let mut writer = &a;
        loop {
            match writer.write(&[0; 8192]) {
                Ok(n) if n > 0 => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                other => panic!("fill failed: {other:?}"),
            }
        }
    }
    let server = ByteStreamImpl::new(AsyncPipe::new(a.into()).unwrap(), mode);
    let state = server.state.clone();
    let pipe = Rc::downgrade(state.pipe.borrow().as_ref().unwrap());
    let bootstrap: Client = capnp_rpc::new_client(server);
    let (host, backend) = tokio::net::UnixStream::pair().unwrap();
    let network = |socket: tokio::net::UnixStream, side| {
        let (r, w) = socket.into_split();
        VatNetwork::new(r.compat(), w.compat_write(), side, Default::default())
    };
    let server_rpc = rpc_system(
        Box::new(network(backend, Side::Server)),
        Some(bootstrap.client),
    );
    let mut server_owner = ManagedRpc::spawn(server_rpc);
    let mut client_rpc = rpc_system(Box::new(network(host, Side::Client)), None);
    let client: Client = client_rpc.bootstrap(Side::Server);
    let mut client_owner = ManagedRpc::spawn(client_rpc);

    for _ in 0..ROUNDS {
        let mut operation: Pin<Box<dyn Future<Output = bool> + '_>> =
            if mode == StreamMode::ReadOnly {
                let mut req = client.read_request();
                req.get().set_max_bytes(1);
                let response = req.send().promise;
                Box::pin(async move { response.await.is_ok() })
            } else {
                let mut req = client.write_request();
                req.get().set_data(&vec![7; 512 * 1024]);
                let response = req.send().promise;
                Box::pin(async move { response.await.is_ok() })
            };
        tokio::select! {
            _ = &mut operation => panic!("operation completed before abandonment"),
            _ = async { while pipe.strong_count() < 2 { tokio::task::yield_now().await; } } => {}
        }
        drop(operation);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while pipe.strong_count() != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("abandoned operation retained the pipe");
        assert!(state.read_gate.try_lock().is_ok());
        assert!(state.write_gate.try_lock().is_ok());
        assert!(!state.closed.is_cancelled());
    }
    close_twice(&client).await;
    assert!(pipe.upgrade().is_none());
    drop(client);
    let joined = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client_owner.shutdown_and_join(),
    )
    .await
    .expect("client join timeout");
    joined.expect("client task").expect("client rpc");
    let joined = tokio::time::timeout(std::time::Duration::from_secs(3), &mut server_owner)
        .await
        .expect("server observe timeout");
    joined.expect("server task").expect("server rpc");
    assert!(state.closed.is_cancelled());
    drop(state);
    assert!(pipe.upgrade().is_none());
}

#[test]
fn managed_shutdown_and_peer_loss_release_pending_io_and_exports() {
    run_for(12, async {
        for mode in [StreamMode::ReadOnly, StreamMode::WriteOnly] {
            managed_transaction(mode, true).await;
            managed_transaction(mode, false).await;
        }
    });
}

async fn managed_transaction(mode: StreamMode, server_shutdown: bool) {
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    let (a, _peer) = UnixStream::pair().unwrap();
    if mode == StreamMode::WriteOnly {
        a.set_nonblocking(true).unwrap();
        let mut writer = &a;
        loop {
            match writer.write(&[0; 8192]) {
                Ok(n) if n > 0 => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                other => panic!("fill failed: {other:?}"),
            }
        }
    }
    let server = ByteStreamImpl::new(AsyncPipe::new(a.into()).unwrap(), mode);
    let state = server.state.clone();
    let pipe = Rc::downgrade(state.pipe.borrow().as_ref().unwrap());
    let bootstrap: Client = capnp_rpc::new_client(server);
    let (host, backend) = tokio::net::UnixStream::pair().unwrap();
    let network = |socket: tokio::net::UnixStream, side| {
        let (r, w) = socket.into_split();
        VatNetwork::new(r.compat(), w.compat_write(), side, Default::default())
    };
    let server_rpc = rpc_system(
        Box::new(network(backend, Side::Server)),
        Some(bootstrap.client),
    );
    let mut server_owner = ManagedRpc::spawn(server_rpc);
    let mut client_rpc = rpc_system(Box::new(network(host, Side::Client)), None);
    let client: Client = client_rpc.bootstrap(Side::Server);
    let mut client_owner = ManagedRpc::spawn(client_rpc);

    let mut operation: Pin<Box<dyn Future<Output = bool> + '_>> = if mode == StreamMode::ReadOnly {
        let mut req = client.read_request();
        req.get().set_max_bytes(1);
        let response = req.send().promise;
        Box::pin(async move { response.await.is_ok() })
    } else {
        let mut req = client.write_request();
        req.get().set_data(&vec![7; 512 * 1024]);
        let response = req.send().promise;
        Box::pin(async move { response.await.is_ok() })
    };
    tokio::select! {
        _ = &mut operation => panic!("operation completed before teardown"),
        _ = async { while pipe.strong_count() < 2 { tokio::task::yield_now().await; } } => {}
    }
    if server_shutdown {
        let joined = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            server_owner.shutdown_and_join(),
        )
        .await
        .expect("server join timeout");
        joined.expect("server task").expect("server rpc");
    } else {
        let joined = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            client_owner.shutdown_and_join(),
        )
        .await
        .expect("client join timeout");
        joined.expect("client task").expect("client rpc");
        let joined = tokio::time::timeout(std::time::Duration::from_secs(3), &mut server_owner)
            .await
            .expect("server observe timeout");
        joined.expect("server task").expect("server rpc");
    }
    let completed = tokio::time::timeout(std::time::Duration::from_secs(3), operation)
        .await
        .expect("pending operation survived teardown");
    assert!(!completed, "pending operation succeeded after teardown");
    assert!(state.closed.is_cancelled());
    assert!(state.read_gate.try_lock().is_ok());
    assert!(state.write_gate.try_lock().is_ok());
    assert_eq!(
        pipe.strong_count(),
        1,
        "pending operation retained the pipe"
    );
    drop(state);
    assert!(pipe.upgrade().is_none(), "pipe survived export release");
    if server_shutdown {
        drop(client_owner);
    } else {
        drop(server_owner);
    }
}
