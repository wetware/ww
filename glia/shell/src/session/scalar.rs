//! One persistent checker and one store per editor. Only the checker owns
//! the graph. The store retains source for live published definitions; an
//! expression or failed evaluation releases its source when the submission ends.
#![allow(
    clippy::result_large_err,
    reason = "preserve the frontend's owned errors without allocating on rejection"
)]

mod body;
mod display;
mod evaluate;
mod heap;
mod shell;
pub use shell::{EvalError, Report, Scalar, Shell};
#[cfg(test)]
mod tests;

use super::{Session, State, Submission, Ticket};
use crate::transport::{Candidate, CompletionReply};
use body::Body;
use glia_frontend::analysis::session::CompletionLimits;
use glia_frontend::analysis::session::{self, Rejected};
use glia_frontend::types::{BindingId, Error, Origin};
use glia_frontend::SOURCE_BYTES;

// Bound checker history separately from live source and payloads. Retained code is charged by capacity, not just length.
const MAX_STARTS: usize = 4096;
const MAX_RECORDS: usize = 8192;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Unsupported(Origin),
    Limit,
    Graph(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Graph(error)
    }
}

fn charge(work: &mut u32, cost: usize) -> Result<(), Failure> {
    if cost > *work as usize {
        *work = 0;
        return Err(Error::WorkLimit.into());
    }
    *work -= cost as u32;
    Ok(())
}

// Charge the possible relocation of all live elements before growing.
fn reserve<T>(items: &mut Vec<T>, work: &mut u32) -> Result<(), Failure> {
    charge(
        work,
        if items.len() == items.capacity() {
            items.len() + 1
        } else {
            1
        },
    )?;
    items.try_reserve(1).map_err(|_| Error::Allocation)?;
    Ok(())
}

/// The directory stores a locator, never a copy of the value. The full
/// binding identity must match even when another session has the same index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Handle {
    index: usize,
    id: BindingId,
}

struct Revision<V> {
    ticket: Ticket,
    source: String,
    binding: Option<(Body, V)>,
    // One visible name plus incoming edges from retained definitions.
    owners: usize,
    alias: Option<Handle>,
    // Intrusive work list for allocation-free, nonrecursive destruction.
    next: Option<usize>,
}

struct Store<V> {
    revisions: Vec<Revision<V>>,
    bytes: usize,
    records: usize,
}

impl<V> Store<V> {
    fn lookup(&self, handle: Handle) -> Option<(&Body, &V)> {
        let (body, value) = self.revisions.get(handle.index)?.binding.as_ref()?;
        (body.target == Some(handle.id)).then_some((body, value))
    }

    fn source(&self, revision: u32) -> Option<&str> {
        let index = self
            .revisions
            .binary_search_by_key(&revision, |r| r.ticket.revision())
            .ok()?;
        let rev = &self.revisions[index];
        rev.binding.as_ref().map(|_| rev.source.as_str())
    }

    // Only earlier revisions can be dependencies. No operation can run
    // concurrently with publication, so frames never need to own a slot.
    fn release(&mut self, displaced: Handle) {
        let mut pending = None;
        let decrement = |revisions: &mut [Revision<V>], h: Handle, pending: &mut Option<usize>| {
            let rev = &mut revisions[h.index];
            debug_assert_eq!(rev.binding.as_ref().unwrap().0.target, Some(h.id));
            rev.owners -= 1;
            if rev.owners == 0 {
                rev.next = pending.replace(h.index);
            }
        };
        decrement(&mut self.revisions, displaced, &mut pending);
        while let Some(index) = pending {
            let rev = &mut self.revisions[index];
            pending = rev.next.take();
            let (body, _value) = rev.binding.take().expect("live dependency");
            self.records -= body.code.capacity();
            self.bytes -= rev.source.len();
            rev.source = String::new();
            for dependency in body.captures().chain(rev.alias.take()) {
                decrement(&mut self.revisions, dependency, &mut pending);
            }
        }
    }
}

/// V is an opaque caller-owned value handle. Its payload has a separate budget.
pub(crate) struct Scalars<V> {
    owner: u32,
    checker: session::Session<Handle>,
    store: Store<V>,
}

impl<V> Scalars<V> {
    pub(crate) fn new(editor: &Session) -> Self {
        Self {
            owner: editor.owner,
            checker: session::Session::default(),
            store: Store {
                revisions: Vec::new(),
                bytes: 0,
                records: 0,
            },
        }
    }

    pub(crate) fn source(&self, revision: u32) -> Option<&str> {
        self.store.source(revision)
    }

    /// Answer one read-only completion query from the authoritative frontend
    /// directory. It never prepares, evaluates, publishes or advances an
    /// evaluation revision.
    pub(crate) fn completion(&self, editor: &Session, at: usize) -> CompletionReply {
        let result = self
            .checker
            .completion(editor.draft(), at, CompletionLimits::default());
        let mut truncated = result.truncated;
        let mut candidates = Vec::with_capacity(result.candidates.len());
        for candidate in result.candidates {
            // Arity is display-shape metadata: a value that does not fit
            // the wire marks the answer truncated instead of misreporting.
            if candidate.arity > u16::MAX as usize {
                truncated = true;
                continue;
            }
            candidates.push(Candidate {
                name: candidate.name,
                function: candidate.function,
                arity: candidate.arity as u16,
            });
        }
        CompletionReply {
            range: result.range,
            candidates,
            truncated,
        }
    }

