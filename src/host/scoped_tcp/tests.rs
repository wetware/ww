//! Exercise the real Host transport with local peers and a Noise reply barrier.
#[cfg(target_os = "linux")]
mod overlap;

use super::*;
use crate::host::{BehaviourEvent, DhtSource, SwarmCommand};
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::{
    identity::Keypair,
    swarm::{DialError, NetworkBehaviour, SwarmEvent},
    StreamProtocol, Swarm,
};
use std::time::Duration;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    time::timeout,
};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const TEST_PROTOCOL: StreamProtocol = StreamProtocol::new("/ww/test/scoped-tcp");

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

fn addr(target: SocketAddrV4) -> Multiaddr {
    Multiaddr::from(*target.ip()).with(Protocol::Tcp(target.port()))
}

async fn listen<B: NetworkBehaviour>(swarm: &mut Swarm<B>) -> SocketAddrV4 {
    listen_at(swarm, SocketAddrV4::new(LOCAL, 0)).await
}

async fn listen_at<B: NetworkBehaviour>(swarm: &mut Swarm<B>, bind: SocketAddrV4) -> SocketAddrV4 {
    let id = swarm.listen_on(addr(bind)).unwrap();
    loop {
        if let SwarmEvent::NewListenAddr {
            listener_id,
            address,
            ..
        } = swarm.select_next_some().await
        {
            if id == listener_id {
                let Some(Protocol::Tcp(port)) = address.iter().nth(1) else {
                    unreachable!()
                };
                return SocketAddrV4::new(*bind.ip(), port);
            }
        }
    }
}

async fn drive<B: NetworkBehaviour>(mut swarm: Swarm<B>) {
    loop {
        swarm.select_next_some().await;
    }
}

fn assert_drained(n: &Net) {
    let stream = &n.swarm.behaviour().stream;
    assert!(stream.dispatch.slot.lock().unwrap().is_none());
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

async fn outcome(n: &mut Net, id: ConnectionId) -> Result<PeerId, DialError> {
    loop {
        match n.swarm.select_next_some().await {
            SwarmEvent::OutgoingConnectionError {
                connection_id,
                error,
                ..
            } => {
                assert_eq!(connection_id, id);
                return Err(error);
            }
            SwarmEvent::ConnectionEstablished {
                connection_id,
                peer_id,
                ..
            } => {
                assert_eq!(connection_id, id);
                return Ok(peer_id);
            }
            _ => {}
        }
    }
}

// Forward multistream-select and the first Noise request to a real listener.
// Keep the reply in the proxy until the test permits authentication.
struct Held {
    target: SocketAddrV4,
    ready: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

async fn hold(server: SocketAddrV4) -> Held {
    hold_at(server, 0).await
}

async fn hold_at(server: SocketAddrV4, port: u16) -> Held {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn relay_header(from: &mut TcpStream, to: &mut TcpStream) {
        for expected in [b"/multistream/1.0.0\n".as_slice(), b"/noise\n"] {
            let n = from.read_u8().await.unwrap();
            assert_eq!(usize::from(n), expected.len());
            let mut bytes = vec![0; usize::from(n)];
            from.read_exact(&mut bytes).await.unwrap();
            assert_eq!(bytes, expected);
            to.write_u8(n).await.unwrap();
            to.write_all(&bytes).await.unwrap();
        }
    }
    let listener = TcpListener::bind((*server.ip(), port)).await.unwrap();
    let target = SocketAddrV4::new(*server.ip(), listener.local_addr().unwrap().port());
    let (notify, ready) = oneshot::channel();
    let (release, go) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        drop(listener);
        let mut dst = TcpStream::connect(server).await.unwrap();
        relay_header(&mut client, &mut dst).await;
        let n = client.read_u16().await.unwrap();
        let mut request = vec![0; usize::from(n)];
        client.read_exact(&mut request).await.unwrap();
        dst.write_u16(n).await.unwrap();
        dst.write_all(&request).await.unwrap();
        relay_header(&mut dst, &mut client).await;
        assert!(dst.peek(&mut [0]).await.unwrap() > 0);
        notify.send(()).unwrap();
        let mut byte = [0];
        tokio::select! {
            released = go => {
                released.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut dst).await;
            }
            closed = client.read(&mut byte) => match closed {
                Ok(0) => {},
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {},
                other => panic!("expected socket close during Noise, got {other:?}"),
            }
        }
    });
    Held {
        target,
        ready,
        release,
        task,
    }
}

