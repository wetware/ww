//! Host relay reservations. Only the listener identifies a particular attempt.
use super::{
    is_circuit_addr, is_lan_addr, is_relay_capable, BehaviourEvent, MAX_RELAY_RESERVATIONS,
};
use libp2p::{
    core::transport::ListenerId, identify, multiaddr::Protocol, swarm::SwarmEvent, Multiaddr,
    PeerId, Swarm,
};
use rpc::NatReachability;
use tokio::time::{Duration, Instant};

// Keep a small pool of alternatives, including the two occupied slots.
const MAX_RELAYS: usize = 16;
const RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Relays {
    peers: Vec<Relay>,
}

pub(super) struct Relay {
    peer: PeerId,
    // Use the latest Identify address on the next attempt. Losing HOP support
    // or all direct addresses disqualifies a peer without closing its listener.
    address: Option<Multiaddr>,
    state: State,
    retry_available: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Idle(Instant),
    Pending(ListenerId),
    Accepted(ListenerId),
}

impl Relays {
    pub(super) fn on_event(&mut self, event: &SwarmEvent<BehaviourEvent>) {
        match event {
            SwarmEvent::Behaviour(BehaviourEvent::Identify(identify::Event::Received {
                peer_id, info, ..
            })) => self.discover(*peer_id, info),
            // ReservationReqAccepted has no listener ID. relay 0.22 requires
            // at least one returned address and emits NewListenAddr for each,
            // including on renewal. Only the first one changes the state.
            SwarmEvent::NewListenAddr { listener_id, .. } => {
                if let Some(relay) = self
                    .peers
                    .iter_mut()
                    .find(|r| r.state == State::Pending(*listener_id))
                {
                    relay.state = State::Accepted(*listener_id);
                    relay.retry_available = true;
                    let peer = relay.peer;
                    let active = self
                        .peers
                        .iter()
                        .filter(|r| matches!(r.state, State::Accepted(_)))
                        .count();
                    tracing::info!(relay = %peer, ?listener_id, active, "Relay reservation accepted");
                }
            }
            // Rejection, timeout and loss of the handler channel all close
            // the listener. Peer-level dial and connection events can refer
            // to other connections. Address expiry is not a terminal event.
            SwarmEvent::ListenerClosed { listener_id, reason, .. } => {
                if let Some(relay) = self.peers.iter_mut().find(|r| {
                    matches!(r.state, State::Pending(id) | State::Accepted(id) if id == *listener_id)
                }) {
                    tracing::info!(relay = %relay.peer, ?listener_id, ?reason, "Relay listener closed");
                    relay.failed();
                }
            }
            _ => {}
        }
    }

    fn discover(&mut self, peer: PeerId, info: &identify::Info) {
        let address = if is_relay_capable(&info.protocols) {
            info.listen_addrs
                .iter()
                .filter(|a| !is_circuit_addr(a))
                .min_by_key(|a| is_lan_addr(a))
                .and_then(|a| a.clone().with_p2p(peer).ok())
                .map(|a| a.with(Protocol::P2pCircuit))
        } else {
            None
        };
        if let Some(relay) = self.peers.iter_mut().find(|r| r.peer == peer) {
            // The retry itself can cause another Identify exchange. Only
            // fresh information rearms it, without bypassing the cooldown.
            relay.retry_available |= relay.address != address;
            relay.address = address;
        } else if address.is_some() {
            if self.peers.len() == MAX_RELAYS {
                // Evict the oldest idle peer, never an outstanding listener.
                let oldest = self
                    .peers
                    .iter()
                    .position(|r| matches!(r.state, State::Idle(_)))
                    .expect("the peer limit exceeds the reservation limit");
                self.peers.remove(oldest);
            }
            self.peers.push(Relay {
                peer,
                address,
                state: State::Idle(Instant::now()),
                retry_available: true,
            });
        }
    }

    // Cancellation-safe in Net::run's select loop. A new swarm event may
    // change the earliest deadline or the NAT status before we reserve.
    pub(super) async fn next(&mut self, nat: NatReachability) -> &mut Relay {
        let occupied = self
            .peers
            .iter()
            .filter(|r| !matches!(r.state, State::Idle(_)))
            .count();
        if nat == NatReachability::Public || occupied >= MAX_RELAY_RESERVATIONS {
            return std::future::pending().await;
        }
        let Some((deadline, relay)) = self
            .peers
            .iter_mut()
            .filter_map(|relay| match relay.state {
                State::Idle(at) if relay.address.is_some() => Some((at, relay)),
                _ => None,
            })
            .min_by_key(|(at, _)| *at)
        else {
            return std::future::pending().await;
        };
        if deadline > Instant::now() {
            tokio::time::sleep_until(deadline).await;
        }
        relay
    }
}

impl Relay {
    pub(super) fn reserve(&mut self, swarm: &mut Swarm<super::Behaviour>) {
        let address = self.address.clone().expect("selected relay has an address");
        tracing::info!(relay = %self.peer, addr = %address, "Requesting relay reservation");
        match swarm.listen_on(address) {
            Ok(id) => self.state = State::Pending(id),
            Err(error) => {
                tracing::warn!(relay = %self.peer, %error, "Failed to request relay reservation");
                self.failed();
            }
        }
    }

    fn failed(&mut self) {
        // One automatic retry per discovery or successful reservation.
        // Keep the cooldown even when waiting for fresh Identify information.
        self.state = State::Idle(Instant::now() + RETRY_DELAY);
        if !self.retry_available {
            self.address = None;
        }
        self.retry_available = false;
    }
}

#[cfg(test)]
mod tests;
