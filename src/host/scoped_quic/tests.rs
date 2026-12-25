//! Exercise the real Host QUIC transport with local peers.
#[cfg(target_os = "linux")]
mod overlap;

use std::{
    collections::{HashMap, HashSet},
    net::{SocketAddr, SocketAddrV4},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use super::*;
use crate::host::{
    scoped_dial::{DiscoveryCandidate, DiscoveryDials, ScopedTransport, QUIC_PROBATION},
    BehaviourEvent, DhtSource,
};
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::{
    core::ConnectedPoint,
    identity::Keypair,
    swarm::{
        dial_opts::{DialOpts, PeerCondition},
        DialError, NetworkBehaviour, SwarmEvent,
    },
    StreamProtocol, Swarm,
};
use tokio::{sync::oneshot, time::timeout};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const TEST_PROTOCOL: StreamProtocol = StreamProtocol::new("/ww/test/scoped-quic");

fn index() -> NonZeroU32 {
    let name = if cfg!(target_os = "macos") {
        "lo0"
    } else {
        "lo"
    };
    NonZeroU32::new(nix::net::if_::if_nametoindex(name).unwrap()).unwrap()
}

fn host() -> Net {
    Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap()
}

fn quic_addr(target: SocketAddrV4) -> Multiaddr {
    Multiaddr::from(*target.ip())
        .with(Protocol::Udp(target.port()))
        .with(Protocol::QuicV1)
}

fn tcp_addr(target: SocketAddrV4) -> Multiaddr {
    Multiaddr::from(*target.ip()).with(Protocol::Tcp(target.port()))
}

fn ip_port(multiaddr: &Multiaddr) -> SocketAddrV4 {
    let mut iter = multiaddr.iter();
    let Some(Protocol::Ip4(ip)) = iter.next() else {
        panic!("expected IPv4 address in {multiaddr}");
    };
    match iter.next() {
        Some(Protocol::Udp(port)) | Some(Protocol::Tcp(port)) => SocketAddrV4::new(ip, port),
        other => panic!("expected UDP or TCP port in {multiaddr}: {other:?}"),
    }
}

fn is_quic(multiaddr: &Multiaddr) -> bool {
    multiaddr
        .iter()
        .any(|protocol| protocol == Protocol::QuicV1)
}

fn is_tcp(multiaddr: &Multiaddr) -> bool {
    multiaddr
        .iter()
        .any(|protocol| matches!(protocol, Protocol::Tcp(_)))
}

async fn listen_quic<B: NetworkBehaviour>(swarm: &mut Swarm<B>) -> SocketAddrV4 {
    let id = swarm
        .listen_on("/ip4/127.0.0.1/udp/0/quic-v1".parse().unwrap())
        .unwrap();
    loop {
        if let SwarmEvent::NewListenAddr {
            listener_id,
            address,
            ..
        } = swarm.select_next_some().await
        {
            if listener_id == id {
                assert!(is_quic(&address));
                return ip_port(&address);
            }
        }
    }
}

async fn listen_tcp<B: NetworkBehaviour>(swarm: &mut Swarm<B>) -> SocketAddrV4 {
    let id = swarm
        .listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .unwrap();
    loop {
        if let SwarmEvent::NewListenAddr {
            listener_id,
            address,
            ..
        } = swarm.select_next_some().await
        {
            if listener_id == id {
                assert!(is_tcp(&address));
                return ip_port(&address);
            }
        }
    }
}

async fn drive<B: NetworkBehaviour>(mut swarm: Swarm<B>) {
    loop {
        swarm.select_next_some().await;
    }
}

async fn capture_established<B: NetworkBehaviour + Send + 'static>(
    mut swarm: Swarm<B>,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::UnboundedReceiver<(PeerId, ConnectedPoint)>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        loop {
            if let SwarmEvent::ConnectionEstablished {
                peer_id, endpoint, ..
            } = swarm.select_next_some().await
            {
                let _ = tx.send((peer_id, endpoint));
            }
        }
    });
    (task, rx)
}

