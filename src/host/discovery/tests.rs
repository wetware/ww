//! Production CandidateSink admission and stock libp2p SmartDial selection.
use super::*;
use crate::host::{
    interfaces::{Assignment, Change, Interface, InterfaceManager, Reconciled},
    Behaviour, BehaviourEvent, DhtSource, SwarmCommand,
};
use authority::{discovery_capnp::Transport, EpochGuard};
use capnp::{message, serialize};
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::{
    core::ConnectedPoint,
    dcutr, identify,
    identity::Keypair,
    multiaddr::Protocol,
    noise, relay,
    swarm::{dial_opts::DialOpts, DialError, NetworkBehaviour, Swarm, SwarmEvent},
    yamux, Multiaddr, PeerId, StreamProtocol, SwarmBuilder,
};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{mpsc, oneshot},
    time::timeout,
};

#[cfg(target_os = "linux")]
mod overlap;

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const TEST_PROTOCOL: StreamProtocol = StreamProtocol::new("/ww/test/stock-quic-discovery");

fn host() -> Net {
    Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap()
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

fn transport_of(address: &Multiaddr) -> &'static str {
    if address.iter().any(|p| matches!(p, Protocol::QuicV1)) {
        "quic"
    } else if address.iter().any(|p| matches!(p, Protocol::Tcp(_))) {
        "tcp"
    } else {
        panic!("expected TCP or QUIC address: {address}")
    }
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
                return ip_port(&address);
            }
        }
    }
}

