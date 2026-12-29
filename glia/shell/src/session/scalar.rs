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
use glia_frontend::source::FhsLibrary;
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
    member: usize,
    id: BindingId,
}

struct Revision<V> {
    ticket: Ticket,
    source: String,
    binding: Option<(Body, V)>,
    // One owner per visible member, plus incoming edges from other
    // revisions. Recursive peers share this owner without counting cycles.
    owners: usize,
    alias: Option<Handle>,
    // Intrusive work list for allocation-free, nonrecursive destruction.
    next: Option<usize>,
    siblings: Vec<Body>,
}

struct Store<V> {
    revisions: Vec<Revision<V>>,
    bytes: usize,
    records: usize,
}

impl<V> Store<V> {
    // Only the first member can initialize an arbitrary value. Every
    // sibling is a delayed function represented by its own exact handle.
    fn lookup(&self, handle: Handle) -> Option<(&Body, Option<&V>)> {
        let revision = self.revisions.get(handle.index)?;
        let (first, value) = revision.binding.as_ref()?;
        let (body, value) = if handle.member == 0 {
            (first, Some(value))
        } else {
            (revision.siblings.get(handle.member - 1)?, None)
        };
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
            debug_assert_eq!(
                if h.member == 0 {
                    rev.binding.as_ref().unwrap().0.target
                } else {
                    rev.siblings[h.member - 1].target
                },
                Some(h.id)
            );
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
            let siblings = std::mem::take(&mut rev.siblings);
            self.bytes -= rev.source.len();
            rev.source = String::new();
            let alias = rev.alias.take();
            for member in std::iter::once(&body).chain(&siblings) {
                self.records -= member.code.capacity();
                for dependency in member.captures().filter(|h| h.index != index) {
                    decrement(&mut self.revisions, dependency, &mut pending);
                }
            }
            if let Some(alias) = alias {
                decrement(&mut self.revisions, alias, &mut pending);
            }
        }
    }
}

/// V is an opaque caller-owned value handle. Its payload has a separate budget.
pub(crate) struct Scalars<V> {
    owner: u32,
    checker: session::Session<Handle>,
    store: Store<V>,
    /// Host-supplied effective standard-library directory, when present.
    library: Option<FhsLibrary>,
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
            library: FhsLibrary::from_env().ok().flatten(),
        }
    }

    pub(crate) fn source(&self, revision: u32) -> Option<&str> {
        self.store.source(revision)
    }

    /// Answer one read-only completion query from the authoritative frontend
    /// directory and effective standard-library lookup. It never prepares,
    /// evaluates, publishes, runs a module initializer or advances an
    /// evaluation revision.
    pub(crate) fn completion(&self, editor: &Session, at: usize) -> CompletionReply {
        let result = self.checker.completion(
            editor.draft(),
            at,
            CompletionLimits::default(),
            self.library.as_ref(),
        );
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
                    let mut siblings = Vec::new();
                    let mut handles = Vec::new();
                    let mut records = store.records;
                    let body = if let glia_frontend::Phrase::Group(group) = view.parsed.root() {
                        if group.len() > MAX_RECORDS - records {
                            return Err(Failure::Limit);
                        }
                        charge(work, group.len())?;
                        siblings
                            .try_reserve_exact(group.len() - 1)
                            .map_err(|_| Error::Allocation)?;
                        handles
                            .try_reserve_exact(group.len() - 1)
                            .map_err(|_| Error::Allocation)?;
                        let mut members = group.definitions();
                        let first = Body::admit(view, store, work, members.next(), 0, records)?;
                        records += first.code.capacity();
                        for (i, def) in members.enumerate() {
                            let member = i + 1;
                            let body = Body::admit(view, store, work, Some(def), member, records)?;
                            let id = body.target.ok_or(Error::InvalidHandle)?;
                            records += body.code.capacity();
                            siblings.push(body);
                            handles.push(Handle {
                                index: store.revisions.len(),
                                member,
                                id,
                            });
                        }
                        first
                    } else {
                        Body::admit(view, store, work, None, 0, records)?
                    };
                    let mut displaced = Vec::new();
                    for ordinal in 0..=siblings.len() {
                        if let Some(id) = view.shadowed(ordinal, work)? {
                            let old = *view.published(id, work)?.ok_or(Error::InvalidHandle)?.value;
                            if old.id != id || store.lookup(old).is_none() {
                                return Err(Error::InvalidHandle.into());
                            }
                            reserve(&mut displaced, work)?;
                            displaced.push(old);
                        }
                    }
                    if !displaced.is_empty() {
                        // Each obsolete group can be released at most once.
                        charge(work, store.records + store.revisions.len())?;
                    }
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
                        siblings,
                        handles,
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
    displaced: Vec<Handle>,
    root: Option<heap::Root>,
    siblings: Vec<Body>,
    handles: Vec<Handle>,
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
                siblings,
                handles,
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
                owners: 1 + siblings.len(),
                alias: None,
                next: None,
                siblings,
            });
            Some(index)
        } else {
            None
        };
        Some(Running {
            body,
            handles,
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
    displaced: Vec<Handle>,
}

impl<V> Provisional<'_, V> {
    fn commit(&mut self, body: Body, value: V, id: BindingId) {
        let Some(index) = self.revision else {
            return;
        };
        debug_assert_eq!(body.target, Some(id));
        let (prior, current) = self.store.revisions.split_at_mut(index);
        let rev = &mut current[0];
        for member in std::iter::once(&body).chain(&rev.siblings) {
            self.store.records += member.code.capacity();
            for dependency in member.captures().filter(|h| h.index != index) {
                prior[dependency.index].owners += 1;
            }
        }
        if let Some(alias) = rev.alias {
            prior[alias.index].owners += 1;
        }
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
    handles: Vec<Handle>,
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
            handles,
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
            .publish_group(
                Handle {
                    index,
                    member: 0,
                    id,
                },
                handles,
            )
            .expect("named target");
        for old in provisional.displaced.drain(..) {
            provisional.store.release(old);
        }
        Ok(published)
    }
}
