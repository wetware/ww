//! One persistent checker and one store per editor. Only the checker owns
//! the graph. Started revisions retain source even when no name is published.
#![allow(
    clippy::result_large_err,
    reason = "preserve the frontend's owned errors without allocating on rejection"
)]

mod body;
mod display;
mod evaluate;
mod shell;
pub use shell::{EvalError, Report, Scalar, Shell};
#[cfg(test)]
mod tests;

use super::{Session, State, Submission, Ticket};
#[cfg(completion_experimental)]
use crate::transport::{Candidate, CompletionReply};
use body::Body;
#[cfg(completion_experimental)]
use glia_frontend::analysis::session::CompletionLimits;
use glia_frontend::analysis::session::{self, Rejected};
use glia_frontend::types::{BindingId, Error, Origin};
use glia_frontend::SOURCE_BYTES;

// Independent limits for a long session. The source cap includes shadows
// and failed starts. Retained code is charged by capacity, not just length.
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
        Some(&self.revisions[index].source)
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

    /// Disposable #1256 experiment: answer one read-only query from the
    /// authoritative frontend directory. It never prepares, evaluates,
    /// publishes or advances a revision. Gated so default guests link no
    /// completion discovery at all.
    #[cfg(completion_experimental)]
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
                    Ok((source, body))
                })?;
        Ok(Prepared {
            checked,
            store,
            input,
        })
    }
}

/// Admission output stays sealed inside the frontend transaction. The caller
/// can still service control input while this exclusive guard exists.
#[must_use]
pub(crate) struct Prepared<'a, V> {
    checked: session::Prepared<'a, Handle, (String, Body)>,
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
        let ((source, body), evaluation) = self.checked.begin_evaluation();
        let store = self.store;
        store.bytes += source.len();
        store.revisions.push(Revision {
            ticket,
            source,
            binding: None,
        });
        Some(Running {
            body,
            store,
            evaluation,
        })
    }
}

/// Drop on expression completion, failure or interruption. Only a successful
/// named initializer transfers its checked body and value into the store.
#[must_use]
pub(crate) struct Running<'a, V> {
    body: Body,
    store: &'a mut Store<V>,
    evaluation: session::Evaluation<'a, Handle>,
}

impl<V> Running<'_, V> {
    /// Call only with a successful value. If cancellation won the race,
    /// return the unpublished value to its owner for disposal.
    pub(crate) fn publish(self, editor: &Session, value: V) -> Result<BindingId, V> {
        let Some(id) = self.evaluation.target() else {
            return Err(value);
        };
        let index = self.store.revisions.len() - 1;
        if editor.state() != State::Pending(self.store.revisions[index].ticket) {
            return Err(value);
        }
        debug_assert_eq!(self.body.target, Some(id));
        // No allocation, callback or suspension between these two writes.
        self.store.records += self.body.code.capacity();
        self.store.revisions[index].binding = Some((self.body, value));
        Ok(self
            .evaluation
            .publish(Handle { index, id })
            .expect("named target"))
    }
}
