//! One interface owner per selected IPv4 binding on an executor LocalSet.
//! The observer supplies complete snapshots and explicit discontinuities.
//! The optional platform driver supplies observations. No stock activation.

use authority::EpochGuard;
use rpc::local_tasks;
use std::{
    collections::BTreeMap,
    future::{poll_fn, Future},
    net::Ipv4Addr,
    num::{NonZeroU32, NonZeroUsize},
    pin::Pin,
    sync::Arc,
    task::Poll,
};
use tokio::task::{JoinError, JoinHandle};
use tokio_util::sync::CancellationToken;

mod grants;
pub use grants::InterfaceGrants;

#[cfg(test)]
mod tests;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod watch;

/// The Host selects one local address and its on-link prefix for this generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Interface {
    pub index: NonZeroU32,
    pub local: Ipv4Addr,
    pub prefix_len: u8,
}

impl Interface {
    pub(super) fn on_link(self, ip: Ipv4Addr) -> bool {
        if self.prefix_len > 32
            || ip.is_unspecified()
            || ip.is_broadcast()
            || ip.is_multicast()
            || ip.is_loopback() != self.local.is_loopback()
        {
            return false;
        }
        let mask = u32::MAX
            .checked_shl(32 - u32::from(self.prefix_len))
            .unwrap_or(0);
        let host = u32::from(ip) & !mask;
        u32::from(ip) & mask == u32::from(self.local) & mask
            && (self.prefix_len >= 31 || (host != 0 && host != !mask))
    }
}

/// Supply all assignments, even on ineligible links. A duplicate local
/// address can make address-based multicast selection ambiguous.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Assignment {
    pub interface: Interface,
    /// The observer checked link state, multicast support and address usability.
    pub eligible: bool,
}

/// The platform decides whether an observation establishes discontinuity.
pub enum Change {
    /// Discard a concurrent enumeration without retiring a healthy owner.
    Rescan,
    /// The link disappeared, changed identity or lost continuity.
    Link(NonZeroU32),
    /// An address was assigned, removed or replaced, even with the same value.
    /// This can invalidate the selected source on a different link.
    Address(Ipv4Addr),
    /// Continuity is uncertain across all links. The subscription still works.
    Lost,
    /// Stop accepting observations until the replacement subscription is ready.
    Failed,
}

/// Hold inside the observation task. Unexpected exit retires its owners
/// even if the task never gets a chance to report failure.
pub struct Observer(Arc<CancellationToken>, InterfaceGrants);

impl Drop for Observer {
    fn drop(&mut self) {
        self.0.cancel();
        self.1.prune();
    }
}

/// Only the most recently started, uninterrupted scan can commit.
pub struct Scan(Arc<()>);

#[derive(Debug, Eq, PartialEq)]
pub enum Reconciled {
    Current,
    /// Some eligible links must wait for capacity or previous owner cleanup.
    AtCapacity,
    /// A newer scan, event, observer or epoch superseded this result.
    Stale,
    /// A partial list could hide a duplicate address. All owners were retired.
    Overflow,
}

/// Object identity distinguishes successive uses of the same binding.
/// Retained references never own sockets, grants or worker tasks.
pub struct Generation {
    manager: Arc<()>,
    interface: Interface,
    epoch: EpochGuard,
    stop: CancellationToken,
}

impl Generation {
    pub fn interface(&self) -> Interface {
        self.interface
    }

    /// Check before exposing new resources and after asynchronous preparation.
    pub fn is_live(&self) -> bool {
        !self.stop.is_cancelled() && self.epoch.check().is_ok()
    }

    /// Cancelling a pending attempt must not retire its parent generation.
    pub fn child_token(&self) -> CancellationToken {
        if self.epoch.check().is_err() {
            self.stop.cancel();
        }
        self.stop.child_token()
    }

    pub async fn cancelled(&self) {
        self.stop.cancelled().await;
    }
}

struct Slot {
    generation: Arc<Generation>,
    task: JoinHandle<()>,
}

/// One manager per Host epoch. Poll [Self::next_exit] alongside observations.
/// Even a retired owner occupies its index and capacity until joined.
pub struct InterfaceManager {
    grants: InterfaceGrants,
    epoch: EpochGuard,
    stop: CancellationToken,
    watcher: JoinHandle<()>,
    max_assignments: NonZeroUsize,
    max_owners: NonZeroUsize,
    observer: Option<Arc<CancellationToken>>,
    scan: Option<Arc<()>>,
    slots: BTreeMap<NonZeroU32, Slot>,
}

impl InterfaceManager {
    /// Call on the same LocalSet as the resources owned by the workers.
    pub fn new(epoch: EpochGuard, max_assignments: NonZeroUsize, max_owners: NonZeroUsize) -> Self {
        let stop = local_tasks::shutdown_token();
        let issued = epoch.issued_seq;
        let mut epochs = epoch.receiver.clone();
        let retire = stop.clone();
        let watcher = tokio::task::spawn_local(local_tasks::track(async move {
            tokio::select! {
                _ = retire.cancelled() => {},
                // A fixed epoch has no sender.
                Ok(_) = epochs.wait_for(|e| e.seq != issued) => retire.cancel(),
            }
        }));
        Self {
            grants: InterfaceGrants::default(),
            epoch,
            stop,
            watcher,
            max_assignments,
            max_owners,
            observer: None,
            scan: None,
            slots: BTreeMap::new(),
        }
    }