async fn listen_both<B: NetworkBehaviour>(swarm: &mut Swarm<B>) -> (SocketAddrV4, SocketAddrV4) {
    let tcp = listen_tcp(swarm).await;
    let quic = listen_quic(swarm).await;
    (tcp, quic)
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

fn target(address: SocketAddrV4, transport: DiscoveryTransport) -> DiscoveryTarget {
    DiscoveryTarget {
        target: address,
        transport,
    }
}

fn quic_target(address: SocketAddrV4) -> DiscoveryTarget {
    target(address, DiscoveryTransport::QuicV1)
}

fn tcp_target(address: SocketAddrV4) -> DiscoveryTarget {
    target(address, DiscoveryTransport::Tcp)
}

fn multiaddr(address: SocketAddrV4) -> Multiaddr {
    Multiaddr::from(*address.ip()).with(Protocol::Tcp(address.port()))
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

async fn drive_any<B: NetworkBehaviour>(mut swarm: Swarm<B>) {
    loop {
        swarm.select_next_some().await;
    }
}

fn request_message(
    peer: &[u8],
    candidates: &[(Ipv4Addr, u16, Transport)],
) -> message::Builder<message::HeapAllocator> {
    let mut msg = message::Builder::new_default();
    {
        let mut proposal = msg.init_root::<candidate_sink::submit_params::Builder>();
        proposal.set_peer_id(peer);
        let mut list = proposal.init_candidates(candidates.len() as u32);
        for (index, (ip, port, transport)) in candidates.iter().enumerate() {
            let mut candidate = list.reborrow().get(index as u32);
            candidate.set_transport(*transport);
            let mut destination = candidate.init_destination();
            destination.set_ipv4((*ip).into());
            destination.set_port(*port);
        }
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
            let target_ip = Ipv4Addr::new(192, 0, 2, 77);

            // A combined candidate list is admitted as one peer submission.
            let msg = request_message(
                candidate.to_bytes().as_slice(),
                &[
                    (target_ip, 43144, Transport::Tcp),
                    (target_ip, 43145, Transport::QuicV1),
                ],
            );
            let params = msg
                .get_root_as_reader::<candidate_sink::submit_params::Reader>()
                .unwrap();
            let admission = sink.admission(params).unwrap();
            assert_eq!(admission.peer, candidate);
            assert_eq!(
                admission.targets,
                vec![
                    tcp_target(SocketAddrV4::new(target_ip, 43144)),
                    quic_target(SocketAddrV4::new(target_ip, 43145))
                ]
            );

            // Empty and oversized candidate lists fail before admission.
            for candidates in [
                vec![],
                (0..=MAX_CANDIDATES)
                    .map(|index| (target_ip, 4000 + index as u16, Transport::Tcp))
                    .collect::<Vec<_>>(),
            ] {
                let msg = request_message(candidate.to_bytes().as_slice(), &candidates);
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

            // Unknown transport ordinals fail instead of selecting TCP.
            let tcp = request_message(
                candidate.to_bytes().as_slice(),
                &[(target_ip, 43144, Transport::Tcp)],
            );
            let quic = request_message(
                candidate.to_bytes().as_slice(),
                &[(target_ip, 43144, Transport::QuicV1)],
            );
            let mut bytes = Vec::new();
            let mut quic_bytes = Vec::new();
            serialize::write_message(&mut bytes, &tcp).unwrap();
            serialize::write_message(&mut quic_bytes, &quic).unwrap();
            let index = bytes
                .iter()
                .zip(&quic_bytes)
                .position(|(a, b)| a != b && *a + 1 == *b)
                .expect("transport byte");
            bytes[index] = 2;
            let unknown =
                serialize::read_message(&bytes[..], message::ReaderOptions::new()).unwrap();
            let params = unknown
                .get_root::<candidate_sink::submit_params::Reader>()
                .unwrap();
            assert_eq!(
                sink.admission(params).unwrap_err().kind,
                capnp::ErrorKind::Failed
            );

            // An unset Cap'n Proto transport enum field reads as TCP.
            let omitted = {
                let mut msg = message::Builder::new_default();
                {
                    let mut proposal = msg.init_root::<candidate_sink::submit_params::Builder>();
                    proposal.set_peer_id(candidate.to_bytes().as_slice());
                    let mut list = proposal.init_candidates(1);
                    let item = list.reborrow().get(0);
                    let mut destination = item.init_destination();
                    destination.set_ipv4(target_ip.into());
                    destination.set_port(43144);
                }
                msg
            };
            let admission = sink
                .admission(
                    omitted
                        .get_root_as_reader::<candidate_sink::submit_params::Reader>()
                        .unwrap(),
                )
                .unwrap();
            assert_eq!(
                admission.targets,
                vec![tcp_target(SocketAddrV4::new(target_ip, 43144))]
            );

            // Invalid peer, self, IPv6, ineligible destination and zero port.
            let invalid = request_message(b"bad", &[(target_ip, 43144, Transport::Tcp)]);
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
            let self_request = request_message(
                local_peer.to_bytes().as_slice(),
                &[(target_ip, 43144, Transport::Tcp)],
            );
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
                    let mut list = proposal.init_candidates(1);
                    let mut candidate = list.reborrow().get(0);
                    candidate.set_transport(Transport::Tcp);
                    let mut destination = candidate.init_destination();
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
            // A valid first candidate cannot make a later invalid candidate
            // partially admissible: the whole list is validated before dispatch.
            let mixed = request_message(
                candidate.to_bytes().as_slice(),
                &[
                    (target_ip, 43144, Transport::Tcp),
                    (ineligible, 43144, Transport::Tcp),
                ],
            );
            assert_eq!(
                sink.admission(
                    mixed
                        .get_root_as_reader::<candidate_sink::submit_params::Reader>()
                        .unwrap()
                )
                .unwrap_err()
                .kind,
                capnp::ErrorKind::Failed
            );
            for (ip, port, transport) in [
                (ineligible, 43144, Transport::Tcp),
                (target_ip, 0, Transport::Tcp),
                (Ipv4Addr::UNSPECIFIED, 43144, Transport::QuicV1),
                (Ipv4Addr::new(192, 0, 2, 255), 43144, Transport::QuicV1),
            ] {
                let msg =
                    request_message(candidate.to_bytes().as_slice(), &[(ip, port, transport)]);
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
                targets: vec![tcp_target(SocketAddrV4::new(target_ip, 43144))],
                generation: generation.child_token(),
                reply: tokio::sync::oneshot::channel().0,
            };
            full_tx.try_send(filler).unwrap();
            let full = DiscoveryDialer::new(full_tx);
            let error = full
                .submit(
                    candidate,
                    vec![quic_target(SocketAddrV4::new(target_ip, 43144))],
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
                    vec![quic_target(SocketAddrV4::new(target_ip, 43144))],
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
                let mut list = proposal.init_candidates(1);
                let mut item = list.reborrow().get(0);
                item.set_transport(Transport::QuicV1);
                let mut destination = item.init_destination();
                destination.set_ipv4(target_ip.into());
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
                targets: rpc_targets,
                reply: rpc_reply,
                ..
            } = request;
            assert_eq!(rpc_peer, candidate);
            assert_eq!(rpc_targets.len(), 1);
            assert_eq!(rpc_targets[0].target.port(), 43146);
            assert_eq!(rpc_targets[0].transport, DiscoveryTransport::QuicV1);
            rpc_reply
                .send(Err(DiscoveryDialError::Overloaded("busy".into())))
                .unwrap();
            let error = rpc.await.unwrap().unwrap_err();
            assert_eq!(error.kind, capnp::ErrorKind::Overloaded);

            // Admission awaits the Host reply and maps errors.
            let submit_token = generation.child_token();
            let submit = {
                let dialer = DiscoveryDialer::new(dial_tx);
                tokio::task::spawn_local(async move {
                    dialer
                        .submit(
                            candidate,
                            vec![
                                tcp_target(SocketAddrV4::new(target_ip, 43144)),
                                quic_target(SocketAddrV4::new(target_ip, 43145)),
                            ],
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
                targets: submitted_targets,
                generation: submitted_generation,
                reply,
            } = request;
            assert_eq!(submitted_peer, candidate);
            assert_eq!(submitted_targets.len(), 2);
            assert_eq!(submitted_targets[0].target.port(), 43144);
            assert_eq!(submitted_targets[1].target.port(), 43145);
            assert!(!submitted_generation.is_cancelled());
            reply.send(Ok(())).unwrap();
            submit.await.unwrap().unwrap();

            // Retiring the generation revokes admission synchronously.
            manager.observe(&observer, Change::Link(row.interface.index));
            let msg = request_message(
                candidate.to_bytes().as_slice(),
                &[(target_ip, 43144, Transport::QuicV1)],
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
                let mut list = proposal.init_candidates(1);
                let mut item = list.reborrow().get(0);
                item.set_transport(Transport::QuicV1);
                let mut destination = item.init_destination();
                destination.set_ipv4(target_ip.into());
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
async fn discovery_authenticates_and_preserves_established_lifetime() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));

        let mut n = host();
        let local = n.local_peer_id();
        let generation = CancellationToken::new();
        let id = n
            .dial_discovered(peer, &[quic_target(target)], &generation)
            .unwrap();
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
        assert!(n
            .dial_discovered(peer, &[quic_target(target)], &generation)
            .is_err());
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
    .expect("discovery authentication stalled");
}

#[tokio::test]
async fn discovery_verifies_expected_peer_identity() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let expected = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));

        let mut n = host();
        let generation = CancellationToken::new();
        let wrong = n
            .dial_discovered(PeerId::random(), &[quic_target(target)], &generation)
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
    .expect("discovery wrong-peer check stalled");
}

#[tokio::test]
async fn smart_dial_prefers_quic_and_falls_back_to_tcp() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let (tcp, quic) = listen_both(&mut server.swarm).await;
        let (server_task, mut established, _) = capture_established(server.swarm).await;

        // Warm up QUIC so the dual-dial preference measurement is not dominated
        // by first-handshake setup on the test thread.
        let mut warm = host();
        let warm_generation = CancellationToken::new();
        let warm_id = warm
            .dial_discovered(peer, &[quic_target(quic)], &warm_generation)
            .unwrap();
        assert_eq!(outcome(&mut warm, warm_id).await.unwrap(), peer);
        let _ = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        drop(warm);

        let mut n = host();
        let generation = CancellationToken::new();
        let id = n
            .dial_discovered(peer, &[tcp_target(tcp), quic_target(quic)], &generation)
            .unwrap();
        assert_eq!(outcome(&mut n, id).await.unwrap(), peer);
        let (_, endpoint) = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        let ConnectedPoint::Listener { send_back_addr, .. } = endpoint else {
            panic!("server endpoint should be listener");
        };
        assert_eq!(transport_of(&send_back_addr), "quic");
        assert_drained(&n);
        drop(n);
        server_task.abort();

        // Silent QUIC loss starts native TCP fallback at the SmartDial stagger.
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp = listen_tcp(&mut server.swarm).await;
        let (server_task, mut established, _) = capture_established(server.swarm).await;
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let silent_target = SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let mut n = host();
        let generation = CancellationToken::new();
        let started = Instant::now();
        let id = n
            .dial_discovered(
                peer,
                &[quic_target(silent_target), tcp_target(tcp)],
                &generation,
            )
            .unwrap();
        assert_eq!(outcome(&mut n, id).await.unwrap(), peer);
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        let (_, endpoint) = timeout(Duration::from_secs(2), established.recv())
            .await
            .unwrap()
            .unwrap();
        let ConnectedPoint::Listener { send_back_addr, .. } = endpoint else {
            panic!("server endpoint should be listener");
        };
        assert_eq!(transport_of(&send_back_addr), "tcp");
        assert_drained(&n);
        drop(n);
        server_task.abort();
    })
    .await
    .expect("SmartDial selection/fallback stalled");
}