    pub(crate) fn prepare<'a>(
        &'a mut self,
        editor: &Session,
        input: &'a Submission,
        work: &'a mut u32,
    ) -> Result<Prepared<'a, V>, Rejected<Failure>> {
        let ticket = input.ticket();
        if self.owner != ticket.owner || editor.state() != State::Pending(ticket) {
            return Err(Rejected::Admission(Error::InvalidHandle.into()));
        }
        let store = &mut self.store;
        let checked =
            self.checker
                .prepare(input.parsed(), ticket.revision(), work, |view, work| {
                    let text = input.source();
                    if store.revisions.len() >= MAX_STARTS
                        || text.len() > SOURCE_BYTES - store.bytes
                    {
                        return Err(Failure::Limit);
                    }
                    reserve(&mut store.revisions, work)?;
                    charge(work, text.len())?;
                    let mut source = String::new();
                    source
                        .try_reserve_exact(text.len())
                        .map_err(|_| Error::Allocation)?;
                    source.push_str(text);
                    let body = Body::admit(view, store, work)?;
                    let displaced = if let Some(id) = view.shadowed(work)? {
                        // Worst case: dropping the last name releases every
                        // retained definition and every capture edge.
                        charge(work, store.records + store.revisions.len())?;
                        let handle = *view.published(id, work)?.ok_or(Error::InvalidHandle)?.value;
                        if handle.id != id || store.lookup(handle).is_none() {
                            return Err(Error::InvalidHandle.into());
                        }
                        Some(handle)
                    } else {
                        None
                    };
                    let root = if body.target.is_some()
                        && body.shape == glia_frontend::types::Shape::I32
                    {
                        Some(heap::Root::reserve().ok_or(Failure::Limit)?)
                    } else {
                        None
                    };
                    Ok(Admission {
                        source,
                        body,
                        displaced,
                        root,
                    })
                })?;
        Ok(Prepared {
            checked,
            store,
            input,
        })
    }
}

struct Admission {
    source: String,
    body: Body,
    displaced: Option<Handle>,
    root: Option<heap::Root>,
}

/// Admission output stays sealed inside the frontend transaction. The caller
/// can still service control input while this exclusive guard exists.
#[must_use]
pub(crate) struct Prepared<'a, V> {
    checked: session::Prepared<'a, Handle, Admission>,
    store: &'a mut Store<V>,
    input: &'a Submission,
}

impl<'a, V> Prepared<'a, V> {
    pub(crate) fn begin_evaluation(self, editor: &Session) -> Option<Running<'a, V>> {
        let ticket = self.input.ticket();
        if editor.state() != State::Pending(ticket) {
            return None;
        }
        // Infallible from here. Commit shared refinements and diagnostic
        // source together. Dropping Running cannot undo either of them.
        let (
            Admission {
                source,
                body,
                displaced,
                root,
            },
            evaluation,
        ) = self.checked.begin_evaluation();
        let store = self.store;
        let revision = if body.target.is_some() {
            let index = store.revisions.len();
            store.bytes += source.len();
            store.revisions.push(Revision {
                ticket,
                source,
                binding: None,
                owners: 1,
                alias: None,
                next: None,
            });
            Some(index)
        } else {
            None
        };
        Some(Running {
            body,
            evaluation,
            root,
            provisional: Provisional {
                store,
                revision,
                committed: false,
                displaced,
            },
        })
    }
}

/// Provisional store slot for a named initializer. Only publication keeps the
/// source and body in the live store; otherwise drop releases them.
struct Provisional<'a, V> {
    store: &'a mut Store<V>,
    revision: Option<usize>,
    committed: bool,
    displaced: Option<Handle>,
}

impl<V> Provisional<'_, V> {
    fn commit(&mut self, body: Body, value: V, id: BindingId) {
        let Some(index) = self.revision else {
            return;
        };
        debug_assert_eq!(body.target, Some(id));
        let alias = self.store.revisions[index].alias;
        for dependency in body.captures().chain(alias) {
            debug_assert!(dependency.index < index && self.store.lookup(dependency).is_some());
            self.store.revisions[dependency.index].owners += 1;
        }
        self.store.records += body.code.capacity();
        self.store.revisions[index].binding = Some((body, value));
        self.committed = true;
    }
}

impl<V> Drop for Provisional<'_, V> {
    fn drop(&mut self) {
        if let Some(index) = self.revision {
            if !self.committed {
                debug_assert_eq!(index + 1, self.store.revisions.len());
                let removed = self.store.revisions.pop().expect("provisional revision");
                self.store.bytes -= removed.source.len();
            }
        }
    }
}

/// Drop on expression completion, failure or interruption. Only a successful
/// named initializer transfers its checked body and value into the store.
#[must_use]
pub(crate) struct Running<'a, V> {
    body: Body,
    root: Option<heap::Root>,
    evaluation: session::Evaluation<'a, Handle>,
    provisional: Provisional<'a, V>,
}

impl<V> Running<'_, V> {
    fn store(&self) -> &Store<V> {
        self.provisional.store
    }

    fn revision(&self) -> Option<usize> {
        self.provisional.revision
    }

    /// Call only with a successful value. If cancellation won the race,
    /// return the unpublished value to its owner for disposal.
    pub(crate) fn publish(self, editor: &Session, value: V) -> Result<BindingId, V> {
        let Running {
            body,
            evaluation,
            mut provisional,
            ..
        } = self;
        let Some(id) = evaluation.target() else {
            return Err(value);
        };
        let Some(index) = provisional.revision else {
            return Err(value);
        };
        if editor.state() != State::Pending(provisional.store.revisions[index].ticket) {
            return Err(value);
        }
        provisional.commit(body, value, id);
        let published = evaluation
            .publish(Handle { index, id })
            .expect("named target");
        // Release only after the new value and all its edges are visible.
        if let Some(old) = provisional.displaced {
            provisional.store.release(old);
        }
        Ok(published)
    }
}
