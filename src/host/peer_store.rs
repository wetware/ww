//! Ephemeral dial hints for `libp2p::peer_store::Behaviour`. Even a successful
//! authenticated dial says nothing about the peer's application authority.

use std::{
    collections::BTreeMap,
    convert::Infallible,
    task::{Context, Poll},
    time::Duration,
};

use libp2p::{
    core::ConnectedPoint,
    peer_store::Store,
    swarm::{DialError, FromSwarm},
    Multiaddr, PeerId,
};
use tokio::time::Instant;

use super::DhtSource;

// 64 full Finder result sets. Eight paths allow TCP and QUIC on both IP
// families plus VPN and relay alternatives. Budget four paths per peer on
// average, at 128 serialized bytes each. Long circuits may borrow headroom
// but one peer may consume at most four maximum-length addresses.
const MAX_PEERS: usize = 1024;
const MAX_ROUTES_PER_PEER: usize = 8;
const MAX_ADDRESS_BYTES: usize = 512;
const MAX_PEER_BYTES: usize = 2048;
const MAX_ROUTES: usize = 4096;
const MAX_BYTES: usize = 512 * 1024;
// Identify requests repeat every five minutes. Allow one missed refresh.
// A one-off routing result gets one interval to serve delayed dials.
const IDENTIFY_TTL: Duration = Duration::from_secs(600);
const KAD_TTL: Duration = Duration::from_secs(300);
const OUTBOUND_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
enum Source {
    Identify,
    Kad(DhtSource),
    Outbound,
}

impl Source {
    fn slot(self) -> usize {
        match self {
            Self::Identify => 0,
            Self::Kad(DhtSource::Lan) => 1,
            Self::Kad(DhtSource::Wan) => 2,
            Self::Outbound => 3,
        }
    }
}

struct Route {
    address: Multiaddr,
    deadlines: [Option<Instant>; 4],
    retry_at: Option<Instant>,
    delay: Duration,
}

impl Route {
    fn backed_off(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|retry| retry > now)
    }

    fn live(&self, now: Instant) -> bool {
        self.deadlines.iter().flatten().any(|end| *end > now)
    }

    // Evict expired routes first, then routes in backoff, then eligible
    // routes. Within a class retain the longest remaining evidence.
    fn priority(&self, now: Instant) -> (bool, bool, Option<Instant>) {
        let last = self.deadlines.iter().flatten().copied().max();
        let live = last.is_some_and(|end| end > now);
        (live, live && !self.backed_off(now), last)
    }
}

#[derive(Default)]
pub(super) struct AddressStore {
    peers: BTreeMap<PeerId, Vec<Route>>,
    routes: usize,
    bytes: usize,
}

fn canonical(peer: PeerId, address: &Multiaddr) -> Option<Multiaddr> {
    if address.is_empty() || address.len() > MAX_ADDRESS_BYTES {
        return None;
    }
    let address = address.clone().with_p2p(peer).ok()?;
    (address.len() <= MAX_ADDRESS_BYTES).then_some(address)
}

// Keep only the first distinct routes that fit one peer. A large report
// cannot repeatedly evict and readmit routes while we process the batch.
fn batch(peer: PeerId, addresses: &[Multiaddr]) -> Vec<Multiaddr> {
    let mut routes = Vec::new();
    let mut bytes = 0;
    for address in addresses.iter().filter_map(|a| canonical(peer, a)) {
        if bytes + address.len() > MAX_PEER_BYTES || routes.contains(&address) {
            continue;
        }
        bytes += address.len();
        routes.push(address);
        if routes.len() == MAX_ROUTES_PER_PEER {
            break;
        }
    }
    routes
}

impl AddressStore {
    // Received carries the effective list after libp2p merges partial pushes.
    // Withdraw only Identify's missing entries, including backed-off routes.
    pub(super) fn identify(&mut self, peer: PeerId, addresses: &[Multiaddr]) {
        let current = batch(peer, addresses);
        let missing: Vec<_> = self
            .peers
            .get(&peer)
            .into_iter()
            .flatten()
            .filter(|route| route.deadlines[Source::Identify.slot()].is_some())
            .filter(|route| !current.contains(&route.address))
            .map(|route| route.address.clone())
            .collect();
        for address in missing {
            self.withdraw(peer, &address, Source::Identify);
        }
        self.apply_batch(peer, &current, Source::Identify, IDENTIFY_TTL);
    }

    pub(super) fn routed(&mut self, peer: PeerId, dht: DhtSource, addresses: &[Multiaddr]) {
        self.apply_batch(peer, &batch(peer, addresses), Source::Kad(dht), KAD_TTL);
    }

    fn observe(&mut self, peer: PeerId, address: &Multiaddr, source: Source, ttl: Duration) {
        if ttl.is_zero() {
            return self.withdraw(peer, address, source);
        }
        if let Some(address) = canonical(peer, address) {
            self.apply_batch(peer, &[address], source, ttl);
        }
    }

