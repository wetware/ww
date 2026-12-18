use super::*;
use libp2p::{
    core::{
        transport::{PortUse, TransportError},
        Endpoint,
    },
    multiaddr::Protocol,
    peer_store::Behaviour,
    swarm::{
        behaviour::{ConnectionEstablished, DialFailure, NewExternalAddrOfPeer},
        ConnectionId, NetworkBehaviour,
    },
};

const LAN: Source = Source::Kad(DhtSource::Lan);
const WAN: Source = Source::Kad(DhtSource::Wan);
const TTL: Duration = Duration::from_secs(300);

fn peer(n: u16) -> PeerId {
    let mut bytes = [0; 34];
    bytes[..2].copy_from_slice(&[0x12, 32]);
    bytes[2..4].copy_from_slice(&n.to_be_bytes());
    PeerId::from_bytes(&bytes).unwrap()
}

fn addr(n: u64) -> Multiaddr {
    Multiaddr::empty().with(Protocol::Memory(n))
}

fn selected(store: &AddressStore, id: PeerId) -> Vec<Multiaddr> {
    store
        .addresses_of_peer(&id)
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}

fn check(store: &AddressStore) {
    let mut count = 0;
    let mut total = 0;
    assert!(store.peers.len() <= MAX_PEERS);
    for (&id, routes) in &store.peers {
        assert!((1..=MAX_ROUTES_PER_PEER).contains(&routes.len()));
        let mut bytes = 0;
        for (i, route) in routes.iter().enumerate() {
            assert!(route.address.len() <= MAX_ADDRESS_BYTES);
            assert_eq!(route.address.iter().last(), Some(Protocol::P2p(id)));
            assert!(!routes[..i].iter().any(|r| r.address == route.address));
            assert!(route.delay <= Duration::from_secs(60));
            bytes += route.address.len();
        }
        assert!(bytes <= MAX_PEER_BYTES);
        count += routes.len();
        total += bytes;
    }
    assert_eq!((store.routes, store.bytes), (count, total));
    assert!(count <= MAX_ROUTES && total <= MAX_BYTES);
}

#[tokio::test(start_paused = true)]
async fn relay_aliases_overlap_and_expire_without_read_refresh() {
    let mut book = Behaviour::new(AddressStore::default());
    let id = peer(1);
    let bare = addr(1)
        .with(Protocol::P2p(peer(2)))
        .with(Protocol::P2pCircuit);
    let full = bare.clone().with_p2p(id).unwrap();
    let conflict = bare.clone().with_p2p(peer(3)).unwrap();
    let store = book.store_mut();
    store.observe(id, &bare, LAN, TTL);
    store.observe(id, &full, WAN, TTL * 2);
    store.observe(id, &conflict, WAN, TTL * 4);
    store.observe(id, &bare, Source::Identify, TTL * 3);
    store.withdraw(id, &conflict, LAN);
    store.failed(id, &conflict);
    assert_eq!(store.routes, 1);
    assert_eq!(store.bytes, full.len());
    store.withdraw(id, &full, Source::Identify);
    tokio::time::advance(TTL).await;
    assert_eq!(
        book.address_of_peer(&id).unwrap().collect::<Vec<_>>(),
        [&full]
    );
    book.on_swarm_event(FromSwarm::NewExternalAddrOfPeer(NewExternalAddrOfPeer {
        peer_id: id,
        addr: &bare,
    }));
    tokio::time::advance(TTL).await;
    assert!(book.address_of_peer(&id).is_none());
    book.store_mut().observe(id, &full, LAN, TTL);
    book.store_mut().withdraw(id, &bare, LAN);
    assert!(book.store().peers.is_empty());
    check(book.store());
}

fn failure(store: &mut AddressStore, id: PeerId, error: DialError) {
    store.on_swarm_event(&FromSwarm::DialFailure(DialFailure {
        peer_id: Some(id),
        connection_id: ConnectionId::new_unchecked(1),
        error: &error,
    }));
}

