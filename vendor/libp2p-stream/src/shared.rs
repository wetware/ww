use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use futures::{channel::mpsc, task::AtomicWaker};
use libp2p_identity::PeerId;
use libp2p_swarm::ConnectionId;
use rand::seq::IteratorRandom as _;

use crate::queue::RequestQueue;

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
