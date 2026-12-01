use std::sync::Arc;

use futures::io::{AsyncRead, AsyncWrite};
use tokio::io::{self, AsyncWriteExt};
use tokio::task::JoinHandle;
use tokio_util::compat::{FuturesAsyncReadCompatExt, FuturesAsyncWriteCompatExt};
use tokio_util::sync::CancellationToken;

use crate::{ByteStreamImpl, ByteStreamState, StreamMode};

/// One established stream retains one Cell admission until its local transport
/// is closed and the two tasks holding the native halves have been joined.
pub(crate) struct RawStreamPumps {
    state: Arc<ByteStreamState>,
    inbound: JoinHandle<()>,
    outbound: JoinHandle<()>,
}

impl RawStreamPumps {
    pub(crate) async fn join(mut self, owner_closed: CancellationToken) -> bool {
        let shutdown = crate::local_tasks::shutdown_token();
        let state = &self.state;
        let close = async {
            tokio::select! {
                _ = owner_closed.cancelled() => state.close(),
                _ = shutdown.cancelled() => state.close(),
                _ = state.closed.cancelled() => {},
            }
        };
        let ((), inbound, outbound) = tokio::join!(
            close,
            Self::join_pump(state, &mut self.inbound),
            Self::join_pump(state, &mut self.outbound),
        );
        inbound && outbound
    }

    async fn join_pump(state: &ByteStreamState, task: &mut JoinHandle<()>) -> bool {
        match task.await {
            Ok(()) => true,
            Err(error) if error.is_cancelled() && state.closed.is_cancelled() => true,
            Err(error) => {
                tracing::warn!(%error, "outbound stream pump failed");
                state.close();
                false
            }
        }
    }
}

impl Drop for RawStreamPumps {
    fn drop(&mut self) {
        // Worker loss cannot certify cleanup. Still revoke a retained export
        // and request destruction of both native halves.
        self.state.close();
    }
}

const DIAL_BUFFER_BYTES: usize = 64 * 1024;

