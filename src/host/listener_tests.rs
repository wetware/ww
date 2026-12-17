use super::reconcile_listener_event;
use crate::logging::SwarmListeners;
use futures::{FutureExt, StreamExt};
use libp2p::{
    core::{
        muxing::StreamMuxerBox,
        transport::{DialOpts, ListenerId, PortUse, Transport, TransportError, TransportEvent},
        Endpoint,
    },
    swarm::{dummy, Config, ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, ToSwarm},
    Multiaddr, PeerId, Swarm,
};
use rpc::NetworkState;
use std::{
    convert::Infallible,
    future::Pending,
    io,
    pin::Pin,
    task::{Context, Poll},
};

type Upgrade = Pending<io::Result<(PeerId, StreamMuxerBox)>>;
type Event = TransportEvent<Upgrade, io::Error>;

// Exercise the locked swarm's ownership and event ordering without sockets.
struct Script(tokio::sync::mpsc::UnboundedReceiver<Event>);

impl Transport for Script {
    type Output = (PeerId, StreamMuxerBox);
    type Error = io::Error;
    type ListenerUpgrade = Upgrade;
    type Dial = Upgrade;

    fn listen_on(&mut self, _: ListenerId, _: Multiaddr) -> Result<(), TransportError<io::Error>> {
        unreachable!()
    }
    fn remove_listener(&mut self, _: ListenerId) -> bool {
        unreachable!()
    }
    fn dial(&mut self, _: Multiaddr, _: DialOpts) -> Result<Upgrade, TransportError<io::Error>> {
        unreachable!()
    }
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Event> {
        self.0.poll_recv(cx).map(Option::unwrap)
    }
}

// Swarm broadcasts every call, even when the external set does not change.
#[derive(Default)]
struct Recorder {
    action: Option<ToSwarm<Infallible, Infallible>>,
    confirmations: usize,
    withdrawals: usize,
}

impl NetworkBehaviour for Recorder {
    type ConnectionHandler = dummy::ConnectionHandler;
    type ToSwarm = Infallible;

    fn handle_established_inbound_connection(
        &mut self,
        _: ConnectionId,
        _: PeerId,
        _: &Multiaddr,
        _: &Multiaddr,
    ) -> Result<Self::ConnectionHandler, ConnectionDenied> {
        unreachable!()
    }
    fn handle_established_outbound_connection(
        &mut self,
        _: ConnectionId,
        _: PeerId,
        _: &Multiaddr,
        _: Endpoint,
        _: PortUse,
    ) -> Result<Self::ConnectionHandler, ConnectionDenied> {
        unreachable!()
    }
    fn on_connection_handler_event(&mut self, _: PeerId, _: ConnectionId, event: Infallible) {
        match event {}
    }
    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Infallible, Infallible>> {
        self.action.take().map_or(Poll::Pending, Poll::Ready)
    }
    fn on_swarm_event(&mut self, event: FromSwarm) {
        match event {
            FromSwarm::ExternalAddrConfirmed(_) => self.confirmations += 1,
            FromSwarm::ExternalAddrExpired(_) => self.withdrawals += 1,
            _ => {}
        }
    }
}

enum Input {
    Transport(Event),
    Confirm(Multiaddr),
    Withdraw(Multiaddr),
}

fn add(listener_id: ListenerId, address: &Multiaddr) -> Input {
    Input::Transport(Event::NewAddress {
        listener_id,
        listen_addr: address.clone(),
    })
}

fn expire(listener_id: ListenerId, address: &Multiaddr) -> Input {
    Input::Transport(Event::AddressExpired {
        listener_id,
        listen_addr: address.clone(),
    })
}

fn close(listener_id: ListenerId) -> Input {
    Input::Transport(Event::ListenerClosed {
        listener_id,
        reason: Ok(()),
    })
}

// Input, snapshot, external set, cumulative confirmations and withdrawals.
type Step<'a> = (
    Input,
    &'a [&'a Multiaddr],
    &'a [&'a Multiaddr],
    usize,
    usize,
);

async fn replay(steps: Vec<Step<'_>>) {
    let (tx, events) = tokio::sync::mpsc::unbounded_channel();
    let mut swarm = Swarm::new(
        Script(events).boxed(),
        Recorder::default(),
        PeerId::random(),
        Config::with_tokio_executor(),
    );
    let state = NetworkState::new();
    let mut logs = SwarmListeners::default();
    let mut behaviour_confirmed = Default::default();
    for (i, (input, members, advertised, adds, removes)) in steps.into_iter().enumerate() {
        match input {
            Input::Transport(event) => tx.send(event).unwrap(),
            Input::Confirm(addr) => {
                swarm.behaviour_mut().action = Some(ToSwarm::ExternalAddrConfirmed(addr))
            }
            Input::Withdraw(addr) => {
                swarm.behaviour_mut().action = Some(ToSwarm::ExternalAddrExpired(addr))
            }
        }
        let event = swarm
            .select_next_some()
            .now_or_never()
            .expect("missing scripted event");
        let relay_expiry = reconcile_listener_event(
            &mut swarm,
            &state,
            &mut logs,
            &mut behaviour_confirmed,
            event,
        )
        .await;
        assert_eq!(relay_expiry, None, "step {i}");
        assert_eq!(
            state.snapshot().await.listen_addrs,
            members.iter().map(|a| a.to_vec()).collect::<Vec<_>>(),
            "step {i}"
        );
        let mut external = swarm.external_addresses().collect::<Vec<_>>();
        external.sort();
        let mut expected_external = advertised.to_vec();
        expected_external.sort();
        assert_eq!(external, expected_external, "step {i}");
        let recorder = swarm.behaviour();
        assert_eq!(
            (recorder.confirmations, recorder.withdrawals),
            (adds, removes),
            "step {i}"
        );
    }
}