fn count_established<B: NetworkBehaviour + Send + 'static>(
    mut swarm: Swarm<B>,
) -> (tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
    let active = Arc::new(AtomicUsize::new(0));
    let count = active.clone();
    let task = tokio::spawn(async move {
        loop {
            match swarm.select_next_some().await {
                SwarmEvent::ConnectionEstablished { .. } => {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                SwarmEvent::ConnectionClosed { .. } => {
                    count.fetch_sub(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
    });
    (task, active)
}

#[derive(Debug)]
enum DialOutcome {
    Established(PeerId, ConnectedPoint),
    Failed(DialError),
}

async fn settle(n: &mut Net, ids: &[ConnectionId]) -> HashMap<ConnectionId, DialOutcome> {
    let mut outcomes = HashMap::new();
    while outcomes.len() < ids.len() {
        match n.swarm.select_next_some().await {
            SwarmEvent::ConnectionEstablished {
                connection_id,
                peer_id,
                endpoint,
                ..
            } if ids.contains(&connection_id) => {
                outcomes.insert(connection_id, DialOutcome::Established(peer_id, endpoint));
            }
            SwarmEvent::OutgoingConnectionError {
                connection_id,
                error,
                ..
            } if ids.contains(&connection_id) => {
                outcomes.insert(connection_id, DialOutcome::Failed(error));
            }
            _ => {}
        }
    }
    outcomes
}

fn assert_drained(n: &Net) {
    let stream = &n.swarm.behaviour().stream;
    assert!(stream.dispatch.slot_is_empty());
    assert!(stream.quic_dispatch.slot_is_empty());
    assert_eq!(stream.pending_dials(), (0, 0));
    assert_eq!(
        n.swarm
            .network_info()
            .connection_counters()
            .num_pending_outgoing(),
        0
    );
}

async fn silent_udp() -> (tokio::net::UdpSocket, SocketAddrV4) {
    let socket = tokio::net::UdpSocket::bind((LOCAL, 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    (socket, SocketAddrV4::new(LOCAL, port))
}

async fn first_datagram(socket: &tokio::net::UdpSocket) -> SocketAddrV4 {
    let mut buf = [0u8; 2048];
    let (_, source) = timeout(Duration::from_secs(2), socket.recv_from(&mut buf))
        .await
        .expect("no QUIC datagram")
        .unwrap();
    source_v4(source)
}

fn source_v4(source: SocketAddr) -> SocketAddrV4 {
    let SocketAddr::V4(source) = source else {
        panic!("expected IPv4 source, got {source}");
    };
    source
}

async fn wait_all_sockets_closed(
    entries: &[(SocketAddrV4, Instant)],
    limit: Duration,
) -> Vec<Duration> {
    let started = Instant::now();
    let mut elapsed: Vec<Option<Duration>> = vec![None; entries.len()];
    while elapsed.iter().any(Option::is_none) {
        for (slot, (address, since)) in elapsed.iter_mut().zip(entries) {
            if slot.is_none() {
                if let Ok(socket) = tokio::net::UdpSocket::bind(SocketAddr::from(*address)).await {
                    drop(socket);
                    *slot = Some(since.elapsed());
                }
            }
        }
        if elapsed.iter().all(Option::is_some) {
            break;
        }
        if started.elapsed() >= limit {
            panic!("scoped sockets were retained past {limit:?}: {elapsed:?}");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    elapsed
        .into_iter()
        .map(|duration| duration.expect("socket released"))
        .collect()
}

async fn wait_sockets_closed(
    first: (SocketAddrV4, Instant),
    second: (SocketAddrV4, Instant),
    limit: Duration,
) -> (Duration, Duration) {
    let elapsed = wait_all_sockets_closed(&[first, second], limit).await;
    (elapsed[0], elapsed[1])
}

fn expect_cancelled(outcome: &DialOutcome) {
    let DialOutcome::Failed(DialError::Transport(errors)) = outcome else {
        panic!("expected transport cancellation, got {outcome:?}");
    };
    let [(_, TransportError::Other(error))] = errors.as_slice() else {
        panic!("expected one transport error, got {errors:?}");
    };
    assert_eq!(error.to_string(), "scoped QUIC dial cancelled");
}

#[tokio::test]
async fn scoped_quic_authenticates_and_carries_a_stream() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));
        let mut n = host();
        let local = n.local_peer_id();
        let stop = CancellationToken::new();
        let id = n
            .dial_scoped_quic(peer, target, index(), LOCAL, &stop)
            .unwrap();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        match outcome {
            DialOutcome::Established(established, endpoint) => {
                assert_eq!(established, peer);
                let ConnectedPoint::Dialer { address, .. } = endpoint else {
                    panic!("expected dialer endpoint");
                };
                assert!(is_quic(&address));
                assert_eq!(ip_port(&address), target);
            }
            other => panic!("unexpected outcome {other:?}"),
        }
        assert_drained(&n);

        let mut control = n.stream_control();
        let probe = async {
            let mut out = control.open_stream(peer, TEST_PROTOCOL).await.unwrap();
            out.write_all(b"ok").await.unwrap();
            out.flush().await.unwrap();
            let (sender, mut input) = incoming.next().await.unwrap();
            assert_eq!(sender, local);
            let mut bytes = [0; 2];
            input.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"ok");
        };
        tokio::pin!(probe);
        loop {
            tokio::select! {
                () = &mut probe => break,
                event = n.swarm.select_next_some() => assert!(!matches!(event,
                    SwarmEvent::Dialing { .. } | SwarmEvent::ConnectionClosed { .. }
                )),
            }
        }
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("scoped QUIC stream stalled");
}

#[tokio::test]
async fn scoped_quic_reports_identify_protocol_compatibility() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));
        let mut n = host();
        let stop = CancellationToken::new();
        let id = n
            .dial_scoped_quic(peer, target, index(), LOCAL, &stop)
            .unwrap();
        let mut established = false;
        let mut identified = false;
        while !(established && identified) {
            match n.swarm.select_next_some().await {
                SwarmEvent::ConnectionEstablished {
                    connection_id,
                    peer_id,
                    endpoint,
                    ..
                } if connection_id == id => {
                    assert_eq!(peer_id, peer);
                    assert!(matches!(endpoint, ConnectedPoint::Dialer { .. }));
                    established = true;
                }
                SwarmEvent::Behaviour(BehaviourEvent::Identify(
                    libp2p::identify::Event::Received { peer_id, info, .. },
                )) if peer_id == peer => {
                    assert_eq!(info.protocol_version, "wetware/0.1.0");
                    assert!(info
                        .listen_addrs
                        .iter()
                        .any(|addr| { is_quic(addr) && ip_port(addr) == target }));
                    identified = true;
                }
                SwarmEvent::OutgoingConnectionError { error, .. } => {
                    panic!("scoped QUIC dial failed: {error}");
                }
                _ => {}
            }
        }
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("Identify exchange stalled");
}

#[tokio::test]
async fn scoped_quic_rejects_wrong_peer_and_preserves_ordinary_dialing() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));
        let mut n = host();
        let stop = CancellationToken::new();

        let wrong = n
            .dial_scoped_quic(PeerId::random(), target, index(), LOCAL, &stop)
            .unwrap();
        match settle(&mut n, &[wrong]).await.remove(&wrong).unwrap() {
            DialOutcome::Failed(DialError::WrongPeerId { obtained, .. }) => {
                assert_eq!(obtained, peer);
            }
            other => panic!("expected WrongPeerId, got {other:?}"),
        }
        assert!(n.swarm.behaviour().stream.candidates(&peer).is_empty());

        let missing = NonZeroU32::new(i32::MAX as u32).unwrap();
        let failed = n
            .dial_scoped_quic(peer, target, missing, LOCAL, &stop)
            .unwrap();
        assert!(matches!(
            settle(&mut n, &[failed]).await.remove(&failed).unwrap(),
            DialOutcome::Failed(DialError::Transport(_))
        ));
        assert_drained(&n);

        n.swarm.behaviour_mut().stream.store_mut().routed(
            peer,
            DhtSource::Lan,
            &[quic_addr(target)],
        );
        let routes = n.swarm.behaviour().stream.candidates(&peer);
        assert_eq!(routes.len(), 1);
        let dial = DialOpts::peer_id(peer).addresses(routes).build();
        let ordinary = dial.connection_id();
        n.swarm.dial(dial).unwrap();
        match settle(&mut n, &[ordinary]).await.remove(&ordinary).unwrap() {
            DialOutcome::Established(established, _) => assert_eq!(established, peer),
            other => panic!("ordinary dial failed: {other:?}"),
        }
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("ordinary control failed");
}

