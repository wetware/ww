//! Exact comparison for admitted `Kind::Equal` operations. The evaluator
//! supplies sealed storage and owns the cancellation and diagnostic sites.
//! Each step visits one value, projects one field or probes one candidate.
use super::{Comparison, Kind};
use crate::numeric::NumericValue;
use std::ops::ControlFlow;

#[cfg(test)]
mod tests;

/// Scalar bits have the interpretation fixed by the checked operand type.
/// A record root must keep its node alive until the root is dropped.
pub enum Value<R> {
    Unit,
    /// Legacy bool and i32 path. Use the same representation on both sides.
    Bits(i32),
    /// The caller validates the kind and payload against the checked type
    /// with [`NumericValue::from_storage`] when projecting from storage.
    Numeric(NumericValue),
    Record(R),
}

pub struct Header {
    /// Session-interned ground identity, including ordered type arguments
    /// and the full defining declaration. Never a block-local TypeId.
    pub descriptor: u64,
    /// None for tuples. Payload presence is reflected in the field count.
    pub constructor: Option<u32>,
    pub fields: u32,
    /// Stable across aliases. Zero is valid when no hint is available.
    pub hint: u32,
    /// Optional compatible logical hash in the same domain for both roots.
    /// For numeric fields hash [`NumericValue::structural_key`]. Leave this
    /// unset when the storage provider cannot supply a compatible hash.
    pub cached_hash: Option<u64>,
}

/// Operations on immutable storage, with no user-defined comparison hooks.
/// Physical aliases must share one immutable header and logical type.
/// Projected roots may be different handles for the same node.
pub trait Storage {
    type Root;
    type Error;
    fn same(&mut self, a: &Self::Root, b: &Self::Root) -> Result<bool, Self::Error>;
    fn header(&mut self, root: &Self::Root) -> Result<Header, Self::Error>;
    fn field(&mut self, root: &Self::Root, index: u32) -> Result<Value<Self::Root>, Self::Error>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure<E> {
    Work,
    Scratch,
    Allocation,
    Storage(E),
}

// One-based indices. The same allocation serves as the exact pair table
// and the explicit depth-first worklist. Completed entries remain indexed.
struct Pair<R> {
    left: R,
    right: R,
    parent: u32,
    link: u32,
    next: u32,
    fields: u32,
}

enum Task<R> {
    Visit(Value<R>, Value<R>),
    Probe(Pair<R>, usize, u32),
    Resume,
}

/// One comparison. Drop the state on cancellation to release its roots.
/// The caller selects the pair bound from its scratch and live-root budgets.
#[must_use]
pub struct Equality<R> {
    negate: bool,
    limit: u32,
    pairs: Vec<Pair<R>>,
    heads: Vec<u32>,
    active: u32,
    task: Task<R>,
}

impl<R> Equality<R> {
    // Limit bucket initialization work even for a large allowance.
    const BUCKETS: u32 = 256;

    /// Upper bound on requested heap bytes, excluding storage-owned roots.
    pub fn scratch_bytes(limit: u32) -> Option<usize> {
        (limit as usize)
            .checked_mul(size_of::<Pair<R>>())?
            .checked_add(limit.min(Self::BUCKETS) as usize * size_of::<u32>())
    }

    /// The caller resolves the operation's operand type in the owning block
    /// and supplies both evaluated values of that type, in source order.
    pub fn start(op: Kind, left: Value<R>, right: Value<R>, limit: u32) -> Option<Self> {
        let Kind::Equal { comparison, .. } = op else {
            return None;
        };
        comparison.is_equality().then_some(Self {
            negate: comparison == Comparison::NotEqual,
            limit,
            pairs: Vec::new(),
            heads: Vec::new(),
            active: 0,
            task: Task::Visit(left, right),
        })
    }

    /// Consume the state so failure cannot be retried as a successful step.
    /// Only Break contains a language result. Every probe consumes work.
    pub fn step<S: Storage<Root = R>>(
        mut self,
        store: &mut S,
        work: &mut u32,
    ) -> Result<ControlFlow<bool, Self>, Failure<S::Error>> {
        use Failure::{Allocation, Scratch, Storage, Work};
        use Value::{Bits, Numeric, Record, Unit};
        *work = work.checked_sub(1).ok_or(Work)?;
        let mismatch = ControlFlow::Break(self.negate);
        match std::mem::replace(&mut self.task, Task::Resume) {
            Task::Visit(a, b) => match (a, b) {
                (Unit, Unit) => {}
                (Bits(x), Bits(y)) if x == y => {}
                (Numeric(x), Numeric(y)) if x.structural_key() == y.structural_key() => {}
                (Record(left), Record(right)) => {
                    if !store.same(&left, &right).map_err(Storage)? {
                        let a = store.header(&left).map_err(Storage)?;
                        let b = store.header(&right).map_err(Storage)?;
                        if a.descriptor != b.descriptor
                            || a.constructor != b.constructor
                            || a.fields != b.fields
                            || matches!((a.cached_hash, b.cached_hash), (Some(x), Some(y)) if x != y)
                        {
                            return Ok(mismatch);
                        }
                        if a.fields > 0 {
                            if self.limit == 0 {
                                return Err(Scratch);
                            }
                            if self.heads.is_empty() {
                                let count = self.limit.min(Self::BUCKETS);
                                *work = work.checked_sub(count).ok_or_else(|| {
                                    *work = 0;
                                    Work
                                })?;
                                self.heads
                                    .try_reserve_exact(count as usize)
                                    .map_err(|_| Allocation)?;
                                self.heads.resize(count as usize, 0);
                                self.pairs
                                    .try_reserve_exact(self.limit as usize)
                                    .map_err(|_| Allocation)?;
                            }
                            let hint = a.hint.wrapping_mul(0x9e3779b1) ^ b.hint.rotate_left(13);
                            let bucket = hint as usize % self.heads.len();
                            let link = self.heads[bucket];
                            let pair = Pair {
                                left,
                                right,
                                parent: self.active,
                                link,
                                next: 0,
                                fields: a.fields,
                            };
                            self.task = Task::Probe(pair, bucket, link);
                        }
                    }
                }
                _ => return Ok(mismatch),
            },
            Task::Probe(pair, bucket, 0) => {
                if self.pairs.len() == self.limit as usize {
                    return Err(Scratch);
                }
                self.pairs.push(pair);
                self.active = self.pairs.len() as u32;
                self.heads[bucket] = self.active;
            }
            Task::Probe(pair, bucket, index) => {
                let other = &self.pairs[index as usize - 1];
                if !store.same(&pair.left, &other.left).map_err(Storage)?
                    || !store.same(&pair.right, &other.right).map_err(Storage)?
                {
                    self.task = Task::Probe(pair, bucket, other.link);
                }
            }
            Task::Resume => {
                let pair = &mut self.pairs[self.active as usize - 1];
                if pair.next == pair.fields {
                    self.active = pair.parent;
                } else {
                    let left = store.field(&pair.left, pair.next).map_err(Storage)?;
                    let right = store.field(&pair.right, pair.next).map_err(Storage)?;
                    pair.next += 1;
                    self.task = Task::Visit(left, right);
                }
            }
        }
        if self.active == 0 && matches!(self.task, Task::Resume) {
            Ok(ControlFlow::Break(!self.negate))
        } else {
            Ok(ControlFlow::Continue(self))
        }
    }
}
