//! Exercise the production CandidateSink contract and stock libp2p QUIC dialing.
use super::*;
use crate::host::{
    interfaces::{Assignment, Change, Interface, InterfaceManager, Reconciled},
    Behaviour,
};
use authority::{discovery_capnp::Transport, EpochGuard};
use capnp::{message, serialize};
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::{
    core::ConnectedPoint,
    identity::Keypair,
    swarm::{dial_opts::DialOpts, DialError, NetworkBehaviour, Swarm, SwarmEvent},
    Multiaddr, PeerId, StreamProtocol,
};
use std::{
    net::Ipv4Addr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::mpsc,
    time::timeout,
};

#[cfg(target_os = "linux")]
mod overlap;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const TEST_PROTOCOL: StreamProtocol = StreamProtocol::new("/ww/test/stock-quic-discovery");

fn index() -> std::num::NonZeroU32 {
    let name = if cfg!(target_os = "macos") {
        "lo0"
    } else {
        "lo"
    };
    std::num::NonZeroU32::new(nix::net::if_::if_nametoindex(name).unwrap()).unwrap()
}

fn host() -> Net {
    Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap()
}

fn ip_port(multiaddr: &Multiaddr) -> std::net::SocketAddrV4 {
    let mut iter = multiaddr.iter();
    let Some(libp2p::multiaddr::Protocol::Ip4(ip)) = iter.next() else {
        panic!("expected IPv4 address in {multiaddr}");
    };
    match iter.next() {
        Some(libp2p::multiaddr::Protocol::Udp(port))
        | Some(libp2p::multiaddr::Protocol::Tcp(port)) => std::net::SocketAddrV4::new(ip, port),
        other => panic!("expected UDP or TCP port in {multiaddr}: {other:?}"),
    }
}

async fn listen_quic<B: NetworkBehaviour>(swarm: &mut Swarm<B>) -> std::net::SocketAddrV4 {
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
                return ip_port(&address);
            }
        }
    }
}

async fn listen_tcp<B: NetworkBehaviour>(swarm: &mut Swarm<B>) -> std::net::SocketAddrV4 {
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
                return ip_port(&address);
            }
        }
    }
}