#[tokio::test]
async fn scoped_quic_child_cancellation_releases_its_socket_and_spares_a_sibling() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let (server_task, mut established_on_server) = capture_established(server.swarm).await;
        let (silent, silent_target) = silent_udp().await;
        let mut n = host();
        let generation = CancellationToken::new();
        let child = generation.child_token();
        let first = n
            .dial_scoped_quic(PeerId::random(), silent_target, index(), LOCAL, &child)
            .unwrap();
        let source = first_datagram(&silent).await;
        assert!(
            tokio::net::UdpSocket::bind(SocketAddr::from(source))
                .await
                .is_err(),
            "attempt socket {source} should still be bound"
        );
        let second = n
            .dial_scoped_quic(peer, target, index(), LOCAL, &generation)
            .unwrap();
        let cancelled_at = Instant::now();
        child.cancel();
        let outcomes = settle(&mut n, &[first, second]).await;
        expect_cancelled(&outcomes[&first]);
        assert!(
            tokio::net::UdpSocket::bind(SocketAddr::from(source))
                .await
                .is_err(),
            "QUIC close drain should retain the socket briefly"
        );
        match &outcomes[&second] {
            DialOutcome::Established(established, _) => assert_eq!(*established, peer),
            other => panic!("sibling failed: {other:?}"),
        }
        assert_drained(&n);
        assert!(n.swarm.is_connected(&peer));

        let (established_peer, endpoint) =
            timeout(Duration::from_secs(2), established_on_server.recv())
                .await
                .expect("server did not observe the scoped connection")
                .unwrap();
        assert_eq!(established_peer, n.local_peer_id());
        let ConnectedPoint::Listener { send_back_addr, .. } = endpoint else {
            panic!("server endpoint should be a listener");
        };
        let second_source = ip_port(&send_back_addr);
        let closed_at = Instant::now();
        assert!(n.swarm.close_connection(second));
        let closed = async {
            loop {
                if let SwarmEvent::ConnectionClosed { connection_id, .. } =
                    n.swarm.select_next_some().await
                {
                    if connection_id == second {
                        break;
                    }
                }
            }
        };
        timeout(Duration::from_secs(2), closed)
            .await
            .expect("connection did not close");
        assert_drained(&n);
        let (cancelled_retained, closed_retained) = wait_sockets_closed(
            (source, cancelled_at),
            (second_source, closed_at),
            Duration::from_secs(8),
        )
        .await;
        println!(
            "pending cancelled socket released after {cancelled_retained:?}; established close socket after {closed_retained:?}"
        );
        server_task.abort();
    })
    .await
    .expect("sibling attempt stalled");
}

