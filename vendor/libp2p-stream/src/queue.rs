//! Native ownership from submission through the handler's irreversible claim.
use std::{
    collections::HashMap,
    mem,
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use futures::task::AtomicWaker;
use libp2p_identity::PeerId;
use linked_hash_map::LinkedHashMap;

use crate::{OpenStreamError, handler::NewStream, shared::Shared};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct RequestId(u64);

impl RequestId {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // fetch_update is available at this crate's Rust 1.88 MSRV.
        #[allow(deprecated)]
        let id = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("stream request identifiers exhausted");
        Self(id)
    }
}

#[derive(Default)]
struct Group {
    sealed: bool,
    queued: HashMap<RequestId, Location>,
}

impl Group {
    fn remove(&mut self, id: RequestId) -> Option<Location> {
        let location = self.queued.remove(&id)?;
        if self.queued.is_empty() || self.queued.capacity() / 4 > self.queued.len() {
            self.queued.shrink_to_fit();
        }
        Some(location)
    }
}

/// Shared withdrawal authority. Sealing the group excludes future enqueue and claim.
#[derive(Clone, Default)]
pub struct WithdrawalGroup(Arc<Mutex<Group>>);

impl WithdrawalGroup {
    /// Seal without running destructors or waking waiters. Finish the returned
    /// sweep after releasing any enclosing lifecycle lock.
    pub fn seal(&self) -> WithdrawalSweep {
        let mut group = lock(&self.0);
        group.sealed = true;
        WithdrawalSweep(mem::take(&mut group.queued))
    }

    fn forget(&self, id: RequestId) {
        lock(&self.0).remove(id);
    }
}

/// Deferred unlink and acknowledgement of requests excluded from claim by a seal.
#[must_use = "finish the withdrawal sweep outside the lifecycle lock"]
pub struct WithdrawalSweep(HashMap<RequestId, Location>);

impl WithdrawalSweep {
    pub fn finish(self) {
        for (id, location) in self.0 {
            location.withdraw(id);
        }
    }
}

struct Location {
    shared: Weak<Mutex<Shared>>,
    queue: Weak<RequestQueue>,
    peer: PeerId,
}

impl Location {
    fn withdraw(self, id: RequestId) {
        let (Some(shared), Some(queue)) = (self.shared.upgrade(), self.queue.upgrade()) else {
            // The queue owner detached the queue and owns its terminal responses.
            return;
        };
        let request = {
            let mut routing = lock(&shared);
            let mut requests = lock(&queue.requests);
            let request = unlink(&mut requests, id);
            if requests.is_empty() {
                routing.forget_empty_pending(self.peer, &queue);
            }
            request
        };
        if let Some(request) = request {
            request.reject(OpenStreamError::Withdrawn);
        }
    }
}

/// Withdraws only the matching prepared or queued request. After handler claim
/// the completion future continues to observe the handler's original response.
#[derive(Clone)]
pub struct WithdrawalHandle {
    id: RequestId,
    group: WithdrawalGroup,
    withdrawn: Arc<AtomicBool>,
}

impl WithdrawalHandle {
    pub(crate) fn new(group: &WithdrawalGroup) -> Self {
        Self {
            id: RequestId::new(),
            group: group.clone(),
            withdrawn: Arc::default(),
        }
    }

    pub fn withdraw(&self) {
        let location = {
            let mut group = lock(&self.group.0);
            self.withdrawn.store(true, Ordering::Relaxed);
            group.remove(self.id)
        };
        if let Some(location) = location {
            location.withdraw(self.id);
        }
    }

    pub(crate) fn enqueue(
        &self,
        shared: &Arc<Mutex<Shared>>,
        peer: PeerId,
        request: NewStream,
    ) -> Result<(), OpenStreamError> {
        let wake = {
            let mut group = lock(&self.group.0);
            if group.sealed || self.withdrawn.load(Ordering::Relaxed) {
                return Err(OpenStreamError::Withdrawn);
            }
            let mut routing = lock(shared);
            if routing.closed {
                return Err(OpenStreamError::QueueClosed);
            }
            let (queue, dial) = routing.queue(peer).ok_or(OpenStreamError::QueueClosed)?;
            lock(&queue.requests).insert(
                self.id,
                Queued {
                    group: Some(self.group.clone()),
                    request,
                },
            );
            group.queued.insert(
                self.id,
                Location {
                    shared: Arc::downgrade(shared),
                    queue: Arc::downgrade(&queue),
                    peer,
                },
            );
            (queue, dial)
        };
        tracing::debug!(%peer, "Queued withdrawable stream");
        wake.0.waker.wake();
        if let Some(dial) = wake.1 {
            dial.wake();
        }
        Ok(())
    }
}

