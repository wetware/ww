use super::*;
use crate::system_capnp::stream_dialer;
use futures::AsyncWriteExt;
use libp2p::identity::Keypair;
use rpc::{outbound::OutboundRegistry, stream_dialer::StreamDialerImpl};

#[tokio::test]
async fn granted_stream_redials_after_finder_completion_and_disconnect() {
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::LocalSet::new().run_until(delayed_dial(None)),
    )
    .await
    .expect("discovery, disconnect and granted service response within deadline");
}

#[tokio::test]
async fn granted_stream_survives_stalled_first_transport() {
    let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    // Bound the entire invocation by the StreamDialer caller's dial budget.
    tokio::time::timeout(
        Duration::from_secs(30),
        tokio::task::LocalSet::new().run_until(delayed_dial(Some(stalled))),
    )
    .await
    .expect("stalled first route exhausted the caller deadline");
}

async fn delayed_dial(stalled: Option<tokio::net::TcpListener>) {
    // No Identify or Kad on the server. Only a successful outbound connection
    // can supply the Host with the working route to this provider.
    let mut server = SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            Default::default(),
            libp2p::noise::Config::new,
            libp2p::yamux::Config::default,
        )
        .unwrap()
        .with_behaviour(|_| libp2p_stream::Behaviour::new())
        .unwrap()
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(30)))
        .build();
    let provider = *server.local_peer_id();
    let mut incoming = server
        .behaviour()
        .new_control()
        .accept(rpc::stream_protocol("delayed").unwrap())
        .unwrap();
    server
        .listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .unwrap();
    let address = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
            break address;
        }
    };

    let mut client = Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap();
    let mut expected = Vec::new();
    if let Some(listener) = &stalled {
        let socket = listener.local_addr().unwrap();
        let first =
            Multiaddr::from(socket.ip()).with(libp2p::multiaddr::Protocol::Tcp(socket.port()));
        client.swarm.behaviour_mut().stream.store_mut().routed(
            provider,
            DhtSource::Lan,
            std::slice::from_ref(&first),
        );
        expected.push(first.with_p2p(provider).unwrap().to_vec());
    }
    expected.push(address.clone().with_p2p(provider).unwrap().to_vec());
    let key = b"delayed-stream".to_vec();
    client
        .swarm
        .behaviour_mut()
        .kad_lan
        .store_mut()
        .add_provider(kad::ProviderRecord::new(
            kad::RecordKey::new(&key),
            provider,
            vec![],
        ))
        .unwrap();
    let client_id = client.local_peer_id();
    let state = NetworkState::from_peer_id(client_id.to_bytes());
    let control = client.stream_control();
    let (commands, rx) = mpsc::channel(1);
    let task = tokio::task::spawn_local(client.run(state.clone(), rx));
    let (reply, connected) = oneshot::channel();
    commands
        .send(SwarmCommand::Connect {
            peer_id: provider,
            addrs: vec![address.clone()],
            reply,
        })
        .await
        .unwrap();
    let original = loop {
        if let SwarmEvent::ConnectionEstablished {
            peer_id,
            connection_id,
            ..
        } = server.select_next_some().await
        {
            assert_eq!(peer_id, client_id);
            break connection_id;
        }
    };
    connected.await.unwrap().unwrap();
    assert_eq!(state.snapshot().await.connected_peer_count, 1);

    // Use Finder's one-slot channel and wait until the Host drops the
    // sender on query cleanup. Do not retain the result addresses for dialing.
    let (reply, mut providers) = mpsc::channel(1);
    let (_cancel, cancel) = watch::channel(false);
    commands
        .send(SwarmCommand::KadFindProviders {
            request: rpc::ProviderQueryId(1),
            key,
            count: 1,
            reply,
            cancel,
        })
        .await
        .unwrap();
    let found = providers.recv().await.expect("provider");
    assert_eq!(found.peer_id, provider.to_bytes());
    assert_eq!(found.addrs, expected);
    assert!(providers.recv().await.is_none());
    server.disconnect_peer_id(client_id).unwrap();
    while !matches!(server.select_next_some().await, SwarmEvent::ConnectionClosed { connection_id, .. } if connection_id == original)
    {
    }
    while state.snapshot().await.connected_peer_count != 0 {
        tokio::task::yield_now().await;
    }

    // Authenticate a second connection before accepting the service stream.
    let started = std::time::Instant::now();
    let response = read_service(control, found.peer_id);
    tokio::pin!(response);
    // Require real negotiation traffic before driving the healthy server.
    // Keep the first socket open without replying until the operation ends.
    let stalled_socket = if let Some(listener) = stalled {
        let (mut socket, _) = tokio::select! {
            () = &mut response => panic!("service returned before stalled dial"),
            result = listener.accept() => result.unwrap(),
        };
        tokio::io::AsyncReadExt::read_exact(&mut socket, &mut [0; 1])
            .await
            .unwrap();
        eprintln!(
            "first connection accepted and negotiation started at {:?}",
            started.elapsed()
        );
        Some(socket)
    } else {
        None
    };
    let redial = loop {
        tokio::select! {
            () = &mut response => panic!("service returned before redial"),
            event = server.select_next_some() => {
                if let SwarmEvent::ConnectionEstablished { peer_id, connection_id, .. } = event {
                    assert_eq!(peer_id, client_id);
                    break connection_id;
                }
            }
        }
    };
    assert_ne!(redial, original);
    let serve = async {
        let (peer, mut stream) = incoming.next().await.unwrap();
        assert_eq!(peer, client_id);
        stream.write_all(b"!").await.unwrap();
        stream.close().await.unwrap();
    };

    let exchange = async { tokio::join!(serve, response) };
    tokio::pin!(exchange);
    loop {
        tokio::select! {
            _ = &mut exchange => break,
            _ = server.select_next_some() => {}
        }
    }
    eprintln!(
        "granted service byte received within {:?}",
        started.elapsed()
    );
    if let Some(mut socket) = stalled_socket {
        // The losing attempt must close before the Host shuts down.
        tokio::io::AsyncReadExt::read_to_end(&mut socket, &mut Vec::new())
            .await
            .unwrap();
    }
    drop(commands);
    task.await.unwrap().unwrap();
}