#[tokio::test]
async fn smart_dial_rejects_wrong_peer_on_each_transport_and_combined_list() {
    timeout(Duration::from_secs(15), async {
        // All candidates reach the same wrong identity. Whichever transport
        // completes first is checked against the expected PeerID; SmartDial is
        // a first-success race, not a per-candidate fail-closed filter.
        let mut wrong = host();
        let wrong_peer = wrong.local_peer_id();
        let (wrong_tcp, wrong_quic) = listen_both(&mut wrong.swarm).await;
        let wrong_task = tokio::spawn(drive(wrong.swarm));
        let expected = PeerId::random();
        for targets in [
            vec![quic_target(wrong_quic)],
            vec![tcp_target(wrong_tcp)],
            vec![tcp_target(wrong_tcp), quic_target(wrong_quic)],
        ] {
            let mut n = host();
            let generation = CancellationToken::new();
            let id = n.dial_discovered(expected, &targets, &generation).unwrap();
            match outcome(&mut n, id).await {
                Err(DialError::WrongPeerId { obtained, .. }) => {
                    assert_eq!(obtained, wrong_peer);
                }
                other => panic!("expected WrongPeerId for {targets:?}, got {other:?}"),
            }
            assert_drained(&n);
            assert!(!n.swarm.is_connected(&wrong_peer));
            assert!(!n.swarm.is_connected(&expected));
        }
        wrong_task.abort();
    })
    .await
    .expect("SmartDial identity check stalled");
}

