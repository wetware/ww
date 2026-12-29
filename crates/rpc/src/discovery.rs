//! Host-wide discovery connectivity snapshot and listener suffix projection.
use authority::{
    discovery_capnp::{connectivity, Transport},
    discovery_types::{encode_listen_suffix, MAX_LISTEN_SUFFIXES},
    EpochGuard,
};
use capnp::Error;
use libp2p::{multiaddr::Protocol, Multiaddr};
use std::{
    cell::Cell,
    collections::BTreeSet,
    net::Ipv4Addr,
    rc::{Rc, Weak},
};
use tokio::sync::watch;

/// Project actual Host listen addresses to canonical transport suffixes for
/// one interface local address. Only exact IPv4 TCP and QUIC v1 listeners
/// bound to that address or the unspecified IPv4 address are eligible.
/// Results are sorted, deduplicated and bounded to the schema limit.
pub fn listen_suffixes(listen_addrs: &[Vec<u8>], local: Ipv4Addr) -> Vec<Vec<u8>> {
    let suffixes: BTreeSet<Vec<u8>> = listen_addrs
        .iter()
        .filter_map(|bytes| listener_suffix(bytes, local))
        .collect();
    suffixes.into_iter().take(MAX_LISTEN_SUFFIXES).collect()
}

fn listener_suffix(bytes: &[u8], local: Ipv4Addr) -> Option<Vec<u8>> {
    let address = Multiaddr::try_from(bytes.to_vec()).ok()?;
    let mut protocols = address.iter();
    match protocols.next()? {
        Protocol::Ip4(ip) if ip == local || ip.is_unspecified() => {}
        _ => return None,
    }
    let (transport, port) = match (protocols.next()?, protocols.next()) {
        (Protocol::Tcp(port), None) => (Transport::Tcp, port),
        (Protocol::Udp(port), Some(Protocol::QuicV1)) if protocols.next().is_none() => {
            (Transport::QuicV1, port)
        }
        _ => return None,
    };
    encode_listen_suffix(transport, port)
}

fn closed() -> Error {
    Error::disconnected("connectivity view closed".into())
}

/// One bounded watchable Boolean per delegation scope on the Host LocalSet.
/// Clients and pending calls hold only weak references to this owner.
pub struct ConnectivityView {
    epoch: EpochGuard,
    connected: Cell<bool>,
    revision: watch::Sender<u64>,
    // Closed when the view owner is dropped, waking an attached host driver.
    stop: watch::Sender<()>,
}

impl ConnectivityView {
    pub fn new(epoch: EpochGuard) -> Rc<Self> {
        Rc::new(Self {
            epoch,
            connected: Cell::new(false),
            revision: watch::channel(1).0,
            stop: watch::channel(()).0,
        })
    }

    /// Drive one view from the Host's actual connectivity state until the
    /// view retires its epoch, is dropped, or the source closes. Coalesces
    /// intermediate state changes through the source watch channel.
    pub async fn drive(view: Weak<Self>, network_state: crate::NetworkState) {
        let mut changes = network_state.subscribe_connectivity();
        loop {
            let connected = *changes.borrow_and_update();
            let Some(current) = view.upgrade() else {
                return;
            };
            let mut epochs = current.epoch.receiver.clone();
            let issued = current.epoch.issued_seq;
            let mut stopped = current.stop.subscribe();
            if current.set(connected).is_err() {
                return;
            }
            drop(current);
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return; },
                Ok(_) = epochs.wait_for(|epoch| epoch.seq != issued) => return,
                _ = stopped.changed() => return,
            }
        }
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

    #[test]
    fn listener_suffixes_select_exact_ipv4_transports_and_bound_output() {
        use authority::discovery_capnp::Transport;
        use authority::discovery_types::encode_listen_suffix;
        let local = Ipv4Addr::new(192, 0, 2, 1);
        let other = Ipv4Addr::new(192, 0, 2, 2);
        let addr = |value: &str| value.parse::<Multiaddr>().unwrap().to_vec();
        let tcp = |port| encode_listen_suffix(Transport::Tcp, port).unwrap();
        let quic = |port| encode_listen_suffix(Transport::QuicV1, port).unwrap();
        let addrs = vec![
            addr("/ip4/0.0.0.0/tcp/2025"),
            addr("/ip4/192.0.2.1/tcp/2026"),
            addr("/ip4/192.0.2.2/tcp/2027"),
            addr("/ip4/0.0.0.0/udp/2025/quic-v1"),
            addr("/ip4/192.0.2.1/udp/2027/quic-v1"),
            addr("/ip6/::/udp/2028/quic-v1"),
            addr("/ip4/0.0.0.0/tcp/2029/ws"),
            addr("/ip4/0.0.0.0/udp/2030"),
            addr("/ip4/0.0.0.0/udp/2031/quic-v1/p2p-circuit"),
            addr("/ip4/0.0.0.0/tcp/0"),
        ];
        assert_eq!(
            listen_suffixes(&addrs, local),
            vec![tcp(2025), tcp(2026), quic(2025), quic(2027)]
        );
        assert_eq!(
            listen_suffixes(&addrs, other),
            vec![tcp(2025), tcp(2027), quic(2025)]
        );
        let duplicate = vec![
            addr("/ip4/0.0.0.0/tcp/2025"),
            addr("/ip4/192.0.2.1/tcp/2025"),
        ];
        assert_eq!(listen_suffixes(&duplicate, local), vec![tcp(2025)]);
        let many: Vec<_> = (0..12)
            .map(|index| addr(&format!("/ip4/0.0.0.0/tcp/{}", 3000 + index)))
            .collect();
        let expected: Vec<_> = (0..8).map(|index| tcp(3000 + index)).collect();
        assert_eq!(listen_suffixes(&many, local), expected);
        assert!(listen_suffixes(&[vec![10, 20]], local).is_empty());
    }

    #[tokio::test]
    async fn host_connectivity_drive_tracks_source_epoch_and_owner() {
        run(async {
            let network = crate::NetworkState::new();
            let (epochs, receiver) = watch::channel(Epoch::zero());
            let view = ConnectivityView::new(EpochGuard {
                issued_seq: 0,
                receiver,
            });
            let client = view.client();
            let driver = tokio::task::spawn_local(ConnectivityView::drive(
                Rc::downgrade(&view),
                network.clone(),
            ));
            assert_eq!(read(&client, 0).await?, (1, false));
            network.set_connected_compatible(true);
            while !view.connected()? {
                tokio::task::yield_now().await;
            }
            assert_eq!(read(&client, 0).await?, (2, true));
            network.set_connected_compatible(false);
            while view.connected()? {
                tokio::task::yield_now().await;
            }
            assert_eq!(read(&client, 0).await?, (3, false));

            network.set_connected_compatible(true);
            let fresh = ConnectivityView::new(EpochGuard::fixed(Epoch::zero()));
            let fresh_driver = tokio::task::spawn_local(ConnectivityView::drive(
                Rc::downgrade(&fresh),
                network.clone(),
            ));
            while !fresh.connected()? {
                tokio::task::yield_now().await;
            }
            assert_eq!(read(&fresh.client(), 0).await?, (2, true));
            drop(fresh);
            tokio::time::timeout(Duration::from_secs(1), fresh_driver)
                .await
                .unwrap()
                .unwrap();

            epochs.send_modify(|epoch| epoch.seq += 1);
            tokio::time::timeout(Duration::from_secs(1), driver)
                .await
                .unwrap()
                .unwrap();
            let error = read(&client, 0).await.unwrap_err();
            assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            Ok(())
        })
        .await;
    }
}
