//! Run only through tests/discovery_quic_linux.py in isolated network namespaces.
//!
//! Records actual stock libp2p QUIC routing behavior: stock transport and OS
//! routing select the outbound interface; expected PeerID verification rejects
//! a route reaching another peer on an overlapping network. Ordinary OS
//! routing is accepted for R3; strict outbound interface confinement is
//! withdrawn as an R3 requirement and may be revisited upon demonstrated
//! need, preferably upstream.
use super::*;
use crate::host::{
    discovery::{DiscoveryDialer, DiscoverySink, DiscoveryTarget, DiscoveryTransport},
    interfaces::{Assignment, Change, Interface, InterfaceManager, Observer, Reconciled},
    SwarmCommand,
};
use authority::{discovery_capnp::candidate_sink, EpochGuard};
use std::{
    io::{self, Write},
    net::SocketAddrV4,
    num::NonZeroU32,
    rc::Rc,
    sync::Arc,
    time::Instant,
};
use tokio::sync::{mpsc, oneshot};

const REMOTE: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 9);
const SERVICE: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43144);
const QUIET: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43145);
const PROBE: SocketAddrV4 = SocketAddrV4::new(REMOTE, 43146);

fn index_of(name: &str) -> NonZeroU32 {
    NonZeroU32::new(nix::net::if_::if_nametoindex(name).unwrap()).unwrap()
}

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
    let listener = server
        .swarm
        .listen_on("/ip4/10.77.0.9/udp/43144/quic-v1".parse().unwrap())
        .unwrap();
    loop {
        if let SwarmEvent::NewListenAddr { listener_id, .. } = server.swarm.select_next_some().await
        {
            if listener_id == listener {
                break;
            }
        }
    }
    println!("READY {id}");
    io::stdout().flush().unwrap();
    drive(server.swarm).await;
}

struct RunningClient {
    dialer: DiscoveryDialer,
    state: rpc::NetworkState,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    _cmd_tx: mpsc::Sender<SwarmCommand>,
}

impl RunningClient {
    fn start() -> Self {
        let net = host();
        let local = net.local_peer_id();
        let dialer = net.discovery_dialer();
        let state = rpc::NetworkState::from_peer_id(local.to_bytes());
        let (cmd_tx, cmd_rx) = mpsc::channel(1);
        let task = tokio::spawn(net.run(state.clone(), cmd_rx));
        Self {
            dialer,
            state,
            task,
            _cmd_tx: cmd_tx,
        }
    }
}

impl Drop for RunningClient {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct GenerationSetup {
    manager: InterfaceManager,
    observer: Observer,
    generation: Arc<Generation>,
    _sink: Rc<DiscoverySink>,
    client: candidate_sink::Client,
}

impl GenerationSetup {
    async fn new(interface: Interface, client: &RunningClient, local_peer_id: PeerId) -> Self {
        let epoch = EpochGuard::fixed(authority::Epoch::zero());
        let mut manager =
            InterfaceManager::new(epoch, 2.try_into().unwrap(), 1.try_into().unwrap());
        let observer = manager.subscribed();
        let row = Assignment {
            interface,
            eligible: true,
        };
        let scan = manager.begin_scan(&observer).unwrap();
        let (tx, rx) = oneshot::channel();
        let mut tx = Some(tx);
        assert_eq!(
            manager.reconcile(scan, &[row], |generation| {
                let _ = tx.take().unwrap().send(generation.clone());
                let wait = generation.clone();
                async move {
                    wait.cancelled().await;
                }
            }),
            Reconciled::Current
        );
        let generation = rx.await.unwrap();
        let sink = Rc::new(DiscoverySink::new(
            generation.clone(),
            local_peer_id,
            client.dialer.clone(),
        ));
        let client = capnp_rpc::new_client_from_rc(sink.clone());
        Self {
            manager,
            observer,
            generation,
            _sink: sink,
            client,
        }
    }

    fn retire(&mut self, change: Change) {
        self.manager.observe(&self.observer, change);
        assert!(!self.generation.is_live());
    }

