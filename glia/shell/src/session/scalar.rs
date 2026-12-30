//! One persistent checker and one store per editor. Only the checker owns
//! the graph. The store retains source for live published definitions; an
//! expression or failed evaluation releases its source when the submission ends.
#![allow(
    clippy::result_large_err,
    reason = "preserve the frontend's owned errors without allocating on rejection"
)]

mod display;
mod evaluate;
mod heap;
mod modules;
mod plan;
mod shell;
mod types;
pub use shell::{EvalError, ModuleErrorKind, Report, Scalar, Shell};
#[cfg(test)]
mod tests;

use super::{Session, State, Submission, Ticket};
use crate::transport::{Candidate, CompletionReply};
use glia_frontend::analysis::session::CompletionLimits;
use glia_frontend::analysis::session::{self, Rejected};
use glia_frontend::lookup::library_sources;
use glia_frontend::phrase::descriptors;
use glia_frontend::source::{
    resolve_phrase, FhsLibrary, ParseOrigin, ResolveError, SourceError, SourceTable,
};
use glia_frontend::types::{BindingId, Error, Origin, Shape};
use glia_frontend::SOURCE_BYTES;
use plan::Admitted;

// Bound checker history separately from live source and payloads. Retained plans
// are charged by executable operation count and cumulative retained bytes.
const MAX_STARTS: usize = 4096;
const MAX_RECORDS: usize = 8192;
const MAX_RETAINED_BYTES: usize = 8 << 20;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Unsupported(Origin),
    Limit,
    Graph(Error),
    Module(String),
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

fn source_failure(error: SourceError) -> Failure {
    match error {
        SourceError::AllocationFailed { .. } => Error::Allocation.into(),
        _ => Failure::Limit,
    }
}

fn resolve_failure(error: ResolveError<String>) -> Failure {
    match error {
        ResolveError::Source(error) => source_failure(error),
        ResolveError::Parse { origin, diagnostic } => {
            let place = match origin {
                ParseOrigin::Source(slot) => format!("source slot {slot}"),
                ParseOrigin::Module { name, path } => format!("module {name} ({path})"),
            };
            Failure::Module(format!("{place}: {diagnostic}"))
        }
        ResolveError::Provider(message) => Failure::Module(message),
        other => Failure::Module(other.to_string()),
    }
}

/// The directory stores a locator, never a copy of the value. User handles
/// retain the full binding identity; module handles name immutable generation
/// entries that remain live for the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handle {
    User {
        index: usize,
        member: usize,
        id: BindingId,
    },
    Module {
        index: usize,
    },
}

struct Binding<V> {
    plan: Admitted,
    value: V,
}

struct Revision<V> {
    ticket: Ticket,
    source: String,
    binding: Option<Binding<V>>,
    // One owner per visible member, plus incoming edges from other
    // revisions. Recursive peers share this owner without counting cycles.
    owners: usize,
    alias: Option<Handle>,
    // Intrusive work list for allocation-free, nonrecursive destruction.
    next: Option<usize>,
}

struct Store<V> {
    revisions: Vec<Revision<V>>,
    bytes: usize,
    records: usize,
    retained: usize,
    modules: modules::ModuleCache,
    types: types::TypeRegistry,
    descriptors: descriptors::Registry,
}

impl<V> Store<V> {
    fn plan(&self, index: usize) -> Option<&Admitted> {
        self.revisions.get(index)?.binding.as_ref().map(|b| &b.plan)
    }