#[tokio::test]
async fn shared_scoped_budget_releases_retired_quic_attempts_and_keeps_admitted_session() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));
        let (_silent, silent_target) = silent_udp().await;
        let mut n = host();
        let local = n.local_peer_id();
        let stop = CancellationToken::new();
        let limit = crate::host::scoped_tcp::MAX_PENDING;
        let mut pending = Vec::with_capacity(limit);
        for _ in 0..limit {
            let id = n
                .dial_scoped_quic_within(
                    PeerId::random(),
                    silent_target,
                    index(),
                    LOCAL,
                    &stop.child_token(),
                    Duration::from_secs(30),
                )
                .unwrap();
            assert!(!pending.contains(&id));
            pending.push(id);
        }
        // One shared budget covers both scoped transports.
        let next = CancellationToken::new();
        let error = n
            .dial_scoped_tcp(peer, target, index(), LOCAL, &next)
            .unwrap_err();
        assert!(
            error.to_string().contains("scoped dial limit reached"),
            "unexpected error: {error}"
        );
        assert!(n
            .dial_scoped_quic_within(peer, target, index(), LOCAL, &next, Duration::from_secs(1))
            .is_err());

        // The scoped budget leaves ordinary QUIC capacity available.
        let mut other = host();
        let other_peer = other.local_peer_id();
        let other_target = listen_quic(&mut other.swarm).await;
        let other_task = tokio::spawn(drive(other.swarm));
        let dial = DialOpts::peer_id(other_peer)
            .addresses(vec![quic_addr(other_target)])
            .build();
        let ordinary = dial.connection_id();
        n.swarm.dial(dial).unwrap();
        match settle(&mut n, &[ordinary]).await.remove(&ordinary).unwrap() {
            DialOutcome::Established(established, _) => assert_eq!(established, other_peer),
            other => panic!("ordinary QUIC dial failed: {other:?}"),
        }

        stop.cancel();
        // Cancelled attempts count against the budget until the Swarm reports
        // the terminal events, even if their tasks already stopped.
        assert!(n
            .dial_scoped_quic_within(peer, target, index(), LOCAL, &next, Duration::from_secs(1))
            .is_err());
        let outcomes = settle(&mut n, &pending).await;
        for id in &pending {
            expect_cancelled(&outcomes[id]);
        }
        assert_drained(&n);

        let id = n
            .dial_scoped_quic(peer, target, index(), LOCAL, &next)
            .unwrap();
        match settle(&mut n, &[id]).await.remove(&id).unwrap() {
            DialOutcome::Established(established, _) => assert_eq!(established, peer),
            other => panic!("replacement scoped QUIC dial failed: {other:?}"),
        }
        assert_drained(&n);
        assert!(n.swarm.behaviour().stream.candidates(&peer).is_empty());

        next.cancel();
        assert!(n.swarm.is_connected(&peer));
        assert!(n.swarm.is_connected(&other_peer));
        // Retirement after admission leaves the established connection usable.
        let mut control = n.stream_control();
        let probe = async {
            let mut out = control.open_stream(peer, TEST_PROTOCOL).await.unwrap();
            out.write_all(b"ok").await.unwrap();
            out.flush().await.unwrap();
            let (sender, mut input) = incoming.next().await.unwrap();
            assert_eq!(sender, local);
            let mut bytes = [0; 2];
            input.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"ok");
        };
        tokio::pin!(probe);
        loop {
            tokio::select! {
                () = &mut probe => break,
                event = n.swarm.select_next_some() => assert!(!matches!(event,
                    SwarmEvent::Dialing { .. } | SwarmEvent::ConnectionEstablished { .. }
                    | SwarmEvent::ConnectionClosed { .. }
                )),
            }
        }
        other_task.abort();
        server_task.abort();
    })
    .await
    .expect("generation cleanup stalled");
}

#[tokio::test]
async fn pending_scoped_quic_shares_duplicate_suppression_and_allows_one_ordinary_dial() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));
        let (_silent, quic_target) = silent_udp().await;
        let mut n = host();
        let stop = CancellationToken::new();
        let quic_id = n
            .dial_scoped_quic(peer, quic_target, index(), LOCAL, &stop)
            .unwrap();
        let condition = n.swarm.behaviour().stream.ordinary_condition(peer);
        assert!(matches!(condition, PeerCondition::Disconnected));
        assert!(matches!(
            n.swarm
                .behaviour()
                .stream
                .ordinary_condition(PeerId::random()),
            PeerCondition::DisconnectedAndNotDialing
        ));
        // A duplicate scoped TCP dial for the same peer is rejected by the
        // shared Swarm dial condition, without leaking its pending entry.
        let duplicate = n.dial_scoped_tcp(peer, tcp_target, index(), LOCAL, &stop);
        assert!(duplicate
            .unwrap_err()
            .to_string()
            .contains("dial condition"));
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        // One ordinary dial can still proceed while the scoped QUIC attempt is pending.
        let dial = DialOpts::peer_id(peer)
            .condition(condition)
            .addresses(vec![tcp_addr(tcp_target)])
            .build();
        let ordinary = dial.connection_id();
        n.swarm.dial(dial).unwrap();
        match settle(&mut n, &[ordinary]).await.remove(&ordinary).unwrap() {
            DialOutcome::Established(established, ConnectedPoint::Dialer { address, .. }) => {
                assert_eq!(established, peer);
                assert!(is_tcp(&address));
                assert_eq!(ip_port(&address), tcp_target);
            }
            other => panic!("ordinary dial with pending scoped QUIC failed: {other:?}"),
        }
        assert!(n.swarm.is_connected(&peer));
        stop.cancel();
        let outcome = settle(&mut n, &[quic_id]).await.remove(&quic_id).unwrap();
        expect_cancelled(&outcome);
        assert_drained(&n);
        assert!(n.swarm.is_connected(&peer));
        server_task.abort();
    })
    .await
    .expect("duplicate or ordinary dial stalled");
}