pub(crate) fn dialed_byte_stream<R, W>(
    stream_read: R,
    stream_write: W,
) -> (ByteStreamImpl, RawStreamPumps)
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
    let (host_side, guest_side) = io::duplex(DIAL_BUFFER_BYTES);
    let (mut host_read, mut host_write) = io::split(host_side);

    let inbound = tokio::task::spawn_local(async move {
        match io::copy(&mut stream_read.compat(), &mut host_write).await {
            Ok(_) => {
                if let Err(error) = host_write.shutdown().await {
                    tracing::debug!("stream→host shutdown error: {error}");
                }
            }
            Err(error) => tracing::debug!("stream→host pump error: {error}"),
        }
    });

    let outbound = tokio::task::spawn_local(async move {
        let mut compat_write = stream_write.compat_write();
        if let Err(error) = io::copy(&mut host_read, &mut compat_write).await {
            tracing::debug!("host→stream pump error: {error}");
        }
    });

    let server = ByteStreamImpl::new_with_pump_abort_handles(
        guest_side,
        StreamMode::Bidirectional,
        [inbound.abort_handle(), outbound.abort_handle()],
    );
    let pumps = RawStreamPumps {
        state: server.state.clone(),
        inbound,
        outbound,
    };
    (server, pumps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use authority::system_capnp;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use tokio::io::AsyncReadExt as _;
    use tokio::sync::oneshot;
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    struct DropTracked<T> {
        inner: T,
        dropped: Arc<AtomicBool>,
        notification: Option<oneshot::Sender<()>>,
    }

    impl<T> DropTracked<T> {
        fn new(inner: T) -> (Self, DropMonitor) {
            let dropped = Arc::new(AtomicBool::new(false));
            let (notification, receiver) = oneshot::channel();
            (
                Self {
                    inner,
                    dropped: dropped.clone(),
                    notification: Some(notification),
                },
                DropMonitor { dropped, receiver },
            )
        }
    }

    impl<T> Drop for DropTracked<T> {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
            if let Some(notification) = self.notification.take() {
                let _ = notification.send(());
            }
        }
    }

    struct DropMonitor {
        dropped: Arc<AtomicBool>,
        receiver: oneshot::Receiver<()>,
    }

    impl DropMonitor {
        fn is_dropped(&self) -> bool {
            self.dropped.load(Ordering::SeqCst)
        }

        async fn wait(&mut self) {
            (&mut self.receiver)
                .await
                .expect("drop notification sender disappeared");
            assert!(self.is_dropped());
        }
    }

    impl<T: AsyncRead + Unpin> AsyncRead for DropTracked<T> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buffer: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.inner).poll_read(cx, buffer)
        }
    }

    impl<T: AsyncWrite + Unpin> AsyncWrite for DropTracked<T> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buffer: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.inner).poll_write(cx, buffer)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_flush(cx)
        }

        fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.inner).poll_close(cx)
        }
    }

    fn monitored_pumps(
        capacity: usize,
    ) -> (
        ByteStreamImpl,
        RawStreamPumps,
        io::DuplexStream,
        DropMonitor,
        DropMonitor,
    ) {
        let (network_side, network_peer) = io::duplex(capacity);
        let (network_read, network_write) = io::split(network_side);
        let (network_read, read_drop) = DropTracked::new(network_read.compat());
        let (network_write, write_drop) = DropTracked::new(network_write.compat_write());
        let (stream, pumps) = dialed_byte_stream(network_read, network_write);
        (stream, pumps, network_peer, read_drop, write_drop)
    }

    fn tracked_dialer_stream(
        capacity: usize,
    ) -> (
        system_capnp::byte_stream::Client,
        io::DuplexStream,
        DropMonitor,
        DropMonitor,
    ) {
        let (stream, pumps, peer, read_drop, write_drop) = monitored_pumps(capacity);
        tokio::task::spawn_local(pumps.join(CancellationToken::new()));
        (capnp_rpc::new_client(stream), peer, read_drop, write_drop)
    }

    #[tokio::test]
    async fn owner_close_joins_both_unpolled_pumps_with_a_retained_server() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (stream, pumps, _peer, read_drop, write_drop) = monitored_pumps(1);
                let owner = CancellationToken::new();
                owner.cancel();
                assert!(pumps.join(owner).await);
                assert!(!stream.state.is_open());
                assert!(read_drop.is_dropped());
                assert!(write_drop.is_dropped());
            })
            .await;
    }

    #[tokio::test]
    async fn executor_shutdown_closes_a_retained_stream_and_joins_its_pumps() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let tasks = crate::local_tasks::LocalTaskScope::enter();
                let (stream, pumps, _peer, read_drop, write_drop) = monitored_pumps(1);
                let owner = CancellationToken::new();
                let joining = pumps.join(owner);
                tokio::pin!(joining);
                assert!(futures::poll!(&mut joining).is_pending());
                tasks.shutdown();
                assert!(joining.await);
                assert!(!stream.state.is_open());
                assert!(read_drop.is_dropped());
                assert!(write_drop.is_dropped());
            })
            .await;
    }

    #[tokio::test]
    async fn unexpected_pump_loss_closes_its_sibling_and_fails_the_join() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (stream, pumps, _peer, read_drop, write_drop) = monitored_pumps(1);
                pumps.inbound.abort();
                assert!(!pumps.join(CancellationToken::new()).await);
                assert!(!stream.state.is_open());
                assert!(read_drop.is_dropped());
                assert!(write_drop.is_dropped());
            })
            .await;
    }

    #[tokio::test]
    async fn peer_half_close_reaches_guest_eof() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, mut network_peer, mut read_drop, _write_drop) =
                    tracked_dialer_stream(64);
                network_peer.write_all(b"request").await.unwrap();
                network_peer.shutdown().await.unwrap();
                read_drop.wait().await;

                let mut request = client.read_request();
                request.get().set_max_bytes(7);
                let response = request.send().promise.await.unwrap();
                assert_eq!(response.get().unwrap().get_data().unwrap(), b"request");

                let mut request = client.read_request();
                request.get().set_max_bytes(1);
                let read = request.send().promise;
                tokio::pin!(read);
                let response = match futures::poll!(read.as_mut()) {
                    Poll::Ready(result) => result.expect("guest EOF read failed"),
                    Poll::Pending => panic!("guest read remained pending after peer EOF"),
                };
                assert!(response.get().unwrap().get_data().unwrap().is_empty());
            })
            .await;
    }

    #[tokio::test]
    async fn peer_half_close_preserves_guest_output() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, mut network_peer, mut read_drop, mut write_drop) =
                    tracked_dialer_stream(64);
                network_peer.shutdown().await.unwrap();
                read_drop.wait().await;

                let mut request = client.read_request();
                request.get().set_max_bytes(1);
                let response = request.send().promise.await.unwrap();
                assert!(response.get().unwrap().get_data().unwrap().is_empty());
                assert!(!write_drop.is_dropped());

                let mut request = client.write_request();
                request.get().set_data(b"response");
                request.send().promise.await.unwrap();
                let mut response = [0u8; 8];
                {
                    let receive = network_peer.read_exact(&mut response);
                    tokio::pin!(receive);
                    tokio::select! {
                        result = &mut receive => {
                            result.unwrap();
                        }
                        () = write_drop.wait() => {
                            panic!("outbound pump dropped before peer received response")
                        }
                    }
                }
                assert_eq!(&response, b"response");
                assert!(!write_drop.is_dropped());

                client.close_request().send().promise.await.unwrap();
                write_drop.wait().await;
            })
            .await;
    }

    #[tokio::test]
    async fn idle_guest_output_remains_live_after_peer_eof() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, mut network_peer, mut read_drop, mut write_drop) =
                    tracked_dialer_stream(1);
                network_peer.shutdown().await.unwrap();
                read_drop.wait().await;

                let mut request = client.read_request();
                request.get().set_max_bytes(1);
                let response = request.send().promise.await.unwrap();
                assert!(response.get().unwrap().get_data().unwrap().is_empty());
                assert!(!write_drop.is_dropped());

                client.close_request().send().promise.await.unwrap();
                write_drop.wait().await;
            })
            .await;
    }

    #[tokio::test]
    async fn close_cancels_pumps_blocked_on_network_input() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, mut network_peer, mut read_drop, mut write_drop) =
                    tracked_dialer_stream(1);
                network_peer.write_all(b"x").await.unwrap();
                let mut request = client.read_request();
                request.get().set_max_bytes(1);
                let response = request.send().promise.await.unwrap();
                assert_eq!(response.get().unwrap().get_data().unwrap(), b"x");
                assert!(!read_drop.is_dropped());
                assert!(!write_drop.is_dropped());

                client.close_request().send().promise.await.unwrap();
                read_drop.wait().await;
                write_drop.wait().await;
            })
            .await;
    }

    #[tokio::test]
    async fn close_cancels_pump_blocked_on_network_output() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, mut network_peer, mut read_drop, mut write_drop) =
                    tracked_dialer_stream(1);
                let mut request = client.write_request();
                let payload = vec![b'x'; DIAL_BUFFER_BYTES];
                request.get().set_data(&payload);
                request.send().promise.await.unwrap();

                let mut accepted = [0u8; 1];
                network_peer.read_exact(&mut accepted).await.unwrap();
                assert_eq!(accepted, [b'x']);
                assert!(!write_drop.is_dropped());

                client.close_request().send().promise.await.unwrap();
                read_drop.wait().await;
                write_drop.wait().await;
            })
            .await;
    }

    #[tokio::test]
    async fn dropping_byte_stream_server_cancels_both_pumps() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, mut network_peer, mut read_drop, mut write_drop) =
                    tracked_dialer_stream(1);
                network_peer.write_all(b"x").await.unwrap();
                let mut request = client.read_request();
                request.get().set_max_bytes(1);
                let response = request.send().promise.await.unwrap();
                assert_eq!(response.get().unwrap().get_data().unwrap(), b"x");

                drop(client);
                read_drop.wait().await;
                write_drop.wait().await;
            })
            .await;
    }
}