    // Only the first member carries the evaluated value. Other group members
    // are delayed functions represented by their exact handle.
    fn lookup(&self, handle: Handle) -> Option<(&Admitted, Option<&V>)> {
        let Handle::User { index, member, id } = handle else {
            return None;
        };
        let revision = self.revisions.get(index)?;
        let Binding { plan, value } = revision.binding.as_ref()?;
        if plan.expected_id(member)? != id {
            return None;
        }
        let value = (member == 0).then_some(value);
        Some((plan, value))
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
            let Handle::User { index, member, id } = h else {
                return;
            };
            let rev = &mut revisions[index];
            debug_assert_eq!(
                rev.binding
                    .as_ref()
                    .and_then(|binding| binding.plan.expected_id(member)),
                Some(id)
            );
            rev.owners -= 1;
            if rev.owners == 0 {
                rev.next = pending.replace(index);
            }
        };
        decrement(&mut self.revisions, displaced, &mut pending);
        while let Some(index) = pending {
            let rev = &mut self.revisions[index];
            pending = rev.next.take();
            let Binding { plan, value } = rev.binding.take().expect("live dependency");
            self.bytes -= rev.source.len();
            rev.source = String::new();
            let alias = rev.alias.take();
            self.records -= plan.records;
            self.retained -= plan.retained;
            if plan.delayed() {
                for resolved in &plan.refs {
                    if let plan::Resolved::Prior(
                        handle @ Handle::User {
                            index: dependency, ..
                        },
                    ) = *resolved
                    {
                        if dependency != index {
                            decrement(&mut self.revisions, handle, &mut pending);
                        }
                    }
                }
            }
            if let Some(alias) = alias {
                decrement(&mut self.revisions, alias, &mut pending);
            }
            drop(value);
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
    /// Module source table retained only while reporting a module check error.
    module_sources: Option<SourceTable>,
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
                retained: 0,
                modules: modules::ModuleCache::default(),
                types: types::TypeRegistry::new(),
                descriptors: descriptors::Registry::default(),
            },
            library: FhsLibrary::from_env().ok().flatten(),
            module_sources: None,
        }
    }

    pub(crate) fn source(&self, revision: u32) -> Option<&str> {
        self.store.source(revision)
    }

    pub(crate) fn diagnostic_source(&self, revision: u32) -> Option<&str> {
        self.module_sources
            .as_ref()
            .and_then(|sources| sources.text(revision))
            .or_else(|| self.store.source(revision))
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
        self.module_sources = None;
        let library = self.library.clone();
        let store = &mut self.store;
        let checked = if let Some(library) = library {
            let (mut sources, prelude) =
                library_sources().map_err(|error| Rejected::Admission(source_failure(error)))?;
            let resolved = resolve_phrase(&mut sources, input.parsed(), |name, limit| {
                library.load_within(name, limit)
            })
            .map_err(|error| Rejected::Admission(resolve_failure(error)))?;
            let config = prelude.config(ticket.revision());
            let contracts = prelude.contracts();
            let prepared = self.checker.prepare_with_imports(
                &sources,
                &resolved,
                config,
                contracts,
                work,
                |view, work| admit(view, store, input, work),
            );
            match prepared {
                Ok(checked) => checked,
                Err(session::ImportRejected::Submission(rejected)) => return Err(rejected),
                Err(session::ImportRejected::Module(failure)) => {
                    self.module_sources = Some(sources);
                    return Err(Rejected::Check(failure));
                }
            }
        } else {
            self.checker
                .prepare(input.parsed(), ticket.revision(), work, |view, work| {
                    admit(view, store, input, work)
                })?
        };
        Ok(Prepared {
            checked,
            store,
            input,
        })
    }
}

