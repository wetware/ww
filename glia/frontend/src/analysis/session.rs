//! Check one already parsed submission against a session's published bindings.
//! The caller owns source revisions, runtime storage and the evaluation decision.
//! Keep one session per submission owner. Never recover by replaying input.
mod names;

use super::{
    check, Application, ArithmeticSteps, Binding, BindingKind, CollectionCall, Detail, Fact,
    Failure, MapItems, PairConstruction, ParameterFact, PipeSteps, ShortCircuitSteps, Tables,
};
use crate::source::{
    copy_source_origin, resolve_origin, resolve_snapshot, resolve_source, snapshot_record_matches,
    source_origin_cost, Dependency, EvidenceOrigin, NonModuleKind, NonModuleSource,
    ProjectionError, RegisteredSource, Snapshot, SourceEvidence, SourceOrigin,
    SourceRegistrationError, SourceRegistrationLimits, SourceRegistry,
};
use crate::types::{self, BindingId, Error, Graph, JoinOperand, Judgment, Origin, Planning};
use crate::{Expr, ParsedPhrase, Phrase};
use glia_lex::{lexical_observation, LexicalClass};
use std::ops::Range;

/// Aggregate UTF-8 bytes retained for published names, including shadowed names.
pub const MAX_NAME_BYTES: usize = crate::SOURCE_BYTES;

/// A rejection by a downstream consumer is separate from a checking failure.
#[derive(Debug, PartialEq, Eq)]
pub enum Rejected<E> {
    Check(Failure),
    Admission(E),
}

// Only transaction creation, validation and storage can reach this conversion.
// Source checking attaches its current revision and span separately.
impl<E> From<Error> for Rejected<E> {
    fn from(error: Error) -> Self {
        Self::Check(match error {
            Error::Conflict(proof) => Failure::Conflict(proof),
            Error::InvalidHandle => Failure::InvalidHandle,
            resource => Failure::Resource(resource),
        })
    }
}

struct Entry {
    id: BindingId,
    parent: Option<BindingId>,
    name: String,
    parameters: Option<Vec<ParameterFact>>,
    origin: Option<Origin>,
    evidence: Option<SourceOrigin>,
}

struct SessionSources {
    snapshot: Snapshot,
    dependencies: Vec<Dependency>,
    non_modules: Vec<NonModuleSource>,
    limits: SourceRegistrationLimits,
    retained_bytes: usize,
    next_phrase: u32,
}

fn registry_error(error: SourceRegistrationError) -> Failure {
    match error {
        SourceRegistrationError::AllocationFailed { .. } => Failure::Resource(Error::Allocation),
        SourceRegistrationError::Projection(error) => match *error {
            ProjectionError::AllocationFailed { .. } => Failure::Resource(Error::Allocation),
            ProjectionError::LimitExceeded { .. } | ProjectionError::LengthOverflow { .. } => {
                Failure::Resource(Error::SchemeLimit)
            }
            ProjectionError::Canonical(_) => Failure::InvalidHandle,
        },
        SourceRegistrationError::LimitExceeded { .. }
        | SourceRegistrationError::LengthOverflow { .. } => Failure::Resource(Error::SchemeLimit),
        SourceRegistrationError::InvalidKey { .. }
        | SourceRegistrationError::InvalidUtf8 { .. }
        | SourceRegistrationError::DigestMismatch { .. }
        | SourceRegistrationError::DuplicateSource { .. }
        | SourceRegistrationError::ConflictingSource { .. } => Failure::InvalidHandle,
    }
}

fn snapshot_metadata_bytes(snapshot: &Snapshot) -> usize {
    let identity = snapshot.identity();
    let identity_len = identity
        .root
        .len()
        .saturating_add(identity.descriptor.len())
        .saturating_add(identity.inventory.len())
        .saturating_add(identity.profile.len());
    let mut total = 0usize;
    for module in snapshot.modules() {
        let base = identity_len.saturating_add(module.name().len());
        for file in module.files() {
            total = total.saturating_add(base.saturating_add(file.path().len()));
        }
    }
    total
}