#[tokio::test]
async fn late_authenticated_quic_result_is_denied_and_closes_its_muxer() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let (server_task, active) = count_established(server.swarm);
        let mut n = host();
        let stop = CancellationToken::new();
        let id = n
            .dial_scoped_quic(peer, target, index(), LOCAL, &stop)
            .unwrap();
        // The pool task completes the handshake independently of Swarm polling.
        timeout(
            Duration::from_secs(2),
            n.swarm.behaviour().stream.quic_dispatch.upgraded.notified(),
        )
        .await
        .expect("QUIC upgrade did not complete");
        stop.cancel();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        assert!(
            matches!(outcome, DialOutcome::Failed(DialError::Denied { .. })),
            "expected late denial, got {outcome:?}"
        );
        let drain = async {
            while active.load(Ordering::SeqCst) != 0 {
                tokio::select! {
                    _ = n.swarm.select_next_some() => {},
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {},
                }
            }
        };
        timeout(Duration::from_secs(2), drain)
            .await
            .expect("denied muxer did not close on the peer");
        assert_eq!(
            n.swarm
                .network_info()
                .connection_counters()
                .num_connections(),
            0
        );
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("late denial stalled");
}

#[tokio::test]
async fn scoped_quic_policy_denial_closes_its_muxer_and_keeps_limits_authoritative() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let (server_task, active) = count_established(server.swarm);
        let mut n = host();
        let limits = n.swarm.behaviour_mut().connection_limits.limits_mut();
        let saved = limits.clone();
        *limits = saved.clone().with_max_established_outgoing(Some(0));
        let stop = CancellationToken::new();
        let id = n
            .dial_scoped_quic(peer, target, index(), LOCAL, &stop)
            .unwrap();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        *n.swarm.behaviour_mut().connection_limits.limits_mut() = saved;
        assert!(
            matches!(outcome, DialOutcome::Failed(DialError::Denied { .. })),
            "expected policy denial, got {outcome:?}"
        );
        let drain = async {
            while active.load(Ordering::SeqCst) != 0 {
                tokio::select! {
                    _ = n.swarm.select_next_some() => {},
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {},
                }
            }
        };
        timeout(Duration::from_secs(2), drain)
            .await
            .expect("denied muxer did not close on the peer");
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("policy denial stalled");
}

async fn assert_no_tcp_established(
    established: &mut tokio::sync::mpsc::UnboundedReceiver<(PeerId, ConnectedPoint)>,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return;
        }
        match timeout(remaining, established.recv()).await {
            Err(_) | Ok(None) => return,
            Ok(Some((_, ConnectedPoint::Listener { local_addr, .. }))) if is_tcp(&local_addr) => {
                panic!("unexpected TCP fallback to {local_addr}");
            }
            Ok(Some(_)) => {}
        }
    }
}

#[tokio::test]
async fn discovery_dials_quic_only_and_tcp_only_candidates() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let quic_target = listen_quic(&mut server.swarm).await;
        let (server_task, mut established) = capture_established(server.swarm).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default().with_probation(Duration::from_secs(5));
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation)
            .transport(ScopedTransport::QuicV1, quic_target);
        let id = dials.start(&mut n, candidate).unwrap();
        assert_eq!(dials.len(), 1);
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        match outcome {
            DialOutcome::Established(established, ConnectedPoint::Dialer { address, .. }) => {
                assert_eq!(established, peer);
                assert!(is_quic(&address));
                assert_eq!(ip_port(&address), quic_target);
            }
            other => panic!("QUIC-only candidate failed: {other:?}"),
        }
        dials.succeeded(id);
        assert_eq!(dials.len(), 0);
        let (established_peer, endpoint) = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(established_peer, n.local_peer_id());
        let ConnectedPoint::Listener { local_addr, .. } = endpoint else {
            panic!("server endpoint should be a listener");
        };
        assert!(is_quic(&local_addr));
        assert_eq!(ip_port(&local_addr), quic_target);
        assert_drained(&n);
        server_task.abort();

        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, mut established) = capture_established(server.swarm).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default();
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation)
            .transport(ScopedTransport::Tcp, tcp_target);
        let id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        match outcome {
            DialOutcome::Established(established, ConnectedPoint::Dialer { address, .. }) => {
                assert_eq!(established, peer);
                assert!(is_tcp(&address));
                assert_eq!(ip_port(&address), tcp_target);
            }
            other => panic!("TCP-only candidate failed: {other:?}"),
        }
        dials.succeeded(id);
        assert_eq!(dials.len(), 0);
        let (established_peer, endpoint) = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(established_peer, n.local_peer_id());
        let ConnectedPoint::Listener { local_addr, .. } = endpoint else {
            panic!("server endpoint should be a listener");
        };
        assert!(is_tcp(&local_addr));
        assert_eq!(ip_port(&local_addr), tcp_target);
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("transport-specific discovery dial stalled");
}

