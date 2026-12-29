use super::*;
use crate::host::{Net, RELAY_HOP_PROTOCOL};
use futures::FutureExt;
use libp2p::{identity::Keypair, swarm::ConnectionId, StreamProtocol};
use tokio::time::advance;

// Use the Host's real relay transport to allocate listener IDs. Script event
// delivery instead of polling the swarm, so no dial or wall-clock wait occurs.
fn net() -> Net {
    Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap()
}

fn identify(peer_id: PeerId, port: u16) -> SwarmEvent<BehaviourEvent> {
    SwarmEvent::Behaviour(BehaviourEvent::Identify(identify::Event::Received {
        peer_id,
        connection_id: ConnectionId::new_unchecked(1),
        info: info(vec![base(port)]),
    }))
}

fn info(listen_addrs: Vec<Multiaddr>) -> identify::Info {
    identify::Info {
        public_key: Keypair::generate_ed25519().public(),
        protocol_version: String::new(),
        agent_version: String::new(),
        listen_addrs,
        protocols: vec![StreamProtocol::new(RELAY_HOP_PROTOCOL)],
        observed_addr: Multiaddr::empty(),
        signed_peer_record: None,
    }
}

fn base(port: u16) -> Multiaddr {
    format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap()
}

fn accepted(relay_peer_id: PeerId, renewal: bool) -> SwarmEvent<BehaviourEvent> {
    SwarmEvent::Behaviour(BehaviourEvent::RelayClient(
        libp2p::relay::client::Event::ReservationReqAccepted {
            relay_peer_id,
            renewal,
            limit: None,
        },
    ))
}

fn listen(listener_id: ListenerId, address: &Multiaddr) -> SwarmEvent<BehaviourEvent> {
    SwarmEvent::NewListenAddr {
        listener_id,
        address: address.clone(),
    }
}

fn close(listener_id: ListenerId, addresses: Vec<Multiaddr>) -> SwarmEvent<BehaviourEvent> {
    SwarmEvent::ListenerClosed {
        listener_id,
        addresses,
        reason: Ok(()),
    }
}

impl Relays {
    fn ready(&mut self) -> Option<&mut Relay> {
        self.next(NatReachability::Unknown).now_or_never()
    }

    fn request(&mut self, net: &mut Net, peer: PeerId) -> ListenerId {
        let relay = self.ready().expect("expected an eligible relay");
        assert_eq!(relay.peer, peer);
        relay.reserve(&mut net.swarm);
        let State::Pending(id) = relay.state else {
            panic!("listen_on failed")
        };
        id
    }
}