fn build_session_registry(
    snapshot: &Snapshot,
    dependencies: &[Dependency],
    non_modules: &[NonModuleSource],
    limits: SourceRegistrationLimits,
) -> Result<SourceRegistry, Failure> {
    let graph = snapshot
        .resolve(snapshot.profile(), dependencies)
        .map_err(|_| Failure::InvalidHandle)?;
    SourceRegistry::new(&graph, non_modules.iter().cloned(), limits).map_err(registry_error)
}

pub(super) struct History<'a> {
    entries: &'a [Entry],
    slots: &'a [u32],
}

impl History<'_> {
    pub(super) fn head(&self) -> Option<BindingId> {
        self.entries.last().map(|b| b.id)
    }
}

struct Pending {
    entry: Entry,
    position: names::Position,
}

// Same publication order. The checker only needs the lexical entries.
// Both slots are reserved before admission and filled under one exclusive borrow.
struct Directory<V> {
    entries: Vec<Entry>,
    current: Option<names::Index>,
    values: Vec<V>,
    bytes: usize,
}

/// V is the caller's opaque value handle. The caller budgets its payload.
pub struct Session<V> {
    graph: Graph,
    directory: Directory<V>,
    revision: Option<u32>,
    active: bool,
    planning: Planning,
    sources: Option<SessionSources>,
    registry: Option<SourceRegistry>,
}

impl<V> Default for Session<V> {
    fn default() -> Self {
        Self {
            graph: Graph::default(),
            directory: Directory {
                entries: Vec::new(),
                current: None,
                values: Vec::new(),
                bytes: 0,
            },
            revision: None,
            active: false,
            planning: Planning::Guarded,
            sources: None,
            registry: None,
        }
    }
}

/// Explicit bounds for the disposable #1256 completion experiment. These are
/// read-only projection limits; they never charge or advance checking work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletionLimits {
    pub max_candidates: usize,
    pub max_entries: usize,
    pub max_response_bytes: usize,
    pub max_observation_bytes: usize,
    pub max_observation_tokens: usize,
}

impl Default for CompletionLimits {
    fn default() -> Self {
        Self {
            max_candidates: 32,
            max_entries: 128,
            max_response_bytes: 8 * 1024,
            max_observation_bytes: 4096,
            max_observation_tokens: 512,
        }
    }
}

/// One bounded read-only published-name candidate. Values, graph handles and
/// capability data never cross this boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionCandidate {
    pub name: String,
    pub function: bool,
    pub arity: usize,
}

/// A bounded completion answer for one exact draft cursor. `range` is the
/// replacement byte range for the current token; an empty prefix may use
/// `cursor..cursor`. A scan-bound result is truncated, never a definitive miss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub range: Range<usize>,
    pub prefix: String,
    pub candidates: Vec<CompletionCandidate>,
    pub truncated: bool,
    pub scanned: usize,
}

impl Completion {
    fn suppressed(cursor: usize, truncated: bool) -> Self {
        Self {
            range: cursor..cursor,
            prefix: String::new(),
            candidates: Vec::new(),
            truncated,
            scanned: 0,
        }
    }
}