#[tokio::test]
async fn discovery_reuses_stock_quic_listener_endpoint_and_cached_dialer() {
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
            .dial_discovered(peer, &[quic_target(target)], &generation)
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
            .dial_discovered(peer_one, &[quic_target(target_one)], &generation_one)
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
            .dial_discovered(peer_two, &[quic_target(target_two)], &generation_two)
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
async fn discovery_shares_bounded_admission_and_duplicate_suppression() {
    timeout(Duration::from_secs(15), async {
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let silent_target = SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let mut n = host();
        let generation = CancellationToken::new();
        for _ in 0..4 {
            n.dial_discovered(PeerId::random(), &[quic_target(silent_target)], &generation)
                .unwrap();
        }
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (4, 0));
        let error = n
            .dial_discovered(PeerId::random(), &[quic_target(silent_target)], &generation)
            .unwrap_err();
        assert!(error.to_string().contains("discovery dial limit reached"));
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (4, 0));
        drop(n);

        // A duplicate discovery dial is rejected; one ordinary dial to the peer
        // can still proceed while the discovery attempt is pending.
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp_addr = listen_tcp(&mut server.swarm).await;
        let (server_task, _established, _) = capture_established(server.swarm).await;
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let silent_target = SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let mut n = host();
        let generation = CancellationToken::new();
        let discovery = n
            .dial_discovered(peer, &[quic_target(silent_target)], &generation)
            .unwrap();
        let condition = n.swarm.behaviour().stream.ordinary_condition(peer);
        assert!(matches!(
            condition,
            libp2p::swarm::dial_opts::PeerCondition::Disconnected
        ));
        let duplicate = n.dial_discovered(peer, &[tcp_target(tcp_addr)], &generation);
        assert!(duplicate
            .unwrap_err()
            .to_string()
            .contains("dial condition"));
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        let ordinary = DialOpts::peer_id(peer)
            .condition(condition)
            .addresses(vec![
                Multiaddr::from(*tcp_addr.ip()).with(Protocol::Tcp(tcp_addr.port()))
            ])
            .build();
        let ordinary_id = ordinary.connection_id();
        n.swarm.dial(ordinary).unwrap();
        assert_eq!(outcome(&mut n, ordinary_id).await.unwrap(), peer);
        assert!(n.swarm.is_connected(&peer));
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        generation.cancel();
        // Stock transports cannot abort an in-flight handshake on retirement;
        // the pending ID stays budgeted until its terminal event.
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        assert!(n
            .dial_discovered(peer, &[quic_target(silent_target)], &generation)
            .is_err());
        let _ = discovery;
        server_task.abort();
    })
    .await
    .expect("shared admission check stalled");
}