async fn read_service(control: libp2p_stream::Control, peer_id: Vec<u8>) {
    let registry = OutboundRegistry::default();
    let owner = registry.register().unwrap();
    let grant: stream_dialer::Client = capnp_rpc::new_client(
        StreamDialerImpl::new(
            control,
            authority::EpochGuard::fixed(authority::Epoch::zero()),
        )
        .with_outbound_registry(registry),
    );
    let mut dial = grant.dial_request();
    dial.hook.set_invocation_origin(owner.origin()).unwrap();
    dial.get().set_peer(&peer_id);
    dial.get().set_protocol("delayed");

    let reply = dial.send().promise.await.unwrap();
    let stream = reply.get().unwrap().get_stream().unwrap();
    let mut read = stream.read_request();
    read.get().set_max_bytes(1);
    let reply = read.send().promise.await.unwrap();
    assert_eq!(reply.get().unwrap().get_data().unwrap(), b"!");
    owner.close_and_join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn finder_routes_only_the_exact_peer_and_stream_reselects_after_expiry() {
    use libp2p::swarm::{DialError, NetworkBehaviour, ToSwarm};
    let mut client = Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap();
    let peer = PeerId::random();
    let other = PeerId::random();
    let bare: Multiaddr = "/memory/1".parse().unwrap();
    let full = bare.clone().with_p2p(peer).unwrap();
    let conflict = bare.clone().with_p2p(other).unwrap();
    let query = client.swarm.behaviour_mut().kad_lan.get_closest_peers(peer);
    let mut routing = HashMap::from([((DhtSource::Lan, query), (peer, 1))]);
    let (sender, _rx) = mpsc::channel(1);
    let (_cancel, cancellation) = watch::channel(false);
    let mut finds = HashMap::from([(
        1,
        FindRequest {
            sender,
            cancellation,
            seen: HashSet::from([peer]),
            queued_peers: HashSet::new(),
            pending: VecDeque::new(),
            remaining: 0,
            limit: 1,
            delivered: 0,
        },
    )]);
    handle_kad_event(
        DhtSource::Lan,
        query,
        kad::QueryResult::GetClosestPeers(Ok(kad::GetClosestPeersOk {
            key: peer.to_bytes(),
            peers: vec![
                kad::PeerInfo {
                    peer_id: other,
                    addrs: vec![bare.clone()],
                },
                kad::PeerInfo {
                    peer_id: peer,
                    addrs: vec![conflict, bare.clone(), full.clone()],
                },
            ],
        })),
        &kad::ProgressStep {
            count: NonZeroUsize::MIN,
            last: true,
        },
        &mut client.swarm,
        &mut HashMap::new(),
        &mut HashMap::new(),
        &mut HashMap::new(),
        &mut ProviderOwnership::default(),
        &mut finds,
        &mut HashMap::new(),
        &mut routing,
    );
    assert!(routing.is_empty());
    assert_eq!(finds[&1].pending[0].info.addrs, [full.to_vec()]);
    let behaviour = client.swarm.behaviour_mut();
    assert!(behaviour.stream.candidates(&other).is_empty());
    // Repeated snapshots cannot renew the route. Both Kad tables retain it.
    behaviour.kad.add_address(&peer, bare.clone());
    behaviour.kad_lan.add_address(&peer, bare);
    tokio::time::advance(Duration::from_secs(299)).await;
    assert_eq!(behaviour.stream.candidates(&peer), [full]);
    tokio::time::advance(Duration::from_secs(1)).await;
    let mut control = behaviour.stream.new_control();
    let mut open =
        std::pin::pin!(control.open_stream(peer, rpc::stream_protocol("expired").unwrap()));
    assert!(futures::poll!(&mut open).is_pending());
    let ToSwarm::Dial { opts } = futures::future::poll_fn(|cx| behaviour.stream.poll(cx)).await
    else {
        panic!("expected application dial");
    };
    assert!(matches!(
        client.swarm.dial(opts),
        Err(DialError::NoAddresses)
    ));
    assert!(open.await.is_err());
    // Kad can still supply an address for an independent extended dial.
    client.swarm.dial(peer).unwrap();
}

#[tokio::test]
async fn stale_route_falls_back_but_wrong_identity_fails_the_open() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut server = Net::new(
            vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()],
            Keypair::generate_ed25519(), None, vec![],
        ).unwrap();
        let server_id = server.local_peer_id();
        let live = loop {
            if let SwarmEvent::NewListenAddr { address, .. } = server.swarm.select_next_some().await {
                break address;
            }
        };
        let protocol = rpc::stream_protocol("fallback").unwrap();
        let mut incoming = server.stream_control().accept(protocol.clone()).unwrap();
        let mut client = Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap();
        let mut control = client.stream_control();
        let wrong = PeerId::random();
        client.swarm.behaviour_mut().stream.store_mut()
            .routed(wrong, DhtSource::Wan, std::slice::from_ref(&live));
        let mut denied = std::pin::pin!(control.open_stream(wrong, protocol.clone()));
        loop {
            tokio::select! {
                _ = server.swarm.select_next_some() => {}
                event = client.swarm.select_next_some() => {
                    if let SwarmEvent::OutgoingConnectionError { error, peer_id, .. } = event {
                        assert_eq!(peer_id, Some(wrong));
                        assert!(matches!(error, libp2p::swarm::DialError::WrongPeerId { obtained, .. } if obtained == server_id));
                        break;
                    }
                }
                result = &mut denied => panic!("unexpected early result {result:?}"),
            }
        }
        assert!(denied.await.is_err());
        let stream = &mut client.swarm.behaviour_mut().stream;
        assert!(stream.candidates(&wrong).is_empty());
        assert!(stream.candidates(&server_id).is_empty());
        // SmartDial ranks non-IP addresses behind IP routes. Use a private
        // loopback TCP route that refuses immediately in the same ranked group.
        let stale: Multiaddr = "/ip4/127.0.0.1/tcp/1".parse().unwrap();
        stream.store_mut().routed(server_id, DhtSource::Lan, &[stale.clone(), live.clone()]);
        let mut retry = client.stream_control();
        let mut open = std::pin::pin!(retry.open_stream(server_id, protocol));
        let mut opened = false;
        let mut accepted = false;
        while !opened || !accepted {
            tokio::select! {
                _ = server.swarm.select_next_some() => {}
                event = client.swarm.select_next_some() => {
                    if let SwarmEvent::ConnectionEstablished { peer_id, concurrent_dial_errors, .. } = event {
                        assert_eq!(peer_id, server_id);
                        assert_eq!(concurrent_dial_errors.unwrap()[0].0, stale.clone().with_p2p(server_id).unwrap());
                    }
                }
                result = &mut open, if !opened => { result.unwrap(); opened = true; }
                result = incoming.next(), if !accepted => {
                    assert_eq!(result.unwrap().0, client.local_peer_id());
                    accepted = true;
                }
            }
        }
        assert_eq!(client.swarm.behaviour().stream.candidates(&server_id), [live.with_p2p(server_id).unwrap()]);
    }).await.expect("wrong identity and fallback within deadline");
}