impl<V> Session<V> {
    /// Authoritative read-only candidate discovery for the shell Cell. It
    /// never calls `prepare`, advances a revision, publishes a binding,
    /// replays an initializer or runs inference on the live graph.
    pub fn completion(&self, source: &str, cursor: usize, limits: CompletionLimits) -> Completion {
        // Callers pass a valid cursor. An out-of-range or mid-character
        // position is suppressed at the floored boundary, never returned as
        // a range that would panic on slicing.
        if cursor > source.len() || !source.is_char_boundary(cursor) {
            let safe = source.floor_char_boundary(cursor.min(source.len()));
            return Completion::suppressed(safe, false);
        }
        let observation = lexical_observation(
            source,
            limits.max_observation_bytes,
            limits.max_observation_tokens,
        );
        if observation.truncated {
            return Completion::suppressed(cursor, true);
        }
        let mut range = cursor..cursor;
        let mut prefix = String::new();
        for token in &observation.tokens {
            if token.span.start < cursor && cursor <= token.span.end {
                if token.class != LexicalClass::Identifier {
                    return Completion::suppressed(cursor, false);
                }
                range = token.span.clone();
                prefix = source[token.span.start..cursor].to_owned();
            } else if token.span.start == cursor && cursor < token.span.end {
                return Completion::suppressed(cursor, false);
            }
        }

        let mut candidates: Vec<CompletionCandidate> = Vec::new();
        let mut scanned = 0;
        let mut projected = 0usize;
        let mut truncated = false;
        for entry in self.directory.entries.iter().rev() {
            if scanned == limits.max_entries {
                truncated = true;
                break;
            }
            scanned += 1;
            if !entry.name.starts_with(&prefix)
                || candidates
                    .iter()
                    .any(|candidate: &CompletionCandidate| candidate.name == entry.name)
            {
                continue;
            }
            if candidates.len() == limits.max_candidates {
                truncated = true;
                break;
            }
            // Conservative envelope for the bounded wire shape: 2 name-length
            // bytes, 1 function flag, 2 arity bytes per candidate, plus the
            // shared frame header and headroom. This is exact for one
            // candidate and conservative above, deliberately decoupled from
            // the concrete frame encoding.
            let bytes = entry.name.len() + 20;
            if projected.saturating_add(bytes) > limits.max_response_bytes {
                truncated = true;
                break;
            }
            projected += bytes;
            candidates.push(CompletionCandidate {
                name: entry.name.clone(),
                function: entry.parameters.is_some(),
                arity: entry.parameters.as_ref().map_or(0, Vec::len),
            });
        }
        // Defensive: every break path above already reports truncation, and
        // a completed scan cannot truncate. This keeps a future break from
        // silently claiming a definitive answer.
        if self.directory.entries.len() > scanned {
            truncated = true;
        }
        Completion {
            range,
            prefix,
            candidates,
            truncated,
            scanned,
        }
    }
}

/// Read-only during admission. Local facts expire on return. The caller retains the syntax.
/// Graph membership alone does not establish a published binding.
pub struct Checked<'a, V> {
    pub parsed: &'a ParsedPhrase,
    pub revision: u32,
    pub graph: &'a Graph,
    pub judgment: Judgment,
    pub effect: JoinOperand,
    /// Only a named top-level definition can publish a value.
    pub target: Option<BindingId>,
    tables: &'a Tables,
    directory: &'a Directory<V>,
    registry: Option<&'a SourceRegistry>,
    source_key: u32,
}

impl Tables {
    fn definition(&self) -> Option<&Binding> {
        self.bindings.last().filter(|b| b.top_level)
    }
}