#[tokio::test(start_paused = true)]
async fn transport_backoff_caps_and_success_resets_only_the_dialed_route() {
    let id = peer(1);
    let mut store = AddressStore::default();
    let a = addr(1).with_p2p(id).unwrap();
    let b = addr(2).with_p2p(id).unwrap();
    store.observe(id, &addr(1), LAN, TTL * 3);
    store.observe(id, &b, LAN, TTL * 3);
    for secs in [1, 2, 4, 8, 16, 32, 60, 60] {
        failure(
            &mut store,
            id,
            DialError::Transport(vec![(
                a.clone(),
                TransportError::MultiaddrNotSupported(a.clone()),
            )]),
        );
        store.observe(id, &addr(1), WAN, TTL);
        tokio::time::advance(Duration::from_secs(secs) - Duration::from_millis(1)).await;
        assert_eq!(selected(&store, id), std::slice::from_ref(&b));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(selected(&store, id), [a.clone(), b.clone()]);
    }
    failure(
        &mut store,
        id,
        DialError::WrongPeerId {
            obtained: peer(2),
            address: addr(1),
        },
    );
    assert!(store.addresses_of_peer(&peer(2)).is_none());
    assert_eq!(selected(&store, id), std::slice::from_ref(&b));
    store.on_swarm_event(&FromSwarm::ConnectionEstablished(ConnectionEstablished {
        peer_id: id,
        connection_id: ConnectionId::new_unchecked(2),
        endpoint: &ConnectedPoint::Dialer {
            address: addr(1),
            role_override: Endpoint::Dialer,
            port_use: PortUse::Reuse,
        },
        failed_addresses: &[addr(2)],
        other_established: 0,
    }));
    assert_eq!(selected(&store, id), std::slice::from_ref(&a));
    store.withdraw(id, &a, LAN);
    store.withdraw(id, &a, WAN);
    store.failed(id, &a);
    assert!(selected(&store, id).is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(selected(&store, id), [a, b.clone()]);
    tokio::time::advance(Duration::from_secs(599)).await;
    assert_eq!(selected(&store, id), [b]);
}

fn long(id: PeerId, n: u64, len: usize) -> Multiaddr {
    let base = addr(n);
    // Subtract the DNS code and its variable-length size prefix.
    let remaining = len - base.clone().with_p2p(id).unwrap().len() - 1;
    let padding = remaining - if remaining <= 128 { 1 } else { 2 };
    let bare = base.with(Protocol::Dns("x".repeat(padding).into()));
    assert_eq!(bare.clone().with_p2p(id).unwrap().len(), len);
    bare
}

#[tokio::test(start_paused = true)]
async fn address_and_peer_bytes_charge_the_suffix_before_admission() {
    let id = peer(1);
    let mut store = AddressStore::default();
    for i in 0..4 {
        store.observe(id, &long(id, i, MAX_ADDRESS_BYTES), LAN, TTL);
    }
    assert_eq!(store.bytes, MAX_PEER_BYTES);
    store.observe(id, &long(id, 4, MAX_ADDRESS_BYTES + 1), LAN, TTL);
    store.observe(id, &long(id, 5, 1024), LAN, TTL);
    assert_eq!(store.routes, 4);
    assert_eq!(
        store.peers[&id][0].address,
        long(id, 0, MAX_ADDRESS_BYTES).with_p2p(id).unwrap()
    );
    store.observe(id, &addr(6), LAN, TTL);
    assert_eq!(
        store.bytes,
        3 * MAX_ADDRESS_BYTES + addr(6).with_p2p(id).unwrap().len()
    );
    check(&store);
}

#[tokio::test(start_paused = true)]
async fn local_eviction_prefers_expired_then_backed_off_then_shortest_lived() {
    let id = peer(1);
    let mut store = AddressStore::default();
    for i in 0..8 {
        store.observe(id, &addr(i), LAN, TTL);
    }
    store.observe(id, &addr(4), LAN, Duration::from_secs(1));
    store.observe(id, &addr(6), LAN, TTL / 2);
    tokio::time::advance(Duration::from_secs(1)).await;
    store.failed(id, &addr(5));
    for (new, victim) in [(8, 4), (9, 5), (10, 6), (11, 0)] {
        store.observe(id, &addr(new), WAN, TTL);
        assert_eq!(store.routes, MAX_ROUTES_PER_PEER);
        assert!(!store.peers[&id]
            .iter()
            .any(|r| r.address == addr(victim).with_p2p(id).unwrap()));
        check(&store);
    }
}

#[tokio::test(start_paused = true)]
async fn global_pressure_evicts_routes_and_whole_peers_at_exact_limits() {
    for (size, per_peer) in [(100, 4), (128, 4), (256, 2)] {
        let mut store = AddressStore::default();
        for n in 0..MAX_PEERS as u16 {
            let id = peer(n);
            for i in 0..per_peer {
                store.observe(id, &long(id, i as u64, size), LAN, TTL);
            }
        }
        assert_eq!(store.bytes, MAX_PEERS * per_peer * size);
        assert_eq!(store.routes, MAX_PEERS * per_peer);
        assert!(store.bytes == MAX_BYTES || store.routes == MAX_ROUTES);
        assert_eq!(store.peers.len(), MAX_PEERS);
        check(&store);
        // Peer 2 would lose the tie with peer 5 if global eviction could
        // discard a route that this same report refreshes.
        let retry = long(peer(2), 0, size);
        store.failed(peer(2), &retry);
        store.failed(peer(5), &long(peer(5), 0, size));
        store.routed(peer(2), DhtSource::Wan, &[addr(10), retry.clone()]);
        assert_eq!(store.peers[&peer(5)].len(), per_peer - 1);
        assert_eq!(store.peers[&peer(2)].len(), per_peer + 1);
        assert!(!selected(&store, peer(2)).contains(&retry.with_p2p(peer(2)).unwrap()));
        check(&store);
        store.observe(peer(2000), &addr(1), LAN, TTL);
        assert!(!store.peers.contains_key(&peer(0)));
        assert_eq!(store.peers.len(), MAX_PEERS);
        check(&store);
    }
}

#[tokio::test(start_paused = true)]
async fn arbitrary_source_updates_match_independent_deadlines() {
    use rand::{rngs::StdRng, Rng, SeedableRng};

    let mut rng = StdRng::seed_from_u64(1042);
    let mut store = AddressStore::default();
    let id = peer(1);
    // Keep this model below eviction thresholds. Use integer ticks and
    // independent source rows instead of inspecting stored deadline slots.
    let mut ends = [[0; 6]; 3];
    let mut tick = 0;
    for _ in 0..10_000 {
        let row = rng.random_range(0..3);
        let source = [LAN, WAN, Source::Identify][row];
        let index = rng.random_range(0..6);
        let mut address = addr(index as u64);
        if rng.random() {
            address = address.with_p2p(id).unwrap();
        }
        match rng.random_range(0..5) {
            0 => {
                tick += 1;
                tokio::time::advance(Duration::from_secs(1)).await;
            }
            1 => {
                store.withdraw(id, &address, source);
                ends[row][index] = 0;
            }
            _ => {
                let seconds = rng.random_range(0..10);
                store.observe(id, &address, source, Duration::from_secs(seconds));
                ends[row][index] = tick + seconds;
            }
        }
        let actual = selected(&store, id);
        for i in 0..6 {
            assert_eq!(
                actual.contains(&addr(i as u64).with_p2p(id).unwrap()),
                ends.iter().any(|row| row[i] > tick)
            );
        }
        check(&store);
    }
}

#[tokio::test(start_paused = true)]
async fn sustained_duplicates_and_churn_leave_no_pending_work() {
    use rand::{rngs::StdRng, Rng, SeedableRng};
    let mut rng = StdRng::seed_from_u64(1038);
    let mut store = AddressStore::default();
    let bare = addr(1);
    let full = bare.clone().with_p2p(peer(1)).unwrap();
    for i in 0..100_000 {
        store.observe(peer(1), if i % 2 == 0 { &bare } else { &full }, LAN, TTL);
    }
    assert_eq!((store.routes, store.bytes), (1, full.len()));
    for _ in 0..10_000 {
        let id = peer(rng.random_range(0..4));
        let address = long(id, rng.random_range(0..16), rng.random_range(2..=5) * 100);
        match rng.random_range(0..6) {
            0 => store.withdraw(id, &address, LAN),
            1 => store.failed(id, &address),
            2 => tokio::time::advance(TTL / 4).await,
            _ => store.observe(id, &address, LAN, TTL),
        }
        check(&store);
    }
    assert!(store
        .poll(&mut Context::from_waker(std::task::Waker::noop()))
        .is_pending());
    assert!(AddressStore::default()
        .addresses_of_peer(&peer(1))
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn replay_cannot_cancel_backoff_and_restart_discards_ephemeral_state() {
    let id = peer(1);
    let mut store = AddressStore::default();
    for i in [1, 2] {
        store.observe(id, &addr(i), LAN, Duration::from_millis(100));
        store.failed(id, &addr(i));
    }
    store.withdraw(id, &addr(1), LAN);
    tokio::time::advance(Duration::from_millis(100)).await;
    for i in [1, 2] {
        store.observe(id, &addr(i), WAN, TTL);
    }
    assert!(selected(&store, id).is_empty());
    tokio::time::advance(Duration::from_millis(900)).await;
    assert_eq!(selected(&store, id).len(), 2);
    store.failed(id, &addr(1));
    store = AddressStore::default();
    assert!(selected(&store, id).is_empty());
    store.observe(id, &addr(1), LAN, TTL);
    assert_eq!(selected(&store, id), [addr(1).with_p2p(id).unwrap()]);
}

#[tokio::test(start_paused = true)]
async fn identify_replaces_only_its_own_evidence_and_kad_sources_age_independently() {
    let mut store = AddressStore::default();
    let id = peer(1);
    let a = addr(1).with_p2p(id).unwrap();
    let b = addr(2).with_p2p(id).unwrap();
    store.identify(id, &[addr(1), addr(2), addr(3)]);
    store.routed(id, DhtSource::Lan, &[a.clone(), addr(1)]);
    tokio::time::advance(KAD_TTL / 2).await;
    store.routed(id, DhtSource::Wan, &[addr(1)]);
    store.identify(id, std::slice::from_ref(&b));
    assert_eq!(selected(&store, id), [a.clone(), b.clone()]);
    tokio::time::advance(KAD_TTL / 2).await;
    assert_eq!(selected(&store, id), [a, b.clone()]);
    tokio::time::advance(KAD_TTL / 2).await;
    assert_eq!(selected(&store, id), std::slice::from_ref(&b));
    tokio::time::advance(IDENTIFY_TTL - KAD_TTL).await;
    assert!(selected(&store, id).is_empty());
}

#[test]
fn one_report_admits_only_a_bounded_set_of_distinct_valid_routes() {
    let id = peer(1);
    let mut input = vec![addr(1).with_p2p(peer(2)).unwrap(), addr(1), addr(1)];
    input.extend((2..1000).map(addr));
    let mut store = AddressStore::default();
    store.identify(id, &input);
    assert_eq!(
        selected(&store, id),
        (1..=8)
            .map(|i| addr(i).with_p2p(id).unwrap())
            .collect::<Vec<_>>()
    );
    store.identify(id, &[]);
    assert!(store.peers.is_empty());
    check(&store);
}

#[tokio::test(start_paused = true)]
async fn repeated_batches_preserve_backoff_under_pressure() {
    let id = peer(1);
    for identify in [false, true] {
        for first in [false, true] {
            let mut store = AddressStore::default();
            let routes: Vec<_> = (0..MAX_ROUTES_PER_PEER as u64).map(addr).collect();
            store.routed(id, DhtSource::Lan, &routes);
            store.failed(id, &addr(0));
            let mut update = [addr(99), addr(0).with_p2p(id).unwrap()];
            if first {
                update.reverse();
            }
            for _ in 0..2 {
                if identify {
                    store.identify(id, &update);
                } else {
                    store.routed(id, DhtSource::Wan, &update);
                }
                let candidates = selected(&store, id);
                assert!(!candidates.contains(&addr(0).with_p2p(id).unwrap()));
                assert!(candidates.contains(&addr(99).with_p2p(id).unwrap()));
                check(&store);
            }
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(selected(&store, id).contains(&addr(0).with_p2p(id).unwrap()));
        }
    }
}
