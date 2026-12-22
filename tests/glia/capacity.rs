//! One qualification owner across all builds and replacement watches.
//! Slots are local bookkeeping. They never reach a guest or identify a Cell.
use super::Role;
use std::{cell::Cell, rc::Rc, sync::Arc};
use tokio::sync::Semaphore;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
    Reserved,
    Preparing,
    ReplyPending,
    WaitPending,
    Cleaned,
    ReplyLost,
    WaitLost,
    SupervisorLost,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Charge {
    build: u64,
    epoch: u64,
    role: Role,
    phase: Phase,
}

const OPERATIONS_PER_LAUNCH: usize = 8;

struct Table {
    last_build: Cell<u64>,
    operations: Arc<Semaphore>,
    slots: Box<[Cell<Option<Charge>>]>,
}

#[derive(Clone)]
pub(in crate::glia_installation) struct Pool(Rc<Table>);

impl Pool {
    pub(in crate::glia_installation) fn new(capacity: usize) -> Self {
        Self(Rc::new(Table {
            last_build: Cell::new(0),
            // Three streams plus public wait, with room for overlapping
            // pipelined lookups. Private wait and kill never use this pool.
            operations: Arc::new(Semaphore::new(OPERATIONS_PER_LAUNCH * capacity)),
            slots: (0..capacity).map(|_| Cell::new(None)).collect(),
        }))
    }

    pub(in crate::glia_installation) fn available(&self) -> usize {
        self.0
            .slots
            .iter()
            .filter(|slot| slot.get().is_none())
            .count()
    }

    pub(super) fn operations(&self) -> Arc<Semaphore> {
        self.0.operations.clone()
    }

    // Only positive controls with no missing evidence may await this barrier.
    pub(super) async fn drained(&self) {
        let total = self.0.slots.len() * OPERATIONS_PER_LAUNCH;
        let _all = self
            .0
            .operations
            .acquire_many(total.try_into().unwrap())
            .await
            .unwrap();
    }

    pub(super) fn count(&self, role: Role, phase: Phase) -> usize {
        self.0
            .slots
            .iter()
            .filter(|slot| {
                slot.get()
                    .is_some_and(|c| (c.role, c.phase) == (role, phase))
            })
            .count()
    }

    // Only the admitted plan supplies roles. Check the entire request before
    // changing a slot. No suspension or user callback in this LocalSet decision.
    pub(super) fn reserve(&self, epoch: u64, roles: &[Role]) -> capnp::Result<Vec<Ticket>> {
        if roles.is_empty()
            || roles
                .iter()
                .enumerate()
                .any(|(i, r)| roles[..i].contains(r))
        {
            return Err(capnp::Error::failed("invalid launch plan".into()));
        }
        if self.available() < roles.len() {
            return Err(capnp::Error::overloaded(
                "compiler launch capacity exhausted".into(),
            ));
        }
        let build = self
            .0
            .last_build
            .get()
            .checked_add(1)
            .ok_or_else(|| capnp::Error::failed("build counter exhausted".into()))?;
        self.0.last_build.set(build);
        Ok(self
            .0
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.get().is_none())
            .zip(roles)
            .map(|((index, slot), &role)| {
                let charge = Charge {
                    build,
                    epoch,
                    role,
                    phase: Phase::Reserved,
                };
                slot.set(Some(charge));
                Ticket {
                    pool: self.clone(),
                    index,
                    charge,
                }
            })
            .collect())
    }
}

// One non-cloneable ticket moves from the build through the worker to its
// join monitor. Only that ticket can change or release its original slot.
pub(super) struct Ticket {
    pool: Pool,
    index: usize,
    charge: Charge,
}

impl Ticket {
    pub(super) fn role(&self) -> Role {
        self.charge.role
    }

    fn set(&mut self, phase: Phase) {
        let slot = &self.pool.0.slots[self.index];
        assert_eq!(slot.get(), Some(self.charge));
        self.charge.phase = phase;
        slot.set(Some(self.charge));
    }

    pub(super) fn prepare(&mut self) {
        assert_eq!(self.charge.phase, Phase::Reserved);
        self.set(Phase::Preparing);
    }

    pub(super) fn dispatch(&mut self) {
        assert_eq!(self.charge.phase, Phase::Preparing);
        self.set(Phase::ReplyPending);
    }

    pub(super) fn returned(&mut self) {
        assert_eq!(self.charge.phase, Phase::ReplyPending);
        self.set(Phase::WaitPending);
    }

    // The monitor consumes this ticket only after joining the worker.
    pub(super) fn finish(mut self, confirmed: bool) {
        self.set(match (self.charge.phase, confirmed) {
            (Phase::WaitPending, true) => Phase::Cleaned,
            (Phase::WaitPending, false) => Phase::WaitLost,
            (Phase::ReplyPending, false) => Phase::ReplyLost,
            _ => unreachable!("invalid supervision outcome"),
        });
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        match self.charge.phase {
            Phase::Reserved | Phase::Preparing | Phase::Cleaned => {
                let slot = &self.pool.0.slots[self.index];
                assert_eq!(slot.get(), Some(self.charge));
                slot.set(None);
            }
            Phase::ReplyPending | Phase::WaitPending => self.set(Phase::SupervisorLost),
            Phase::ReplyLost | Phase::WaitLost | Phase::SupervisorLost => {}
        }
    }
}