impl<V> Checked<'_, V> {
    pub fn fact(&self, expr: Expr<'_>) -> Option<&Fact> {
        if !self.parsed.owns(expr) {
            return None;
        }
        self.tables.facts[expr.index()].as_ref()
    }

    pub fn pattern(&self, pattern: crate::Pattern<'_>) -> Option<super::PatternFact> {
        self.tables.pattern(&self.parsed.arena, pattern)
    }

    /// Includes a discarded top-level definition even when target is absent.
    pub fn definition(&self) -> Option<&Binding> {
        self.tables.definition()
    }

    pub fn effect(&self, expr: Expr<'_>) -> Option<JoinOperand> {
        self.fact(expr).map(|fact| fact.effect)
    }

    /// Current submission only. Resolve older definitions through published().
    pub fn binding(&self, id: BindingId) -> Option<&Binding> {
        self.tables.binding(id)
    }

    pub fn parameters(&self, id: BindingId) -> Option<&[ParameterFact]> {
        let BindingKind::Function { parameters } = self.binding(id)?.kind else {
            return None;
        };
        Some(&self.tables.parameters[parameters.range()])
    }

    pub fn literal_parameters(&self, expr: Expr<'_>) -> Option<&[ParameterFact]> {
        let Detail::Literal(parameters) = self.fact(expr)?.detail else {
            return None;
        };
        Some(&self.tables.parameters[parameters.range()])
    }

    pub fn stages<'a>(
        &'a self,
        expr: Expr<'a>,
    ) -> Option<impl ExactSizeIterator<Item = (Expr<'a>, &'a Application)> + DoubleEndedIterator>
    {
        self.fact(expr)?;
        self.tables.stages(expr)
    }

    /// Ordered elements followed by the optional spread, without allocation.
    pub fn list<'a>(
        &'a self,
        expr: Expr<'a>,
    ) -> Option<
        impl ExactSizeIterator<Item = crate::analysis::ListItem<'a>> + DoubleEndedIterator + 'a,
    > {
        self.tables.list(expr, self.fact(expr)?, self.graph.joins())
    }

    pub fn arithmetic<'a>(&'a self, expr: Expr<'a>) -> Option<ArithmeticSteps<'a>> {
        self.tables
            .arithmetic(expr, self.fact(expr)?, self.graph.joins())
    }

    pub fn map<'a>(&'a self, expr: Expr<'a>) -> Option<MapItems<'a>> {
        self.tables.map(expr, self.fact(expr)?, self.graph.joins())
    }

    pub fn pipe<'a>(&'a self, expr: Expr<'a>) -> Option<PipeSteps<'a>> {
        self.tables.pipe(expr, self.fact(expr)?)
    }

    pub fn short_circuit<'a>(&'a self, expr: Expr<'a>) -> Option<ShortCircuitSteps<'a>> {
        self.tables
            .short_circuit(expr, self.fact(expr)?, self.graph.joins())
    }

    pub fn collection<'a>(&'a self, expr: Expr<'a>) -> Option<CollectionCall<'a>> {
        if !self.parsed.owns(expr) {
            return None;
        }
        self.tables.collection(expr, self.graph, self.source_key)
    }

    pub fn pair<'a>(&'a self, expr: Expr<'a>) -> Option<PairConstruction<'a>> {
        self.tables.pair(expr, self.fact(expr)?)
    }

    /// Exact registered source for an origin, validating half-open bounds.
    pub fn registered_source(&self, origin: &Origin) -> Option<RegisteredSource<'_>> {
        let registry = self.registry?;
        resolve_source(registry, origin)
    }

    /// Deterministic provenance summary without source bytes or registry tokens.
    pub fn source_origin(&self, origin: &Origin) -> Option<SourceOrigin> {
        let registry = self.registry?;
        resolve_origin(registry, origin)
    }

    /// Exact snapshot evidence for a registered origin.
    pub fn source_evidence(&self, origin: &Origin) -> Option<SourceEvidence<'_>> {
        let registry = self.registry?;
        resolve_snapshot(registry, origin)
    }

    /// Snapshot provenance summary without source bytes or SourceId tokens.
    pub fn evidence_origin(&self, origin: &Origin) -> Option<EvidenceOrigin> {
        let registry = self.registry?;
        match resolve_source(registry, origin)? {
            RegisteredSource::Snapshot(record) => Some(record.origin()),
            RegisteredSource::NonModule(_) => None,
        }
    }

    /// Exact validated non-module source record for an origin.
    pub fn non_module(&self, origin: &Origin) -> Option<&NonModuleSource> {
        let registry = self.registry?;
        match resolve_source(registry, origin)? {
            RegisteredSource::NonModule(source) => Some(source),
            RegisteredSource::Snapshot(_) => None,
        }
    }

    /// Published entries remain sorted by graph slot, with gaps for locals
    /// and failed evaluations. Charge a search bound even on a miss.
    pub fn published(
        &self,
        id: BindingId,
        work: &mut u32,
    ) -> Result<Option<Published<'_, V>>, Error> {
        let entries = &self.directory.entries;
        types::charge(
            work,
            1 + (usize::BITS - entries.len().leading_zeros()) as usize,
        )?;
        let Ok(i) = entries.binary_search_by_key(&id.index, |entry| entry.id.index) else {
            return Ok(None);
        };
        let entry = &entries[i];
        if entry.id != id {
            return Ok(None);
        }
        if let Some(origin) = &entry.origin {
            let Some(expected) = &entry.evidence else {
                return Ok(None);
            };
            let Some(registry) = self.registry else {
                return Ok(None);
            };
            let Some(current) = resolve_source(registry, origin) else {
                return Ok(None);
            };
            let matches = match (current, expected) {
                (RegisteredSource::Snapshot(record), SourceOrigin::Snapshot(evidence)) => {
                    snapshot_record_matches(record, evidence)
                }
                (RegisteredSource::NonModule(source), SourceOrigin::NonModule(evidence)) => {
                    source.kind() == evidence.kind
                        && source.key() == evidence.key
                        && source.digest() == evidence.digest
                        && source.length() == evidence.length
                }
                _ => false,
            };
            if !matches {
                return Ok(None);
            }
            let Ok((_, binding_origin, _)) = self.graph.initializer(entry.id) else {
                return Ok(None);
            };
            if binding_origin != origin {
                return Ok(None);
            }
        }
        Ok(Some(Published {
            name: &entry.name,
            value: &self.directory.values[i],
            parameters: entry.parameters.as_deref(),
            origin: entry.origin.as_ref(),
            evidence: entry.evidence.as_ref(),
        }))
    }
}

