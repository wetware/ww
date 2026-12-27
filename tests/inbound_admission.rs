//! Exercise negotiated streams before any listener or live RPC budget runs.

use std::{future::Future, time::Duration};

use futures::{future::join_all, AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::{
    core::{transport::MemoryTransport, upgrade::Version},
    identity, noise,
    swarm::{Config, SwarmEvent},
    yamux, PeerId, Stream, StreamProtocol, Swarm, Transport,
};
use libp2p_stream::{Behaviour, Control, IncomingStreams};
use tokio::{task::JoinSet, time::timeout};

fn swarm(behaviour: Behaviour) -> Swarm<Behaviour> {
    let key = identity::Keypair::generate_ed25519();
    let transport = MemoryTransport::default()
        .upgrade(Version::V1)
        .authenticate(noise::Config::new(&key).unwrap())
        .multiplex(yamux::Config::default())
        .boxed();
    Swarm::new(
        transport,
        behaviour,
        key.public().to_peer_id(),
        Config::with_tokio_executor().with_idle_connection_timeout(Duration::from_secs(30)),
    )
}

struct Pair {
    server: Control,
    client: Control,
    peer: PeerId,
    drivers: JoinSet<()>,
}

async fn over_memory<F: Future<Output = ()>>(behaviour: Behaviour, test: impl FnOnce(Pair) -> F) {
    timeout(Duration::from_secs(10), async {
        let mut server = swarm(behaviour);
        let mut client = swarm(Behaviour::new());
        let mut pair = Pair {
            server: server.behaviour().new_control(),
            client: client.behaviour().new_control(),
            peer: *server.local_peer_id(),
            drivers: JoinSet::new(),
        };
        server.listen_on("/memory/0".parse().unwrap()).unwrap();
        loop {
            if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
                client.dial(address).unwrap();
                break;
            }
        }
        pair.drivers
            .spawn(async move { while server.next().await.is_some() {} });
        loop {
            if let SwarmEvent::ConnectionEstablished { peer_id, .. } =
                client.select_next_some().await
            {
                assert_eq!(peer_id, pair.peer);
                break;
            }
        }
        pair.drivers
            .spawn(async move { while client.next().await.is_some() {} });
        test(pair).await;
    })
    .await
    .expect("memory admission timed out");
}

impl Pair {
    // Successful outbound negotiation alone does not establish inbound admission.
    // Wait for every decision without polling the listener or dropping the streams.
    async fn burst(&self, protocol: &StreamProtocol, count: usize) -> Vec<Stream> {
        let decided = || {
            let s = self.server.inbound_stats();
            s.accepted + s.registration_full + s.aggregate_full + s.reserved_full + s.stale
        };
        let target = decided() + count as u64;
        let streams = join_all((0..count).map(|_| {
            let mut client = self.client.clone();
            async move {
                client
                    .open_stream(self.peer, protocol.clone())
                    .await
                    .unwrap()
            }
        }))
        .await;
        while decided() < target {
            tokio::task::yield_now().await;
        }
        streams
    }

    async fn exchange(&self, protocol: &StreamProtocol, listener: &mut IncomingStreams) {
        let mut client = self.burst(protocol, 1).await.pop().unwrap();
        let (_, mut server) = listener.next().await.unwrap();
        server.write_all(b"X").await.unwrap();
        server.flush().await.unwrap();
        let mut byte = [0];
        client.read_exact(&mut byte).await.unwrap();
        assert_eq!(&byte, b"X");
    }
}

#[tokio::test]
async fn host_absorbs_unpolled_bursts_on_each_application_protocol() {
    over_memory(ww::host::application_streams(), |pair| async move {
        for protocol in [
            StreamProtocol::new(rpc::user_terminal::PROTOCOL),
            rpc::vat_protocol("probe").unwrap(),
            rpc::stream_protocol("probe").unwrap(),
        ] {
            let mut listener = pair.server.clone().accept(protocol.clone()).unwrap();
            let _clients = pair.burst(&protocol, 48).await;
            let s = pair.server.inbound_stats();
            assert_eq!(s.pending, 48, "{protocol}: {s:?}");
            for _ in 0..48 {
                listener.next().await.unwrap();
            }
            assert_eq!(pair.server.inbound_stats().pending, 0);
        }
        let s = pair.server.inbound_stats();
        assert_eq!((s.high_water, s.accepted, s.delivered), (48, 144, 144));
    })
    .await;
}

