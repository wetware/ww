//! Registration-scoped inbound handoff. No stream destruction, wake or
//! asynchronous work under the registry lock.
use std::{
    collections::HashMap,
    mem,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use futures::task::AtomicWaker;
use libp2p_identity::PeerId;
use libp2p_swarm::{ConnectionId, Stream, StreamProtocol};

use crate::{AlreadyRegistered, queue::lock};

/// Cumulative for one behaviour. Each accepted stream is either pending,
/// delivered, expired, evicted or closed. Rejected arrivals never enter that total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InboundStats {
    pub pending: usize,
    pub high_water: usize,
    /// Longest queue residence among streams delivered to listeners.
    pub max_wait: Duration,
    pub accepted: u64,
    pub delivered: u64,
    pub expired: u64,
    pub evicted: u64,
    pub closed: u64,
    pub registration_full: u64,
    pub aggregate_full: u64,
    pub stale: u64,
}

struct Registration {
    id: u64,
    ready: Arc<AtomicWaker>,
}

struct Pending {
    id: u64,
    connection: ConnectionId,
    peer: PeerId,
    stream: Stream,
    arrived: Instant,
}

#[derive(Default)]
struct Registry {
    registrations: HashMap<StreamProtocol, Registration>,
    last_id: u64,
    stopped: bool,
    // One bounded, arrival-ordered list. Scans are bounded by pending
    // capacity, even with many idle registrations. No per-listener buffers.
    pending: Vec<Pending>,
    // Reused only under aggregate pressure. At most one key per occupied slot.
    depths: HashMap<u64, usize>,
    stats: InboundStats,
}

impl Registry {
    /// Transfer one slot only when doing so strictly reduces the difference
    /// in depths. Never displace a sole entry, or shuffle equal contenders.
    fn displace_tail(&mut self, incoming: usize) -> Option<Pending> {
        self.depths.clear();
        let mut threshold = incoming + 2;
        let mut victim = None;
        for (i, pending) in self.pending.iter().enumerate() {
            let depth = self.depths.entry(pending.id).or_default();
            *depth += 1;
            // Last maximum wins: the newest tail among the longest queues.
            if *depth >= threshold {
                victim = Some(i);
                threshold = *depth;
            }
        }
        let index = victim?;
        self.stats.evicted += 1;
        Some(self.pending.remove(index))
    }

    fn discard(&mut self, remove: impl FnMut(&mut Pending) -> bool) -> Vec<Pending> {
        let retired: Vec<_> = self.pending.extract_if(.., remove).collect();
        self.stats.closed += retired.len() as u64;
        retired
    }

    fn expire(&mut self, now: Instant, age: Duration) -> Vec<Pending> {
        let count = self
            .pending
            .partition_point(|p| now.duration_since(p.arrived) >= age);
        self.stats.expired += count as u64;
        self.pending.drain(..count).collect()
    }
}

pub(crate) struct Inbound {
    registry: Mutex<Registry>,
    per_registration: usize,
    aggregate: usize,
    max_age: Duration,
    timer: AtomicWaker,
}

impl Default for Inbound {
    fn default() -> Self {
        Self::new(1, usize::MAX, Duration::MAX)
    }
}

impl Inbound {
    pub(crate) fn new(per_registration: usize, aggregate: usize, max_age: Duration) -> Self {
        assert!(per_registration > 0 && aggregate > 0 && !max_age.is_zero());
        Self {
            registry: Mutex::default(),
            per_registration,
            aggregate,
            max_age,
            timer: AtomicWaker::new(),
        }
    }

    pub(crate) fn stats(&self) -> InboundStats {
        let state = lock(&self.registry);
        InboundStats {
            pending: state.pending.len(),
            ..state.stats
        }
    }

    pub(crate) fn accept(
        self: &Arc<Self>,
        protocol: StreamProtocol,
    ) -> Result<IncomingStreams, AlreadyRegistered> {
        let mut state = lock(&self.registry);
        if state.stopped || state.registrations.contains_key(&protocol) {
            return Err(AlreadyRegistered);
        }
        let id = state
            .last_id
            .checked_add(1)
            .expect("registration id exhausted");
        state.last_id = id;
        let ready = Arc::new(AtomicWaker::new());
        state.registrations.insert(
            protocol.clone(),
            Registration {
                id,
                ready: ready.clone(),
            },
        );
        Ok(IncomingStreams {
            inbound: self.clone(),
            protocol,
            id,
            ready,
        })
    }

