//! Positions in the append-only publication directory, never graph indices.
//! Track the first 64 distinct spellings. A shadow replaces its position even
//! after saturation. No eviction means a miss is definitive until then.
use super::History;
use crate::types::{self, BindingId, Error, Transaction};
use std::cmp::Ordering;

const CAPACITY: usize = 64;

#[derive(Clone)]
pub(super) struct Index {
    slots: [u32; CAPACITY],
    len: usize,
}

#[derive(Clone, Copy)]
pub(super) enum Position {
    Occupied(usize),
    Vacant(usize),
    Full,
}

impl Index {
    pub(super) fn snapshot(&self, work: &mut u32) -> Result<Self, Error> {
        types::charge(work, CAPACITY)?;
        Ok(self.clone())
    }

    pub(super) fn slots(&self) -> &[u32] {
        &self.slots[..self.len]
    }

    // The exclusive preparation guard keeps the sorted positions stable.
    // Charge initialization, moves and the final write before admission.
    pub(super) fn publish(index: &mut Option<Self>, position: Position, slot: usize) {
        let index = index.get_or_insert_with(|| Self {
            slots: [0; CAPACITY],
            len: 0,
        });
        let at = match position {
            Position::Full => return,
            Position::Occupied(at) => at,
            Position::Vacant(at) => {
                index.slots.copy_within(at..index.len, at + 1);
                index.len += 1;
                at
            }
        };
        // Every directory entry owns a distinct graph binding.
        const { assert!(types::MAX_NODES <= u32::MAX as usize) };
        index.slots[at] = slot as u32;
    }
}

impl History<'_> {
    fn search(
        &self,
        name: &str,
        mut charge: impl FnMut(usize) -> Result<(), Error>,
    ) -> Result<Position, Error> {
        charge(1)?;
        let (mut lo, mut hi) = (0, self.slots.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            charge(1)?;
            let slot = self.slots[mid] as usize;
            let candidate = if let Some(entry) = self.entries.get(slot) {
                &entry.name
            } else {
                &self.planned[slot - self.entries.len()].entry.name
            };
            let order = match candidate.len().cmp(&name.len()) {
                Ordering::Equal => {
                    charge(name.len())?;
                    candidate.as_str().cmp(name)
                }
                other => other,
            };
            match order {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(Position::Occupied(mid)),
            }
        }
        Ok(if self.slots.len() == CAPACITY {
            Position::Full
        } else {
            Position::Vacant(lo)
        })
    }

    pub(super) fn plan(&self, name: &str, work: &mut u32) -> Result<Position, Error> {
        let position = self.search(name, |cost| types::charge(work, cost))?;
        self.charge_write(position, work)?;
        Ok(position)
    }

    pub(super) fn charge_write(&self, position: Position, work: &mut u32) -> Result<(), Error> {
        let cost = match position {
            Position::Occupied(_) => 1,
            Position::Vacant(at) => 1 + self.slots.len() - at,
            Position::Full => 0,
        };
        if self.slots.is_empty() {
            types::charge(work, CAPACITY)?;
        }
        types::charge(work, cost)
    }

    pub(in crate::analysis) fn lookup(
        &self,
        tx: &mut Transaction<'_>,
        head: BindingId,
        name: &str,
    ) -> Result<Option<BindingId>, Error> {
        self.resolve(head, name, |cost| tx.charge(cost))
    }

    pub(super) fn resolve(
        &self,
        head: BindingId,
        name: &str,
        mut charge: impl FnMut(usize) -> Result<(), Error>,
    ) -> Result<Option<BindingId>, Error> {
        // Only the current published scope can use this index. Historical
        // captures and aliases always retain their original full IDs.
        let mut scope = Some(head);
        for (i, entry) in self.entries.iter().rev().enumerate() {
            if Some(entry.id) != scope {
                return Err(Error::InvalidHandle);
            }
            charge(1)?;
            if entry.name.len() == name.len() {
                charge(name.len())?;
                if entry.name == name {
                    return Ok(scope);
                }
            }
            // Try the newest publication first. On a saturated miss resume
            // the original charged parent walk without revisiting the head.
            if i == 0 {
                match self.search(name, &mut charge)? {
                    Position::Occupied(at) => {
                        return Ok(Some(self.entries[self.slots[at] as usize].id))
                    }
                    Position::Vacant(_) => return Ok(None),
                    Position::Full => {}
                }
            }
            scope = entry.parent;
        }
        if scope.is_some() {
            return Err(Error::InvalidHandle);
        }
        Ok(None)
    }
}