#[tokio::test]
async fn discovery_prefers_quic_when_both_transports_are_eligible() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let quic_target = listen_quic(&mut server.swarm).await;
        let tcp_target = listen_tcp(&mut server.swarm).await;
        assert_ne!(quic_target.port(), tcp_target.port());
        let (server_task, mut established) = capture_established(server.swarm).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default().with_probation(Duration::from_secs(5));
        let started = Instant::now();
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation)
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        let elapsed = started.elapsed();
        match outcome {
            DialOutcome::Established(established, ConnectedPoint::Dialer { address, .. }) => {
                assert_eq!(established, peer);
                assert!(is_quic(&address));
                assert_eq!(ip_port(&address), quic_target);
            }
            other => panic!("both-transport candidate failed: {other:?}"),
        }
        dials.succeeded(id);
        assert_eq!(dials.len(), 0);
        let (established_peer, endpoint) = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(established_peer, n.local_peer_id());
        let ConnectedPoint::Listener { local_addr, .. } = endpoint else {
            panic!("server endpoint should be a listener");
        };
        assert!(is_quic(&local_addr));
        assert_eq!(ip_port(&local_addr), quic_target);
        assert_no_tcp_established(&mut established).await;
        println!("scoped QUIC loopback handshake {elapsed:?}");
        assert!(elapsed < Duration::from_secs(5));
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("QUIC preference stalled");
}

#[tokio::test]
async fn discovery_falls_back_to_tcp_once_after_quic_probation() {
    timeout(Duration::from_secs(10), async {
        let (_silent, quic_target) = silent_udp().await;
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, mut established) = capture_established(server.swarm).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default();
        let started = Instant::now();
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation)
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let quic_id = dials.start(&mut n, candidate).unwrap();
        assert_eq!(dials.len(), 1);
        let outcomes = settle(&mut n, &[quic_id]).await;
        let quic_elapsed = started.elapsed();
        let DialOutcome::Failed(error) = &outcomes[&quic_id] else {
            panic!("expected QUIC probation failure, got {:?}", outcomes[&quic_id]);
        };
        assert!(matches!(error, DialError::Transport(_)));
        assert!(quic_elapsed + Duration::from_millis(1) >= QUIC_PROBATION);
        let tcp_id = dials
            .failed(&mut n, quic_id, error)
            .unwrap()
            .expect("TCP fallback should start");
        assert_ne!(tcp_id, quic_id);
        assert_eq!(dials.len(), 1);
        assert!(dials.failed(&mut n, quic_id, error).unwrap().is_none());
        let outcomes = settle(&mut n, &[tcp_id]).await;
        let fallback_elapsed = started.elapsed();
        match &outcomes[&tcp_id] {
            DialOutcome::Established(established, ConnectedPoint::Dialer { address, .. }) => {
                assert_eq!(*established, peer);
                assert!(is_tcp(address));
                assert_eq!(ip_port(address), tcp_target);
            }
            other => panic!("TCP fallback failed: {other:?}"),
        }
        dials.succeeded(tcp_id);
        assert_eq!(dials.len(), 0);
        println!(
            "scoped QUIC probation failed after {quic_elapsed:?}; TCP fallback established after {fallback_elapsed:?}"
        );
        assert!(fallback_elapsed >= quic_elapsed);
        assert!(fallback_elapsed < Duration::from_secs(5));
        let (established_peer, endpoint) = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(established_peer, n.local_peer_id());
        let ConnectedPoint::Listener { local_addr, .. } = endpoint else {
            panic!("server endpoint should be a listener");
        };
        assert!(is_tcp(&local_addr));
        assert_eq!(ip_port(&local_addr), tcp_target);
        assert_no_tcp_established(&mut established).await;
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("TCP fallback stalled");
}

#[tokio::test]
async fn discovery_does_not_fall_back_after_retirement_or_interface_failure() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, mut established) = capture_established(server.swarm).await;
        let (_silent, quic_target) = silent_udp().await;

        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default();
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation.clone())
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let id = dials.start(&mut n, candidate).unwrap();
        generation.cancel();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        let DialOutcome::Failed(error) = &outcome else {
            panic!("expected cancellation, got {outcome:?}");
        };
        assert!(matches!(error, DialError::Transport(_)));
        assert!(dials.failed(&mut n, id, error).unwrap().is_none());
        assert_eq!(dials.len(), 0);
        assert_no_tcp_established(&mut established).await;
        assert_drained(&n);

        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default();
        let missing = NonZeroU32::new(i32::MAX as u32).unwrap();
        let candidate = DiscoveryCandidate::new(peer, missing, LOCAL, generation)
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        let DialOutcome::Failed(error) = &outcome else {
            panic!("expected interface failure, got {outcome:?}");
        };
        assert!(matches!(error, DialError::Transport(_)));
        assert!(dials.failed(&mut n, id, error).unwrap().is_none());
        assert_eq!(dials.len(), 0);
        assert_no_tcp_established(&mut established).await;
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("no-fallback boundaries stalled");
}