#[tokio::test]
async fn scoped_failure_does_not_drain_an_ordinary_stream_to_the_same_peer() {
    check_ordinary_stream(false).await;
}

#[tokio::test]
async fn scoped_admission_limit_does_not_take_the_ordinary_stream_queue() {
    check_ordinary_stream(true).await;
}

async fn check_ordinary_stream(deny_at_admission: bool) {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let target = listen(&mut server.swarm).await;
        let server = tokio::spawn(drive(server.swarm));
        let scoped = hold(target).await;
        let ordinary = hold(target).await;
        let mut n = host();
        let stop = CancellationToken::new();
        let id = n
            .dial_scoped_tcp(peer, scoped.target, index(), LOCAL, &stop)
            .unwrap();
        scoped.ready.await.unwrap();
        // Synchronous refusal must clear only the rejected dispatch.
        assert!(n
            .dial_scoped_tcp(peer, target, index(), LOCAL, &stop)
            .is_err());
        n.swarm.behaviour_mut().stream.store_mut().routed(
            peer,
            DhtSource::Lan,
            &[addr(ordinary.target)],
        );
        let mut control = n.stream_control();
        let mut open = std::pin::pin!(control.open_stream(peer, TEST_PROTOCOL));
        assert!(futures::poll!(&mut open).is_pending());
        let ordinary_id = loop {
            match n.swarm.select_next_some().await {
                SwarmEvent::Dialing { connection_id, .. } => break connection_id,
                SwarmEvent::OutgoingConnectionError { error, .. } => panic!("{error}"),
                _ => {}
            }
        };
        ordinary.ready.await.unwrap();
        assert_eq!(
            n.swarm
                .network_info()
                .connection_counters()
                .num_pending_outgoing(),
            2
        );
        if deny_at_admission {
            // Simulate the Host reaching its established connection limit
            // while both handshakes are pending. Restore capacity only
            // after the scoped attempt has been rejected.
            let limits = n.swarm.behaviour_mut().connection_limits.limits_mut();
            let saved = limits.clone();
            *limits = saved.clone().with_max_established_outgoing(Some(0));
            scoped.release.send(()).unwrap();
            assert!(matches!(
                outcome(&mut n, id).await,
                Err(DialError::Denied { .. })
            ));
            *n.swarm.behaviour_mut().connection_limits.limits_mut() = saved;
            let mut closed = scoped.task;
            loop {
                tokio::select! {
                    result = &mut closed => break result.unwrap(),
                    event = n.swarm.select_next_some() => assert!(!matches!(event,
                        SwarmEvent::ConnectionEstablished { .. } | SwarmEvent::OutgoingConnectionError { .. }
                    )),
                }
            }
        } else {
            stop.cancel();
            assert!(matches!(
                outcome(&mut n, id).await,
                Err(DialError::Transport(_))
            ));
            scoped.task.await.unwrap();
        }
        assert!(futures::poll!(&mut open).is_pending());
        ordinary.release.send(()).unwrap();
        assert_eq!(outcome(&mut n, ordinary_id).await.unwrap(), peer);
        assert_drained(&n);
        let mut out = open.await.unwrap();
        out.write_all(b"ok").await.unwrap();
        out.flush().await.unwrap();
        let (sender, mut input) = incoming.next().await.unwrap();
        assert_eq!(sender, n.local_peer_id());
        let mut bytes = [0; 2];
        input.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"ok");
        server.abort();
        ordinary.task.abort();
    })
    .await
    .expect("same-peer stream stalled");
}

#[tokio::test]
async fn explicit_connect_keeps_its_reply_and_suppresses_duplicate_ordinary_dials() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen(&mut server.swarm).await;
        let server = tokio::spawn(drive(server.swarm));
        let scoped = hold(target).await;
        let ordinary = hold(target).await;
        let mut n = host();
        let stop = CancellationToken::new();
        n.dial_scoped_tcp(peer, scoped.target, index(), LOCAL, &stop)
            .unwrap();
        scoped.ready.await.unwrap();
        let state = rpc::NetworkState::from_peer_id(n.local_peer_id().to_bytes());
        let (tx, rx) = mpsc::channel(2);
        let request = || {
            let (reply, result) = oneshot::channel();
            tx.try_send(SwarmCommand::Connect {
                peer_id: peer,
                addrs: vec![addr(ordinary.target)],
                reply,
            })
            .unwrap();
            result
        };
        let mut run = std::pin::pin!(n.run(state, rx));
        let check = async {
            let first = request();
            ordinary.ready.await.unwrap();
            assert!(request().await.unwrap().is_err());
            stop.cancel();
            scoped.task.await.unwrap();
            // The first reply belongs to the ordinary dial. Holding the
            // server response prevents that dial from winning this race.
            assert!(request().await.unwrap().is_err());
            ordinary.release.send(()).unwrap();
            first.await.unwrap().unwrap();
        };
        tokio::select! {
            result = &mut run => panic!("Host stopped early: {result:?}"),
            () = check => {}
        }
        drop(tx);
        run.await.unwrap();
        server.abort();
        ordinary.task.abort();
    })
    .await
    .expect("explicit connect stalled");
}