async fn capture_established(
    mut swarm: Swarm<Behaviour>,
) -> (
    tokio::task::JoinHandle<()>,
    mpsc::UnboundedReceiver<(PeerId, ConnectedPoint)>,
    Arc<AtomicUsize>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let active = Arc::new(AtomicUsize::new(0));
    let count = active.clone();
    let task = tokio::spawn(async move {
        loop {
            match swarm.select_next_some().await {
                SwarmEvent::ConnectionEstablished {
                    peer_id, endpoint, ..
                } => {
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = tx.send((peer_id, endpoint));
                }
                SwarmEvent::ConnectionClosed { .. } => {
                    count.fetch_sub(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
    });
    (task, rx, active)
}

async fn drive(mut swarm: Swarm<Behaviour>) {
    loop {
        swarm.select_next_some().await;
    }
}

async fn outcome(n: &mut Net, id: ConnectionId) -> std::result::Result<PeerId, DialError> {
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

async fn poll_client_once(n: &mut Net) {
    loop {
        let mut next = std::pin::pin!(n.swarm.select_next_some());
        match futures::poll!(&mut next) {
            std::task::Poll::Pending => return,
            std::task::Poll::Ready(SwarmEvent::Dialing { .. }) => continue,
            std::task::Poll::Ready(other) => {
                panic!("unexpected client event before handshake: {other:?}")
            }
        }
    }
}

fn assert_drained(n: &Net) {
    let stream = &n.swarm.behaviour().stream;
    assert_eq!(stream.pending_dials(), (0, 0));
    assert_eq!(
        n.swarm
            .network_info()
            .connection_counters()
            .num_pending_outgoing(),
        0
    );
}

fn request_message(
    peer: &[u8],
    ip: Ipv4Addr,
    port: u16,
    transport: Option<Transport>,
) -> message::Builder<message::HeapAllocator> {
    let mut msg = message::Builder::new_default();
    {
        let mut proposal = msg.init_root::<candidate_sink::submit_params::Builder>();
        proposal.set_peer_id(peer);
        if let Some(transport) = transport {
            proposal.set_transport(transport);
        }
        let mut destination = proposal.init_destination();
        destination.set_ipv4(ip.into());
        destination.set_port(port);
    }
    msg
}

fn peer(byte: u8) -> PeerId {
    let mut bytes = [byte; 34];
    bytes[..2].copy_from_slice(&[0x12, 32]);
    PeerId::from_bytes(&bytes).unwrap()
}

#[tokio::test]
async fn discovery_sink_enforces_contract_eligibility_and_stale_generation() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let epoch = EpochGuard::fixed(authority::Epoch::zero());
            let mut manager =
                InterfaceManager::new(epoch, 2.try_into().unwrap(), 1.try_into().unwrap());
            let observer = manager.subscribed();
            let row = Assignment {
                interface: Interface {
                    index: 7.try_into().unwrap(),
                    local: Ipv4Addr::new(192, 0, 2, 1),
                    prefix_len: 24,
                },
                eligible: true,
            };
            let scan = manager.begin_scan(&observer).unwrap();
            let (generation_tx, generation_rx) = tokio::sync::oneshot::channel();
            let mut generation_tx = Some(generation_tx);
            assert_eq!(
                manager.reconcile(scan, &[row], |generation| {
                    let _ = generation_tx.take().unwrap().send(generation.clone());
                    let wait = generation.clone();
                    async move {
                        wait.cancelled().await;
                    }
                }),
                Reconciled::Current
            );
            let generation = generation_rx.await.unwrap();
            let (dial_tx, mut dial_rx) = mpsc::channel(DISCOVERY_DIAL_QUEUE);
            let local_peer = peer(1);
            let sink = std::rc::Rc::new(DiscoverySink::new(
                generation.clone(),
                local_peer,
                DiscoveryDialer::new(dial_tx.clone()),
            ));
            let candidate = peer(2);
            let ineligible = Ipv4Addr::new(198, 51, 100, 9);
            let target = Ipv4Addr::new(192, 0, 2, 77);

            // Omitted transport reads as TCP; explicit QUIC stays explicit.
            let msg = request_message(candidate.to_bytes().as_slice(), target, 43144, None);
            let params = msg
                .get_root_as_reader::<candidate_sink::submit_params::Reader>()
                .unwrap();
            let admission = sink.admission(params).unwrap();
            assert_eq!(admission.transport, DiscoveryTransport::Tcp);
            assert_eq!(admission.peer, candidate);
            assert_eq!(admission.target, std::net::SocketAddrV4::new(target, 43144));
            assert_eq!(admission.index.get(), 7);
            assert_eq!(admission.source, Ipv4Addr::new(192, 0, 2, 1));

            let msg = request_message(
                candidate.to_bytes().as_slice(),
                target,
                43145,
                Some(Transport::QuicV1),
            );
            let params = msg
                .get_root_as_reader::<candidate_sink::submit_params::Reader>()
                .unwrap();
            let admission = sink.admission(params).unwrap();
            assert_eq!(admission.transport, DiscoveryTransport::QuicV1);
            assert_eq!(admission.target.port(), 43145);

            // Unknown transport ordinals fail instead of selecting TCP.
            let msg = request_message(candidate.to_bytes().as_slice(), target, 43144, None);
            let mut bytes = Vec::new();
            serialize::write_message(&mut bytes, &msg).unwrap();
            bytes[16] = 2;
            let unknown =
                serialize::read_message(&bytes[..], message::ReaderOptions::new()).unwrap();
            let params = unknown
                .get_root::<candidate_sink::submit_params::Reader>()
                .unwrap();
            assert_eq!(
                sink.admission(params).unwrap_err().kind,
                capnp::ErrorKind::Failed
            );

            // Invalid peer, self, IPv6, ineligible destination and zero port.
            let invalid = request_message(b"bad", target, 43144, None);
            assert_eq!(
                sink.admission(
                    invalid
                        .get_root_as_reader::<candidate_sink::submit_params::Reader>()
                        .unwrap()
                )
                .unwrap_err()
                .kind,
                capnp::ErrorKind::Failed
            );
            let self_request =
                request_message(local_peer.to_bytes().as_slice(), target, 43144, None);
            assert_eq!(
                sink.admission(
                    self_request
                        .get_root_as_reader::<candidate_sink::submit_params::Reader>()
                        .unwrap()
                )
                .unwrap_err()
                .kind,
                capnp::ErrorKind::Failed
            );
            let msg = {
                let mut msg = message::Builder::new_default();
                {
                    let mut proposal = msg.init_root::<candidate_sink::submit_params::Builder>();
                    proposal.set_peer_id(candidate.to_bytes().as_slice());
                    let mut destination = proposal.init_destination();
                    destination.set_ipv6(&[0; 16]);
                    destination.set_port(43144);
                }
                msg
            };
            assert_eq!(
                sink.admission(
                    msg.get_root_as_reader::<candidate_sink::submit_params::Reader>()
                        .unwrap()
                )
                .unwrap_err()
                .kind,
                capnp::ErrorKind::Unimplemented
            );
            for (ip, port, transport) in [
                (ineligible, 43144, None),
                (target, 0, None),
                (Ipv4Addr::UNSPECIFIED, 43144, Some(Transport::QuicV1)),
                (
                    Ipv4Addr::new(192, 0, 2, 255),
                    43144,
                    Some(Transport::QuicV1),
                ),
            ] {
                let msg = request_message(candidate.to_bytes().as_slice(), ip, port, transport);
                assert_eq!(
                    sink.admission(
                        msg.get_root_as_reader::<candidate_sink::submit_params::Reader>()
                            .unwrap()
                    )
                    .unwrap_err()
                    .kind,
                    capnp::ErrorKind::Failed
                );
            }

            // Channel saturation rejects immediately without waiting.
            let (full_tx, mut full_rx) = mpsc::channel(1);
            let filler = DiscoveryDial::Dial {
                peer: candidate,
                target: std::net::SocketAddrV4::new(target, 43144),
                index: row.interface.index,
                source: row.interface.local,
                transport: DiscoveryTransport::Tcp,
                generation: generation.child_token(),
                reply: tokio::sync::oneshot::channel().0,
            };
            full_tx.try_send(filler).unwrap();
            let full = DiscoveryDialer::new(full_tx);
            let error = full
                .submit(
                    candidate,
                    std::net::SocketAddrV4::new(target, 43144),
                    row.interface.index,
                    row.interface.local,
                    DiscoveryTransport::QuicV1,
                    generation.child_token(),
                )
                .await
                .unwrap_err();
            assert!(matches!(error, DiscoveryDialError::Overloaded(_)));
            let canceled = CancellationToken::new();
            canceled.cancel();
            let error = full
                .submit(
                    candidate,
                    std::net::SocketAddrV4::new(target, 43144),
                    row.interface.index,
                    row.interface.local,
                    DiscoveryTransport::QuicV1,
                    canceled,
                )
                .await
                .unwrap_err();
            assert_eq!(error, DiscoveryDialError::Retired);
            assert!(full_rx.try_recv().is_ok());

            // Exercise the actual CandidateSink server decode and error mapping.
            let client: candidate_sink::Client = capnp_rpc::new_client_from_rc(sink.clone());
            let mut call = client.submit_request();
            {
                let mut proposal = call.get();
                proposal.set_peer_id(candidate.to_bytes().as_slice());
                proposal.set_transport(Transport::QuicV1);
                let mut destination = proposal.init_destination();
                destination.set_ipv4(target.into());
                destination.set_port(43146);
            }
            let rpc =
                tokio::task::spawn_local(async move { call.send().promise.await.map(|_| ()) });
            let request = timeout(Duration::from_secs(1), dial_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let DiscoveryDial::Dial {
                peer: rpc_peer,
                target: rpc_target,
                transport: rpc_transport,
                reply: rpc_reply,
                ..
            } = request;
            assert_eq!(rpc_peer, candidate);
            assert_eq!(rpc_target.port(), 43146);
            assert_eq!(rpc_transport, DiscoveryTransport::QuicV1);
            rpc_reply
                .send(Err(DiscoveryDialError::Overloaded("busy".into())))
                .unwrap();
            let error = rpc.await.unwrap().unwrap_err();
            assert_eq!(error.kind, capnp::ErrorKind::Overloaded);

            // Omitted transport is admitted as TCP through the RPC server path.
            let mut call = client.submit_request();
            {
                let mut proposal = call.get();
                proposal.set_peer_id(candidate.to_bytes().as_slice());
                let mut destination = proposal.init_destination();
                destination.set_ipv4(target.into());
                destination.set_port(43147);
            }
            let rpc =
                tokio::task::spawn_local(async move { call.send().promise.await.map(|_| ()) });
            let request = timeout(Duration::from_secs(1), dial_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let DiscoveryDial::Dial {
                peer: rpc_peer,
                target: rpc_target,
                transport: rpc_transport,
                reply: rpc_reply,
                ..
            } = request;
            assert_eq!(rpc_peer, candidate);
            assert_eq!(rpc_target.port(), 43147);
            assert_eq!(rpc_transport, DiscoveryTransport::Tcp);
            rpc_reply.send(Ok(())).unwrap();
            rpc.await.unwrap().unwrap();

            // Admission awaits the Host reply and maps errors.
            let submit_token = generation.child_token();
            let submit = {
                let dialer = DiscoveryDialer::new(dial_tx);
                tokio::task::spawn_local(async move {
                    dialer
                        .submit(
                            candidate,
                            std::net::SocketAddrV4::new(target, 43144),
                            7.try_into().unwrap(),
                            Ipv4Addr::new(192, 0, 2, 1),
                            DiscoveryTransport::QuicV1,
                            submit_token,
                        )
                        .await
                })
            };
            let request = timeout(Duration::from_secs(1), dial_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let DiscoveryDial::Dial {
                peer: submitted_peer,
                target: submitted_target,
                transport,
                index: submitted_index,
                source: submitted_source,
                generation: submitted_generation,
                reply,
            } = request;
            assert_eq!(submitted_peer, candidate);
            assert_eq!(submitted_target.port(), 43144);
            assert_eq!(transport, DiscoveryTransport::QuicV1);
            assert_eq!(submitted_index.get(), 7);
            assert_eq!(submitted_source, Ipv4Addr::new(192, 0, 2, 1));
            assert!(!submitted_generation.is_cancelled());
            reply.send(Ok(())).unwrap();
            submit.await.unwrap().unwrap();

            // Retiring the generation revokes admission synchronously.
            manager.observe(&observer, Change::Link(row.interface.index));
            let msg = request_message(
                candidate.to_bytes().as_slice(),
                target,
                43144,
                Some(Transport::QuicV1),
            );
            let error = sink
                .admission(
                    msg.get_root_as_reader::<candidate_sink::submit_params::Reader>()
                        .unwrap(),
                )
                .unwrap_err();
            assert_eq!(
                membrane::call_failure_code(&error),
                Some(membrane::CallFailureCode::TargetRevoked)
            );
            let mut call = client.submit_request();
            {
                let mut proposal = call.get();
                proposal.set_peer_id(candidate.to_bytes().as_slice());
                proposal.set_transport(Transport::QuicV1);
                let mut destination = proposal.init_destination();
                destination.set_ipv4(target.into());
                destination.set_port(43144);
            }
            let error = call.send().promise.await.map(|_| ()).unwrap_err();
            assert_eq!(
                membrane::call_failure_code(&error),
                Some(membrane::CallFailureCode::TargetRevoked)
            );
            assert!(!generation.is_live());
            manager.shutdown().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn stock_quic_discovery_authenticates_and_preserves_established_lifetime() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));

        let mut n = host();
        let local = n.local_peer_id();
        let generation = CancellationToken::new();
        let id = n.dial_discovered_quic(peer, target, &generation).unwrap();
        assert_eq!(outcome(&mut n, id).await.unwrap(), peer);
        assert_drained(&n);

        {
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
                    _ = n.swarm.select_next_some() => {},
                }
            }
        }

        // Generation retirement must not disturb an established connection.
        generation.cancel();
        assert!(n.swarm.is_connected(&peer));
        assert!(n.dial_discovered_quic(peer, target, &generation).is_err());
        {
            let mut control = n.stream_control();
            let probe_after = async {
                let mut out = control.open_stream(peer, TEST_PROTOCOL).await.unwrap();
                out.write_all(b"after").await.unwrap();
                out.flush().await.unwrap();
                let (sender, mut input) = incoming.next().await.unwrap();
                assert_eq!(sender, local);
                let mut bytes = [0; 5];
                input.read_exact(&mut bytes).await.unwrap();
                assert_eq!(&bytes, b"after");
            };
            tokio::pin!(probe_after);
            loop {
                tokio::select! {
                    () = &mut probe_after => break,
                    _ = n.swarm.select_next_some() => {},
                }
            }
        }
        assert!(n.swarm.close_connection(id));
        let closed = async {
            loop {
                if let SwarmEvent::ConnectionClosed { connection_id, .. } =
                    n.swarm.select_next_some().await
                {
                    if connection_id == id {
                        break;
                    }
                }
            }
        };
        timeout(Duration::from_secs(2), closed)
            .await
            .expect("connection did not close");
        server_task.abort();
    })
    .await
    .expect("stock QUIC discovery stalled");
}

#[tokio::test]
async fn stock_quic_discovery_verifies_expected_peer_identity() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let expected = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));

        let mut n = host();
        let generation = CancellationToken::new();
        let wrong = n
            .dial_discovered_quic(PeerId::random(), target, &generation)
            .unwrap();
        match outcome(&mut n, wrong).await {
            Err(DialError::WrongPeerId { obtained, .. }) => assert_eq!(obtained, expected),
            other => panic!("expected WrongPeerId, got {other:?}"),
        }
        assert_drained(&n);
        assert!(!n.swarm.is_connected(&expected));
        server_task.abort();
    })
    .await
    .expect("stock QUIC wrong-peer check stalled");
}