#[tokio::test]
async fn discovery_does_not_fall_back_on_identity_or_policy_failure() {
    timeout(Duration::from_secs(10), async {
        // Wrong authenticated identity: no TCP fallback even though TCP is eligible.
        let mut server = host();
        let server_peer = server.local_peer_id();
        let quic_target = listen_quic(&mut server.swarm).await;
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, mut established) = capture_established(server.swarm).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default().with_probation(Duration::from_secs(5));
        let wrong_peer = PeerId::random();
        let candidate = DiscoveryCandidate::new(wrong_peer, index(), LOCAL, generation)
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        let DialOutcome::Failed(error) = outcome else {
            panic!("expected identity failure");
        };
        assert!(
            matches!(error, DialError::WrongPeerId { obtained, .. } if obtained == server_peer)
        );
        assert!(dials.failed(&mut n, id, &error).unwrap().is_none());
        assert_eq!(dials.len(), 0);
        assert_no_tcp_established(&mut established).await;
        assert_drained(&n);
        server_task.abort();

        // Policy denial on QUIC: no TCP fallback.
        let mut server = host();
        let peer = server.local_peer_id();
        let quic_target = listen_quic(&mut server.swarm).await;
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, mut established) = capture_established(server.swarm).await;
        let mut n = host();
        let limits = n.swarm.behaviour_mut().connection_limits.limits_mut();
        let saved = limits.clone();
        *limits = saved.clone().with_max_established_outgoing(Some(0));
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default().with_probation(Duration::from_secs(5));
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation)
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
        *n.swarm.behaviour_mut().connection_limits.limits_mut() = saved;
        let DialOutcome::Failed(error) = outcome else {
            panic!("expected policy denial");
        };
        assert!(matches!(error, DialError::Denied { .. }));
        assert!(dials.failed(&mut n, id, &error).unwrap().is_none());
        assert_eq!(dials.len(), 0);
        assert_no_tcp_established(&mut established).await;
        assert_drained(&n);
        server_task.abort();

        // Policy denial on the TCP fallback: the attempt ends with no retry.
        let (_silent, quic_target) = silent_udp().await;
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, active) = count_established(server.swarm);
        let mut n = host();
        let limits = n.swarm.behaviour_mut().connection_limits.limits_mut();
        let saved = limits.clone();
        *limits = saved.clone().with_max_established_outgoing(Some(0));
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default();
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation)
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let quic_id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[quic_id]).await.remove(&quic_id).unwrap();
        let DialOutcome::Failed(error) = outcome else {
            panic!("expected QUIC probation failure");
        };
        assert!(matches!(error, DialError::Transport(_)));
        let tcp_id = dials
            .failed(&mut n, quic_id, &error)
            .unwrap()
            .expect("TCP fallback should start");
        let outcome = settle(&mut n, &[tcp_id]).await.remove(&tcp_id).unwrap();
        *n.swarm.behaviour_mut().connection_limits.limits_mut() = saved;
        let DialOutcome::Failed(error) = outcome else {
            panic!("expected TCP fallback policy denial");
        };
        assert!(matches!(error, DialError::Denied { .. }));
        assert!(dials.failed(&mut n, tcp_id, &error).unwrap().is_none());
        assert_eq!(dials.len(), 0);
        let drain = async {
            while active.load(Ordering::SeqCst) != 0 {
                tokio::select! {
                    _ = n.swarm.select_next_some() => {},
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {},
                }
            }
        };
        timeout(Duration::from_secs(2), drain)
            .await
            .expect("denied fallback muxer did not close on the peer");
        assert_drained(&n);
        server_task.abort();
    })
    .await
    .expect("identity or policy fallback boundary stalled");
}