    /// Call only after subscribing, before the initial enumeration.
    pub fn subscribed(&mut self) -> Observer {
        self.scan = None;
        if let Some(old) = self.observer.take() {
            old.cancel();
            self.grants.prune();
        }
        let id = Arc::new(self.stop.child_token());
        self.observer = Some(id.clone());
        Observer(id, self.grants())
    }

    fn accepts(&self, observer: &Observer) -> bool {
        self.observer
            .as_ref()
            .is_some_and(|id| Arc::ptr_eq(id, &observer.0))
            && !observer.0.is_cancelled()
            && self.epoch.check().is_ok()
    }

    fn retire_all(&mut self) {
        for slot in self.slots.values() {
            slot.generation.stop.cancel();
        }
        self.grants.prune();
    }

    /// Invalidate before any await. Coalescing rescans never erases a retirement.
    pub fn observe(&mut self, observer: &Observer, change: Change) {
        if !self.accepts(observer) {
            return;
        }
        self.scan = None;
        match change {
            Change::Rescan => return,
            Change::Link(index) => {
                if let Some(slot) = self.slots.get(&index) {
                    slot.generation.stop.cancel();
                }
            }
            Change::Address(ip) => {
                for slot in self.slots.values() {
                    if slot.generation.interface.local == ip {
                        slot.generation.stop.cancel();
                    }
                }
            }
            Change::Lost => return self.retire_all(),
            Change::Failed => {
                observer.0.cancel();
                self.observer = None;
            }
        }
        self.grants.prune();
    }

    pub fn begin_scan(&mut self, observer: &Observer) -> Option<Scan> {
        if !self.accepts(observer) {
            return None;
        }
        let id = Arc::new(());
        self.scan = Some(id.clone());
        Some(Scan(id))
    }

    /// Drain pending notifications before submitting a complete enumeration.
    /// The factory must defer setup to the local future. The future owns
    /// setup, service and teardown.
    /// It must honor cancellation during setup and join its work before returning.
    pub fn reconcile<F: Future<Output = ()> + 'static>(
        &mut self,
        scan: Scan,
        rows: &[Assignment],
        mut start: impl FnMut(Arc<Generation>) -> F,
    ) -> Reconciled {
        let Some(observer) = &self.observer else {
            return Reconciled::Stale;
        };
        if !self
            .scan
            .as_ref()
            .is_some_and(|id| Arc::ptr_eq(id, &scan.0))
            || observer.is_cancelled()
            || self.epoch.check().is_err()
        {
            return Reconciled::Stale;
        }
        self.scan = None;
        if rows.len() > self.max_assignments.get() {
            self.retire_all();
            return Reconciled::Overflow;
        }

        // Collapse exact duplicate rows. Withhold conflicting assignments,
        // including a second occurrence on an otherwise ineligible link.
        let mut addresses = BTreeMap::new();
        for &row in rows {
            addresses
                .entry(row.interface.local)
                .and_modify(|saved| {
                    if *saved != Some(row) {
                        *saved = None
                    }
                })
                .or_insert(Some(row));
        }
        // Sorted by local address. Prefer the existing binding over any
        // alternative, even when a lower address appears on that link.
        let mut selected = BTreeMap::new();
        for row in addresses.into_values().flatten() {
            let b = row.interface;
            if !row.eligible || b.local.is_loopback() || !b.on_link(b.local) {
                continue;
            }
            let choice = selected.entry(b.index).or_insert(b);
            if self
                .slots
                .get(&b.index)
                .is_some_and(|slot| slot.generation.interface == b && slot.generation.is_live())
            {
                *choice = b;
            }
        }
        for (&index, slot) in &self.slots {
            if selected.get(&index) != Some(&slot.generation.interface) {
                slot.generation.stop.cancel();
            }
        }

        self.grants.prune();
        let mut result = Reconciled::Current;
        for (index, interface) in selected {
            if let Some(slot) = self.slots.get(&index) {
                if !slot.generation.is_live() {
                    result = Reconciled::AtCapacity;
                }
                continue;
            }
            if self.slots.len() >= self.max_owners.get() {
                result = Reconciled::AtCapacity;
                continue;
            }
            let generation = Arc::new(Generation {
                manager: self.grants.identity.clone(),
                interface,
                epoch: self.epoch.clone(),
                stop: observer.child_token(),
            });
            let retire = generation.stop.clone().drop_guard();
            let owner = start(generation.clone());
            let current = generation.clone();
            let task = tokio::task::spawn_local(local_tasks::track(async move {
                let _retire = retire;
                if current.is_live() {
                    owner.await;
                }
            }));
            self.slots.insert(index, Slot { generation, task });
        }
        result
    }

    /// Cancellation-safe. After an exit, request a fresh scan before replacing
    /// any resource. A failed worker cannot take a sibling's slot.
    pub async fn next_exit(&mut self) -> (NonZeroU32, Result<(), JoinError>) {
        let (index, result) = poll_fn(|cx| {
            for (&index, slot) in &mut self.slots {
                if let Poll::Ready(result) = Pin::new(&mut slot.task).poll(cx) {
                    return Poll::Ready((index, result));
                }
            }
            Poll::Pending
        })
        .await;
        self.grants.prune();
        self.slots.remove(&index);
        self.scan = None;
        (index, result)
    }

    pub async fn shutdown(mut self) -> Result<(), JoinError> {
        self.stop.cancel();
        self.grants.prune();
        let mut result = (&mut self.watcher).await;
        while !self.slots.is_empty() {
            result = result.and(self.next_exit().await.1);
        }
        result
    }
}

impl Drop for InterfaceManager {
    fn drop(&mut self) {
        self.stop.cancel();
        self.grants.prune();
    }
}