#[tokio::test]
async fn discovery_rejects_late_admission_after_generation_retirement() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_quic(&mut server.swarm).await;
        let (server_task, mut established, active) = capture_established(server.swarm).await;

        let mut n = host();
        let generation = CancellationToken::new();
        let id = n
            .dial_discovered(peer, &[quic_target(target)], &generation)
            .unwrap();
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
        assert!(n
            .dial_discovered(peer, &[quic_target(target)], &generation)
            .is_err());
        server_task.abort();
    })
    .await
    .expect("late admission check stalled");
}

#[tokio::test]
async fn discovery_dialer_admits_tcp_and_quic_through_host_run() {
    timeout(Duration::from_secs(15), async {
        let mut tcp_server = host();
        let tcp_peer = tcp_server.local_peer_id();
        let tcp_addr = listen_tcp(&mut tcp_server.swarm).await;
        let (tcp_task, mut tcp_established, _) = capture_established(tcp_server.swarm).await;

        let mut quic_server = host();
        let quic_peer = quic_server.local_peer_id();
        let quic_addr = listen_quic(&mut quic_server.swarm).await;
        let (quic_task, mut quic_established, _) = capture_established(quic_server.swarm).await;

        let client = host();
        let local = client.local_peer_id();
        let dialer = client.discovery_dialer();
        let state = rpc::NetworkState::from_peer_id(local.to_bytes());
        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        let run = tokio::spawn(client.run(state, cmd_rx));

        let tcp_generation = CancellationToken::new();
        dialer
            .submit(tcp_peer, vec![tcp_target(tcp_addr)], tcp_generation)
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
            Some(Protocol::Tcp(_))
        ));

        let quic_generation = CancellationToken::new();
        dialer
            .submit(quic_peer, vec![quic_target(quic_addr)], quic_generation)
            .await
            .unwrap();
        let (client_peer, endpoint) = timeout(Duration::from_secs(2), quic_established.recv())
            .await
            .expect("discovery did not connect")
            .unwrap();
        assert_eq!(client_peer, local);
        let ConnectedPoint::Listener { send_back_addr, .. } = endpoint else {
            panic!("QUIC server endpoint should be a listener");
        };
        assert!(matches!(
            send_back_addr.iter().nth(1),
            Some(Protocol::Udp(_))
        ));

        let retired = CancellationToken::new();
        retired.cancel();
        let error = dialer
            .submit(tcp_peer, vec![tcp_target(tcp_addr)], retired)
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
async fn discovery_dialer_maps_pending_limit_to_overloaded() {
    timeout(Duration::from_secs(15), async {
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let target = SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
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
                    vec![quic_target(target)],
                    CancellationToken::new(),
                )
                .await
                .unwrap();
        }
        let error = dialer
            .submit(
                PeerId::random(),
                vec![quic_target(target)],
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
async fn discovery_releases_pending_budget_after_handshake_timeout() {
    timeout(Duration::from_secs(15), async {
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let target = SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());
        let mut n = host();
        let generation = CancellationToken::new();
        let id = n
            .dial_discovered(PeerId::random(), &[quic_target(target)], &generation)
            .unwrap();
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
        generation.cancel();
        poll_client_once(&mut n).await;
        let result = timeout(Duration::from_secs(10), outcome(&mut n, id))
            .await
            .expect("handshake timeout did not settle");
        assert!(
            matches!(result, Err(DialError::Transport(_))),
            "unexpected timeout outcome: {result:?}"
        );
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (0, 0));
        assert_drained(&n);
        let next = CancellationToken::new();
        assert!(n
            .dial_discovered(PeerId::random(), &[quic_target(target)], &next)
            .is_ok());
        assert_eq!(n.swarm.behaviour().stream.pending_dials(), (1, 0));
    })
    .await
    .expect("timeout cleanup check stalled");
}

#[tokio::test]
async fn ordinary_stream_survives_pending_discovery_to_same_peer() {
    timeout(Duration::from_secs(15), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let tcp = listen_tcp(&mut server.swarm).await;
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let server_task = tokio::spawn(drive(server.swarm));

        let client = host();
        let local = client.local_peer_id();
        let control = client.stream_control();
        let silent = UdpSocket::bind((LOCAL, 0)).await.unwrap();
        let silent_target = SocketAddrV4::new(LOCAL, silent.local_addr().unwrap().port());

        // Seed the application address book, then install the pending
        // discovery attempt before starting the Host loop.
        let mut client = client;
        let address = Multiaddr::from(*tcp.ip()).with(Protocol::Tcp(tcp.port()));
        client
            .swarm
            .behaviour_mut()
            .stream
            .store_mut()
            .identify(peer, &[address]);
        let generation = CancellationToken::new();
        let _discovery = client
            .dial_discovered(peer, &[quic_target(silent_target)], &generation)
            .unwrap();
        let state = rpc::NetworkState::from_peer_id(local.to_bytes());
        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        let run = tokio::spawn(client.run(state, cmd_rx));

        // Application stream dialing remains usable while discovery is pending
        // for the same peer.
        let mut control = control;
        let mut out = timeout(
            Duration::from_secs(3),
            control.open_stream(peer, TEST_PROTOCOL),
        )
        .await
        .expect("ordinary stream open stalled behind discovery")
        .unwrap();
        out.write_all(b"before").await.unwrap();
        out.flush().await.unwrap();
        let (sender, mut input) = timeout(Duration::from_secs(3), incoming.next())
            .await
            .expect("server did not accept ordinary stream")
            .unwrap();
        assert_eq!(sender, local);
        let mut bytes = [0; 6];
        input.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"before");

        // Retiring discovery does not disturb the established ordinary stream.
        generation.cancel();
        out.write_all(b"after").await.unwrap();
        out.flush().await.unwrap();
        let mut bytes = [0; 5];
        input.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"after");
        drop(out);
        drop(cmd_tx);
        run.abort();
        server_task.abort();
        let _ = tcp;
    })
    .await
    .expect("ordinary stream regression stalled");
}