#[tokio::test]
async fn repeated_retired_generations_accumulate_draining_sockets_outside_budget() {
    timeout(Duration::from_secs(15), async {
        let limit = crate::host::scoped_tcp::MAX_PENDING;
        let mut n = host();
        let mut silent_sockets = Vec::new();
        let mut drained = Vec::new();
        for _ in 0..(limit + 4) {
            let generation = CancellationToken::new();
            let (silent, target) = silent_udp().await;
            let id = n
                .dial_scoped_quic(PeerId::random(), target, index(), LOCAL, &generation)
                .unwrap();
            let source = first_datagram(&silent).await;
            let cancelled_at = Instant::now();
            generation.cancel();
            let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
            expect_cancelled(&outcome);
            assert!(
                tokio::net::UdpSocket::bind(SocketAddr::from(source))
                    .await
                    .is_err(),
                "cancelled attempt socket {source} should remain bound during drain"
            );
            assert!(n
                .dial_scoped_quic(PeerId::random(), target, index(), LOCAL, &generation)
                .is_err());
            silent_sockets.push(silent);
            drained.push((source, cancelled_at));
            assert_eq!(n.swarm.behaviour().stream.pending_dials(), (0, 0));
        }
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (0, 0));
        assert_drained(&n);
        let unique: HashSet<_> = drained.iter().map(|(source, _)| *source).collect();
        assert_eq!(unique.len(), drained.len());
        assert!(drained.len() > limit);
        for (source, _) in &drained {
            assert!(
                tokio::net::UdpSocket::bind(SocketAddr::from(*source))
                    .await
                    .is_err(),
                "retired socket {source} released before its drain window ended"
            );
        }

        // The scoped admission budget is free and admits another generation while
        // every retired generation still retains its draining socket.
        let fresh = CancellationToken::new();
        let (fresh_socket, fresh_target) = silent_udp().await;
        let fresh_id = n
            .dial_scoped_quic(
                PeerId::random(),
                fresh_target,
                index(),
                LOCAL,
                &fresh,
            )
            .unwrap();
        let fresh_source = first_datagram(&fresh_socket).await;
        let fresh_cancelled = Instant::now();
        fresh.cancel();
        let outcome = settle(&mut n, &[fresh_id])
            .await
            .remove(&fresh_id)
            .unwrap();
        expect_cancelled(&outcome);
        silent_sockets.push(fresh_socket);
        drained.push((fresh_source, fresh_cancelled));
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (0, 0));
        assert_drained(&n);

        let elapsed = wait_all_sockets_closed(&drained, Duration::from_secs(8)).await;
        let max = *elapsed.iter().max().unwrap();
        println!(
            "{} retired generations accumulated draining sockets outside budget; all released within {max:?}",
            drained.len()
        );
        assert!(max < Duration::from_secs(8));
        assert_drained(&n);
        drop(silent_sockets);
    })
    .await
    .expect("draining socket accumulation stalled");
}

#[tokio::test]
async fn retirement_after_quic_timeout_or_during_tcp_fallback_starts_no_fallback() {
    timeout(Duration::from_secs(10), async {
        // Retire after the QUIC probation error is observed but before the selector consumes it.
        let (_silent, quic_target) = silent_udp().await;
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, mut established) = capture_established(server.swarm).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default();
        let candidate = DiscoveryCandidate::new(peer, index(), LOCAL, generation.clone())
            .transport(ScopedTransport::QuicV1, quic_target)
            .transport(ScopedTransport::Tcp, tcp_target);
        let quic_id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[quic_id]).await.remove(&quic_id).unwrap();
        let DialOutcome::Failed(error) = &outcome else {
            panic!("expected QUIC probation failure, got {outcome:?}");
        };
        assert!(matches!(error, DialError::Transport(_)));
        generation.cancel();
        assert!(dials.failed(&mut n, quic_id, error).unwrap().is_none());
        assert_eq!(dials.len(), 0);
        assert_no_tcp_established(&mut established).await;
        assert_drained(&n);
        server_task.abort();

        // Retire while the TCP fallback is already connected and waiting for Noise.
        let (_silent, quic_target) = silent_udp().await;
        let listener = tokio::net::TcpListener::bind((LOCAL, 0)).await.unwrap();
        let tcp_target = SocketAddrV4::new(LOCAL, listener.local_addr().unwrap().port());
        let (accepted_tx, accepted_rx) = oneshot::channel();
        let (hold_tx, hold_rx) = oneshot::channel::<()>();
        let accept_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _ = accepted_tx.send(());
            let _ = hold_rx.await;
            drop(stream);
        });
        let mut n = host();
        let generation = CancellationToken::new();
        let mut dials = DiscoveryDials::default();
        let candidate =
            DiscoveryCandidate::new(PeerId::random(), index(), LOCAL, generation.clone())
                .transport(ScopedTransport::QuicV1, quic_target)
                .transport(ScopedTransport::Tcp, tcp_target);
        let quic_id = dials.start(&mut n, candidate).unwrap();
        let outcome = settle(&mut n, &[quic_id]).await.remove(&quic_id).unwrap();
        let DialOutcome::Failed(error) = &outcome else {
            panic!("expected QUIC probation failure, got {outcome:?}");
        };
        let tcp_id = dials
            .failed(&mut n, quic_id, error)
            .unwrap()
            .expect("TCP fallback should start");
        timeout(Duration::from_secs(2), accepted_rx)
            .await
            .expect("TCP fallback did not reach its listener")
            .unwrap();
        generation.cancel();
        let outcome = settle(&mut n, &[tcp_id]).await.remove(&tcp_id).unwrap();
        let DialOutcome::Failed(error) = &outcome else {
            panic!("expected fallback cancellation, got {outcome:?}");
        };
        assert!(matches!(error, DialError::Transport(_)));
        assert!(dials.failed(&mut n, tcp_id, error).unwrap().is_none());
        assert_eq!(dials.len(), 0);
        assert_drained(&n);
        assert_eq!(
            n.swarm
                .network_info()
                .connection_counters()
                .num_connections(),
            0
        );
        let _ = hold_tx.send(());
        accept_task.await.unwrap();
    })
    .await
    .expect("fallback retirement boundary stalled");
}