#[tokio::test]
async fn stock_quic_discovery_reuses_stock_listener_endpoint_and_cached_dialer() {
    timeout(Duration::from_secs(20), async {
        // Stock libp2p-quic may reuse an eligible listener endpoint for outbound dials.
        let mut client = host();
        let listen_id = client
            .swarm
            .listen_on("/ip4/127.0.0.1/udp/0/quic-v1".parse().unwrap())
            .unwrap();
        let listener_port = loop {
            if let SwarmEvent::NewListenAddr {
                listener_id,
                address,
                ..
            } = client.swarm.select_next_some().await
            {
                if listener_id == listen_id {
                    break ip_port(&address).port();
                }
            }
        };
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let (server_task, mut established, _) = capture_established(server.swarm).await;
        let generation = CancellationToken::new();
        let id = client
            .dial_discovered_quic(peer, target, &generation)
            .unwrap();
        assert_eq!(outcome(&mut client, id).await.unwrap(), peer);
        let (client_peer, endpoint) = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(client_peer, client.local_peer_id());
        let ConnectedPoint::Listener { send_back_addr, .. } = endpoint else {
            panic!("server endpoint should be a listener");
        };
        assert_eq!(
            ip_port(&send_back_addr).port(),
            listener_port,
            "stock quic should reuse the eligible listener endpoint"
        );
        server_task.abort();

        // With no listener, stock quic caches one dialer endpoint per family
        // across attempts and generations.
        let mut server_one = host();
        let peer_one = server_one.local_peer_id();
        let target_one = listen_quic(&mut server_one.swarm).await;
        let (task_one, mut established_one, _) = capture_established(server_one.swarm).await;
        let mut server_two = host();
        let peer_two = server_two.local_peer_id();
        let target_two = listen_quic(&mut server_two.swarm).await;
        let (task_two, mut established_two, _) = capture_established(server_two.swarm).await;

        let mut n = host();
        let generation_one = CancellationToken::new();
        let first = n
            .dial_discovered_quic(peer_one, target_one, &generation_one)
            .unwrap();
        assert_eq!(outcome(&mut n, first).await.unwrap(), peer_one);
        let (_, endpoint_one) = timeout(Duration::from_secs(2), established_one.recv())
            .await
            .unwrap()
            .unwrap();
        let ConnectedPoint::Listener {
            send_back_addr: source_one,
            ..
        } = endpoint_one
        else {
            panic!("server one endpoint should be a listener");
        };
        let generation_two = CancellationToken::new();
        let second = n
            .dial_discovered_quic(peer_two, target_two, &generation_two)
            .unwrap();
        assert_eq!(outcome(&mut n, second).await.unwrap(), peer_two);
        let (_, endpoint_two) = timeout(Duration::from_secs(2), established_two.recv())
            .await
            .unwrap()
            .unwrap();
        let ConnectedPoint::Listener {
            send_back_addr: source_two,
            ..
        } = endpoint_two
        else {
            panic!("server two endpoint should be a listener");
        };
        assert_eq!(
            ip_port(&source_one).port(),
            ip_port(&source_two).port(),
            "stock quic should reuse cached family dialer endpoint across generations"
        );
        task_one.abort();
        task_two.abort();
    })
    .await
    .expect("stock QUIC endpoint reuse check stalled");
}

