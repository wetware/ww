//! Exercise the vendored stream dial request without changing production dialing.

use std::{future::poll_fn, num::NonZeroU8, time::Duration};

use futures::{poll, StreamExt};
use libp2p::{
    core::{transport::MemoryTransport, upgrade::Version},
    identify, identity, kad, noise,
    swarm::{
        dial_opts::{DialOpts, PeerCondition},
        Config, DialError, NetworkBehaviour, SwarmEvent, ToSwarm,
    },
    yamux, Multiaddr, PeerId, StreamProtocol, Swarm, Transport,
};
use libp2p_stream::{OpenStreamError, WithdrawalGroup};

#[derive(NetworkBehaviour)]
struct Probe {
    identify: identify::Behaviour,
    stream: libp2p_stream::Behaviour,
    wan: kad::Behaviour<kad::store::MemoryStore>,
    lan: kad::Behaviour<kad::store::MemoryStore>,
}

fn swarm() -> Swarm<Probe> {
    let key = identity::Keypair::generate_ed25519();
    let local = key.public().to_peer_id();
    let transport = MemoryTransport::default()
        .upgrade(Version::V1)
        .authenticate(noise::Config::new(&key).unwrap())
        .multiplex(yamux::Config::default())
        .boxed();
    let dht = |protocol| {
        kad::Behaviour::with_config(
            local,
            kad::store::MemoryStore::new(local),
            kad::Config::new(protocol),
        )
    };
    Swarm::new(
        transport,
        Probe {
            identify: identify::Behaviour::new(identify::Config::new(
                "/probe".into(),
                key.public(),
            )),
            stream: libp2p_stream::Behaviour::new(),
            wan: dht(kad::PROTOCOL_NAME),
            lan: dht(StreamProtocol::new("/ipfs/lan/kad/1.0.0")),
        },
        local,
        Config::with_tokio_executor()
            .with_idle_connection_timeout(Duration::from_secs(30))
            .with_dial_concurrency_factor(NonZeroU8::new(1).unwrap()),
    )
}

// Exhaust every candidate. A successful first dial could hide extra addresses.
async fn attempts(
    client: &mut Swarm<Probe>,
    peer: PeerId,
    selected: Option<Vec<Multiaddr>>,
) -> Vec<Multiaddr> {
    // Use the withdrawable stream request used by rpc::vat_dial.
    let control = client.behaviour().stream.new_control();
    let group = WithdrawalGroup::default();
    let (_withdraw, open) = control.prepare_open(peer, StreamProtocol::new("/probe/1"), &group);
    let mut open = std::pin::pin!(open);
    assert!(poll!(&mut open).is_pending());

    // Intercept only the explicit cases at the stream -> Swarm boundary.
    // The control case runs unchanged through Swarm's normal behaviour poll.
    let expected = if let Some(addresses) = selected {
        let stream = &mut client.behaviour_mut().stream;
        let ToSwarm::Dial { opts } = poll_fn(|cx| stream.poll(cx)).await else {
            panic!("expected stream dial");
        };
        assert_eq!(opts.get_peer_id(), Some(peer));
        let empty = addresses.is_empty();
        let explicit = DialOpts::peer_id(peer)
            .condition(PeerCondition::DisconnectedAndNotDialing)
            .addresses(addresses)
            .build();
        if empty {
            assert!(matches!(client.dial(explicit), Err(DialError::NoAddresses)));
            assert!(matches!(open.await, Err(OpenStreamError::Io(_))));
            return vec![];
        }
        let id = explicit.connection_id();
        client.dial(explicit).unwrap();
        id
    } else {
        loop {
            if let SwarmEvent::Dialing {
                peer_id,
                connection_id,
            } = client.select_next_some().await
            {
                assert_eq!(peer_id, Some(peer));
                break connection_id;
            }
        }
    };

    loop {
        if let SwarmEvent::OutgoingConnectionError {
            peer_id,
            error,
            connection_id,
        } = client.select_next_some().await
        {
            assert_eq!(peer_id, Some(peer));
            assert_eq!(connection_id, expected);
            let DialError::Transport(errors) = error else {
                panic!("unexpected failure: {error}");
            };
            assert!(matches!(open.await, Err(OpenStreamError::Io(_))));
            return errors.into_iter().map(|(addr, _)| addr).collect();
        }
    }
}

async fn probe_selection() {
    let mut client = swarm();
    let mut server = swarm();
    let peer = *server.local_peer_id();
    let identified: Multiaddr = "/memory/1".parse().unwrap();
    server.listen_on(identified.clone()).unwrap();
    while !matches!(
        server.select_next_some().await,
        SwarmEvent::NewListenAddr { .. }
    ) {}
    client.dial(identified.clone()).unwrap();
    loop {
        tokio::select! {
            _ = server.select_next_some() => {}
            event = client.select_next_some() => {
                if let SwarmEvent::Behaviour(ProbeEvent::Identify(
                    identify::Event::Received { peer_id, info, .. }
                )) = event {
                    assert_eq!(peer_id, peer);
                    assert!(info.listen_addrs.contains(&identified));
                    break;
                }
            }
        }
    }
    drop(server);
    while !matches!(
        client.select_next_some().await,
        SwarmEvent::ConnectionClosed { .. }
    ) {}

    // Keep the old listener exclusively in Identify. Each DHT contributes
    // a distinct unreachable address so every source is observable.
    let wan: Multiaddr = "/memory/2".parse().unwrap();
    let lan: Multiaddr = "/memory/3".parse().unwrap();
    let selected: Multiaddr = "/memory/4".parse().unwrap();
    let probe = client.behaviour_mut();
    probe.wan.remove_peer(&peer);
    probe.lan.remove_peer(&peer);
    probe.wan.add_address(&peer, wan.clone());
    probe.lan.add_address(&peer, lan.clone());

    assert!(attempts(&mut client, peer, Some(vec![])).await.is_empty());
    assert_eq!(
        attempts(&mut client, peer, Some(vec![selected.clone()])).await,
        [selected.with_p2p(peer).unwrap()]
    );
    // Run this last because transport errors can prune the sibling caches.
    assert_eq!(
        attempts(&mut client, peer, None).await,
        [identified, wan, lan].map(|addr| addr.with_p2p(peer).unwrap())
    );
}

#[tokio::test]
async fn explicit_stream_dials_exclude_identify_and_both_kad_tables() {
    tokio::time::timeout(Duration::from_secs(10), probe_selection())
        .await
        .expect("stream dial did not settle");
}