#[tokio::test]
async fn stale_discovery_failure_does_not_drain_an_ordinary_stream_to_same_peer() {
    check_ordinary_stream(false).await;
}

#[tokio::test]
async fn discovery_admission_denial_does_not_take_the_ordinary_stream_queue() {
    check_ordinary_stream(true).await;
}

async fn check_ordinary_stream(deny_at_admission: bool) {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let mut incoming = server.stream_control().accept(TEST_PROTOCOL).unwrap();
        let target = listen_tcp(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));
        let discovery_proxy = hold(target).await;
        let ordinary_proxy = hold(target).await;
        let mut n = host();
        let generation = CancellationToken::new();
        let id = n
            .dial_discovered(peer, &[tcp_target(discovery_proxy.target)], &generation)
            .unwrap();
        discovery_proxy.ready.await.unwrap();
        // Synchronous duplicate refusal must clear only the rejected dispatch.
        assert!(n
            .dial_discovered(peer, &[tcp_target(target)], &generation)
            .is_err());
        n.swarm.behaviour_mut().stream.store_mut().routed(
            peer,
            DhtSource::Lan,
            &[multiaddr(ordinary_proxy.target)],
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
        ordinary_proxy.ready.await.unwrap();
        assert_eq!(
            n.swarm
                .network_info()
                .connection_counters()
                .num_pending_outgoing(),
            2
        );
        if deny_at_admission {
            let limits = n.swarm.behaviour_mut().connection_limits.limits_mut();
            let saved = limits.clone();
            *limits = saved.clone().with_max_established_outgoing(Some(0));
            discovery_proxy.release.send(()).unwrap();
            assert!(matches!(
                outcome(&mut n, id).await,
                Err(DialError::Denied { .. })
            ));
            *n.swarm.behaviour_mut().connection_limits.limits_mut() = saved;
            let mut closed = discovery_proxy.task;
            loop {
                tokio::select! {
                    result = &mut closed => break result.unwrap(),
                    event = n.swarm.select_next_some() => assert!(!matches!(event,
                        SwarmEvent::ConnectionEstablished { .. } | SwarmEvent::OutgoingConnectionError { .. }
                    )),
                }
            }
        } else {
            generation.cancel();
            discovery_proxy.release.send(()).unwrap();
            assert!(matches!(
                outcome(&mut n, id).await,
                Err(DialError::Denied { .. })
            ));
            // Polling the Swarm releases the denied muxer and closes the proxy.
            let mut closed = discovery_proxy.task;
            loop {
                tokio::select! {
                    result = &mut closed => break result.unwrap(),
                    event = n.swarm.select_next_some() => assert!(!matches!(event,
                        SwarmEvent::ConnectionEstablished { .. } | SwarmEvent::OutgoingConnectionError { .. }
                    )),
                }
            }
        }
        assert!(futures::poll!(&mut open).is_pending());
        ordinary_proxy.release.send(()).unwrap();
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
        server_task.abort();
        ordinary_proxy.task.abort();
    })
    .await
    .expect("same-peer stream stalled");
}