#[tokio::test]
async fn authenticated_inbound_connection_can_still_complete_an_ordinary_connect() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen(&mut server.swarm).await;
        let ordinary = hold(target).await;
        let mut n = host();
        let local = n.local_peer_id();
        let address = listen(&mut n.swarm).await;
        let state = rpc::NetworkState::from_peer_id(local.to_bytes());
        let (tx, rx) = mpsc::channel(1);
        let (reply, result) = oneshot::channel();
        tx.try_send(SwarmCommand::Connect {
            peer_id: peer,
            addrs: vec![addr(ordinary.target)],
            reply,
        })
        .unwrap();
        let client = tokio::spawn(n.run(state, rx));
        // Hold the outbound Noise reply until the peer connects back.
        let mut ready = ordinary.ready;
        loop {
            tokio::select! {
                result = &mut ready => break result.unwrap(),
                _ = server.swarm.select_next_some() => {}
            }
        }
        server
            .swarm
            .dial(
                DialOpts::peer_id(local)
                    .addresses(vec![addr(address)])
                    .build(),
            )
            .unwrap();
        let server = tokio::spawn(drive(server.swarm));
        result.await.unwrap().unwrap();
        drop(tx);
        client.await.unwrap().unwrap();
        ordinary.task.await.unwrap();
        server.abort();
    })
    .await
    .expect("inbound connection did not resolve Connect");
}

#[tokio::test]
async fn late_authenticated_result_is_denied_and_the_swarm_closes_its_muxer() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen(&mut server.swarm).await;
        let server = tokio::spawn(drive(server.swarm));
        let scoped = hold(target).await;
        let mut n = host();
        let stop = CancellationToken::new();
        let id = n
            .dial_scoped_tcp(peer, scoped.target, index(), LOCAL, &stop)
            .unwrap();
        scoped.ready.await.unwrap();
        scoped.release.send(()).unwrap();
        // Tokio drives upgrades independently. Retire after a real upgrade
        // has succeeded but before this Swarm polls its pending result.
        n.swarm
            .behaviour()
            .stream
            .dispatch
            .upgraded
            .notified()
            .await;
        stop.cancel();
        assert!(matches!(
            outcome(&mut n, id).await,
            Err(DialError::Denied { .. })
        ));
        assert_eq!(
            n.swarm
                .network_info()
                .connection_counters()
                .num_connections(),
            0
        );
        assert_drained(&n);
        assert!(n.swarm.behaviour().stream.candidates(&peer).is_empty());
        // Zero counters do not imply a closed socket. The pool must still
        // poll the dropped muxer. Check the proxy exits before stopping Net.
        let mut closed = scoped.task;
        assert!(futures::poll!(&mut closed).is_pending());
        let state = rpc::NetworkState::from_peer_id(n.local_peer_id().to_bytes());
        let (tx, rx) = mpsc::channel(1);
        let mut run = std::pin::pin!(n.run(state, rx));
        tokio::select! {
            result = &mut run => panic!("Host stopped early: {result:?}"),
            result = &mut closed => result.unwrap(),
        }
        drop(tx);
        run.await.unwrap();
        server.abort();
    })
    .await
    .expect("denied connection retained");
}

