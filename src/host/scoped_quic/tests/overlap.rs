//! Run only through tests/scoped_quic_linux.py in isolated network namespaces.
use super::*;
use std::io::Write;

const REMOTE: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 9);
const SERVICE: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43144);
const STALLED: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43145);
const STALLED2: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43146);
const FALLBACK_TCP: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43147);
const QUIET: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43148);

fn index_of(name: &str) -> NonZeroU32 {
    NonZeroU32::new(nix::net::if_::if_nametoindex(name).unwrap()).unwrap()
}

// Keep polling the runtime while the driver observes socket state or edits links.
async fn step(name: &str) -> String {
    println!("STEP {name}");
    io::stdout().flush().unwrap();
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        assert_ne!(io::stdin().read_line(&mut line).unwrap(), 0);
        line.trim().to_owned()
    })
    .await
    .unwrap()
}

async fn peer() {
    let mut server = host();
    let id = server.local_peer_id();
    let quic = server
        .swarm
        .listen_on("/ip4/10.77.0.9/udp/43144/quic-v1".parse().unwrap())
        .unwrap();
    let tcp = server
        .swarm
        .listen_on("/ip4/10.77.0.9/tcp/43147".parse().unwrap())
        .unwrap();
    let (mut have_quic, mut have_tcp) = (false, false);
    while !(have_quic && have_tcp) {
        if let SwarmEvent::NewListenAddr { listener_id, .. } = server.swarm.select_next_some().await
        {
            have_quic |= listener_id == quic;
            have_tcp |= listener_id == tcp;
        }
    }
    println!("READY {id}");
    io::stdout().flush().unwrap();
    drive(server.swarm).await;
}

async fn verify(index: NonZeroU32, source: Ipv4Addr, peer: PeerId, stop: &CancellationToken) {
    let mut n = host();
    let id = n
        .dial_scoped_quic(peer, SERVICE, index, source, stop)
        .unwrap();
    let outcome = settle(&mut n, &[id]).await.remove(&id).unwrap();
    match outcome {
        DialOutcome::Established(established, _) => assert_eq!(established, peer),
        other => panic!("scoped QUIC failed: {other:?}"),
    }
    assert_drained(&n);
}

