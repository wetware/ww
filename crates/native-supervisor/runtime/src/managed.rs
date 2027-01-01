//! Managed Cap'n Proto teardown for the private supervisor transport.
//!
//! A bare `RpcSystem` can complete its network task before releasing exported
//! `Process` and `ByteStream` capabilities or cancelling pending method
//! futures. Finish that ownership bookkeeping before the driver joins.
use capnp::capability::{Client, Promise};
use capnp_rpc::{Connection, Disconnector, RpcSystem, VatNetwork};
use std::cell::RefCell;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::task::{JoinError, JoinHandle};
use tokio_util::sync::CancellationToken;

const DISCONNECT_GRACE: Duration = Duration::from_secs(1);

/// Construct an RPC system that terminalizes connection ownership before its
/// network future completes. Owners must still disconnect on cancellation.
pub(crate) fn rpc_system<VatId: 'static>(
    network: Box<dyn VatNetwork<VatId>>,
    bootstrap: Option<Client>,
) -> RpcSystem<VatId> {
    let disconnect = Rc::new(RefCell::new(None));
    let rpc = RpcSystem::new(
        Box::new(DisconnectNetwork {
            inner: network,
            disconnect: disconnect.clone(),
        }),
        bootstrap,
    );
    *disconnect.borrow_mut() = Some(rpc.get_disconnector());
    rpc
}

/// Initiate connection terminalization through one supported future poll.
/// The vendored disconnector settles pending work and releases exports during
/// this poll. Waiting for its transport bookkeeping can deadlock an ending RPC
/// task set; a still-live driver is subsequently polled through the bounded
/// grace window.
async fn initiate_disconnect<VatId: 'static>(disconnect: Disconnector<VatId>) -> capnp::Result<()> {
    let mut disconnect = std::pin::pin!(disconnect);
    poll_fn(|cx| match disconnect.as_mut().poll(cx) {
        Poll::Ready(result) => Poll::Ready(result),
        Poll::Pending => Poll::Ready(Ok(())),
    })
    .await
}

fn record(first: &mut Option<capnp::Error>, error: capnp::Error) {
    if let Some(previous) = first {
        eprintln!(
            "ww-native-supervisor: secondary RPC disconnect failure after {previous}: {error}"
        );
    } else {
        *first = Some(error);
    }
}

struct DisconnectNetwork<VatId: 'static> {
    inner: Box<dyn VatNetwork<VatId>>,
    disconnect: Rc<RefCell<Option<Disconnector<VatId>>>>,
}

impl<VatId: 'static> VatNetwork<VatId> for DisconnectNetwork<VatId> {
    fn connect(&mut self, vat: VatId) -> Option<Box<dyn Connection<VatId>>> {
        self.inner.connect(vat)
    }

    fn accept(&mut self) -> Promise<Box<dyn Connection<VatId>>, capnp::Error> {
        self.inner.accept()
    }

    fn drive_until_shutdown(&mut self) -> Promise<(), capnp::Error> {
        let network = self.inner.drive_until_shutdown();
        let disconnect = self.disconnect.clone();
        Promise::from_future(async move {
            let result = network.await;
            let disconnect = disconnect.borrow_mut().take();
            let teardown = match disconnect {
                Some(disconnect) => initiate_disconnect(disconnect).await,
                None => Ok(()),
            };
            match (result, teardown) {
                (Err(mut first), Err(secondary)) => {
                    eprintln!("ww-native-supervisor: secondary RPC disconnect failure after {first}: {secondary}");
                    if first.kind == capnp::ErrorKind::Disconnected {
                        first.kind = capnp::ErrorKind::Failed;
                    }
                    Err(first)
                }
                (Err(first), Ok(())) => Err(first),
                (Ok(()), teardown) => teardown,
            }
        })
    }
}

/// One owner of the supervisor RPC worker. Dropping requests disconnect
/// without blocking; `shutdown_and_join` joins bounded terminalization.
pub(crate) struct ManagedRpc {
    shutdown: CancellationToken,
    task: JoinHandle<capnp::Result<()>>,
}

impl ManagedRpc {
    pub(crate) fn spawn<VatId: 'static>(rpc: RpcSystem<VatId>) -> Self {
        let disconnector = rpc.get_disconnector();
        let shutdown = CancellationToken::new();
        let cancelled = shutdown.clone();
        let task = tokio::task::spawn_local(async move {
            let mut rpc = Box::pin(rpc);
            let result = tokio::select! {
                biased;
                result = &mut rpc => Some(result),
                _ = cancelled.cancelled() => None,
            };
            let mut first = None;
            let driver_live = result.is_none();
            if let Some(Err(error)) = result {
                record(&mut first, error);
            }
            if let Err(error) = initiate_disconnect(disconnector).await {
                record(&mut first, error);
            }
            // Only cancellation leaves a live driver safe to poll for the
            // close flush. Never resume a completed or unwound RpcSystem.
            if driver_live {
                match tokio::time::timeout(DISCONNECT_GRACE, &mut rpc).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => record(&mut first, error),
                    Err(_) => record(
                        &mut first,
                        capnp::Error::failed("RPC disconnect grace expired".into()),
                    ),
                }
            }
            first.map_or(Ok(()), Err)
        });
        Self { shutdown, task }
    }

    pub(crate) fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Outer success certifies terminalization, even if the inner RPC result
    /// failed. A `JoinError` means the worker did not prove terminalization.
    pub(crate) async fn shutdown_and_join(&mut self) -> Result<capnp::Result<()>, JoinError> {
        self.shutdown();
        (&mut self.task).await
    }
}

impl Future for ManagedRpc {
    type Output = Result<capnp::Result<()>, JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.task).poll(cx)
    }
}

impl Drop for ManagedRpc {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::capability::Promise;
    use capnp_rpc::rpc_twoparty_capnp::Side;

    struct PendingNetwork;
    impl VatNetwork<Side> for PendingNetwork {
        fn connect(&mut self, _: Side) -> Option<Box<dyn Connection<Side>>> {
            None
        }
        fn accept(&mut self) -> Promise<Box<dyn Connection<Side>>, capnp::Error> {
            Promise::from_future(std::future::pending())
        }
        fn drive_until_shutdown(&mut self) -> Promise<(), capnp::Error> {
            Promise::from_future(std::future::pending())
        }
    }

    #[test]
    fn shutdown_bounds_a_live_driver() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let rpc = rpc_system(Box::new(PendingNetwork), None);
            let mut owner = ManagedRpc::spawn(rpc);
            let start = std::time::Instant::now();
            let result = owner
                .shutdown_and_join()
                .await
                .expect("worker join")
                .unwrap_err();
            assert!(result.extra.contains("RPC disconnect grace expired"));
            assert!(start.elapsed() >= DISCONNECT_GRACE);
            assert!(start.elapsed() < DISCONNECT_GRACE + Duration::from_millis(500));
        });
    }
}