fn admit<V>(
    view: &session::Checked<'_, Handle>,
    store: &mut Store<V>,
    input: &Submission,
    work: &mut u32,
) -> Result<Admission, Failure> {
    if matches!(view.parsed.root(), glia_frontend::Phrase::Types(_)) {
        let catalog = types::Catalog::new(view, work)?;
        let mut next_types = store.types.begin(work)?;
        next_types.remember(&catalog, work)?;
        if store
            .retained
            .saturating_add(store.descriptors.retained_bytes())
            .saturating_add(store.types.retained_bytes())
            .saturating_add(next_types.retained_bytes())
            > MAX_RETAINED_BYTES
        {
            return Err(Failure::Limit);
        }
        return Ok(Admission::Types { next_types });
    }
    let text = input.source();
    if store.revisions.len() >= MAX_STARTS || text.len() > SOURCE_BYTES - store.bytes {
        return Err(Failure::Limit);
    }
    reserve(&mut store.revisions, work)?;
    charge(work, text.len())?;
    let mut source = String::new();
    source
        .try_reserve_exact(text.len())
        .map_err(|_| Error::Allocation)?;
    source.push_str(text);
    let mut handles = Vec::new();
    let plan::PlanAdmission {
        admitted,
        modules,
        next_descriptors,
        next_types,
    } = plan::admit(view, store, work)?;
    let retained = view.target.is_some();
    if retained && admitted.first_target() != view.target {
        return Err(Error::InvalidHandle.into());
    }
    let user_records = if retained { admitted.records } else { 0 };
    let added_records = user_records.saturating_add(modules.records);
    if added_records > MAX_RECORDS.saturating_sub(store.records) {
        return Err(Failure::Limit);
    }
    let user_retained = if retained { admitted.retained } else { 0 };
    let added_retained = user_retained.saturating_add(modules.retained);
    if added_retained > MAX_RETAINED_BYTES.saturating_sub(store.retained) {
        return Err(Failure::Limit);
    }
    let mut displaced = Vec::new();
    for ordinal in 0..admitted.members().len().max(1) {
        if let Some(id) = view.shadowed(ordinal, work)? {
            let old = *view.published(id, work)?.ok_or(Error::InvalidHandle)?.value;
            let Handle::User { id: old_id, .. } = old else {
                return Err(Error::InvalidHandle.into());
            };
            if old_id != id || store.lookup(old).is_none() {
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
    let root = if retained && view.graph.resolve(admitted.plan.judgment().ty, work)?.1 == Shape::I32
    {
        Some(heap::Root::reserve().ok_or(Failure::Limit)?)
    } else {
        None
    };
    let siblings = admitted.members().len().saturating_sub(1);
    if siblings > 0 {
        charge(work, admitted.members().len())?;
        handles
            .try_reserve_exact(siblings)
            .map_err(|_| Error::Allocation)?;
        for (member, entry) in admitted.members().iter().enumerate().skip(1) {
            handles.push(Handle::User {
                index: store.revisions.len(),
                member,
                id: entry.declaration.binding,
            });
        }
    }
    Ok(Admission::Value {
        source,
        plan: admitted,
        modules,
        displaced,
        root,
        handles,
        next_descriptors,
        next_types,
    })
}

#[allow(
    clippy::large_enum_variant,
    reason = "avoid allocating the admission guard during fallible preparation"
)]
enum Admission {
    Value {
        source: String,
        plan: Admitted,
        modules: modules::ModuleAdmission,
        displaced: Vec<Handle>,
        root: Option<heap::Root>,
        handles: Vec<Handle>,
        next_descriptors: descriptors::Registry,
        next_types: types::TypeRegistry,
    },
    Types {
        next_types: types::TypeRegistry,
    },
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
    pub(crate) fn publish_types(self, editor: &Session) -> Option<bool> {
        let ticket = self.input.ticket();
        if editor.state() != State::Pending(ticket) {
            return None;
        }
        let (admission, evaluation) = self.checked.begin_evaluation();
        match admission {
            Admission::Types { next_types } => {
                let published = evaluation.publish_types();
                if published {
                    self.store.types = next_types;
                }
                Some(published)
            }
            Admission::Value { .. } => None,
        }
    }

    pub(crate) fn begin_evaluation(self, editor: &Session) -> Option<Running<'a, V>> {
        let ticket = self.input.ticket();
        if editor.state() != State::Pending(ticket) {
            return None;
        }
        // Infallible from here. Commit shared refinements and diagnostic
        // source together. Dropping Running cannot undo either of them.
        let (admission, evaluation) = self.checked.begin_evaluation();
        let Admission::Value {
            source,
            plan,
            modules,
            displaced,
            root,
            handles,
            next_descriptors,
            next_types,
        } = admission
        else {
            return None;
        };
        let store = self.store;
        store.descriptors = next_descriptors;
        store.types = next_types;
        let modules::ModuleAdmission {
            pending,
            initializers,
            roots,
            records,
            retained,
        } = modules;
        store.modules.commit(pending);
        store.records += records;
        store.retained += retained;
        let target = evaluation.target();
        let revision = if let Some(target) = target {
            debug_assert_eq!(plan.first_target(), Some(target));
            let index = store.revisions.len();
            store.bytes += source.len();
            store.revisions.push(Revision {
                ticket,
                source,
                binding: None,
                owners: plan.target_count(),
                alias: None,
                next: None,
            });
            Some(index)
        } else {
            None
        };
        Some(Running {
            plan,
            handles,
            module_initializers: initializers,
            module_roots: roots,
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
    fn commit(&mut self, plan: Admitted, value: V, id: BindingId) {
        let Some(index) = self.revision else {
            return;
        };
        debug_assert_eq!(plan.first_target(), Some(id));
        let records = plan.records;
        let retained = plan.retained;
        let delayed = plan.delayed();
        let alias = self.store.revisions[index].alias;
        self.store.records += records;
        self.store.retained += retained;
        let (prior, current) = self.store.revisions.split_at_mut(index);
        if delayed {
            for resolved in &plan.refs {
                if let plan::Resolved::Prior(Handle::User {
                    index: dependency, ..
                }) = *resolved
                {
                    if dependency != index {
                        prior[dependency].owners += 1;
                    }
                }
            }
        }
        if let Some(Handle::User {
            index: alias_index, ..
        }) = alias
        {
            prior[alias_index].owners += 1;
        }
        current[0].binding = Some(Binding { plan, value });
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
    plan: Admitted,
    root: Option<heap::Root>,
    handles: Vec<Handle>,
    module_initializers: Vec<usize>,
    module_roots: Vec<Option<heap::Root>>,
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
            plan,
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
        provisional.commit(plan, value, id);
        let published = evaluation
            .publish_group(
                Handle::User {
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