#[tokio::test]
async fn stock_quic_discovery_shares_bounded_admission_and_duplicate_suppression() {
    timeout(Duration::from_secs(15), async {
        // Shared pending budget covers scoped TCP and stock QUIC.
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let silent_target = std::net::SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let held_tcp = TcpListener::bind((LOCAL, 0)).await.unwrap();
        let tcp_target = std::net::SocketAddrV4::new(LOCAL, held_tcp.local_addr().unwrap().port());
        let mut n = host();
        let generation = CancellationToken::new();
        for _ in 0..2 {
            n.dial_discovered_quic(PeerId::random(), silent_target, &generation)
                .unwrap();
        }
        for _ in 0..2 {
            n.dial_scoped_tcp(PeerId::random(), tcp_target, index(), LOCAL, &generation)
                .unwrap();
        }
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (4, 0));
        let error = n
            .dial_discovered_quic(PeerId::random(), silent_target, &generation)
            .unwrap_err();
        assert!(error.to_string().contains("scoped dial limit reached"));
        assert!(n
            .dial_scoped_tcp(PeerId::random(), tcp_target, index(), LOCAL, &generation,)
            .is_err());
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (4, 0));
        drop(held_tcp);
        drop(n);

        // Duplicate scoped dial is rejected; one ordinary dial to the peer
        // can still proceed while the scoped QUIC attempt is pending.
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_target = listen_tcp(&mut server.swarm).await;
        let (server_task, _established, _) = capture_established(server.swarm).await;
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let silent_target = std::net::SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let mut n = host();
        let generation = CancellationToken::new();
        let scoped = n
            .dial_discovered_quic(peer, silent_target, &generation)
            .unwrap();
        let condition = n.swarm.behaviour().stream.ordinary_condition(peer);
        assert!(matches!(
            condition,
            libp2p::swarm::dial_opts::PeerCondition::Disconnected
        ));
        let duplicate = n.dial_scoped_tcp(peer, tcp_target, index(), LOCAL, &generation);
        assert!(duplicate
            .unwrap_err()
            .to_string()
            .contains("dial condition"));
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        let ordinary = DialOpts::peer_id(peer)
            .condition(condition)
            .addresses(vec![Multiaddr::from(*tcp_target.ip())
                .with(libp2p::multiaddr::Protocol::Tcp(tcp_target.port()))])
            .build();
        let ordinary_id = ordinary.connection_id();
        n.swarm.dial(ordinary).unwrap();
        assert_eq!(outcome(&mut n, ordinary_id).await.unwrap(), peer);
        assert!(n.swarm.is_connected(&peer));
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        generation.cancel();
        // Stock QUIC cannot abort a pending handshake; the cancelled attempt's
        // ID stays budgeted until the transport reports its terminal outcome.
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        assert!(n
            .dial_discovered_quic(peer, silent_target, &generation)
            .is_err());
        let _ = scoped;
        server_task.abort();
    })
    .await
    .expect("shared admission check stalled");
}

