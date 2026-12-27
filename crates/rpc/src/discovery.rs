//! Host-wide discovery connectivity snapshot. The Host updates the Boolean
//! from authenticated, protocol-compatible Wetware connections only.
use authority::{discovery_capnp::connectivity, EpochGuard};
use capnp::Error;
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};
use tokio::sync::watch;

fn closed() -> Error {
    Error::disconnected("connectivity view closed".into())
}

/// One bounded watchable Boolean per delegation scope on the Host LocalSet.
/// Clients and pending calls hold only weak references to this owner.
pub struct ConnectivityView {
    epoch: EpochGuard,
    connected: Cell<bool>,
    revision: watch::Sender<u64>,
}

impl ConnectivityView {
    pub fn new(epoch: EpochGuard) -> Rc<Self> {
        Rc::new(Self {
            epoch,
            connected: Cell::new(false),
            revision: watch::channel(1).0,
        })
    }

    pub fn client(self: &Rc<Self>) -> connectivity::Client {
        capnp_rpc::new_client(Server(Rc::downgrade(self)))
    }

    /// The single outstanding watch slot is shared across all aliases.
    pub fn has_waiter(&self) -> bool {
        self.revision.receiver_count() != 0
    }

    pub fn connected(&self) -> capnp::Result<bool> {
        self.check()?;
        Ok(self.connected.get())
    }

    /// Update the Host-wide Boolean. Returns true when a transition occurred.
    /// Repeated values do not advance the revision or wake a pending watch.
    pub fn set(&self, connected: bool) -> capnp::Result<bool> {
        self.check()?;
        if self.connected.get() == connected {
            return Ok(false);
        }
        let current = *self.revision.borrow();
        let Some(next) = current.checked_add(1) else {
            // Never reuse a revision, even on counter exhaustion.
            self.revision.send_replace(0);
            return Err(closed());
        };
        self.connected.set(connected);
        self.revision.send_replace(next);
        Ok(true)
    }

    fn check(&self) -> capnp::Result<()> {
        self.epoch.check()?;
        if *self.revision.borrow() == 0 {
            return Err(closed());
        }
        Ok(())
    }
}

struct Server(Weak<ConnectivityView>);