#[tokio::test]
async fn shared_expiry_and_reinsertion() {
    let a = ListenerId::next();
    let b = ListenerId::next();
    let x = "/ip4/127.0.0.1/tcp/2025".parse().unwrap();
    replay(vec![
        (add(a, &x), &[&x], &[&x], 1, 0),
        (add(a, &x), &[&x], &[&x], 1, 0),
        (add(b, &x), &[&x], &[&x], 1, 0),
        (expire(a, &x), &[&x], &[&x], 1, 0),
        (expire(a, &x), &[&x], &[&x], 1, 0),
        (expire(b, &x), &[], &[], 1, 1),
        (expire(b, &x), &[], &[], 1, 1),
        (add(a, &x), &[&x], &[&x], 2, 1),
    ])
    .await;
}

#[tokio::test]
async fn closure_with_shared_and_exclusive_addresses() {
    let a = ListenerId::next();
    let b = ListenerId::next();
    let x = "/ip4/127.0.0.1/tcp/2025".parse().unwrap();
    let y = "/ip4/127.0.0.2/tcp/2025".parse().unwrap();
    replay(vec![
        (add(a, &x), &[&x], &[&x], 1, 0),
        (add(a, &y), &[&x, &y], &[&x, &y], 2, 0),
        (add(b, &x), &[&x, &y], &[&x, &y], 2, 0),
        (close(a), &[&x], &[&x], 2, 1),
        (close(b), &[], &[], 2, 2),
        (expire(b, &x), &[], &[], 2, 2),
        (close(b), &[], &[], 2, 2),
    ])
    .await;
}

#[tokio::test]
async fn circuit_closure_does_not_signal_reservation_expiry() {
    let a = ListenerId::next();
    let x = "/ip4/127.0.0.1/tcp/2025/p2p-circuit".parse().unwrap();
    let y = "/ip4/127.0.0.2/tcp/2025/p2p-circuit".parse().unwrap();
    replay(vec![
        (add(a, &x), &[&x], &[&x], 1, 0),
        (add(a, &y), &[&x, &y], &[&x, &y], 2, 0),
        (close(a), &[], &[], 2, 2),
    ])
    .await;
}

#[tokio::test]
async fn same_port_different_transports() {
    let a = ListenerId::next();
    let b = ListenerId::next();
    let tcp = "/ip4/127.0.0.1/tcp/2025".parse().unwrap();
    let quic = "/ip4/127.0.0.1/udp/2025/quic-v1".parse().unwrap();
    replay(vec![
        (add(a, &tcp), &[&tcp], &[&tcp], 1, 0),
        (add(b, &quic), &[&tcp, &quic], &[&tcp, &quic], 2, 0),
        (expire(a, &tcp), &[&quic], &[&quic], 2, 1),
        (add(a, &tcp), &[&quic, &tcp], &[&quic, &tcp], 3, 1),
        (close(b), &[&tcp], &[&tcp], 3, 2),
    ])
    .await;
}

#[tokio::test]
async fn unspecified_addresses_are_snapshot_only() {
    let a = ListenerId::next();
    let x = "/ip4/0.0.0.0/tcp/2025".parse().unwrap();
    let y = "/ip6/::/udp/2025/quic-v1".parse().unwrap();
    replay(vec![
        (add(a, &x), &[&x], &[], 0, 0),
        (expire(a, &x), &[], &[], 0, 0),
        (add(a, &y), &[&y], &[], 0, 0),
        (close(a), &[], &[], 0, 0),
    ])
    .await;
}

#[tokio::test]
async fn unknown_expiry_and_empty_closure_are_inert() {
    let a = ListenerId::next();
    let x = "/ip4/127.0.0.1/tcp/2025".parse().unwrap();
    replay(vec![
        (expire(a, &x), &[], &[], 0, 0),
        (close(a), &[], &[], 0, 0),
    ])
    .await;
}

#[tokio::test]
async fn independent_confirmations_survive_listener_loss() {
    let a = ListenerId::next();
    let b = ListenerId::next();
    let x: Multiaddr = "/ip4/127.0.0.1/tcp/2025".parse().unwrap();
    let y: Multiaddr = "/ip4/127.0.0.2/tcp/2025/p2p-circuit".parse().unwrap();
    replay(vec![
        (add(a, &x), &[&x], &[&x], 1, 0),
        (Input::Confirm(x.clone()), &[&x], &[&x], 2, 0),
        (expire(a, &x), &[], &[&x], 2, 0),
        (Input::Confirm(y.clone()), &[], &[&x, &y], 3, 0),
        (add(a, &y), &[&y], &[&x, &y], 4, 0),
        (close(a), &[], &[&x, &y], 4, 0),
        (Input::Withdraw(y.clone()), &[], &[&x], 4, 1),
        (add(b, &y), &[&y], &[&x, &y], 5, 1),
        (close(b), &[], &[&x], 5, 2),
    ])
    .await;
}