#[tokio::test]
async fn stock_quic_discovery_rejects_late_admission_after_generation_retirement() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let (server_task, mut established, active) = capture_established(server.swarm).await;

        let mut n = host();
        let generation = CancellationToken::new();
        let id = n.dial_discovered_quic(peer, target, &generation).unwrap();
        // Start the lazy stock QUIC dial future without consuming the queued
        // ConnectionEstablished event, then let the pool complete the handshake.
        poll_client_once(&mut n).await;
        let (client_peer, _) = timeout(Duration::from_secs(2), established.recv())
            .await
            .expect("server did not observe handshake")
            .unwrap();
        assert_eq!(client_peer, n.local_peer_id());
        generation.cancel();
        match outcome(&mut n, id).await {
            Err(DialError::Denied { .. }) => {}
            other => panic!("expected stale admission denial, got {other:?}"),
        }
        assert_eq!(
            n.swarm
                .network_info()
                .connection_counters()
                .num_connections(),
            0
        );
        assert_drained(&n);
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
        assert!(!n.swarm.is_connected(&peer));
        assert!(n.dial_discovered_quic(peer, target, &generation).is_err());
        server_task.abort();
    })
    .await
    .expect("late admission check stalled");
}

#[tokio::test]
async fn discovery_dialer_admits_tcp_and_stock_quic_through_host_run() {
    timeout(Duration::from_secs(15), async {
        let mut tcp_server = host();
        let tcp_peer = tcp_server.local_peer_id();
        let tcp_target = listen_tcp(&mut tcp_server.swarm).await;
        let (tcp_task, mut tcp_established, _) = capture_established(tcp_server.swarm).await;

        let mut quic_server = host();
        let quic_peer = quic_server.local_peer_id();
        let quic_target = listen_quic(&mut quic_server.swarm).await;
        let (quic_task, mut quic_established, _) = capture_established(quic_server.swarm).await;

        let client = host();
        let local = client.local_peer_id();
        let dialer = client.discovery_dialer();
        let state = rpc::NetworkState::from_peer_id(local.to_bytes());
        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        let run = tokio::spawn(client.run(state, cmd_rx));

        let tcp_generation = CancellationToken::new();
        dialer
            .submit(
                tcp_peer,
                tcp_target,
                index(),
                LOCAL,
                DiscoveryTransport::Tcp,
                tcp_generation,
            )
            .await
            .unwrap();
        let (client_peer, endpoint) = timeout(Duration::from_secs(2), tcp_established.recv())
            .await
            .expect("TCP discovery did not connect")
            .unwrap();
        assert_eq!(client_peer, local);
        let ConnectedPoint::Listener { send_back_addr, .. } = endpoint else {
            panic!("TCP server endpoint should be a listener");
        };
        assert!(matches!(
            send_back_addr.iter().nth(1),
            Some(libp2p::multiaddr::Protocol::Tcp(_))
        ));

        let quic_generation = CancellationToken::new();
        dialer
            .submit(
                quic_peer,
                quic_target,
                index(),
                LOCAL,
                DiscoveryTransport::QuicV1,
                quic_generation,
            )
            .await
            .unwrap();
        let (client_peer, endpoint) = timeout(Duration::from_secs(2), quic_established.recv())
            .await
            .expect("stock QUIC discovery did not connect")
            .unwrap();
        assert_eq!(client_peer, local);
        let ConnectedPoint::Listener { send_back_addr, .. } = endpoint else {
            panic!("QUIC server endpoint should be a listener");
        };
        assert!(matches!(
            send_back_addr.iter().nth(1),
            Some(libp2p::multiaddr::Protocol::Udp(_))
        ));

        // Retired generations are rejected synchronously through the same path.
        let retired = CancellationToken::new();
        retired.cancel();
        let error = dialer
            .submit(
                tcp_peer,
                tcp_target,
                index(),
                LOCAL,
                DiscoveryTransport::Tcp,
                retired,
            )
            .await
            .unwrap_err();
        assert_eq!(error, DiscoveryDialError::Retired);
        drop(cmd_tx);
        run.abort();
        tcp_task.abort();
        quic_task.abort();
    })
    .await
    .expect("discovery dialer integration stalled");
}