    /// The selected protocol must have been in this snapshot. Any new
    /// registration for the same name will have a strictly greater id.
    pub(crate) fn snapshot(&self) -> (Vec<StreamProtocol>, u64) {
        let state = lock(&self.registry);
        (state.registrations.keys().cloned().collect(), state.last_id)
    }

    pub(crate) fn submit(
        &self,
        snapshot: u64,
        protocol: StreamProtocol,
        connection: ConnectionId,
        peer: PeerId,
        stream: Stream,
    ) {
        // On rejection, release the lock before dropping expired streams.
        let expired;
        let mut state = lock(&self.registry);
        let Some(registration) = state
            .registrations
            .get(&protocol)
            .filter(|r| r.id <= snapshot)
        else {
            state.stats.stale += 1;
            return;
        };
        let id = registration.id;
        let ready = registration.ready.clone();
        let arrived = Instant::now();
        expired = state.expire(arrived, self.max_age);
        let depth = state.pending.iter().filter(|p| p.id == id).count();
        if depth >= self.per_registration {
            state.stats.registration_full += 1;
            return;
        }
        let displaced = if state.pending.len() == self.aggregate {
            let Some(tail) = state.displace_tail(depth) else {
                state.stats.aggregate_full += 1;
                return;
            };
            Some(tail)
        } else {
            None
        };
        let arm = state.pending.is_empty();
        state.pending.push(Pending {
            id,
            connection,
            peer,
            stream,
            arrived,
        });
        state.stats.high_water = state.stats.high_water.max(state.pending.len());
        state.stats.accepted += 1;
        drop(state);
        drop(expired);
        drop(displaced);
        if arm {
            self.timer.wake();
        }
        ready.wake();
    }

    pub(crate) fn disconnect(&self, connection: ConnectionId) {
        let retired = lock(&self.registry).discard(|p| p.connection == connection);
        drop(retired);
    }

    pub(crate) fn shutdown(&self) {
        let mut state = lock(&self.registry);
        state.stopped = true;
        let registrations = mem::take(&mut state.registrations);
        let retired = mem::take(&mut state.pending);
        state.stats.closed += retired.len() as u64;
        drop(state);
        drop(retired);
        self.timer.take();
        for registration in registrations.into_values() {
            registration.ready.wake();
        }
    }

    /// Driven by the swarm even if nobody polls the receiving listener.
    pub(crate) fn next_expiry(&self, cx: &Context<'_>) -> Option<Instant> {
        self.timer.register(cx.waker());
        let mut state = lock(&self.registry);
        let expired = state.expire(Instant::now(), self.max_age);
        let deadline = state
            .pending
            .first()
            .and_then(|p| p.arrived.checked_add(self.max_age));
        drop(state);
        drop(expired);
        deadline
    }
}

/// Dropping this handle unregisters the protocol and disposes its pending streams.
#[must_use = "Streams do nothing unless polled."]
pub struct IncomingStreams {
    inbound: Arc<Inbound>,
    protocol: StreamProtocol,
    id: u64,
    ready: Arc<AtomicWaker>,
}

impl IncomingStreams {
    /// Like StreamExt::next, also returning the negotiation completion time.
    /// Callers with an admission deadline can include time spent in the queue.
    pub async fn next_with_arrival(&mut self) -> Option<(PeerId, Stream, Instant)> {
        std::future::poll_fn(|cx| self.poll_inbound(cx)).await
    }

    fn poll_inbound(&self, cx: &mut Context<'_>) -> Poll<Option<(PeerId, Stream, Instant)>> {
        self.ready.register(cx.waker());
        let mut state = lock(&self.inbound.registry);
        if state.stopped {
            return Poll::Ready(None);
        }
        let now = Instant::now();
        let expired = state.expire(now, self.inbound.max_age);
        let result = if let Some(index) = state.pending.iter().position(|p| p.id == self.id) {
            let item = state.pending.remove(index);
            state.stats.delivered += 1;
            state.stats.max_wait = state.stats.max_wait.max(now.duration_since(item.arrived));
            Poll::Ready(Some((item.peer, item.stream, item.arrived)))
        } else {
            Poll::Pending
        };
        drop(state);
        drop(expired);
        result
    }
}

impl futures::Stream for IncomingStreams {
    type Item = (PeerId, Stream);
    fn poll_next(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_inbound(cx)
            .map(|item| item.map(|(peer, stream, _)| (peer, stream)))
    }
}

impl Drop for IncomingStreams {
    fn drop(&mut self) {
        let mut state = lock(&self.inbound.registry);
        state.registrations.remove(&self.protocol);
        let retired = state.discard(|p| p.id == self.id);
        drop(state);
        drop(retired);
    }
}