#[tokio::test]
async fn no_ordinary_route_and_one_cancelled_child_leave_the_sibling_dial_intact() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen(&mut server.swarm).await;
        let server = tokio::spawn(drive(server.swarm));
        let a = hold(target).await;
        let b = hold(target).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let child = generation.child_token();
        let first = n
            .dial_scoped_tcp(PeerId::random(), a.target, index(), LOCAL, &child)
            .unwrap();
        let second = n
            .dial_scoped_tcp(peer, b.target, index(), LOCAL, &generation)
            .unwrap();
        a.ready.await.unwrap();
        b.ready.await.unwrap();

        // An open with no ordinary route must fail immediately. It must
        // neither wait on the scoped connection nor redial its address.
        let mut control = n.stream_control();
        let mut open = std::pin::pin!(control.open_stream(peer, TEST_PROTOCOL));
        let error = loop {
            tokio::select! {
                result = &mut open => break result.unwrap_err(),
                event = n.swarm.select_next_some() => assert!(!matches!(event,
                    SwarmEvent::Dialing { .. } | SwarmEvent::OutgoingConnectionError { .. }
                )),
            }
        };
        let libp2p_stream::OpenStreamError::Io(error) = error else {
            panic!("expected NoAddresses, got {error}");
        };
        assert_eq!(error.to_string(), DialError::NoAddresses.to_string());
        child.cancel();
        assert!(matches!(
            outcome(&mut n, first).await,
            Err(DialError::Transport(_))
        ));
        a.task.await.unwrap();
        assert_eq!(
            n.swarm
                .network_info()
                .connection_counters()
                .num_pending_outgoing(),
            1
        );
        b.release.send(()).unwrap();
        assert_eq!(outcome(&mut n, second).await.unwrap(), peer);
        b.task.abort();
        server.abort();
    })
    .await
    .expect("sibling attempt stalled");
}

#[tokio::test]
async fn retired_generation_releases_each_pending_attempt_and_accepts_replacement() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let target = listen(&mut server.swarm).await;
        let server = tokio::spawn(drive(server.swarm));
        let mut n = host();
        let stop = CancellationToken::new();
        let mut pending = std::collections::HashSet::new();
        let mut proxies = Vec::new();
        for _ in 0..MAX_PENDING {
            let proxy = hold(target).await;
            let id = n
                .dial_scoped_tcp(
                    PeerId::random(),
                    proxy.target,
                    index(),
                    LOCAL,
                    &stop.child_token(),
                )
                .unwrap();
            assert!(pending.insert(id));
            proxy.ready.await.unwrap();
            proxies.push((proxy.task, proxy.release));
        }
        let next = CancellationToken::new();
        assert!(n
            .dial_scoped_tcp(peer, target, index(), LOCAL, &next)
            .is_err());

        // The scoped TCP budget leaves ordinary QUIC capacity available.
        let mut other = host();
        let other_peer = other.local_peer_id();
        other
            .swarm
            .listen_on("/ip4/127.0.0.1/udp/0/quic-v1".parse().unwrap())
            .unwrap();
        let other_target = loop {
            if let SwarmEvent::NewListenAddr { address, .. } = other.swarm.select_next_some().await
            {
                break address;
            }
        };
        let other = tokio::spawn(drive(other.swarm));
        let dial = DialOpts::peer_id(other_peer)
            .addresses(vec![other_target])
            .build();
        let ordinary = dial.connection_id();
        n.swarm.dial(dial).unwrap();
        assert_eq!(outcome(&mut n, ordinary).await.unwrap(), other_peer);

        stop.cancel();
        // Cancelled attempts count against the budget until the Swarm
        // reports the terminal events, even if the sockets already closed.
        assert!(n
            .dial_scoped_tcp(peer, target, index(), LOCAL, &next)
            .is_err());
        while !pending.is_empty() {
            if let SwarmEvent::OutgoingConnectionError {
                connection_id,
                error,
                ..
            } = n.swarm.select_next_some().await
            {
                assert!(matches!(error, DialError::Transport(_)));
                assert!(pending.remove(&connection_id));
            }
        }
        for (task, _release) in proxies {
            task.await.unwrap();
        }
        assert_drained(&n);
        assert!(n
            .dial_scoped_tcp(peer, target, index(), LOCAL, &stop)
            .is_err());
        let id = n
            .dial_scoped_tcp(peer, target, index(), LOCAL, &next)
            .unwrap();
        assert_eq!(outcome(&mut n, id).await.unwrap(), peer);
        assert_drained(&n);
        assert!(n.swarm.behaviour().stream.candidates(&peer).is_empty());
        next.cancel();
        assert!(n.swarm.is_connected(&peer));
        assert!(n.swarm.is_connected(&other_peer));
        // Continue polling both Swarms. Cancellation must leave the admitted
        // connection usable for a new stream without another dial.
        let mut control = n.stream_control();
        let probe = async {
            let mut out = control.open_stream(peer, TEST_PROTOCOL).await.unwrap();
            out.write_all(b"ok").await.unwrap();
            out.flush().await.unwrap();
            let (_, mut input) = incoming.next().await.unwrap();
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
        other.abort();
        server.abort();
    })
    .await
    .expect("generation cleanup stalled");
}