#[tokio::test]
async fn stalled_services_hit_independent_then_aggregate_limits() {
    let limits = Behaviour::with_inbound_limits(2, 4, Duration::from_secs(30));
    over_memory(limits, |mut pair| async move {
        let a = rpc::vat_protocol("stalled").unwrap();
        let b = rpc::stream_protocol("slow").unwrap();
        let c = StreamProtocol::new(rpc::user_terminal::PROTOCOL);
        let stalled = pair.server.accept(a.clone()).unwrap();
        let mut slow = pair.server.accept(b.clone()).unwrap();
        let mut live = pair.server.accept(c.clone()).unwrap();
        let _first = pair.burst(&a, 3).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.registration_full), (2, 1));
        pair.exchange(&c, &mut live).await;
        let mut oldest = pair.burst(&b, 1).await.pop().unwrap();
        let mut tail = pair.burst(&b, 1).await.pop().unwrap();
        // 2/2/0 becomes 2/1/1. Another arrival for C would only swap depths.
        let _third = pair.burst(&c, 2).await;
        let s = pair.server.inbound_stats();
        assert_eq!(
            (s.pending, s.high_water, s.evicted, s.aggregate_full),
            (4, 4, 1, 1)
        );
        assert!(!matches!(tail.read(&mut [0]).await, Ok(1)));
        // Dequeue C and refill B before polling B or closing either listener.
        // This requires both the aggregate slot and B's evicted charge.
        live.next().await.unwrap();
        let _refill = pair.burst(&b, 1).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.evicted, s.closed, s.accepted), (4, 1, 0, 7));
        let (_, mut survivor) = slow.next().await.unwrap();
        survivor.write_all(b"X").await.unwrap();
        survivor.flush().await.unwrap();
        let mut byte = [0];
        oldest.read_exact(&mut byte).await.unwrap();
        assert_eq!(&byte, b"X");
        drop(stalled);
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.closed), (1, 2));
        let mut replacement = pair.server.accept(a.clone()).unwrap();
        pair.exchange(&a, &mut replacement).await;

        // Controls and registrations outlive the Swarms. Shutdown must reclaim
        // the final queued stream and terminate even the empty registrations.
        pair.drivers.shutdown().await;
        assert!(slow.next().await.is_none());
        assert!(live.next().await.is_none());
        assert!(replacement.next().await.is_none());
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.closed, s.delivered, s.accepted), (0, 3, 4, 8));
        assert_eq!((s.expired, s.evicted), (0, 1));
    })
    .await;
}

#[tokio::test]
async fn a_full_host_preserves_the_last_stream_of_each_registration() {
    // Keep expiration outside this test's timeout so slow CI scheduling
    // cannot free a slot while the peer negotiates 96 distinct protocols.
    let per_registration = ww::host::PENDING_PER_REGISTRATION;
    let capacity = 2 * per_registration;
    let limits =
        Behaviour::with_inbound_limits(per_registration, capacity, Duration::from_secs(30));
    over_memory(limits, |mut pair| async move {
        let terminal = StreamProtocol::new(rpc::user_terminal::PROTOCOL);
        let mut live = pair.server.accept(terminal.clone()).unwrap();
        let mut registrations = Vec::new();
        let mut clients = Vec::new();
        for i in 0..capacity {
            let name = rpc::stream_protocol(&format!("service{i}")).unwrap();
            registrations.push(pair.server.accept(name.clone()).unwrap());
            clients.extend(pair.burst(&name, 1).await);
        }
        let _refused = pair.burst(&terminal, 1).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.evicted, s.aggregate_full), (capacity, 0, 1));
        drop(registrations.pop());
        pair.exchange(&terminal, &mut live).await;
        drop(registrations);
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.closed, s.delivered), (0, capacity as u64, 1));
    })
    .await;
}

