use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, Mutex, MutexGuard},
};

use futures::{channel::mpsc, task::AtomicWaker};
use libp2p_identity::PeerId;
use libp2p_swarm::{ConnectionId, Stream, StreamProtocol};
use rand::seq::IteratorRandom as _;

use crate::{AlreadyRegistered, IncomingStreams, queue::RequestQueue};

#[derive(Default)]
pub(crate) struct Inbound {
    /// Tracks the supported inbound protocols created via
    /// [`Control::accept`](crate::Control::accept).
    ///
    /// For each [`StreamProtocol`], we hold the [`mpsc::Sender`] corresponding to the
    /// [`mpsc::Receiver`] in [`IncomingStreams`].
    supported_inbound_protocols: HashMap<StreamProtocol, mpsc::Sender<(PeerId, Stream)>>,
}

impl Inbound {
    pub(crate) fn accept(
        &mut self,
        protocol: StreamProtocol,
    ) -> Result<IncomingStreams, AlreadyRegistered> {
        self.supported_inbound_protocols
            .retain(|_, sender| !sender.is_closed());

        if self.supported_inbound_protocols.contains_key(&protocol) {
            return Err(AlreadyRegistered);
        }

        let (sender, receiver) = mpsc::channel(0);
        self.supported_inbound_protocols
            .insert(protocol.clone(), sender);

        Ok(IncomingStreams::new(receiver))
    }

    /// Lists the protocols for which we have an active [`IncomingStreams`] instance.
    pub(crate) fn supported_inbound_protocols(&mut self) -> Vec<StreamProtocol> {
        self.supported_inbound_protocols
            .retain(|_, sender| !sender.is_closed());

        self.supported_inbound_protocols.keys().cloned().collect()
    }

    pub(crate) fn on_inbound_stream(
        &mut self,
        remote: PeerId,
        stream: Stream,
        protocol: StreamProtocol,
    ) {
        match self.supported_inbound_protocols.entry(protocol.clone()) {
            Entry::Occupied(mut entry) => match entry.get_mut().try_send((remote, stream)) {
                Ok(()) => {}
                Err(e) if e.is_full() => {
                    tracing::debug!(%protocol, "Channel is full, dropping inbound stream");
                }
                Err(e) if e.is_disconnected() => {
                    tracing::debug!(%protocol, "Channel is gone, dropping inbound stream");
                    entry.remove();
                }
                _ => unreachable!(),
            },
            Entry::Vacant(_) => {
                tracing::debug!(%protocol, "channel is gone, dropping inbound stream");
            }
        }
    }
}

pub(crate) struct Shared {
    connections: HashMap<ConnectionId, PeerId>,
    handlers: HashMap<ConnectionId, Arc<RequestQueue>>,
    pending: HashMap<PeerId, Arc<RequestQueue>>,
    // The pinned channel(0) with one sender has room for one notification.
    // Taking the peer restores the slot. Wake the Swarm outside routing locks.
    dial_sender: mpsc::Sender<PeerId>,
    pub(crate) dial_waker: Arc<AtomicWaker>,
    pub(crate) closed: bool,
}

impl Shared {
    pub(crate) fn lock(shared: &Arc<Mutex<Shared>>) -> MutexGuard<'_, Shared> {
        shared.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Shared {
    pub(crate) fn new(dial_sender: mpsc::Sender<PeerId>, dial_waker: Arc<AtomicWaker>) -> Self {
        Self {
            dial_sender,
            dial_waker,
            closed: false,
            connections: Default::default(),
            handlers: Default::default(),
            pending: Default::default(),
        }
    }

    pub(crate) fn on_connection_established(&mut self, conn: ConnectionId, peer: PeerId) {
        self.connections.insert(conn, peer);
    }

    pub(crate) fn on_connection_closed(&mut self, conn: ConnectionId) {
        self.connections.remove(&conn);
    }

    pub(crate) fn take_pending(&mut self, peer: PeerId) -> Option<Arc<RequestQueue>> {
        let queue = self.pending.remove(&peer)?;
        // A retained Control can outlive many disconnected peers.
        if self.pending.is_empty() || self.pending.capacity() / 4 > self.pending.len() {
            self.pending.shrink_to_fit();
        }
        Some(queue)
    }

    pub(crate) fn forget_empty_pending(&mut self, peer: PeerId, queue: &Arc<RequestQueue>) {
        if self
            .pending
            .get(&peer)
            .is_some_and(|entry| Arc::ptr_eq(entry, queue))
        {
            self.take_pending(peer);
        }
    }

    pub(crate) fn queue(
        &mut self,
        peer: PeerId,
    ) -> Option<(Arc<RequestQueue>, Option<Arc<AtomicWaker>>)> {
        let mut connected = false;
        let live = self
            .connections
            .iter()
            .filter(|(_, p)| **p == peer)
            .filter_map(|(id, _)| {
                connected = true;
                self.handlers.get(id)
            })
            .choose(&mut rand::rng());
        if let Some(queue) = live {
            return Some((queue.clone(), None));
        }
        // Handler destruction can precede the Behaviour's ConnectionClosed
        // event. A closed connected route cannot accept or initiate a dial.
        if connected {
            return None;
        }
        let wake = if !self.closed && self.dial_sender.try_send(peer).is_ok() {
            Some(self.dial_waker.clone())
        } else {
            None
        };
        Some((self.pending.entry(peer).or_default().clone(), wake))
    }

    pub(crate) fn receiver(&mut self, peer: PeerId, id: ConnectionId) -> Arc<RequestQueue> {
        let queue = self.take_pending(peer).unwrap_or_default();
        self.handlers.insert(id, queue.clone());
        queue
    }

    pub(crate) fn remove_handler(&mut self, id: ConnectionId) {
        self.handlers.remove(&id);
    }

    pub(crate) fn close(&mut self) -> Vec<(PeerId, Arc<RequestQueue>)> {
        self.closed = true;
        self.pending
            .iter()
            .map(|(peer, queue)| (*peer, queue.clone()))
            .collect()
    }
}