async fn hub() {
    let a = index_of("patha");
    let b = index_of("pathb");
    let pa: PeerId = step("peer-a").await.parse().unwrap();
    let pb: PeerId = step("peer-b").await.parse().unwrap();
    assert_ne!(pa, pb);
    let old_ip = Ipv4Addr::new(10, 77, 0, 1);
    let ip = Ipv4Addr::new(10, 77, 0, 3);
    let b_ip = Ipv4Addr::new(10, 77, 0, 2);
    let old = CancellationToken::new();
    let active = CancellationToken::new();
    let survivor = CancellationToken::new();
    verify(a, old_ip, pa, &old).await;
    verify(b, b_ip, pb, &survivor).await;

    assert_eq!(step("replace").await, "replaced");
    old.cancel();
    assert_eq!(index_of("patha"), a);
    let mut n = host();
    assert!(n.dial_scoped_quic(pa, SERVICE, a, old_ip, &old).is_err());
    verify(a, ip, pa, &active).await;

    // Hold two pending scoped QUIC attempts on A and two live connections to B.
    let mut syn = host();
    let pending = syn.dial_scoped_quic(pa, STALLED, a, ip, &active).unwrap();
    let mut n = host();
    let first = n.dial_scoped_quic(pa, STALLED2, a, ip, &active).unwrap();
    let second = n.dial_scoped_quic(pb, SERVICE, b, b_ip, &survivor).unwrap();
    let ordinary = DialOpts::peer_id(pb)
        .condition(n.swarm.behaviour().stream.ordinary_condition(pb))
        .addresses(vec![quic_addr(SERVICE)])
        .build();
    let live = ordinary.connection_id();
    n.swarm.dial(ordinary).unwrap();
    let outcomes = settle(&mut n, &[second, live]).await;
    for id in [second, live] {
        match &outcomes[&id] {
            DialOutcome::Established(peer, _) => assert_eq!(*peer, pb),
            other => panic!("B connection failed: {other:?}"),
        }
    }
    assert!(n.swarm.is_connected(&pb));

    assert_eq!(step("delete").await, "deleted");
    active.cancel();
    let outcomes = settle(&mut syn, &[pending]).await;
    expect_cancelled(&outcomes[&pending]);
    let outcomes = settle(&mut n, &[first]).await;
    expect_cancelled(&outcomes[&first]);
    assert_eq!(
        syn.swarm
            .network_info()
            .connection_counters()
            .num_connections(),
        0
    );
    assert_drained(&syn);
    assert!(!n.swarm.is_connected(&pa));
    assert!(n.swarm.is_connected(&pb));
    assert!(n.dial_scoped_quic(pa, SERVICE, a, ip, &active).is_err());
    assert_drained(&n);
    assert_eq!(step("retired").await, "released");
    assert!(n.swarm.close_connection(second));
    loop {
        if let SwarmEvent::ConnectionClosed { connection_id, .. } = n.swarm.select_next_some().await
        {
            if connection_id == second {
                break;
            }
        }
    }
    assert!(n.swarm.is_connected(&pb));

    assert_eq!(step("control").await, "go");
    let socket = std::net::UdpSocket::bind((ip, 0)).unwrap();
    socket.send_to(b"control", SocketAddr::V4(SERVICE)).unwrap();
    // A port not matched by earlier terminal filters carries the from_moved count.
    socket
        .send_to(b"control", SocketAddr::V4(SocketAddrV4::new(REMOTE, 43149)))
        .unwrap();
    drop(socket);

    let pc: PeerId = step("reuse").await.parse().unwrap();
    assert_ne!(pc, pa);
    assert_ne!(pc, pb);
    assert_eq!(index_of("patha"), a);
    assert!(n.dial_scoped_quic(pa, SERVICE, a, ip, &active).is_err());
    assert_eq!(step("stale").await, "fresh");
    verify(a, ip, pc, &CancellationToken::new()).await;

    // QUIC preference when both transports are eligible on the reused interface.
    let mut q = host();
    let generation = CancellationToken::new();
    let mut dials = DiscoveryDials::default().with_probation(Duration::from_secs(5));
    let candidate = DiscoveryCandidate::new(pc, a, ip, generation)
        .transport(ScopedTransport::QuicV1, SERVICE)
        .transport(ScopedTransport::Tcp, FALLBACK_TCP);
    let id = dials.start(&mut q, candidate).unwrap();
    let outcome = settle(&mut q, &[id]).await.remove(&id).unwrap();
    match outcome {
        DialOutcome::Established(peer, ConnectedPoint::Dialer { address, .. }) => {
            assert_eq!(peer, pc);
            assert!(is_quic(&address));
        }
        other => panic!("QUIC preference failed: {other:?}"),
    }
    dials.succeeded(id);
    assert_eq!(dials.len(), 0);
    assert_drained(&q);
    assert_eq!(step("quic").await, "tcp");

    // Bounded TCP fallback stays on the selected interface instead of ordinary routing to B.
    let mut f = host();
    let generation = CancellationToken::new();
    let mut dials = DiscoveryDials::default();
    let candidate = DiscoveryCandidate::new(pc, a, ip, generation)
        .transport(ScopedTransport::QuicV1, QUIET)
        .transport(ScopedTransport::Tcp, FALLBACK_TCP);
    let quic_id = dials.start(&mut f, candidate).unwrap();
    let outcome = settle(&mut f, &[quic_id]).await.remove(&quic_id).unwrap();
    let DialOutcome::Failed(error) = outcome else {
        panic!("expected QUIC probation failure: {outcome:?}");
    };
    let tcp_id = dials
        .failed(&mut f, quic_id, &error)
        .unwrap()
        .expect("TCP fallback should start");
    let outcome = settle(&mut f, &[tcp_id]).await.remove(&tcp_id).unwrap();
    match outcome {
        DialOutcome::Established(peer, ConnectedPoint::Dialer { address, .. }) => {
            assert_eq!(peer, pc);
            assert!(is_tcp(&address));
            assert_eq!(ip_port(&address), FALLBACK_TCP);
        }
        other => panic!("TCP fallback failed: {other:?}"),
    }
    dials.succeeded(tcp_id);
    assert_eq!(dials.len(), 0);
    assert_drained(&f);
    assert_eq!(step("fallback").await, "checked");
    println!("PASS overlap");
}

#[tokio::test]
#[ignore = "requires isolated veth pairs and a controlling process, see doc/scoped-quic.md"]
async fn linux_veth() {
    match std::env::var("WW_SCOPED_QUIC_ROLE").as_deref() {
        Ok("peer") => peer().await,
        Ok("hub") => hub().await,
        _ => panic!("run tests/scoped_quic_linux.py"),
    }
}