#[tokio::test(start_paused = true)]
async fn host_backoff_recovers_and_network_restart_forgets_learned_routes() {
    let identity = Keypair::generate_ed25519();
    let mut client = Net::new(vec![], identity.clone(), None, vec![]).unwrap();
    let peer = PeerId::random();
    // An unsupported transport produces deterministic Swarm failure feedback.
    let route: Multiaddr = "/memory/42".parse().unwrap();
    let full = route.clone().with_p2p(peer).unwrap();
    client
        .swarm
        .behaviour_mut()
        .stream
        .store_mut()
        .identify(peer, std::slice::from_ref(&route));
    client
        .swarm
        .dial(
            DialOpts::peer_id(peer)
                .addresses(vec![route.clone()])
                .build(),
        )
        .unwrap();
    while !matches!(client.swarm.select_next_some().await,
        SwarmEvent::OutgoingConnectionError { peer_id: Some(id), .. } if id == peer)
    {}
    assert!(client.swarm.behaviour().stream.candidates(&peer).is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(
        client.swarm.behaviour().stream.candidates(&peer),
        std::slice::from_ref(&full)
    );

    let local = client.local_peer_id();
    drop(client);
    let mut restarted = Net::new(vec![], identity, None, vec![]).unwrap();
    assert_eq!(restarted.local_peer_id(), local);
    let stream = &mut restarted.swarm.behaviour_mut().stream;
    assert!(stream.candidates(&peer).is_empty());
    stream.store_mut().identify(peer, &[route]);
    assert_eq!(stream.candidates(&peer), [full]);
}