#[tokio::test(start_paused = true)]
async fn successive_relay_losses() {
    let mut net = net();
    let mut relays = Relays::default();
    for port in 3001..=3003 {
        let peer = PeerId::random();
        relays.on_event(&identify(peer, port));
        let id = relays.request(&mut net, peer);
        let address = base(port)
            .with(Protocol::P2p(peer))
            .with(Protocol::P2pCircuit);
        relays.on_event(&accepted(peer, false));
        relays.on_event(&listen(id, &address));
        assert_eq!(relays.peers.last().unwrap().state, State::Accepted(id));
        if port != 3003 {
            relays.on_event(&close(id, vec![address]));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn renewal_shared_addresses_and_expiry_do_not_change_capacity() {
    let mut net = net();
    let mut relays = Relays::default();
    let [a, b, c, d] = std::array::from_fn(|_| PeerId::random());
    for peer in [a, b, c, d] {
        relays.on_event(&identify(peer, 3001));
    }
    let first = relays.request(&mut net, a);
    let second = relays.request(&mut net, b);
    assert!(relays.ready().is_none());
    let x = base(3001).with(Protocol::P2pCircuit);
    let y = base(3002).with(Protocol::P2pCircuit);
    for event in [
        accepted(a, false),
        listen(first, &x),
        listen(second, &x),
        accepted(a, true),
        listen(first, &x),
        listen(first, &y),
        SwarmEvent::ExpiredListenAddr {
            listener_id: second,
            address: x.clone(),
        },
    ] {
        relays.on_event(&event);
        assert!(relays.ready().is_none());
    }
    relays.on_event(&close(second, vec![]));
    relays.request(&mut net, c);
    relays.on_event(&close(second, vec![]));
    assert!(relays.ready().is_none());
    relays.on_event(&close(first, vec![x, y]));
    relays.request(&mut net, d);
    assert!(relays.ready().is_none());
}

#[tokio::test(start_paused = true)]
async fn pending_failure_retries_once_and_ignores_late_events() {
    let mut net = net();
    let mut relays = Relays::default();
    let peer = PeerId::random();
    let discovery = identify(peer, 3001);
    relays.on_event(&discovery);
    let old = relays.request(&mut net, peer);
    relays.on_event(&SwarmEvent::OutgoingConnectionError {
        connection_id: ConnectionId::new_unchecked(2),
        peer_id: Some(peer),
        error: libp2p::swarm::DialError::NoAddresses,
    });
    assert_eq!(relays.peers[0].state, State::Pending(old));
    relays.on_event(&SwarmEvent::ListenerClosed {
        listener_id: old,
        addresses: vec![],
        reason: Err(std::io::ErrorKind::ConnectionRefused.into()),
    });
    relays.on_event(&discovery);
    assert!(relays.ready().is_none());
    let start = tokio::time::Instant::now();
    assert_eq!(relays.next(NatReachability::Unknown).await.peer, peer);
    assert_eq!(start.elapsed(), RETRY_DELAY);
    let new = relays.request(&mut net, peer);
    assert_ne!(old, new);
    relays.on_event(&discovery);
    relays.on_event(&accepted(peer, false));
    relays.on_event(&listen(old, &base(3001).with(Protocol::P2pCircuit)));
    relays.on_event(&close(old, vec![]));
    assert_eq!(relays.peers[0].state, State::Pending(new));
    relays.on_event(&close(new, vec![]));
    advance(RETRY_DELAY * 10).await;
    assert!(relays.ready().is_none());
    relays.on_event(&discovery);
    relays.request(&mut net, peer);
}

#[tokio::test(start_paused = true)]
async fn rediscovery_updates_the_next_request_without_replacing_a_listener() {
    let mut net = net();
    let mut relays = Relays::default();
    let peer = PeerId::random();
    relays.on_event(&identify(peer, 3001));
    assert!(relays
        .next(NatReachability::Public)
        .now_or_never()
        .is_none());
    let relay = relays
        .next(NatReachability::Private)
        .now_or_never()
        .unwrap();
    relay.reserve(&mut net.swarm);
    let State::Pending(id) = relay.state else {
        panic!("listen_on failed")
    };
    relays.on_event(&listen(id, &base(3001).with(Protocol::P2pCircuit)));
    relays.on_event(&identify(peer, 3002));
    assert!(relays.ready().is_none());
    relays.on_event(&close(id, vec![]));
    relays.on_event(&identify(peer, 3003));
    assert!(relays.ready().is_none());
    advance(RETRY_DELAY).await;
    assert_eq!(
        relays.ready().unwrap().address,
        Some(
            base(3003)
                .with(Protocol::P2p(peer))
                .with(Protocol::P2pCircuit)
        )
    );
    relays.request(&mut net, peer);
}

#[tokio::test(start_paused = true)]
async fn candidate_pressure_preserves_pending_and_accepted_listeners() {
    let mut net = net();
    let mut relays = Relays::default();
    let [a, b] = std::array::from_fn(|_| PeerId::random());
    relays.on_event(&identify(a, 3001));
    relays.on_event(&identify(b, 3002));
    let first = relays.request(&mut net, a);
    let second = relays.request(&mut net, b);
    relays.on_event(&listen(first, &base(3001).with(Protocol::P2pCircuit)));
    for _ in 0..MAX_RELAYS * 2 {
        let discovery = identify(PeerId::random(), 3003);
        relays.on_event(&discovery);
        relays.on_event(&discovery);
        assert!(relays.ready().is_none());
    }
    assert_eq!(relays.peers.len(), MAX_RELAYS);
    assert_eq!(relays.peers[0].state, State::Accepted(first));
    assert_eq!(relays.peers[1].state, State::Pending(second));
    relays.on_event(&close(second, vec![]));
    let next = relays.ready().unwrap();
    assert!(![a, b].contains(&next.peer));
    next.reserve(&mut net.swarm);
    assert!(relays.ready().is_none());
}

#[tokio::test(start_paused = true)]
async fn immediate_listen_error_leaves_both_slots_free() {
    let mut net = net();
    let mut relays = Relays::default();
    let [a, b, c] = std::array::from_fn(|_| PeerId::random());
    // The transport rejects a circuit with no relay transport address.
    relays.discover(a, &info(vec![Multiaddr::empty()]));
    relays.ready().unwrap().reserve(&mut net.swarm);
    assert!(relays.ready().is_none());
    relays.on_event(&identify(b, 3002));
    relays.on_event(&identify(c, 3003));
    relays.request(&mut net, b);
    relays.request(&mut net, c);
}

#[tokio::test(start_paused = true)]
async fn missing_address_and_withdrawn_hop_support_are_ineligible() {
    let mut relays = Relays::default();
    let peer = PeerId::random();
    let mut info = info(vec![]);
    relays.discover(peer, &info);
    assert!(relays.ready().is_none());
    info.listen_addrs.push(base(3002).with(Protocol::P2p(peer)));
    relays.discover(peer, &info);
    assert_eq!(
        relays.ready().unwrap().address,
        Some(info.listen_addrs[0].clone().with(Protocol::P2pCircuit))
    );
    info.protocols.clear();
    relays.discover(peer, &info);
    assert!(relays.ready().is_none());
}

#[tokio::test]
async fn failed_relay_dial_closes_the_pending_listener() {
    use futures::StreamExt;

    let mut net = net();
    let mut relays = Relays::default();
    let peer = PeerId::random();
    // The real relay transport accepts the request, but the Host has no
    // memory transport for the underlying dial. No sockets are involved.
    // SmartDial staggers non-IP ("other") candidates by 100ms (futures-timer),
    // so observe this in real time rather than paused tokio time.
    relays.discover(peer, &info(vec![Protocol::Memory(1).into()]));
    let id = relays.request(&mut net, peer);
    tokio::time::timeout(Duration::from_secs(5), async {
        while relays.peers[0].state == State::Pending(id) {
            let event = net.swarm.select_next_some().await;
            relays.on_event(&event);
            if matches!(event, SwarmEvent::ListenerClosed { listener_id, .. } if listener_id == id)
            {
                assert!(matches!(relays.peers[0].state, State::Idle(_)));
                return;
            }
        }
        panic!("released the pending reservation before listener closure");
    })
    .await
    .unwrap();
}