impl connectivity::Server for Server {
    async fn watch(
        self: Rc<Self>,
        params: connectivity::WatchParams,
        mut results: connectivity::WatchResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after();
        let view = self.0.upgrade().ok_or_else(closed)?;
        view.check()?;
        // No await between capacity check, registration and comparison.
        // Dropping the RPC future drops the sole waiter, including on cancellation.
        if view.has_waiter() {
            return Err(Error::overloaded("watch already pending".into()));
        }
        let mut changes = view.revision.subscribe();
        let current = *changes.borrow_and_update();
        if after > current {
            return Err(Error::failed("future revision".into()));
        }
        if after == current {
            let mut epochs = view.epoch.receiver.clone();
            let issued = view.epoch.issued_seq;
            drop(view);
            tokio::select! {
                result = changes.changed() => result.map_err(|_| closed())?,
                Ok(_) = epochs.wait_for(|epoch| epoch.seq != issued) => {}
            }
        }
        let view = self.0.upgrade().ok_or_else(closed)?;
        view.check()?;
        let mut out = results.get();
        out.set_revision(*view.revision.borrow());
        out.set_connected(view.connected.get());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use authority::Epoch;
    use membrane::{call_failure_code, CallFailureCode};
    use std::time::Duration;
    use tokio::{sync::watch, task::LocalSet};

    async fn read(client: &connectivity::Client, after: u64) -> capnp::Result<(u64, bool)> {
        let mut call = client.watch_request();
        call.get().set_after(after);
        let reply = call.send().promise.await?;
        let snapshot = reply.get()?;
        Ok((snapshot.get_revision(), snapshot.get_connected()))
    }

    async fn waiter(view: &ConnectivityView, pending: bool) {
        while view.has_waiter() != pending {
            tokio::task::yield_now().await;
        }
    }

    async fn run(test: impl std::future::Future<Output = capnp::Result<()>>) {
        LocalSet::new()
            .run_until(tokio::time::timeout(Duration::from_secs(5), test))
            .await
            .expect("Connectivity test stalled")
            .unwrap();
    }

    #[tokio::test]
    async fn snapshots_transitions_coalescing_and_cancellation() {
        run(async {
            let view = ConnectivityView::new(EpochGuard::fixed(Epoch::zero()));
            let client = view.client();
            assert_eq!(read(&client, 0).await?, (1, false));
            assert_eq!(
                read(&client, 2).await.unwrap_err().kind,
                capnp::ErrorKind::Failed
            );
            {
                let mut pending = Box::pin(read(&client, 1));
                tokio::select! {
                    _ = waiter(&view, true) => {},
                    _ = &mut pending => panic!("current revision returned early"),
                }
                assert_eq!(
                    read(&view.client(), 0).await.unwrap_err().kind,
                    capnp::ErrorKind::Overloaded
                );
                assert!(view.set(true)?);
                assert_eq!(pending.await?, (2, true));
            }
            assert!(!view.set(true)?);
            assert_eq!(read(&client, 0).await?, (2, true));
            assert_eq!(read(&client, 1).await?, (2, true));
            assert!(view.connected()?);

            let mut pending = Box::pin(read(&client, 2));
            assert!(futures::poll!(&mut pending).is_pending());
            assert!(view.set(false)?);
            assert_eq!(pending.await?, (3, false));

            assert!(view.set(true)?);
            let mut pending = Box::pin(read(&client, 4));
            assert!(futures::poll!(&mut pending).is_pending());
            assert!(view.set(false)?);
            assert!(view.set(true)?);
            assert_eq!(pending.await?, (6, true));

            let mut pending = Box::pin(read(&client, 6));
            assert!(futures::poll!(&mut pending).is_pending());
            assert!(!view.set(true)?);
            assert!(futures::poll!(&mut pending).is_pending());
            assert!(view.set(false)?);
            assert_eq!(pending.await?, (7, false));

            {
                let mut cancelled = Box::pin(read(&client, 7));
                tokio::select! {
                    _ = waiter(&view, true) => {},
                    _ = &mut cancelled => panic!("current revision returned early"),
                }
            }
            waiter(&view, false).await;
            assert!(view.set(true)?);
            assert_eq!(read(&client, 0).await?, (8, true));
            assert_eq!(read(&client, 7).await?, (8, true));

            let mut pending = Box::pin(read(&client, 8));
            assert!(futures::poll!(&mut pending).is_pending());
            drop(view);
            assert_eq!(
                pending.await.unwrap_err().kind,
                capnp::ErrorKind::Disconnected
            );
            assert_eq!(
                read(&client, 0).await.unwrap_err().kind,
                capnp::ErrorKind::Disconnected
            );
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn exhaustion_closes_without_reusing_a_revision() {
        run(async {
            let view = ConnectivityView::new(EpochGuard::fixed(Epoch::zero()));
            let client = view.client();
            assert_eq!(read(&client, 0).await?, (1, false));
            view.revision.send_replace(u64::MAX);
            assert_eq!(
                view.set(true).unwrap_err().kind,
                capnp::ErrorKind::Disconnected
            );
            assert_eq!(
                read(&client, 0).await.unwrap_err().kind,
                capnp::ErrorKind::Disconnected
            );
            assert_eq!(
                view.set(false).unwrap_err().kind,
                capnp::ErrorKind::Disconnected
            );
            assert_eq!(*view.revision.borrow(), 0);
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn epoch_retirement_rejects_pending_and_future_watches() {
        run(async {
            let (epochs, receiver) = watch::channel(Epoch::zero());
            let epoch = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let view = ConnectivityView::new(epoch);
            let client = view.client();
            let mut pending = Box::pin(read(&client, 1));
            tokio::select! {
                _ = waiter(&view, true) => {},
                _ = &mut pending => panic!("current revision returned early"),
            }
            epochs.send_modify(|epoch| epoch.seq += 1);
            let error = pending.await.unwrap_err();
            assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            let error = read(&client, 0).await.unwrap_err();
            assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            let error = view.set(true).unwrap_err();
            assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            assert!(!view.has_waiter());
            Ok(())
        })
        .await;
    }
}
