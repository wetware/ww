//! Run only through tests/scoped_tcp_linux.py in isolated network namespaces.
use super::*;
use std::io::Write;

const REMOTE: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 9);
const SERVICE: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43144);
const STALLED: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43145);
const NOISE: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43146);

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
    listen_at(&mut server.swarm, SERVICE).await;
    let proxy = hold_at(SERVICE, NOISE.port()).await;
    let task = tokio::spawn(drive(server.swarm));
    println!("READY {id}");
    io::stdout().flush().unwrap();
    proxy.ready.await.unwrap();
    assert_eq!(step("held").await, "release");
    proxy.release.send(()).unwrap();
    proxy.task.await.unwrap();
    task.await.unwrap();
}

async fn verify(index: NonZeroU32, source: Ipv4Addr, peer: PeerId, stop: &CancellationToken) {
    let mut n = host();
    let id = n
        .dial_scoped_tcp(peer, SERVICE, index, source, stop)
        .unwrap();
    assert_eq!(outcome(&mut n, id).await.unwrap(), peer);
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
    assert!(n.dial_scoped_tcp(pa, SERVICE, a, old_ip, &old).is_err());
    verify(a, ip, pa, &active).await;

    // A second Host lets us hold two attempts to A without overriding
    // ordinary duplicate suppression. Both share the interface generation.
    let mut syn = host();
    let pending = syn.dial_scoped_tcp(pa, STALLED, a, ip, &active).unwrap();
    let first = n.dial_scoped_tcp(pa, NOISE, a, ip, &active).unwrap();
    let second = n.dial_scoped_tcp(pb, NOISE, b, b_ip, &survivor).unwrap();
    let ordinary = DialOpts::peer_id(pb)
        .condition(n.swarm.behaviour().stream.ordinary_condition(pb))
        .addresses(vec![addr(SERVICE)])
        .build();
    let live = ordinary.connection_id();
    n.swarm.dial(ordinary).unwrap();
    assert_eq!(outcome(&mut n, live).await.unwrap(), pb);
    assert_eq!(step("delete").await, "deleted");
    active.cancel();
    for result in [
        outcome(&mut syn, pending).await,
        outcome(&mut n, first).await,
    ] {
        // libp2p wraps the adapter error in several transports. Do not
        // count a generic transport failure or handshake timeout as cancellation.
        let Err(DialError::Transport(errors)) = result else {
            panic!("expected adapter cancellation, got {result:?}");
        };
        let [(_, TransportError::Other(error))] = errors.as_slice() else {
            panic!("expected one transport error, got {errors:?}");
        };
        assert_eq!(error.to_string(), "scoped TCP dial cancelled");
    }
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
    assert!(n.dial_scoped_tcp(pa, SERVICE, a, ip, &active).is_err());
    assert_eq!(step("retired").await, "released");
    assert_eq!(outcome(&mut n, second).await.unwrap(), pb);
    assert_drained(&n);
    assert!(n.swarm.close_connection(second));
    loop {
        if let SwarmEvent::ConnectionClosed { connection_id, .. } = n.swarm.select_next_some().await
        {
            assert_eq!(connection_id, second);
            break;
        }
    }
    assert!(n.swarm.is_connected(&pb));
    assert_eq!(step("control").await, "go");
    // A source-only bind can now reach B through the ordinary route.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind((ip, 0).into()).unwrap();
    drop(socket.connect(SERVICE.into()).await.unwrap());
    let pc: PeerId = step("reuse").await.parse().unwrap();
    assert_ne!(pc, pa);
    assert_ne!(pc, pb);
    assert_eq!(index_of("patha"), a);
    assert!(n.dial_scoped_tcp(pa, SERVICE, a, ip, &active).is_err());
    assert_eq!(step("stale").await, "fresh");
    verify(a, ip, pc, &CancellationToken::new()).await;
    println!("PASS overlap");
}

#[tokio::test]
#[ignore = "requires isolated veth pairs and a controlling process, see doc/scoped-tcp.md"]
async fn linux_veth() {
    match std::env::var("WW_SCOPED_TCP_ROLE").as_deref() {
        Ok("peer") => peer().await,
        Ok("hub") => hub().await,
        _ => panic!("run tests/scoped_tcp_linux.py"),
    }
}
