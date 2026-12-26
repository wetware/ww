//! Select routes only for new application stream dials. Kad, explicit
//! connects, relays and DCUtR keep their own dial options.

use std::{
    collections::HashMap,
    num::NonZeroU8,
    task::{Context, Poll},
};

use libp2p::{
    core::{transport::PortUse, Endpoint},
    peer_store,
    swarm::{
        dial_opts::{DialOpts, PeerCondition},
        ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent,
        THandlerOutEvent, ToSwarm,
    },
    Multiaddr, PeerId,
};

use tokio_util::sync::CancellationToken;

use super::{peer_store::AddressStore, scoped_tcp};

/// One registration can absorb the qualified recovery burst without
/// monopolizing the Host. These limits apply before live RPC admission.
pub const PENDING_PER_REGISTRATION: usize = 48;

pub fn application_streams() -> libp2p_stream::Behaviour {
    // Keep one aggregate slot for the Host-controlled user Terminal,
    // including the interval between consecutive generations.
    libp2p_stream::Behaviour::with_reserved_inbound_slot(
        PENDING_PER_REGISTRATION,
        2 * PENDING_PER_REGISTRATION,
        // Limit time spent retaining unread transport buffers. This is
        // separate from the login deadline and transport receive credit.
        std::time::Duration::from_millis(250),
    )
}

/// Host stream behaviour with one bounded source of application dial routes.
pub struct Streams {
    pub(super) dispatch: scoped_tcp::Dispatch,
    // Both maps contain pending attempts only. Keep cancelled IDs until
    // the terminal event so late results cannot affect another attempt.
    // One shared budget and admission map cover scoped TCP and stock QUIC.
    scoped: HashMap<ConnectionId, (PeerId, CancellationToken)>,
    ordinary: HashMap<ConnectionId, PeerId>,
    inner: libp2p_stream::Behaviour,
    addresses: peer_store::Behaviour<AddressStore>,
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            dispatch: Default::default(),
            scoped: HashMap::new(),
            ordinary: HashMap::new(),
            inner: application_streams(),
            addresses: peer_store::Behaviour::new(AddressStore::default()),
        }
    }
}

/// Shared pending budget for interface-scoped discovery attempts (TCP and
/// stock QUIC). Reject synchronously; never wait for capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ScopedDialLimit;

impl std::fmt::Display for ScopedDialLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("scoped dial limit reached")
    }
}

impl std::error::Error for ScopedDialLimit {}

impl Streams {
    /// Open or accept streams through the existing libp2p control API.
    pub fn new_control(&self) -> libp2p_stream::Control {
        self.inner.new_control()
    }

    #[cfg(test)]
    pub(super) fn pending_dials(&self) -> (usize, usize) {
        (self.scoped.len(), self.ordinary.len())
    }

    pub(super) fn begin_scoped(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        stop: CancellationToken,
    ) -> Result<(), ScopedDialLimit> {
        if self.scoped.len() >= scoped_tcp::MAX_PENDING {
            return Err(ScopedDialLimit);
        }
        self.scoped.insert(id, (peer, stop));
        Ok(())
    }

    // A speculative dial must not suppress the first ordinary request.
    // Keep the stock condition for all subsequent ordinary requests.
    pub(super) fn ordinary_condition(&self, peer: PeerId) -> PeerCondition {
        if self.scoped.values().any(|(p, _)| *p == peer)
            && !self.ordinary.values().any(|p| *p == peer)
        {
            PeerCondition::Disconnected
        } else {
            PeerCondition::DisconnectedAndNotDialing
        }
    }

    pub(super) fn store_mut(&mut self) -> &mut AddressStore {
        self.addresses.store_mut()
    }

    pub(super) fn candidates(&self, peer: &PeerId) -> Vec<Multiaddr> {
        self.addresses
            .address_of_peer(peer)
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }
}

impl NetworkBehaviour for Streams {
    type ConnectionHandler = THandler<libp2p_stream::Behaviour>;
    type ToSwarm = ();

    // The store has a dummy handler and emits no events. Use it for
    // feedback and lookup only. In particular, do not contribute addresses
    // to unrelated extended dials via handle_pending_outbound_connection.
    fn on_swarm_event(&mut self, event: FromSwarm) {
        let id = match event {
            FromSwarm::DialFailure(e) => Some(e.connection_id),
            FromSwarm::ConnectionEstablished(e) => Some(e.connection_id),
            _ => None,
        };
        if let Some(id) = id {
            self.ordinary.remove(&id);
            if self.scoped.remove(&id).is_some() {
                // A scoped address cannot seed or back off ordinary routes.
                // The stream handler needs successful connections, but its
                // failure path drains all queued requests for this PeerId.
                if matches!(event, FromSwarm::ConnectionEstablished(_)) {
                    self.inner.on_swarm_event(event);
                }
                return;
            }
        }
        self.addresses.on_swarm_event(event);
        self.inner.on_swarm_event(event);
    }

    fn handle_pending_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: Option<PeerId>,
        _: &[Multiaddr],
        _: Endpoint,
    ) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        if let Some(peer) = peer {
            if !self.scoped.contains_key(&id) {
                self.ordinary.insert(id, peer);
            }
        }
        Ok(Vec::new())
    }

    fn handle_established_inbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.inner
            .handle_established_inbound_connection(id, peer, local, remote)
    }

    fn handle_established_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        address: &Multiaddr,
        role: Endpoint,
        port: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        // The upgrade may have succeeded before retirement and waited in
        // the pool. Check before the stream handler takes pending requests.
        if let Some((expected, stop)) = self.scoped.get(&id) {
            if *expected != peer || stop.is_cancelled() {
                return Err(ConnectionDenied::new(std::io::Error::other(
                    "stale scoped dial",
                )));
            }
        }
        self.inner
            .handle_established_outbound_connection(id, peer, address, role, port)
    }

    fn on_connection_handler_event(
        &mut self,
        peer: PeerId,
        id: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        self.inner.on_connection_handler_event(peer, id, event);
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        match self.inner.poll(cx) {
            Poll::Ready(ToSwarm::Dial { opts }) => {
                // Even an empty list must stay explicit so Identify and Kad
                // cannot restore withdrawn routes.
                let peer = opts.get_peer_id().expect("stream requests name a peer");
                let opts = DialOpts::peer_id(peer)
                    .condition(self.ordinary_condition(peer))
                    // Swarm starts every transport timeout before polling the
                    // first route. Give one alternative time to negotiate even
                    // if the first stalls. Keep the global dial limit unchanged.
                    .override_dial_concurrency_factor(NonZeroU8::new(2).unwrap())
                    .addresses(self.candidates(&peer))
                    .build();
                Poll::Ready(ToSwarm::Dial { opts })
            }
            other => other,
        }
    }
}
