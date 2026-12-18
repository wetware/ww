//! Select routes only for new application stream dials. Kad, explicit
//! connects, relays and DCUtR keep their own dial options.

use std::{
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

use super::peer_store::AddressStore;

/// Host stream behaviour with one bounded source of application dial routes.
pub struct Streams {
    inner: libp2p_stream::Behaviour,
    addresses: peer_store::Behaviour<AddressStore>,
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            inner: libp2p_stream::Behaviour::new(),
            addresses: peer_store::Behaviour::new(AddressStore::default()),
        }
    }
}

impl Streams {
    /// Open or accept streams through the existing libp2p control API.
    pub fn new_control(&self) -> libp2p_stream::Control {
        self.inner.new_control()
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
        self.addresses.on_swarm_event(event);
        self.inner.on_swarm_event(event);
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
                // The vendored behaviour queues by peer. Preserve its condition.
                // Even an empty list must stay explicit so Identify and Kad
                // cannot restore withdrawn routes.
                let peer = opts.get_peer_id().expect("stream requests name a peer");
                let opts = DialOpts::peer_id(peer)
                    .condition(PeerCondition::DisconnectedAndNotDialing)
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