#[tokio::test]
async fn only_the_current_reserved_registration_can_use_the_last_slot() {
    let per_registration = ww::host::PENDING_PER_REGISTRATION;
    let capacity = 2 * per_registration;
    // As in the unreserved control, keep expiry outside the test timeout.
    let limits =
        Behaviour::with_reserved_inbound_slot(per_registration, capacity, Duration::from_secs(30));
    over_memory(limits, |mut pair| async move {
        let mut registrations = Vec::new();
        let mut clients = Vec::new();
        for i in 0..capacity - 1 {
            let name = rpc::stream_protocol(&format!("service{i}")).unwrap();
            registrations.push(pair.server.accept(name.clone()).unwrap());
            clients.extend(pair.burst(&name, 1).await);
        }

        // Even a native caller using the exact protocol gets no privilege
        // from the name. The reservation persists across listener gaps.
        let terminal = StreamProtocol::new(rpc::user_terminal::PROTOCOL);
        let ordinary = pair.server.accept(terminal.clone()).unwrap();
        let _refused = pair.burst(&terminal, 1).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.reserved_pending, s.reserved_full), (95, 0, 1));
        drop(ordinary);

        let owner = pair.server.accept_reserved(terminal.clone()).unwrap();
        let app = rpc::vat_protocol("terminal").unwrap();
        assert!(pair.server.accept_reserved(app.clone()).is_err());
        let _app = pair.server.accept(app.clone()).unwrap();
        let _old = pair.burst(&terminal, 1).await;
        let _full = pair.burst(&app, 1).await;
        let s = pair.server.inbound_stats();
        assert_eq!(
            (s.pending, s.reserved_pending, s.aggregate_full),
            (96, 1, 1)
        );
        drop(owner);
        let _gap = pair.burst(&app, 1).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.reserved_pending, s.reserved_full), (95, 0, 2));
        let mut successor = pair.server.accept_reserved(terminal.clone()).unwrap();
        pair.exchange(&terminal, &mut successor).await;
        drop(registrations);
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.reserved_pending, s.evicted), (0, 0, 0));
        assert_eq!((s.accepted, s.closed, s.delivered), (97, 96, 1));
    })
    .await;
}

#[tokio::test]
async fn displacement_preserves_reserved_and_ordinary_progress() {
    let limits = Behaviour::with_reserved_inbound_slot(3, 4, Duration::from_secs(30));
    over_memory(limits, |mut pair| async move {
        let service = rpc::vat_protocol("busy").unwrap();
        let busy = pair.server.accept(service.clone()).unwrap();
        let probe = rpc::stream_protocol("probe").unwrap();
        let mut other = pair.server.accept(probe.clone()).unwrap();
        let terminal = StreamProtocol::new(rpc::user_terminal::PROTOCOL);
        let mut owner = pair.server.accept_reserved(terminal.clone()).unwrap();
        let _ordinary = pair.burst(&service, 3).await;
        pair.exchange(&probe, &mut other).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.evicted, s.reserved_full), (2, 1, 0));

        // Both registrations reach depth two. A new probe takes one
        // excess slot from the reserved listener, whose tail is newest.
        let _reserved = pair.burst(&terminal, 2).await;
        assert_eq!(pair.server.inbound_stats().reserved_pending, 2);
        let _probe = pair.burst(&probe, 1).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.reserved_pending, s.evicted), (4, 1, 2));
        owner.next().await.unwrap();
        drop((busy, other));
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.reserved_pending), (0, 0));
        assert_eq!(s.accepted, s.closed + s.delivered + s.evicted);
    })
    .await;
}

#[tokio::test]
async fn idle_queue_expires_without_another_arrival_or_listener_poll() {
    let limits = Behaviour::with_inbound_limits(1, 1, Duration::from_millis(100));
    over_memory(limits, |mut pair| async move {
        let protocol = rpc::stream_protocol("idle").unwrap();
        let mut listener = pair.server.accept(protocol.clone()).unwrap();
        let mut client = pair.burst(&protocol, 1).await.pop().unwrap();
        // Wait on the remote endpoint so no observation of the queue drives expiry.
        assert!(!matches!(client.read(&mut [0]).await, Ok(1)));
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.expired, s.closed), (0, 1, 0));
        pair.exchange(&protocol, &mut listener).await;
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.accepted, s.delivered), (0, 2, 1));
    })
    .await;
}