    async fn shutdown(self) {
        let Self { manager, .. } = self;
        manager.shutdown().await.unwrap();
    }
}

async fn submit_quic(
    client: &candidate_sink::Client,
    peer: PeerId,
    target: SocketAddrV4,
) -> capnp::Result<()> {
    let mut call = client.submit_request();
    {
        let mut proposal = call.get();
        proposal.set_peer_id(peer.to_bytes().as_slice());
        let mut candidates = proposal.init_candidates(1);
        let mut candidate = candidates.reborrow().get(0);
        candidate.set_transport(authority::discovery_capnp::Transport::QuicV1);
        let mut destination = candidate.init_destination();
        destination.set_ipv4((*target.ip()).into());
        destination.set_port(target.port());
    }
    call.send().promise.await.map(|_| ())
}

async fn wait_connected(state: &rpc::NetworkState, expected: u32, limit: Duration) {
    let deadline = Instant::now() + limit;
    loop {
        let count = state.snapshot().await.connected_peer_count;
        if count == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected} connected peers, got {count}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn expect_revoked(result: capnp::Result<()>) {
    let error = result.unwrap_err();
    assert_eq!(
        membrane::call_failure_code(&error),
        Some(membrane::CallFailureCode::TargetRevoked)
    );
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
    let mut setups = Vec::new();

    // OS route prefers pathb. A direct stock QUIC dial carrying a patha
    // generation token for peer A reaches B and is rejected by expected PeerID
    // verification; packets still traversed pathb (recorded by the driver).
    // Await the terminal failure before proceeding so duplicate dial conditions
    // cannot race the next step. Production CandidateSink admission is exercised
    // by the following route/sink steps and loopback regressions.
    let mut wrong = host();
    let wrong_generation = CancellationToken::new();
    let wrong_id = wrong
        .dial_discovered(
            pa,
            &[DiscoveryTarget {
                target: SERVICE,
                transport: DiscoveryTransport::QuicV1,
            }],
            &wrong_generation,
        )
        .unwrap();
    match outcome(&mut wrong, wrong_id).await {
        Err(libp2p::swarm::DialError::WrongPeerId { obtained, .. }) => assert_eq!(obtained, pb),
        other => panic!("expected wrong-peer rejection through pathb, got {other:?}"),
    }
    assert!(!wrong.swarm.is_connected(&pb));
    assert_eq!(step("wrong-peer").await, "routed");

    // OS route now prefers patha; a fresh production sink generation bound to
    // patha reaches peer A. (The wrong-peer step above is direct stock QUIC.)
    let client = RunningClient::start();
    let local = PeerId::from_bytes(client.state.local_peer_id()).unwrap();
    let mut old = GenerationSetup::new(
        Interface {
            index: a,
            local: old_ip,
            prefix_len: 24,
        },
        &client,
        local,
    )
    .await;
    submit_quic(&old.client, pa, SERVICE).await.unwrap();
    wait_connected(&client.state, 1, Duration::from_secs(3)).await;
    assert_eq!(step("via-a").await, "ok");

    // Generation retirement leaves the established connection intact. A
    // stale sink submission dispatches nothing before/after address replacement.
    old.retire(Change::Address(old_ip));
    assert_eq!(client.state.snapshot().await.connected_peer_count, 1);
    expect_revoked(submit_quic(&old.client, pa, PROBE).await);
    assert_eq!(step("replace").await, "replaced");
    setups.push(old);

    // Fresh generation on the replaced address reaches peer A via patha.
    let client2 = RunningClient::start();
    let local2 = PeerId::from_bytes(client2.state.local_peer_id()).unwrap();
    let mut replaced = GenerationSetup::new(
        Interface {
            index: a,
            local: ip,
            prefix_len: 24,
        },
        &client2,
        local2,
    )
    .await;
    submit_quic(&replaced.client, pa, SERVICE).await.unwrap();
    wait_connected(&client2.state, 1, Duration::from_secs(3)).await;
    assert_eq!(step("via-replace").await, "deleted");

    // Link deletion retires the generation; stale submission sends no probe.
    replaced.retire(Change::Link(a));
    expect_revoked(submit_quic(&replaced.client, pa, PROBE).await);
    assert_eq!(step("stale-delete").await, "via-b");
    setups.push(replaced);

    // With pathb the surviving route, stock QUIC authenticates B at the same
    // overlapping address. Cross-interface isolation is not pinned.
    let client3 = RunningClient::start();
    let local3 = PeerId::from_bytes(client3.state.local_peer_id()).unwrap();
    let path_b = GenerationSetup::new(
        Interface {
            index: b,
            local: b_ip,
            prefix_len: 24,
        },
        &client3,
        local3,
    )
    .await;
    submit_quic(&path_b.client, pb, SERVICE).await.unwrap();
    wait_connected(&client3.state, 1, Duration::from_secs(3)).await;
    assert_eq!(step("via-b").await, "reuse");
    setups.push(path_b);

    // Reuse A's index/address for C. The retired patha-index generation is
    // stale and sends no packets to C; a fresh generation authenticates C.
    let pc: PeerId = step("reuse").await.parse().unwrap();
    expect_revoked(submit_quic(&setups[1].client, pa, PROBE).await);
    assert_eq!(step("stale-reuse").await, "fresh");

    let client4 = RunningClient::start();
    let local4 = PeerId::from_bytes(client4.state.local_peer_id()).unwrap();
    let mut reused = GenerationSetup::new(
        Interface {
            index: a,
            local: ip,
            prefix_len: 24,
        },
        &client4,
        local4,
    )
    .await;
    submit_quic(&reused.client, pc, SERVICE).await.unwrap();
    wait_connected(&client4.state, 1, Duration::from_secs(3)).await;
    assert_eq!(step("via-c").await, "cancel");

    // Pending stock QUIC handshake to a dropped destination. Retiring the
    // generation blocks new/stale submissions but cannot abort the existing
    // transport future; the driver records continuing retransmissions.
    submit_quic(&reused.client, PeerId::random(), QUIET)
        .await
        .unwrap();
    assert_eq!(step("quiet-sent").await, "quiet-seen");
    reused.retire(Change::Address(ip));
    assert_eq!(client4.state.snapshot().await.connected_peer_count, 1);
    expect_revoked(submit_quic(&reused.client, pa, PROBE).await);
    assert_eq!(step("cancel").await, "hold");
    assert_eq!(step("retransmit").await, "done");
    assert_eq!(client4.state.snapshot().await.connected_peer_count, 1);
    setups.push(reused);

    for setup in setups {
        setup.shutdown().await;
    }
    println!("PASS overlap");
}

#[tokio::test]
#[ignore = "requires isolated veth pairs and a controlling process, see doc/discovery-transport.md"]
async fn linux_veth() {
    tokio::task::LocalSet::new()
        .run_until(async {
            match std::env::var("WW_DISCOVERY_QUIC_ROLE").as_deref() {
                Ok("peer") => peer().await,
                Ok("hub") => hub().await,
                _ => panic!("run tests/discovery_quic_linux.py"),
            }
        })
        .await;
}