struct Queued {
    group: Option<WithdrawalGroup>,
    request: NewStream,
}

impl Queued {
    fn reject(self, error: OpenStreamError) {
        let NewStream { protocol, sender } = self.request;
        drop(protocol);
        let _ = sender.send(Err(error));
    }
}

// linked-hash-map caches freed nodes. Release its entire free list on empty
// or geometric shrink, including while a stalled sibling remains queued.
// This preserves amortized O(1) removal and bounds retained node storage.
fn unlink(queue: &mut LinkedHashMap<RequestId, Queued>, id: RequestId) -> Option<Queued> {
    let removed = queue.remove(&id)?;
    if queue.is_empty() || queue.capacity() / 4 > queue.len() {
        queue.shrink_to_fit();
    }
    Some(removed)
}

#[derive(Default)]
pub(crate) struct RequestQueue {
    requests: Mutex<LinkedHashMap<RequestId, Queued>>,
    pub(crate) waker: AtomicWaker,
}

impl RequestQueue {
    pub(crate) fn push_ordinary(&self, request: NewStream) {
        lock(&self.requests).insert(
            RequestId::new(),
            Queued {
                group: None,
                request,
            },
        );
    }

    pub(crate) fn poll_claim(&self, cx: &mut Context<'_>) -> Poll<NewStream> {
        self.waker.register(cx.waker());
        loop {
            let (id, owner) = {
                let mut queue = lock(&self.requests);
                match queue.front() {
                    None => return Poll::Pending,
                    Some((
                        id,
                        Queued {
                            group: Some(group), ..
                        },
                    )) => (*id, group.clone()),
                    Some((id, _)) => {
                        let id = *id;
                        return Poll::Ready(unlink(&mut queue, id).unwrap().request);
                    }
                }
            };
            // Do not acquire a group lock with a queue lock held. The original
            // head may have been withdrawn while acquiring these locks.
            let (request, claimed) = {
                let mut group = lock(&owner.0);
                let mut queue = lock(&self.requests);
                let Some(request) = unlink(&mut queue, id) else {
                    continue;
                };
                let enrolled = group.remove(id).is_some();
                (request, !group.sealed && enrolled)
            };
            if claimed {
                return Poll::Ready(request.request);
            }
            request.reject(OpenStreamError::Withdrawn);
        }
    }

    // Detach under the queue lock before taking any group lock. An intervening
    // withdrawal cannot acknowledge a node owned by this drain.
    pub(crate) fn drain(&self, dial_failure: Option<&str>) {
        let requests = mem::take(&mut *lock(&self.requests));
        for (id, request) in requests {
            if let Some(group) = &request.group {
                group.forget(id);
            }
            if let Some(reason) = dial_failure {
                request.reject(
                    std::io::Error::new(std::io::ErrorKind::NotConnected, reason.to_owned()).into(),
                );
            } else if request.group.is_some() {
                request.reject(OpenStreamError::QueueClosed);
            }
            // Ordinary opens historically observe response-channel loss when
            // their connection handler disappears. Preserve that distinction.
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.requests).is_empty()
    }