#[tokio::test]
async fn explicit_connect_keeps_its_reply_and_suppresses_duplicate_ordinary_dials() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_tcp(&mut server.swarm).await;
        let server_task = tokio::spawn(drive(server.swarm));
        let discovery_proxy = hold(target).await;
        let ordinary_proxy = hold(target).await;
        let mut n = host();
        let generation = CancellationToken::new();
        n.dial_discovered(peer, &[tcp_target(discovery_proxy.target)], &generation)
            .unwrap();
        discovery_proxy.ready.await.unwrap();
        let state = rpc::NetworkState::from_peer_id(n.local_peer_id().to_bytes());
        let (tx, rx) = mpsc::channel(2);
        let request = || {
            let (reply, result) = oneshot::channel();
            tx.try_send(SwarmCommand::Connect {
                peer_id: peer,
                addrs: vec![multiaddr(ordinary_proxy.target)],
                reply,
            })
            .unwrap();
            result
        };
        let mut run = std::pin::pin!(n.run(state, rx));
        let check = async {
            let first = request();
            ordinary_proxy.ready.await.unwrap();
            assert!(request().await.unwrap().is_err());
            generation.cancel();
            discovery_proxy.release.send(()).unwrap();
            discovery_proxy.task.await.unwrap();
            // The first reply belongs to the ordinary dial. Holding the
            // server response prevents that dial from winning this race.
            assert!(request().await.unwrap().is_err());
            ordinary_proxy.release.send(()).unwrap();
            first.await.unwrap().unwrap();
        };
        tokio::select! {
            result = &mut run => panic!("Host stopped early: {result:?}"),
            () = check => {}
        }
        drop(tx);
        run.await.unwrap();
        server_task.abort();
        ordinary_proxy.task.abort();
    })
    .await
    .expect("explicit connect stalled");
}