/// The graph's initializer retains the declaration origin and immediate alias.
pub struct Published<'a, V> {
    pub name: &'a str,
    pub value: &'a V,
    pub parameters: Option<&'a [ParameterFact]>,
    pub origin: Option<&'a Origin>,
    pub evidence: Option<&'a SourceOrigin>,
}

impl<V> Directory<V> {
    fn history(&self) -> History<'_> {
        History {
            entries: &self.entries,
            slots: self.current.as_ref().map_or(&[], names::Index::slots),
        }
    }

    fn reserve(
        &mut self,
        work: &mut u32,
        name: &str,
        binding: &Binding,
        tables: &Tables,
        provenance: Option<(Origin, SourceOrigin)>,
    ) -> Result<Pending, Error> {
        let parameters = match binding.kind {
            BindingKind::Function { parameters } => Some(&tables.parameters[parameters.range()]),
            _ => None,
        };
        let provenance_cost = provenance
            .as_ref()
            .map_or(0, |(_, evidence)| source_origin_cost(evidence));
        types::charge(
            work,
            1 + name.len() + parameters.map_or(0, <[_]>::len) + provenance_cost,
        )?;
        if name.len() > MAX_NAME_BYTES - self.bytes {
            return Err(Error::SchemeLimit);
        }
        let position = self.history().plan(name, work)?;
        self.entries.try_reserve(1).map_err(|_| Error::Allocation)?;
        self.values.try_reserve(1).map_err(|_| Error::Allocation)?;
        let mut owned = String::new();
        owned
            .try_reserve_exact(name.len())
            .map_err(|_| Error::Allocation)?;
        owned.push_str(name);
        let parameters = if let Some(params) = parameters {
            let mut retained = Vec::new();
            retained
                .try_reserve_exact(params.len())
                .map_err(|_| Error::Allocation)?;
            retained.extend_from_slice(params);
            Some(retained)
        } else {
            None
        };
        let (origin, evidence) = match provenance {
            Some((origin, evidence)) => {
                let evidence = copy_source_origin(&evidence)?;
                (Some(origin), Some(evidence))
            }
            None => (None, None),
        };
        let entry = Entry {
            id: binding.id,
            parent: binding.parent,
            name: owned,
            parameters,
            origin,
            evidence,
        };
        Ok(Pending { entry, position })
    }
}

// A forgotten public guard must never expose tentative refinements.
// Normal drop releases the session after the transaction has rolled back.
struct Active<'a>(&'a mut bool);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        *self.0 = false;
    }
}

#[must_use = "drop to cancel before evaluation"]
pub struct Prepared<'a, V, A> {
    tx: types::Prepared<'a, A>,
    evaluation: Evaluation<'a, V>,
}

impl<'a, V, A> Prepared<'a, V, A> {
    /// Recheck the active ticket and cancellation immediately before start.
    pub fn begin_evaluation(self) -> (A, Evaluation<'a, V>) {
        (self.tx.begin_evaluation(), self.evaluation)
    }
}

/// Drop on interruption, evaluation failure or an expression result.
/// Already committed refinements remain in the graph.
pub struct Evaluation<'a, V> {
    directory: &'a mut Directory<V>,
    pending: Option<Pending>,
    _active: Active<'a>,
}