    // Only canonical batches that fit one peer reach this point.
    fn apply_batch(
        &mut self,
        peer: PeerId,
        addresses: &[Multiaddr],
        source: Source,
        ttl: Duration,
    ) {
        let now = Instant::now();
        let Some(end) = now.checked_add(ttl) else {
            return;
        };
        for address in addresses {
            if let Some(route) = self
                .peers
                .get_mut(&peer)
                .and_then(|routes| routes.iter_mut().find(|r| &r.address == address))
            {
                if matches!(source, Source::Outbound) {
                    route.retry_at = None;
                    route.delay = Duration::ZERO;
                }
                route.deadlines[source.slot()] = Some(end);
                continue;
            }

            self.make_room(peer, address.len(), now, addresses);
            let mut deadlines = [None; 4];
            deadlines[source.slot()] = Some(end);
            self.bytes += address.len();
            self.routes += 1;
            self.peers.entry(peer).or_default().push(Route {
                // Detach from potentially much larger caller-owned backing buffers.
                address: Multiaddr::try_from(address.to_vec()).expect("validated multiaddr"),
                deadlines,
                retry_at: None,
                delay: Duration::ZERO,
            });
        }
    }

    fn withdraw(&mut self, peer: PeerId, address: &Multiaddr, source: Source) {
        let Some(address) = canonical(peer, address) else {
            return;
        };
        let Some(routes) = self.peers.get_mut(&peer) else {
            return;
        };
        let Some(index) = routes.iter().position(|r| r.address == address) else {
            return;
        };
        routes[index].deadlines[source.slot()] = None;
        // Withdrawing and replaying evidence must not cancel an active
        // backoff. The inactive route remains charged and evictable.
        let now = Instant::now();
        if !routes[index].live(now) && !routes[index].backed_off(now) {
            self.remove(peer, index);
        }
    }

    fn remove(&mut self, peer: PeerId, index: usize) {
        let routes = self.peers.get_mut(&peer).expect("stored peer");
        self.bytes -= routes.remove(index).address.len();
        self.routes -= 1;
        if routes.is_empty() {
            self.peers.remove(&peer);
        }
    }

    // Admit new evidence. Resolve local pressure before evicting other
    // peers. Peer pressure costs a whole peer, ranked by its best path.
    // Ties evict the lowest PeerId, then the earliest inserted route.
    // Only scan the global table under pressure. No eviction/expiry queue.
    // Evict outside this batch so a replay cannot recreate a failed route
    // without its backoff. The batch fits even if every other route must go.
    fn make_room(&mut self, peer: PeerId, len: usize, now: Instant, batch: &[Multiaddr]) {
        while let Some(routes) = self.peers.get(&peer) {
            let bytes: usize = routes.iter().map(|r| r.address.len()).sum();
            if routes.len() < MAX_ROUTES_PER_PEER && bytes + len <= MAX_PEER_BYTES {
                break;
            }
            let (index, _) = routes
                .iter()
                .enumerate()
                .filter(|(_, r)| !batch.contains(&r.address))
                .min_by_key(|(_, r)| r.priority(now))
                .unwrap();
            self.remove(peer, index);
        }
        if self.peers.len() == MAX_PEERS && !self.peers.contains_key(&peer) {
            let (&victim, routes) = self
                .peers
                .iter()
                .min_by_key(|(_, routes)| routes.iter().map(|r| r.priority(now)).max())
                .unwrap();
            for index in (0..routes.len()).rev() {
                self.remove(victim, index);
            }
        }
        while self.routes == MAX_ROUTES || self.bytes + len > MAX_BYTES {
            let (&victim, index, _) = self
                .peers
                .iter()
                .flat_map(|(id, routes)| routes.iter().enumerate().map(move |(i, r)| (id, i, r)))
                .filter(|(id, _, r)| **id != peer || !batch.contains(&r.address))
                .min_by_key(|(_, _, r)| r.priority(now))
                .unwrap();
            self.remove(victim, index);
        }
    }

    fn failed(&mut self, peer: PeerId, address: &Multiaddr) {
        let Some(routes) = self.peers.get_mut(&peer) else {
            return;
        };
        let Some(address) = canonical(peer, address) else {
            return;
        };
        let Some(route) = routes.iter_mut().find(|r| r.address == address) else {
            return;
        };
        // Damp rapid failures, but retry a transient outage within a minute.
        route.delay = (route.delay * 2).clamp(Duration::from_secs(1), Duration::from_secs(60));
        route.retry_at = Some(Instant::now() + route.delay);
    }
}

impl Store for AddressStore {
    type Event = Infallible;

    fn on_swarm_event(&mut self, event: &FromSwarm) {
        match event {
            FromSwarm::ConnectionEstablished(info) => {
                if let ConnectedPoint::Dialer { address, .. } = info.endpoint {
                    for failed in info.failed_addresses {
                        self.failed(info.peer_id, failed);
                    }
                    self.observe(info.peer_id, address, Source::Outbound, OUTBOUND_TTL);
                }
            }
            FromSwarm::DialFailure(info) => {
                let Some(peer) = info.peer_id else { return };
                match info.error {
                    DialError::Transport(errors) => {
                        for (address, _) in errors {
                            self.failed(peer, address);
                        }
                    }
                    // Never transfer evidence to the identity actually reached.
                    DialError::WrongPeerId { address, .. } | DialError::LocalPeerId { address } => {
                        self.failed(peer, address)
                    }
                    _ => {}
                }
            }
            // NewExternalAddrOfPeer includes rebroadcasts. Only source owners
            // can refresh Identify or either DHT's evidence.
            _ => {}
        }
    }

    fn addresses_of_peer(&self, peer: &PeerId) -> Option<impl Iterator<Item = &Multiaddr>> {
        let now = Instant::now();
        let mut selected = self
            .peers
            .get(peer)?
            .iter()
            .filter(move |r| r.live(now) && !r.backed_off(now))
            .map(|r| &r.address)
            .peekable();
        selected.peek()?;
        Some(selected)
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<Self::Event> {
        Poll::Pending
    }
}

#[cfg(test)]
mod tests;