#[tokio::test]
async fn authenticated_inbound_connection_can_still_complete_an_ordinary_connect() {
    timeout(Duration::from_secs(10), async {
        let mut server = host();
        let peer = server.local_peer_id();
        let target = listen_tcp(&mut server.swarm).await;
        let ordinary_proxy = hold(target).await;
        let mut n = host();
        let local = n.local_peer_id();
        let address = multiaddr(listen_tcp(&mut n.swarm).await);
        let state = rpc::NetworkState::from_peer_id(local.to_bytes());
        let (tx, rx) = mpsc::channel(1);
        let (reply, result) = oneshot::channel();
        tx.try_send(SwarmCommand::Connect {
            peer_id: peer,
            addrs: vec![multiaddr(ordinary_proxy.target)],
            reply,
        })
        .unwrap();
        let client = tokio::spawn(n.run(state, rx));
        // Hold the outbound Noise reply until the peer connects back.
        let mut ready = ordinary_proxy.ready;
        loop {
            tokio::select! {
                result = &mut ready => break result.unwrap(),
                _ = server.swarm.select_next_some() => {}
            }
        }
        server
            .swarm
            .dial(DialOpts::peer_id(local).addresses(vec![address]).build())
            .unwrap();
        let server_task = tokio::spawn(drive(server.swarm));
        result.await.unwrap().unwrap();
        drop(tx);
        client.await.unwrap().unwrap();
        ordinary_proxy.task.await.unwrap();
        server_task.abort();
    })
    .await
    .expect("inbound connection did not resolve Connect");
}

#[tokio::test]
async fn stock_relay_reservation_and_direct_connection_upgrade() {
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
        let ra = multiaddr(listen_tcp(&mut r).await);
        r.add_external_address(ra.clone());
        let mut dst = host().swarm;
        let peer = *dst.local_peer_id();
        listen_tcp(&mut dst).await;
        listen_tcp(&mut src).await;
        let circuit = ra
            .with(Protocol::P2p(*r.local_peer_id()))
            .with(Protocol::P2pCircuit)
            .with(Protocol::P2p(peer));
        let r = tokio::spawn(drive_any(r));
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
        let dst = tokio::spawn(drive_any(dst));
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

#[test]
fn discovery_target_addresses_deduplicate_and_validate() {
    let target = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 77), 43144);
    let addresses =
        discovery_addresses(&[tcp_target(target), tcp_target(target), quic_target(target)])
            .unwrap();
    assert_eq!(addresses.len(), 2);
    assert!(addresses
        .iter()
        .any(|address| transport_of(address) == "tcp"));
    assert!(addresses
        .iter()
        .any(|address| transport_of(address) == "quic"));
    assert!(discovery_addresses(&[]).is_err());
    assert!(
        discovery_addresses(&[tcp_target(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 43144))])
            .is_err()
    );
    assert!(discovery_addresses(&[tcp_target(SocketAddrV4::new(
        Ipv4Addr::new(192, 0, 2, 77),
        0
    ))])
    .is_err());
}