impl<V> Evaluation<'_, V> {
    pub fn target(&self) -> Option<BindingId> {
        self.pending.as_ref().map(|b| b.entry.id)
    }

    /// Publish once after successful evaluation. Return the value unchanged
    /// for an expression or discard. No allocation or user callback intervenes.
    pub fn publish(self, value: V) -> Result<BindingId, V> {
        let Some(Pending { entry, position }) = self.pending else {
            return Err(value);
        };
        let id = entry.id;
        names::Index::publish(
            &mut self.directory.current,
            position,
            self.directory.entries.len(),
        );
        self.directory.bytes += entry.name.len();
        self.directory.entries.push(entry);
        self.directory.values.push(value);
        Ok(id)
    }
}

impl<V> Session<V> {
    /// Current retained registry for exact registered source lookup.
    pub fn registry(&self) -> Option<&SourceRegistry> {
        self.registry.as_ref()
    }

    /// Exact registered source for an origin, including rejected phrases.
    pub fn registered_source(&self, origin: &Origin) -> Option<RegisteredSource<'_>> {
        let registry = self.registry.as_ref()?;
        resolve_source(registry, origin)
    }

    /// Deterministic provenance summary without source bytes or registry tokens.
    pub fn source_origin(&self, origin: &Origin) -> Option<SourceOrigin> {
        let registry = self.registry.as_ref()?;
        resolve_origin(registry, origin)
    }

    /// Exact snapshot evidence for a registered origin, including rejected phrases.
    pub fn source_evidence(&self, origin: &Origin) -> Option<SourceEvidence<'_>> {
        let registry = self.registry.as_ref()?;
        resolve_snapshot(registry, origin)
    }

    /// Snapshot provenance summary without source bytes or SourceId tokens.
    pub fn evidence_origin(&self, origin: &Origin) -> Option<EvidenceOrigin> {
        let registry = self.registry.as_ref()?;
        match resolve_source(registry, origin)? {
            RegisteredSource::Snapshot(record) => Some(record.origin()),
            RegisteredSource::NonModule(_) => None,
        }
    }

    /// Create a session that retains an owned immutable snapshot and module
    /// graph dependency edges for all future phrases. Ordinary software
    /// upgrades do not mutate this retained evidence; a new snapshot uses a
    /// separate session.
    pub fn with_snapshot(
        snapshot: &Snapshot,
        dependencies: &[Dependency],
        limits: SourceRegistrationLimits,
    ) -> Result<Self, Failure> {
        Self::with_snapshot_and_planning(snapshot, dependencies, limits, Planning::Guarded)
    }

    pub fn with_snapshot_and_planning(
        snapshot: &Snapshot,
        dependencies: &[Dependency],
        limits: SourceRegistrationLimits,
        planning: Planning,
    ) -> Result<Self, Failure> {
        let snapshot = snapshot.clone();
        let mut owned_dependencies = Vec::new();
        owned_dependencies
            .try_reserve_exact(dependencies.len())
            .map_err(|_| Failure::Resource(Error::Allocation))?;
        owned_dependencies.extend_from_slice(dependencies);
        let non_modules = Vec::new();
        let registry =
            build_session_registry(&snapshot, &owned_dependencies, &non_modules, limits)?;
        let retained_bytes = snapshot_metadata_bytes(&snapshot);
        Ok(Self {
            planning,
            registry: Some(registry),
            sources: Some(SessionSources {
                snapshot,
                dependencies: owned_dependencies,
                non_modules,
                limits,
                retained_bytes,
                next_phrase: 0,
            }),
            ..Self::default()
        })
    }

    /// Parse and check one registered shell phrase against retained evidence.
    /// Every phrase receives a fresh deterministic source slot; old bindings
    /// remain valid only while their exact evidence is retained in the session.
    #[allow(
        clippy::result_large_err,
        reason = "report allocation failure and owned conflict evidence without boxing either error"
    )]
    pub fn prepare_source<'a, A, E>(
        &'a mut self,
        source: &str,
        revision: u32,
        work: &'a mut u32,
        admit: impl FnOnce(&Checked<'_, V>, &mut u32) -> Result<A, E>,
    ) -> Result<Prepared<'a, V, A>, Rejected<E>> {
        if self.sources.is_none()
            || self.active
            || self.revision.is_some_and(|last| revision <= last)
        {
            return Err(Rejected::Check(Failure::InvalidHandle));
        }
        let (slot, registry) = {
            let sources = self
                .sources
                .as_mut()
                .expect("checked registered source state");
            let phrase = sources.next_phrase;
            let next = phrase
                .checked_add(1)
                .ok_or(Rejected::Check(Failure::Resource(Error::SchemeLimit)))?;
            let cost = source
                .len()
                .saturating_add(sources.retained_bytes)
                .saturating_add(64)
                .max(1);
            types::charge(work, cost).map_err(|error| Rejected::Check(Failure::Resource(error)))?;
            let mut key = String::new();
            key.try_reserve_exact(16)
                .map_err(|_| Rejected::Check(Failure::Resource(Error::Allocation)))?;
            key.push_str("shell/");
            let mut digits = [b'0'; 10];
            let mut number = phrase;
            for slot in digits.iter_mut().rev() {
                *slot = b'0' + (number % 10) as u8;
                number /= 10;
            }
            key.push_str(std::str::from_utf8(&digits).expect("ASCII digits"));
            let source_record = NonModuleSource::new(
                NonModuleKind::Entry,
                key.clone(),
                source.as_bytes().to_vec(),
            )
            .map_err(|error| Rejected::Check(registry_error(error)))?;
            let mut candidate = Vec::new();
            candidate
                .try_reserve_exact(sources.non_modules.len() + 1)
                .map_err(|_| Rejected::Check(Failure::Resource(Error::Allocation)))?;
            for retained in &sources.non_modules {
                candidate.push(retained.clone());
            }
            candidate.push(source_record.clone());
            let registry = build_session_registry(
                &sources.snapshot,
                &sources.dependencies,
                &candidate,
                sources.limits,
            )
            .map_err(Rejected::Check)?;
            let slot = registry
                .iter()
                .find_map(|(id, registered)| match registered {
                    RegisteredSource::NonModule(non_module)
                        if non_module.kind() == NonModuleKind::Entry && non_module.key() == key =>
                    {
                        Some(id.get())
                    }
                    _ => None,
                })
                .ok_or(Rejected::Check(Failure::InvalidHandle))?;
            let metadata = key.len().saturating_add(source.len());
            let retained_bytes = sources
                .retained_bytes
                .checked_add(metadata)
                .ok_or(Rejected::Check(Failure::Resource(Error::SchemeLimit)))?;
            sources
                .non_modules
                .try_reserve(1)
                .map_err(|_| Rejected::Check(Failure::Resource(Error::Allocation)))?;
            sources.non_modules.push(source_record);
            sources.retained_bytes = retained_bytes;
            sources.next_phrase = next;
            (slot, registry)
        };
        self.registry = Some(registry);
        self.revision = Some(revision);
        let parsed = crate::parse_phrase(source).map_err(|diagnostic| {
            Rejected::Check(Failure::Parse {
                revision: slot,
                diagnostic,
            })
        })?;
        let mut tx = self.graph.begin_with_planning(work, self.planning)?;
        let mut span = 0..0;
        let tables = check::phrase_at(
            &mut tx,
            &parsed,
            slot,
            revision,
            &mut span,
            self.directory.history(),
        )
        .map_err(|problem| Rejected::Check(problem.at(Origin { source: slot, span })))?;
        let registry = self.registry.as_ref();
        let directory = &mut self.directory;
        let mut pending = None;
        let tx = tx.prepare(|graph, work| {
            let (judgment, effect) = match parsed.root() {
                Phrase::Expression(expr) => {
                    let fact = tables.facts[expr.index()].ok_or(Error::InvalidHandle)?;
                    (fact.judgment, fact.effect)
                }
                Phrase::Definition(def) => {
                    let binding = tables.definition().ok_or(Error::InvalidHandle)?;
                    if let Some(name) = &def.binder.value {
                        let (_, origin, _) = graph.initializer(binding.id)?;
                        if origin.source != slot {
                            return Err(Rejected::Check(Failure::InvalidHandle));
                        }
                        let origin = origin.clone();
                        let registry = registry.ok_or(Error::InvalidHandle)?;
                        let evidence =
                            resolve_origin(registry, &origin).ok_or(Error::InvalidHandle)?;
                        let evidence = copy_source_origin(&evidence)?;
                        pending = Some(directory.reserve(
                            work,
                            name,
                            binding,
                            &tables,
                            Some((origin, evidence)),
                        )?);
                    }
                    let judgment = graph.initializer(binding.id)?.0;
                    let effect = match binding.kind {
                        BindingKind::Value => {
                            tables.facts[def.body.index()]
                                .ok_or(Error::InvalidHandle)?
                                .effect
                        }
                        _ => judgment.evaluation.into(),
                    };
                    (judgment, effect)
                }
            };
            let view = Checked {
                parsed: &parsed,
                revision,
                graph,
                judgment,
                effect,
                target: pending.as_ref().map(|b| b.entry.id),
                tables: &tables,
                directory,
                registry,
                source_key: slot,
            };
            admit(&view, work).map_err(Rejected::Admission)
        })?;
        self.active = true;
        Ok(Prepared {
            tx,
            evaluation: Evaluation {
                directory: &mut self.directory,
                pending,
                _active: Active(&mut self.active),
            },
        })
    }

    /// Supply the parsed owner and a fresh increasing revision, even on retry.
    /// Admission must reserve its own resources and return owned output or error.
    /// The remaining work allowance is shared across checking and admission.
    #[allow(
        clippy::result_large_err,
        reason = "report allocation failure and owned conflict evidence without boxing either error"
    )]
    pub fn prepare<'a, A, E>(
        &'a mut self,
        parsed: &ParsedPhrase,
        revision: u32,
        work: &'a mut u32,
        admit: impl FnOnce(&Checked<'_, V>, &mut u32) -> Result<A, E>,
    ) -> Result<Prepared<'a, V, A>, Rejected<E>> {
        if self.sources.is_some()
            || self.active
            || self.revision.is_some_and(|last| revision <= last)
        {
            return Err(Rejected::Check(Failure::InvalidHandle));
        }
        self.revision = Some(revision);
        let mut tx = self.graph.begin_with_planning(work, self.planning)?;
        let mut span = 0..0;
        let tables = check::phrase(
            &mut tx,
            parsed,
            revision,
            &mut span,
            self.directory.history(),
        )
        .map_err(|problem| {
            Rejected::Check(problem.at(Origin {
                source: revision,
                span,
            }))
        })?;
        let mut pending = None;
        let tx = tx.prepare(|graph, work| {
            let (judgment, effect) = match parsed.root() {
                Phrase::Expression(expr) => {
                    let fact = tables.facts[expr.index()].ok_or(Error::InvalidHandle)?;
                    (fact.judgment, fact.effect)
                }
                Phrase::Definition(def) => {
                    let binding = tables.definition().ok_or(Error::InvalidHandle)?;
                    if let Some(name) = &def.binder.value {
                        pending = Some(self.directory.reserve(work, name, binding, &tables, None)?);
                    }
                    let judgment = graph.initializer(binding.id)?.0;
                    let effect = match binding.kind {
                        BindingKind::Value => {
                            tables.facts[def.body.index()]
                                .ok_or(Error::InvalidHandle)?
                                .effect
                        }
                        _ => judgment.evaluation.into(),
                    };
                    (judgment, effect)
                }
            };
            let view = Checked {
                parsed,
                revision,
                graph,
                judgment,
                effect,
                target: pending.as_ref().map(|b| b.entry.id),
                tables: &tables,
                directory: &self.directory,
                registry: None,
                source_key: revision,
            };
            admit(&view, work).map_err(Rejected::Admission)
        })?;
        self.active = true;
        Ok(Prepared {
            tx,
            evaluation: Evaluation {
                directory: &mut self.directory,
                pending,
                _active: Active(&mut self.active),
            },
        })
    }
}

#[cfg(test)]
mod tests;
