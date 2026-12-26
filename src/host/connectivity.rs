//! Host-wide authenticated protocol-compatible connection tracking.
use libp2p::{identify, swarm::ConnectionId, PeerId};
use std::collections::HashMap;

/// Identify protocol version emitted by a compatible Wetware Host.
pub(crate) const WETWARE_PROTOCOL_VERSION: &str = "wetware/0.1.0";

struct ConnectionState {
    peer: PeerId,
    compatible: bool,
}

/// Tracks only currently established, identified as protocol-compatible
/// connections. A connection established before Identify is authenticated
/// but not yet known to be compatible. Pending dials never enter this set.
#[derive(Default)]
pub(super) struct ConnectivityTracker {
    connections: HashMap<ConnectionId, ConnectionState>,
}

impl ConnectivityTracker {
    pub(super) fn established(&mut self, connection_id: ConnectionId, peer: PeerId) {
        self.connections.insert(
            connection_id,
            ConnectionState {
                peer,
                compatible: false,
            },
        );
    }

    pub(super) fn identify(
        &mut self,
        connection_id: ConnectionId,
        peer: PeerId,
        info: &identify::Info,
    ) {
        if let Some(state) = self.connections.get_mut(&connection_id) {
            if state.peer == peer {
                state.compatible = info.protocol_version == WETWARE_PROTOCOL_VERSION;
            }
        }
    }

    pub(super) fn closed(&mut self, connection_id: ConnectionId) {
        self.connections.remove(&connection_id);
    }

    pub(super) fn connected(&self) -> bool {
        self.connections.values().any(|state| state.compatible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::{identity::Keypair, Multiaddr};

    fn info(protocol_version: &str) -> identify::Info {
        identify::Info {
            public_key: Keypair::generate_ed25519().public(),
            protocol_version: protocol_version.to_owned(),
            agent_version: String::new(),
            listen_addrs: vec![],
            protocols: vec![],
            observed_addr: Multiaddr::empty(),
            signed_peer_record: None,
        }
    }

    fn id(n: usize) -> ConnectionId {
        ConnectionId::new_unchecked(n)
    }

    #[test]
    fn pending_and_unidentified_connections_do_not_qualify() {
        let mut tracker = ConnectivityTracker::default();
        assert!(!tracker.connected());
        let peer = PeerId::random();
        tracker.established(id(1), peer);
        assert!(!tracker.connected());
        tracker.identify(id(1), peer, &info("ipfs/0.1.0"));
        assert!(!tracker.connected());
        tracker.identify(id(1), peer, &info("wetware/0.2.0"));
        assert!(!tracker.connected());
        tracker.identify(id(1), peer, &info(WETWARE_PROTOCOL_VERSION));
        assert!(tracker.connected());
        tracker.closed(id(1));
        assert!(!tracker.connected());
    }

    #[test]
    fn multiple_connections_and_stale_identify_are_isolated() {
        let mut tracker = ConnectivityTracker::default();
        let a = PeerId::random();
        let b = PeerId::random();
        tracker.established(id(1), a);
        tracker.established(id(2), a);
        tracker.identify(id(1), a, &info(WETWARE_PROTOCOL_VERSION));
        tracker.identify(id(1), b, &info(WETWARE_PROTOCOL_VERSION));
        tracker.identify(id(2), a, &info("other"));
        tracker.identify(id(99), a, &info(WETWARE_PROTOCOL_VERSION));
        assert!(tracker.connected());
        tracker.closed(id(2));
        assert!(tracker.connected());
        tracker.identify(id(2), a, &info(WETWARE_PROTOCOL_VERSION));
        assert!(tracker.connected());
        tracker.closed(id(1));
        assert!(!tracker.connected());
        tracker.closed(id(99));
        assert!(!tracker.connected());
    }

    #[tokio::test]
    async fn host_connection_events_drive_compatible_connectivity() {
        use crate::host::{Net, SwarmCommand};
        use authority::{Epoch, EpochGuard};
        use rpc::discovery::ConnectivityView;
        use rpc::NetworkState;
        use std::{rc::Rc, time::Duration};
        use tokio::sync::{mpsc, oneshot};

        async fn wait_connected(changes: &mut tokio::sync::watch::Receiver<bool>, expected: bool) {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if *changes.borrow_and_update() == expected {
                        return;
                    }
                    changes.changed().await.unwrap();
                }
            })
            .await
            .expect("connectivity transition timed out");
        }

        async fn view_snapshot(view: &Rc<ConnectivityView>) -> capnp::Result<(u64, bool)> {
            let mut call = view.client().watch_request();
            call.get().set_after(0);
            let reply = call.send().promise.await?;
            let snapshot = reply.get()?;
            Ok((snapshot.get_revision(), snapshot.get_connected()))
        }

        let local = tokio::task::LocalSet::new();
        local
            .run_until(tokio::time::timeout(Duration::from_secs(20), async {
                let server_key = Keypair::generate_ed25519();
                let server_id = server_key.public().to_peer_id();
                let server = Net::new(
                    vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()],
                    server_key,
                    None,
                    vec![],
                )
                .unwrap();
                let server_state = NetworkState::from_peer_id(server_id.to_bytes());
                let (server_tx, server_rx) = mpsc::channel(1);
                let server_task =
                    tokio::task::spawn_local(server.run(server_state.clone(), server_rx));
                let address =
                    Multiaddr::try_from(server_state.wait_for_listen_addr().await).unwrap();

                let client_key = Keypair::generate_ed25519();
                let client_id = client_key.public().to_peer_id();
                let client = Net::new(vec![], client_key, None, vec![]).unwrap();
                let client_state = NetworkState::from_peer_id(client_id.to_bytes());
                let (client_tx, client_rx) = mpsc::channel(1);
                let client_task =
                    tokio::task::spawn_local(client.run(client_state.clone(), client_rx));
                let mut client_conn = client_state.subscribe_connectivity();
                let mut server_conn = server_state.subscribe_connectivity();

                let (reply, connected) = oneshot::channel();
                client_tx
                    .send(SwarmCommand::Connect {
                        peer_id: server_id,
                        addrs: vec![address],
                        reply,
                    })
                    .await
                    .unwrap();
                connected.await.unwrap().unwrap();

                let view = ConnectivityView::new(EpochGuard::fixed(Epoch::zero()));
                let driver = tokio::task::spawn_local(ConnectivityView::drive(
                    Rc::downgrade(&view),
                    client_state.clone(),
                ));
                wait_connected(&mut client_conn, true).await;
                wait_connected(&mut server_conn, true).await;
                while !view.connected().unwrap() {
                    tokio::task::yield_now().await;
                }
                assert_eq!(view_snapshot(&view).await.unwrap(), (2, true));

                server_task.abort();
                let _ = server_task.await;
                wait_connected(&mut client_conn, false).await;
                while view.connected().unwrap() {
                    tokio::task::yield_now().await;
                }
                assert_eq!(view_snapshot(&view).await.unwrap(), (3, false));

                drop(view);
                tokio::time::timeout(Duration::from_secs(1), driver)
                    .await
                    .unwrap()
                    .unwrap();
                drop(client_tx);
                drop(server_tx);
                let _ = client_task.await;
            }))
            .await
            .expect("host connectivity events timed out");
    }
}