#[tokio::test]
async fn epoch_retirement_wins_over_ready_backlogs_for_all_listener_types() {
    use authority::{
        system_capnp::{executor, membrane, stream_listener, vat_listener},
        Epoch, EpochGuard, KernelReadyGate,
    };
    use capnp::traits::HasTypeId;
    use std::sync::Arc;

    struct UnusedExecutor;
    impl executor::Server for UnusedExecutor {}

    over_memory(ww::host::application_streams(), |mut pair| async move {
        // Drive the Swarms independently. Stop polling the actual listeners
        // until all four have pending work and the epoch has already changed.
        let listeners = tokio::task::LocalSet::new();
        let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
        let guard = EpochGuard {
            issued_seq: 0,
            receiver: receiver.clone(),
        };
        let terminal = listeners
            .run_until(async {
                let app = authority::membrane_client(receiver.clone(), b"test");
                let stream: stream_listener::Client =
                    capnp_rpc::new_client(rpc::stream_listener::StreamListenerImpl::new(
                        pair.server.clone(),
                        guard.clone(),
                    ));
                let mut listen = stream.listen_request();
                listen
                    .get()
                    .set_executor(capnp_rpc::new_client(UnusedExecutor));
                listen.get().set_protocol("raw");
                listen.get().set_membrane(app.clone());
                listen.send().promise.await.unwrap();

                let vat: vat_listener::Client = capnp_rpc::new_client(
                    rpc::vat_listener::VatListenerImpl::new(pair.server.clone(), guard.clone()),
                );
                let mut raw = vat.serve_raw_request();
                raw.get().set_protocol("raw");
                raw.get()
                    .init_cap()
                    .set_as_capability(app.client.clone().hook);
                raw.send().promise.await.unwrap();

                let mut auth = vat.serve_authenticated_request();
                auth.get().set_protocol("signed");
                auth.get().init_cap().set_as_capability(app.client.hook);
                let mut policy = auth.get().init_policy();
                let mut profile = policy.reborrow().init_profiles(1).get(0);
                profile.set_name("graft");
                let mut method = profile.init_methods(1).get(0);
                method.set_interface_id(membrane::Client::TYPE_ID);
                method.set_ordinal(0);
                let mut recipient = policy.init_recipients(1).get(0);
                recipient.set_profile("graft");
                let key = identity::Keypair::generate_ed25519();
                recipient.set_verifying_key(&key.public().try_into_ed25519().unwrap().to_bytes());
                auth.send().promise.await.unwrap();

                rpc::NetworkState::from_peer_id(pair.peer.to_bytes())
                    .bind_user_terminal(
                        pair.server.clone(),
                        guard,
                        Arc::new(KernelReadyGate::new(receiver)),
                        Default::default(),
                    )
                    .unwrap()
            })
            .await;

        let protocols = [
            rpc::stream_protocol("raw").unwrap(),
            rpc::vat_protocol("raw").unwrap(),
            rpc::vat_protocol("signed").unwrap(),
            StreamProtocol::new(rpc::user_terminal::PROTOCOL),
        ];
        let mut clients = Vec::new();
        for protocol in &protocols {
            clients.extend(pair.burst(protocol, 2).await);
        }
        let s = pair.server.inbound_stats();
        assert_eq!((s.pending, s.reserved_pending), (8, 2));
        epoch.send_modify(|e| e.seq += 1);
        listeners
            .run_until(async {
                while pair.server.inbound_stats().pending > 0 {
                    tokio::task::yield_now().await;
                }
                terminal.shutdown().await.unwrap();
            })
            .await;
        let s = pair.server.inbound_stats();
        assert_eq!(s.reserved_pending, 0);
        assert_eq!((s.closed, s.delivered, s.expired), (8, 0, 0));
        for protocol in protocols {
            let mut replacement = pair.server.accept(protocol.clone()).unwrap();
            pair.exchange(&protocol, &mut replacement).await;
        }
    })
    .await;
}