#[tokio::test]
async fn discovery_dialer_maps_shared_pending_limit_to_overloaded() {
    timeout(Duration::from_secs(15), async {
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let target = std::net::SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let client = host();
        let local = client.local_peer_id();
        let dialer = client.discovery_dialer();
        let state = rpc::NetworkState::from_peer_id(local.to_bytes());
        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        let run = tokio::spawn(client.run(state, cmd_rx));
        for _ in 0..4 {
            dialer
                .submit(
                    PeerId::random(),
                    target,
                    index(),
                    LOCAL,
                    DiscoveryTransport::QuicV1,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
        }
        let error = dialer
            .submit(
                PeerId::random(),
                target,
                index(),
                LOCAL,
                DiscoveryTransport::QuicV1,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, DiscoveryDialError::Overloaded(_)),
            "{error:?}"
        );
        drop(cmd_tx);
        run.abort();
    })
    .await
    .expect("pending-limit mapping stalled");
}

#[tokio::test]
async fn stock_quic_discovery_releases_pending_budget_after_handshake_timeout() {
    timeout(Duration::from_secs(15), async {
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let target = std::net::SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let mut n = host();
        let generation = CancellationToken::new();
        let id = n
            .dial_discovered_quic(PeerId::random(), target, &generation)
            .unwrap();
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        generation.cancel();
        poll_client_once(&mut n).await;
        let result = timeout(Duration::from_secs(10), outcome(&mut n, id))
            .await
            .expect("stock QUIC handshake timeout did not settle");
        assert!(
            matches!(result, Err(DialError::Transport(_))),
            "unexpected timeout outcome: {result:?}"
        );
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (0, 0));
        assert_drained(&n);
        let next = CancellationToken::new();
        assert!(n
            .dial_discovered_quic(PeerId::random(), target, &next)
            .is_ok());
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
    })
    .await
    .expect("timeout cleanup check stalled");
}