#[tokio::test]
async fn scoped_dial_never_falls_back_to_an_ordinary_route_or_another_identity() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen(&mut server.swarm).await;
        let server = tokio::spawn(drive(server.swarm));
        let mut n = host();
        let stop = CancellationToken::new();
        let other = PeerId::random();
        let wrong = n
            .dial_scoped_tcp(other, target, index(), LOCAL, &stop)
            .unwrap();
        assert!(matches!(
            outcome(&mut n, wrong).await,
            Err(DialError::WrongPeerId { .. })
        ));
        n.swarm
            .behaviour_mut()
            .stream
            .store_mut()
            .routed(peer, DhtSource::Lan, &[addr(target)]);
        let routes = n.swarm.behaviour().stream.candidates(&peer);
        assert_eq!(routes.len(), 1);
        let missing = NonZeroU32::new(i32::MAX as u32).unwrap();
        let id = n
            .dial_scoped_tcp(peer, target, missing, LOCAL, &stop)
            .unwrap();
        assert!(matches!(
            outcome(&mut n, id).await,
            Err(DialError::Transport(_))
        ));
        assert_eq!(n.swarm.behaviour().stream.candidates(&peer), routes);
        let dial = DialOpts::peer_id(peer).addresses(routes).build();
        let ordinary = dial.connection_id();
        n.swarm.dial(dial).unwrap();
        assert_eq!(outcome(&mut n, ordinary).await.unwrap(), peer);
        assert_drained(&n);
        server.abort();
    })
    .await
    .expect("ordinary control failed");
}

#[tokio::test]
async fn stock_relay_reservation_and_direct_connection_upgrade() {
    use libp2p::{dcutr, identify, relay, SwarmBuilder};
    #[derive(NetworkBehaviour)]
    struct Server {
        relay: relay::Behaviour,
        identify: identify::Behaviour,
    }
    timeout(Duration::from_secs(60), async {
        let mut src = host().swarm;
        let mut r = SwarmBuilder::with_new_identity()
            .with_tokio()
            .with_tcp(
                Default::default(),
                noise::Config::new,
                yamux::Config::default,
            )
            .unwrap()
            .with_behaviour(|key| Server {
                relay: relay::Behaviour::new(key.public().to_peer_id(), Default::default()),
                identify: identify::Behaviour::new(identify::Config::new(
                    "wetware/0.1.0".into(),
                    key.public(),
                )),
            })
            .unwrap()
            .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(60)))
            .build();
        let ra = addr(listen(&mut r).await);
        r.add_external_address(ra.clone());
        let mut dst = host().swarm;
        let peer = *dst.local_peer_id();
        listen(&mut dst).await;
        listen(&mut src).await;
        let circuit = ra
            .with(Protocol::P2p(*r.local_peer_id()))
            .with(Protocol::P2pCircuit)
            .with(Protocol::P2p(peer));
        let r = tokio::spawn(drive(r));
        let id = dst.listen_on(circuit.clone()).unwrap();
        let (mut ready, mut identified) = (false, false);
        while !ready || !identified {
            match dst.select_next_some().await {
                SwarmEvent::NewListenAddr { listener_id, .. } if listener_id == id => ready = true,
                SwarmEvent::Behaviour(BehaviourEvent::Identify(identify::Event::Received {
                    ..
                })) => identified = true,
                _ => {}
            }
        }
        let dst = tokio::spawn(drive(dst));
        src.dial(circuit).unwrap();
        let (mut relayed, mut direct, mut upgraded) = (false, None, None);
        loop {
            match src.select_next_some().await {
                SwarmEvent::ConnectionEstablished {
                    peer_id,
                    endpoint,
                    connection_id,
                    ..
                } if peer_id == peer => {
                    if endpoint.is_relayed() {
                        relayed = true;
                    } else {
                        direct = Some(connection_id);
                    }
                }
                SwarmEvent::Behaviour(BehaviourEvent::Dcutr(dcutr::Event {
                    remote_peer_id,
                    result,
                })) if remote_peer_id == peer => {
                    upgraded = Some(result.expect("DCUtR failed"));
                }
                _ => {}
            }
            if relayed && direct.is_some() && direct == upgraded {
                break;
            }
        }
        r.abort();
        dst.abort();
    })
    .await
    .expect("relay or DCUtR stalled");
}