    pub(crate) fn close_withdrawable(&self) {
        let removed = {
            let mut requests = lock(&self.requests);
            let keys: Vec<_> = requests
                .iter()
                .filter_map(|(id, request)| request.group.as_ref().map(|_| *id))
                .collect();
            keys.into_iter()
                .map(|id| (id, unlink(&mut requests, id).unwrap()))
                .collect::<Vec<_>>()
        };
        for (id, request) in removed {
            request.group.as_ref().unwrap().forget(id);
            request.reject(OpenStreamError::QueueClosed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Behaviour, Control, handler::Handler};
    use futures::{FutureExt, channel::mpsc, task::noop_waker_ref};
    use libp2p_swarm::{ConnectionHandler, ConnectionId, StreamProtocol};

    const FIRST: StreamProtocol = StreamProtocol::new("/first");
    const SECOND: StreamProtocol = StreamProtocol::new("/second");

    fn routing() -> Arc<Mutex<Shared>> {
        let (sender, _) = mpsc::channel(0);
        Arc::new(Mutex::new(Shared::new(sender, Arc::default())))
    }

    fn assert_lost(result: Result<libp2p_swarm::Stream, OpenStreamError>) {
        let Err(OpenStreamError::Io(error)) = result else {
            panic!("expected response-channel loss")
        };
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<futures::channel::oneshot::Canceled>()
        );
    }

    #[test]
    fn withdraw_and_seal_before_first_poll_submit_nothing() {
        let shared = routing();
        let control = Control::new(shared.clone(), Default::default());
        let peer = PeerId::random();
        let group = WithdrawalGroup::default();
        let (handle, open) = control.clone().prepare_open(peer, FIRST, &group);
        handle.withdraw();
        assert!(matches!(
            open.now_or_never(),
            Some(Err(OpenStreamError::Withdrawn))
        ));
        let (_, open) = control.prepare_open(peer, FIRST, &group);
        group.seal().finish();
        assert!(matches!(
            open.now_or_never(),
            Some(Err(OpenStreamError::Withdrawn))
        ));
        assert!(lock(&shared).take_pending(peer).is_none());
    }

    #[test]
    fn sealed_queue_transfers_without_claim_and_preserves_ordinary_fifo() {
        let shared = routing();
        let control = Control::new(shared.clone(), Default::default());
        let peer = PeerId::random();
        let group = WithdrawalGroup::default();
        let (_, open) = control.clone().prepare_open(peer, FIRST, &group);
        let mut closed = Box::pin(open);
        assert!(closed.as_mut().now_or_never().is_none());

        // The group seal precedes claim but its deferred unlink has not run.
        let sweep = group.seal();
        let other = WithdrawalGroup::default();
        let mut ordinary = control.clone();
        let mut first = Box::pin(ordinary.open_stream(peer, FIRST));
        assert!(first.as_mut().now_or_never().is_none());
        let (second_handle, open) = control.prepare_open(peer, SECOND, &other);
        let mut second = Box::pin(open);
        assert!(second.as_mut().now_or_never().is_none());

        let queue = lock(&shared).receiver(peer, ConnectionId::new_unchecked(1));
        let cx = &mut Context::from_waker(noop_waker_ref());
        for expected in [FIRST, SECOND] {
            let Poll::Ready(claim) = queue.poll_claim(cx) else {
                panic!("missing sibling")
            };
            assert_eq!(claim.protocol, expected);
            if expected == SECOND {
                second_handle.withdraw();
            }
            let _ = claim
                .sender
                .send(Err(OpenStreamError::UnsupportedProtocol(expected)));
        }
        sweep.finish();
        assert!(matches!(
            closed.now_or_never(),
            Some(Err(OpenStreamError::Withdrawn))
        ));
        assert!(
            matches!(first.now_or_never(), Some(Err(OpenStreamError::UnsupportedProtocol(p))) if p == FIRST)
        );
        assert!(
            matches!(second.now_or_never(), Some(Err(OpenStreamError::UnsupportedProtocol(p))) if p == SECOND)
        );
        assert!(queue.poll_claim(cx).is_pending());
    }

    #[test]
    fn stopped_peer_dial_frees_nodes_without_polling_the_swarm() {
        let shared = routing();
        let control = Control::new(shared.clone(), Default::default());
        let peer = PeerId::random();
        let group = WithdrawalGroup::default();
        let mut handles = Vec::new();
        let mut waiters = Vec::new();
        for _ in 0..256 {
            let (handle, open) = control.clone().prepare_open(peer, FIRST, &group);
            let mut open = Box::pin(open);
            assert!(open.as_mut().now_or_never().is_none());
            handles.push(handle);
            waiters.push(open);
        }
        let queue = lock(&group.0)
            .queued
            .values()
            .next()
            .unwrap()
            .queue
            .upgrade()
            .unwrap();
        for (handle, open) in handles.drain(1..).zip(waiters.drain(1..)) {
            handle.withdraw();
            handle.withdraw();
            assert!(matches!(
                open.now_or_never(),
                Some(Err(OpenStreamError::Withdrawn))
            ));
        }
        assert_eq!(lock(&queue.requests).len(), 1);
        assert!(lock(&queue.requests).capacity() <= 7);
        assert!(lock(&group.0).queued.capacity() <= 7);
        handles.pop().unwrap().withdraw();
        assert_eq!(lock(&group.0).queued.capacity(), 0);
        assert!(matches!(
            waiters.pop().unwrap().now_or_never(),
            Some(Err(OpenStreamError::Withdrawn))
        ));
        assert_eq!(lock(&queue.requests).capacity(), 0);
        assert!(lock(&shared).take_pending(peer).is_none());
    }

    #[test]
    fn handler_shutdown_disposes_only_unclaimed_and_preserves_ordinary_errors() {
        let shared = routing();
        let mut ordinary = Control::new(shared.clone(), Default::default());
        let peer = PeerId::random();
        let id = ConnectionId::new_unchecked(1);
        let queue = lock(&shared).receiver(peer, id);
        lock(&shared).on_connection_established(id, peer);
        let mut handler = Handler::new(peer, id, shared, Default::default(), queue);
        let group = WithdrawalGroup::default();
        let (claimed_handle, open) = ordinary.clone().prepare_open(peer, FIRST, &group);
        let mut claimed = Box::pin(open);
        assert!(claimed.as_mut().now_or_never().is_none());
        assert!(
            handler
                .poll(&mut Context::from_waker(noop_waker_ref()))
                .is_ready()
        );
        claimed_handle.withdraw();
        assert!(claimed.as_mut().now_or_never().is_none());

        let (_, open) = ordinary.clone().prepare_open(peer, FIRST, &group);
        let mut queued = Box::pin(open);
        let mut legacy = Box::pin(ordinary.open_stream(peer, SECOND));
        assert!(queued.as_mut().now_or_never().is_none());
        assert!(legacy.as_mut().now_or_never().is_none());
        drop(handler);
        assert!(matches!(
            queued.now_or_never(),
            Some(Err(OpenStreamError::QueueClosed))
        ));
        assert_lost(claimed.now_or_never().unwrap());
        assert_lost(legacy.now_or_never().unwrap());
        assert!(lock(&group.0).queued.is_empty());
    }

    #[test]
    fn closing_connected_routes_do_not_initiate_another_peer_dial() {
        let (sender, mut dials) = mpsc::channel(0);
        let shared = Arc::new(Mutex::new(Shared::new(sender, Arc::default())));
        let mut control = Control::new(shared.clone(), Default::default());
        let peer = PeerId::random();
        let closed_id = ConnectionId::new_unchecked(1);
        let live_id = ConnectionId::new_unchecked(2);
        let group = WithdrawalGroup::default();

        let live = {
            let mut routing = lock(&shared);
            routing.receiver(peer, closed_id);
            routing.on_connection_established(closed_id, peer);
            let live = routing.receiver(peer, live_id);
            routing.on_connection_established(live_id, peer);
            routing.remove_handler(closed_id);
            live
        };
        let (_, open) = control.clone().prepare_open(peer, FIRST, &group);
        let mut sibling = Box::pin(open);
        assert!(sibling.as_mut().now_or_never().is_none());
        let cx = &mut Context::from_waker(noop_waker_ref());
        let Poll::Ready(claim) = live.poll_claim(cx) else {
            panic!("expected live sibling connection")
        };
        // Finish closing both queues while the sibling's claimed request
        // retains its independent native result.
        lock(&shared).remove_handler(live_id);
        let (_, rejected) = control.clone().prepare_open(peer, SECOND, &group);
        assert!(matches!(
            rejected.now_or_never(),
            Some(Err(OpenStreamError::QueueClosed))
        ));
        let legacy = control.open_stream(peer, SECOND).now_or_never().unwrap();
        assert!(
            matches!(legacy, Err(OpenStreamError::Io(ref error)) if error.kind() == std::io::ErrorKind::ConnectionReset)
        );
        assert_lost(legacy);
        assert!(lock(&shared).take_pending(peer).is_none());
        assert!(dials.try_recv().is_err());
        assert!(sibling.as_mut().now_or_never().is_none());
        let _ = claim
            .sender
            .send(Err(OpenStreamError::UnsupportedProtocol(FIRST)));
        assert!(
            matches!(sibling.now_or_never(), Some(Err(OpenStreamError::UnsupportedProtocol(p))) if p == FIRST)
        );
    }

    #[test]
    fn behaviour_shutdown_disposes_preconnection_requests_with_controls_alive() {
        let behaviour = Behaviour::new();
        let control = behaviour.new_control();
        let group = WithdrawalGroup::default();
        let (_, open) = control
            .clone()
            .prepare_open(PeerId::random(), FIRST, &group);
        let mut queued = Box::pin(open);
        assert!(queued.as_mut().now_or_never().is_none());
        drop(behaviour);
        assert!(matches!(
            queued.now_or_never(),
            Some(Err(OpenStreamError::QueueClosed))
        ));
        let (_, open) = control.prepare_open(PeerId::random(), SECOND, &group);
        assert!(matches!(
            open.now_or_never(),
            Some(Err(OpenStreamError::QueueClosed))
        ));
        assert!(lock(&group.0).queued.is_empty());
    }
}
