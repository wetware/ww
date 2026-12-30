//! Check one already parsed submission against a session's published bindings.
//! The caller owns source revisions, runtime storage and the evaluation decision.
//! Keep one session per submission owner. Never recover by replaying input.
mod imports;
mod names;

use super::ordinary::Registered;
use super::{
    check, modules, Analysis, Application, ArithmeticSteps, Binding, BindingKind, CollectionCall,
    Detail, ExportKind, Fact, Failure, MapItems, ModuleAnalysisConfig, OperationDeclaration,
    PairConstruction, ParameterFact, PipeSteps, ResolvedImport, ShortCircuitSteps, Tables,
};
use crate::lookup::{ModuleLookupError, VisibleExport};
use crate::source::{FhsLibrary, ResolveError, ResolvedPhrase, SourceTable};
use crate::types::{self, BindingId, Error, Graph, JoinOperand, Judgment, Origin, Planning};
use crate::{Expr, ParsedPhrase, Phrase};
use glia_lex::{lexical_observation, LexicalClass, LexicalToken};
use std::ops::Range;

/// Aggregate bytes for published names and retained type declaration spans.
pub const MAX_NAME_BYTES: usize = crate::SOURCE_BYTES;
/// Bounded checking work for one read-only module export completion query.
const MODULE_LOOKUP_WORK: u32 = 1 << 20;

/// A rejection by a downstream consumer is separate from a checking failure.
#[derive(Debug, PartialEq, Eq)]
pub enum Rejected<E> {
    Check(Failure),
    Admission(E),
}

/// Module diagnostics refer to the supplied source table. Submission
/// diagnostics refer to session revisions, including copied scheme evidence.
#[derive(Debug, PartialEq, Eq)]
pub enum ImportRejected<E> {
    Module(Failure),
    Submission(Rejected<E>),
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
    // The target of this immediate alias is a checked import scheme. Unlike
    // an ordinary alias target it never enters the published directory.
    import_alias: bool,
    id: BindingId,
    parent: Option<BindingId>,
    name: String,
    parameters: Option<Vec<ParameterFact>>,
}

pub(super) struct History<'a> {
    pub(super) ordinary: &'a [Registered],
    pub(super) types: &'a [Vec<types::TypeDeclaration>],
    pub(super) imported: &'a [super::Families],
    entries: &'a [Entry],
    slots: &'a [u32],
    planned: &'a [Pending],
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
    ordinary: Vec<Registered>,
    sources: imports::Sources,
    some_shadowed: bool,
    imported: Vec<super::Families>,
    types: Vec<Vec<types::TypeDeclaration>>,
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
}

impl<V> Default for Session<V> {
    fn default() -> Self {
        Self {
            graph: Graph::default(),
            directory: Directory {
                ordinary: Vec::new(),
                sources: imports::Sources::default(),
                some_shadowed: false,
                imported: Vec::new(),
                types: Vec::new(),
                entries: Vec::new(),
                current: None,
                values: Vec::new(),
                bytes: 0,
            },
            revision: None,
            active: false,
            planning: Planning::Guarded,
        }
    }
}

/// Explicit bounds for read-only completion projection: candidate count,
/// response size, and the lexical observation window. They never charge or
/// advance checking work. Every visible definition is eligible regardless
/// of age.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletionLimits {
    pub max_candidates: usize,
    pub max_response_bytes: usize,
    pub max_observation_bytes: usize,
    pub max_observation_tokens: usize,
}

impl Default for CompletionLimits {
    fn default() -> Self {
        Self {
            max_candidates: 32,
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
/// `cursor..cursor`. A truncated answer may omit matches: it is neither a
/// definitive miss nor a unique match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub range: Range<usize>,
    pub prefix: String,
    pub candidates: Vec<CompletionCandidate>,
    pub truncated: bool,
}

impl Completion {
    fn suppressed(cursor: usize, truncated: bool) -> Self {
        Self {
            range: cursor..cursor,
            prefix: String::new(),
            candidates: Vec::new(),
            truncated,
        }
    }
}

enum CompletionTarget<'a> {
    Unqualified,
    Module,
    Exports(&'a str),
}

struct CompletionContext<'a> {
    range: Range<usize>,
    prefix: String,
    target: CompletionTarget<'a>,
}

struct CandidateEntry<'a> {
    name: &'a str,
    function: bool,
    arity: usize,
}

fn is_separator(token: &LexicalToken, source: &str) -> bool {
    token.class == LexicalClass::Operator && &source[token.span.clone()] == "::"
}

fn completion_context<'a>(
    source: &'a str,
    cursor: usize,
    limits: CompletionLimits,
) -> Result<CompletionContext<'a>, Completion> {
    // Callers pass a valid cursor. An out-of-range or mid-character
    // position is suppressed at the floored boundary, never returned as
    // a range that would panic on slicing.
    if cursor > source.len() || !source.is_char_boundary(cursor) {
        let safe = source.floor_char_boundary(cursor.min(source.len()));
        return Err(Completion::suppressed(safe, false));
    }
    let observation = lexical_observation(
        source,
        limits.max_observation_bytes,
        limits.max_observation_tokens,
    );
    if observation.truncated {
        return Err(Completion::suppressed(cursor, true));
    }
    let tokens = &observation.tokens;
    // A following delimiter is outside the replacement span. Preserve an
    // existing identifier at its start, including the member in List::|map.
    let next = tokens.partition_point(|token| token.span.start < cursor);
    let previous = next
        .checked_sub(1)
        .filter(|&i| tokens[i].span.end >= cursor);
    if let Some(token) = tokens.get(next).filter(|t| t.span.start == cursor) {
        let at_boundary = previous.is_some_and(|i| {
            (tokens[i].class == LexicalClass::Identifier || is_separator(&tokens[i], source))
                && matches!(
                    token.class,
                    LexicalClass::Punctuation | LexicalClass::Operator
                )
        });
        if !at_boundary {
            return Err(Completion::suppressed(cursor, false));
        }
    }
    if let Some(index) = previous {
        let token = &tokens[index];
        if token.class == LexicalClass::Identifier {
            if index >= 1 && is_separator(&tokens[index - 1], source) {
                if index >= 2 && tokens[index - 2].class == LexicalClass::Identifier {
                    return Ok(CompletionContext {
                        range: token.span.clone(),
                        prefix: source[token.span.start..cursor].to_owned(),
                        target: CompletionTarget::Exports(&source[tokens[index - 2].span.clone()]),
                    });
                }
                return Err(Completion::suppressed(cursor, false));
            }
            return Ok(CompletionContext {
                range: token.span.clone(),
                prefix: source[token.span.start..cursor].to_owned(),
                target: if tokens.get(next).is_some_and(|t| is_separator(t, source)) {
                    CompletionTarget::Module
                } else {
                    CompletionTarget::Unqualified
                },
            });
        }
        if is_separator(token, source)
            && cursor == token.span.end
            && index >= 1
            && tokens[index - 1].class == LexicalClass::Identifier
        {
            return Ok(CompletionContext {
                range: cursor..cursor,
                prefix: String::new(),
                target: CompletionTarget::Exports(&source[tokens[index - 1].span.clone()]),
            });
        }
        return Err(Completion::suppressed(cursor, false));
    }
    // No token contains the cursor. A cursor after `Module::`, including in
    // whitespace after it, completes the module's exports at the cursor.
    if let Some(index) = tokens.iter().rposition(|token| token.span.end <= cursor) {
        if is_separator(&tokens[index], source) {
            if index >= 1 && tokens[index - 1].class == LexicalClass::Identifier {
                return Ok(CompletionContext {
                    range: cursor..cursor,
                    prefix: String::new(),
                    target: CompletionTarget::Exports(&source[tokens[index - 1].span.clone()]),
                });
            }
            return Err(Completion::suppressed(cursor, false));
        }
    }
    Ok(CompletionContext {
        range: cursor..cursor,
        prefix: String::new(),
        target: CompletionTarget::Unqualified,
    })
}

fn project_candidates<'a>(
    entries: impl IntoIterator<Item = CandidateEntry<'a>>,
    prefix: &str,
    limits: CompletionLimits,
) -> (Vec<CompletionCandidate>, bool) {
    let mut candidates: Vec<CompletionCandidate> = Vec::new();
    let mut projected = 0usize;
    let mut truncated = false;
    for entry in entries {
        if !entry.name.starts_with(prefix)
            || candidates
                .iter()
                .any(|candidate: &CompletionCandidate| candidate.name.as_str() == entry.name)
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
            name: entry.name.to_owned(),
            function: entry.function,
            arity: entry.arity,
        });
    }
    (candidates, truncated)
}

impl<V> Session<V> {
    /// Authoritative read-only candidate discovery for the shell Cell. It
    /// never calls `prepare`, advances a revision, publishes a binding,
    /// replays an initializer or runs inference on the live graph. Every
    /// visible definition is eligible regardless of age; shadowing keeps the
    /// newest publication, and bounds limit only the returned answer. An
    /// optional effective standard-library lookup supplies visible module
    /// names and checked public module exports; it never evaluates module
    /// initializers.
    pub fn completion(
        &self,
        source: &str,
        cursor: usize,
        limits: CompletionLimits,
        library: Option<&FhsLibrary>,
    ) -> Completion {
        let context = match completion_context(source, cursor, limits) {
            Ok(context) => context,
            Err(suppressed) => return suppressed,
        };
        let (candidates, truncated) = match context.target {
            CompletionTarget::Unqualified | CompletionTarget::Module => {
                let bindings = match context.target {
                    CompletionTarget::Module => &[][..],
                    _ => self.directory.entries.as_slice(),
                };
                let bindings = bindings.iter().rev().map(|entry| CandidateEntry {
                    name: &entry.name,
                    function: entry.parameters.is_some(),
                    arity: entry.parameters.as_ref().map_or(0, Vec::len),
                });
                let mut lookup_truncated = false;
                let modules = match library {
                    Some(library) => match library.module_names() {
                        Ok(names) => Some(names),
                        Err(_) => {
                            // An unreadable library can hide matching module
                            // names; keep the answer incomplete so a sole
                            // binding candidate never auto-accepts.
                            lookup_truncated = true;
                            None
                        }
                    },
                    None => None,
                };
                let module_entries =
                    modules
                        .as_deref()
                        .unwrap_or(&[])
                        .iter()
                        .map(|name| CandidateEntry {
                            name,
                            function: false,
                            arity: 0,
                        });
                let (candidates, truncated) =
                    project_candidates(bindings.chain(module_entries), &context.prefix, limits);
                (candidates, truncated || lookup_truncated)
            }
            CompletionTarget::Exports(module) => {
                let mut lookup_truncated = false;
                let checked = match library {
                    Some(library) => {
                        let mut work = MODULE_LOOKUP_WORK;
                        match library.module_exports(module, &mut work) {
                            Ok(checked) => Some(checked),
                            Err(ModuleLookupError::Resolve(ResolveError::MissingModule(
                                missing,
                            ))) if missing.as_str() == module => {
                                // A readable library definitively lacks this
                                // module. An unreadable directory could hide
                                // it, so keep that answer incomplete.
                                if library.module_names().is_err() {
                                    lookup_truncated = true;
                                }
                                None
                            }
                            Err(error) => {
                                lookup_truncated = error.is_incomplete();
                                None
                            }
                        }
                    }
                    None => None,
                };
                let exports = match &checked {
                    Some(checked) => checked.exports.as_slice(),
                    None => &[] as &[VisibleExport],
                };
                let entries = exports.iter().map(|export| CandidateEntry {
                    name: &export.name,
                    function: matches!(export.kind, ExportKind::Function),
                    arity: export.arity,
                });
                let (candidates, truncated) = project_candidates(entries, &context.prefix, limits);
                (candidates, truncated || lookup_truncated)
            }
        };
        Completion {
            range: context.range,
            prefix: context.prefix,
            candidates,
            truncated,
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
    /// First named top-level target. See `target_at` for additional members.
    pub target: Option<BindingId>,
    dependencies: &'a [Analysis<'a>],
    linked: Option<&'a [modules::LinkedModule]>,
    tables: &'a Tables,
    directory: &'a Directory<V>,
    pending: &'a [Pending],
}

impl Tables {
    fn definition(&self) -> Option<&Binding> {
        self.bindings
            .first()
            .filter(|b| b.recursive && b.top_level)
            .or_else(|| self.bindings.last().filter(|b| b.top_level))
    }
}

impl<'s, V> Checked<'s, V> {
    pub fn type_declarations(&self) -> &[types::TypeDeclaration] {
        &self.tables.types
    }

    pub fn declaration(&self, id: types::DeclarationId) -> Option<&types::TypeDeclaration> {
        let i = self
            .directory
            .types
            .binary_search_by_key(&id.source(), |g| g[0].id.source())
            .ok();
        std::iter::once(&self.tables.types)
            .chain(i.map(|i| &self.directory.types[i]))
            .find_map(|g| g.get(id.ordinal() as usize).filter(|d| d.id == id))
    }

    /// Borrowed for admission only. Build owned plans before returning.
    pub fn dependencies(&self) -> &'s [Analysis<'s>] {
        self.dependencies
    }

    /// Resolve a current submission reference, keeping its instance in this graph.
    #[allow(clippy::result_large_err)]
    pub fn resolve_import(
        &self,
        binding: BindingId,
        work: &mut u32,
    ) -> Result<Option<ResolvedImport<'s, 's>>, Failure> {
        modules::resolve_link(self.dependencies, self.graph, self.linked, binding, work)
    }

    /// Follow an edge within the same dependency closure.
    #[allow(clippy::result_large_err)]
    pub fn resolve_dependency(
        &self,
        consumer: &Analysis<'_>,
        binding: BindingId,
        work: &mut u32,
    ) -> Result<Option<ResolvedImport<'s, 's>>, Failure> {
        modules::resolve_dependency(self.dependencies, consumer, binding, work)
    }

    pub fn fact(&self, expr: Expr<'_>) -> Option<&Fact> {
        if !self.parsed.owns(expr) {
            return None;
        }
        self.tables.facts[expr.index()].as_ref()
    }

    pub fn pattern(&self, pattern: crate::Pattern<'_>) -> Option<super::PatternFact> {
        self.tables.pattern(self.parsed.arena(), pattern)
    }

    /// The first definition, including a discard when the target is absent.
    pub fn definition(&self) -> Option<&Binding> {
        self.tables.definition()
    }

    /// Named publication targets, in source order. The first is also `target`.
    pub fn target_at(&self, ordinal: usize) -> Option<BindingId> {
        self.pending.get(ordinal).map(|p| p.entry.id)
    }

    /// Recursive members have consecutive graph slots reserved before any
    /// formals. Validate the complete identity before returning a position.
    pub fn target_position(&self, id: BindingId) -> Option<usize> {
        let ordinal = id.index.checked_sub(self.target?.index)? as usize;
        (self.target_at(ordinal)? == id).then_some(ordinal)
    }

    pub fn effect(&self, expr: Expr<'_>) -> Option<JoinOperand> {
        self.fact(expr).map(|fact| fact.effect)
    }

    /// A declaration installed at session creation, never a source alias.
    pub(crate) fn ordinary(&self, id: BindingId) -> Option<super::Ordinary<'_>> {
        let item = self.directory.ordinary.get(id.index as usize)?;
        (item.id == id).then(|| item.view())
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
        self.tables.collection(expr, self.graph, self.revision)
    }

    pub fn pair<'a>(&'a self, expr: Expr<'a>) -> Option<PairConstruction<'a>> {
        self.tables.pair(expr, self.fact(expr)?)
    }

    /// Return the prior binding displaced by the target at this source ordinal.
    /// No change to the directory occurs during admission.
    pub fn shadowed(&self, ordinal: usize, work: &mut u32) -> Result<Option<BindingId>, Error> {
        let history = self.directory.history();
        let (Some(pending), Some(head)) = (self.pending.get(ordinal), history.head()) else {
            return Ok(None);
        };
        history.resolve(head, &pending.entry.name, |cost| types::charge(work, cost))
    }

    /// Published entries remain sorted by graph slot, with gaps for locals
    /// and failed evaluations. Charge a search bound even on a miss.
    pub fn published(
        &self,
        id: BindingId,
        work: &mut u32,
    ) -> Result<Option<Published<'_, V>>, Error> {
        Ok(self
            .published_with_import(id, work)?
            .map(|(entry, _)| entry))
    }

    pub(crate) fn published_with_import(
        &self,
        id: BindingId,
        work: &mut u32,
    ) -> Result<Option<(Published<'_, V>, bool)>, Error> {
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
        Ok(Some((
            Published {
                name: &entry.name,
                value: &self.directory.values[i],
                parameters: entry.parameters.as_deref(),
            },
            entry.import_alias,
        )))
    }
}

/// The graph's initializer retains the declaration origin and immediate alias.
pub struct Published<'a, V> {
    pub name: &'a str,
    pub value: &'a V,
    pub parameters: Option<&'a [ParameterFact]>,
}

impl<V> Directory<V> {
    fn history(&self) -> History<'_> {
        History {
            ordinary: &self.ordinary,
            types: &self.types,
            imported: &self.imported,
            entries: &self.entries,
            planned: &[],
            slots: self.current.as_ref().map_or(&[], names::Index::slots),
        }
    }
}

impl Pending {
    fn reserve(
        work: &mut u32,
        name: &str,
        binding: &Binding,
        tables: &Tables,
        history: &History<'_>,
        available: usize,
    ) -> Result<Pending, Error> {
        let parameters = match binding.kind {
            BindingKind::Function { parameters } => Some(&tables.parameters[parameters.range()]),
            _ => None,
        };
        types::charge(work, 1 + name.len() + parameters.map_or(0, <[_]>::len))?;
        if name.len() > available {
            return Err(Error::SchemeLimit);
        }
        let position = history.plan(name, work)?;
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
        let entry = Entry {
            import_alias: false,
            id: binding.id,
            parent: binding.parent,
            name: owned,
            parameters,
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
    imported: Vec<super::Families>,
    import_bytes: usize,
    sources: imports::Batch,
}

impl<'a, V, A> Prepared<'a, V, A> {
    /// Recheck the active ticket and cancellation immediately before start.
    pub fn begin_evaluation(self) -> (A, Evaluation<'a, V>) {
        let admitted = self.tx.begin_evaluation();
        // Equality evidence follows the graph commit, even if execution
        // subsequently fails. This never introduces a name into scope.
        self.evaluation.directory.sources.commit(self.sources);
        self.evaluation.directory.bytes += self.import_bytes;
        self.evaluation.directory.imported.extend(self.imported);
        (admitted, self.evaluation)
    }
}

struct PendingTypes {
    declarations: Vec<types::TypeDeclaration>,
    bytes: usize,
    shadows_some: bool,
}

/// Drop on interruption, evaluation failure or an expression result.
/// Already committed refinements remain in the graph.
pub struct Evaluation<'a, V> {
    directory: &'a mut Directory<V>,
    pending: Vec<Pending>,
    types: Option<PendingTypes>,
    _active: Active<'a>,
}

impl<V> Evaluation<'_, V> {
    pub fn target(&self) -> Option<BindingId> {
        self.pending.first().map(|b| b.entry.id)
    }

    /// Publish a complete type submission without installing a runtime value.
    /// Dropping the evaluation before this call leaves the old namespace intact.
    pub fn publish_types(self) -> bool {
        let Some(group) = self.types else {
            return false;
        };
        self.directory.bytes += group.bytes;
        self.directory.some_shadowed |= group.shadows_some;
        self.directory.types.push(group.declarations);
        true
    }

    /// Publish once after successful evaluation. Return the value unchanged
    /// for an expression, discard or multi-member group. No allocation or
    /// user callback intervenes. Use `publish_group` for multiple members.
    pub fn publish(self, value: V) -> Result<BindingId, V> {
        self.publish_group(value, Vec::new())
            .map_err(|(value, _)| value)
    }

    /// Publish all targets in source order under the same exclusive guard.
    /// A count mismatch returns every value without modifying the directory.
    pub fn publish_group(self, first: V, rest: Vec<V>) -> Result<BindingId, (V, Vec<V>)> {
        let Some(id) = self.target() else {
            return Err((first, rest));
        };
        if rest.len() != self.pending.len() - 1 {
            return Err((first, rest));
        }
        for (Pending { entry, position }, value) in self
            .pending
            .into_iter()
            .zip(std::iter::once(first).chain(rest))
        {
            names::Index::publish(
                &mut self.directory.current,
                position,
                self.directory.entries.len(),
            );
            self.directory.bytes += entry.name.len();
            self.directory.entries.push(entry);
            self.directory.values.push(value);
        }
        Ok(id)
    }
}

impl<V> Session<V> {
    /// Opt in to a fixed subset of pure I32 bit primitives for this session.
    /// The caller selects declaration sites in its own compiler source table.
    /// Source modules still own their complete namespace when resolved.
    pub fn with_i32_bits(
        sources: &SourceTable,
        declarations: &[super::OrdinaryDeclaration],
        work: &mut u32,
    ) -> Result<Self, Error> {
        if declarations.is_empty() || declarations.len() > 6 {
            return Err(Error::InvalidHandle);
        }
        types::charge(work, declarations.len())?;
        for entry in declarations {
            if !matches!(entry.kind, super::OrdinaryKind::I32Bit(_))
                || sources
                    .get(entry.origin.source)
                    .is_none_or(|src| src.module.is_some())
            {
                return Err(Error::InvalidHandle);
            }
            let (module, member) = entry.kind.name();
            super::validate_scheme_spelling(sources, &entry.origin, module, member)
                .map_err(|_| Error::InvalidHandle)?;
        }
        let mut session = Self::default();
        let mut tx = session.graph.begin(work)?;
        let empty = tx.concrete([], declarations[0].origin.clone())?;
        session.directory.ordinary = super::Selection::Ordinary(declarations)
            .install(&mut tx, empty)?
            .ordinary;
        tx.commit()?;
        Ok(session)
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
        self.start_revision(revision)?;
        self.prepare_linked(parsed, revision, &[], &[], work, admit)
    }

    /// Check producers and expose them during the same transactional admission
    /// as an ordinary submission. Use a fresh config.revision even on retry.
    #[allow(clippy::result_large_err)]
    pub fn prepare_with_imports<'a, A, E>(
        &'a mut self,
        sources: &SourceTable,
        phrase: &ResolvedPhrase<'_>,
        config: ModuleAnalysisConfig<'_>,
        contracts: &[OperationDeclaration],
        work: &'a mut u32,
        admit: impl FnOnce(&Checked<'_, V>, &mut u32) -> Result<A, E>,
    ) -> Result<Prepared<'a, V, A>, ImportRejected<E>> {
        let revision = config.revision;
        self.start_revision(revision)
            .map_err(ImportRejected::Submission)?;
        let mut pending = imports::Batch::default();
        let dependencies = modules::analyze_graph_with(
            sources,
            &phrase.graph,
            config,
            contracts,
            work,
            |module, imports, work| {
                self.directory
                    .sources
                    .select(&mut pending, sources, module, imports, work)
            },
        )
        .map_err(ImportRejected::Module)?;
        self.directory
            .sources
            .reserve(&pending)
            .map_err(ImportRejected::Module)?;
        let interfaces = modules::interfaces(&dependencies, phrase.direct.keys(), work)
            .map_err(ImportRejected::Module)?;
        let mut links = modules::build_link_specs(sources, &interfaces, true, work)
            .map_err(ImportRejected::Module)?;
        for link in &mut links {
            let sites = phrase
                .direct
                .get(&link.module)
                .ok_or(ImportRejected::Module(Failure::InvalidHandle))?;
            link.session_sites = Some((revision, sites));
        }
        let mut prepared = self
            .prepare_linked(phrase.parsed, revision, &dependencies, &links, work, admit)
            .map_err(ImportRejected::Submission)?;
        prepared.sources = pending;
        Ok(prepared)
    }

    #[allow(clippy::result_large_err)]
    fn start_revision<E>(&mut self, revision: u32) -> Result<(), Rejected<E>> {
        if self.active || self.revision.is_some_and(|last| revision <= last) {
            return Err(Rejected::Check(Failure::InvalidHandle));
        }
        self.revision = Some(revision);
        Ok(())
    }

    #[allow(clippy::result_large_err)]
    fn prepare_linked<'a, A, E>(
        &'a mut self,
        parsed: &ParsedPhrase,
        revision: u32,
        dependencies: &[Analysis<'_>],
        links: &[modules::LinkedModuleSpec<'_>],
        work: &'a mut u32,
        admit: impl FnOnce(&Checked<'_, V>, &mut u32) -> Result<A, E>,
    ) -> Result<Prepared<'a, V, A>, Rejected<E>> {
        let parsed = if self.directory.some_shadowed {
            parsed.ordinary.first().unwrap_or(parsed)
        } else {
            parsed
        };
        let mut tx = self.graph.begin_with_planning(work, self.planning)?;
        let mut span = 0..0;
        let (tables, linked) = check::phrase_at(
            &mut tx,
            parsed,
            revision,
            &mut span,
            self.directory.history(),
            links,
        )
        .map_err(|problem| {
            Rejected::Check(problem.at(Origin {
                source: revision,
                span,
            }))
        })?;
        // A checked source table is borrowed only until admission. Keep the
        // shared declarations used by this graph under the same byte budget
        // as local declarations. Each producer occurs once in dependencies.
        let mut imported = Vec::new();
        let mut available = MAX_NAME_BYTES - self.directory.bytes;
        for producer in dependencies {
            tx.charge(1)?;
            let Some(group) = producer.meta.as_ref().and_then(|m| m.module_types.as_ref()) else {
                continue;
            };
            let id = group[0].id;
            tx.charge(self.directory.imported.len())?;
            if self
                .directory
                .imported
                .iter()
                .any(|prior| prior[0].id == id)
                || (tables.types.is_empty() && !tx.mentions_group(id)?)
            {
                continue;
            }
            tx.charge(group.len())?;
            for decl in group.iter() {
                available = available
                    .checked_sub(decl.span.len())
                    .ok_or(Error::SchemeLimit)?;
            }
            types::push(&mut imported, group.clone())?;
        }
        let import_bytes = MAX_NAME_BYTES - self.directory.bytes - available;
        self.directory
            .imported
            .try_reserve(imported.len())
            .map_err(|_| Error::Allocation)?;
        let type_result = if !tables.types.is_empty() {
            let group = &tables.types;
            let mut bytes = 0;
            let mut shadows_some = false;
            for decl in group {
                tx.charge(1 + decl.constructors.len())?;
                bytes += decl.span.len();
                shadows_some |= decl.constructor("Some").is_some();
            }
            if bytes > available {
                return Err(Error::SchemeLimit.into());
            }
            self.directory
                .types
                .try_reserve(1)
                .map_err(|_| Error::Allocation)?;
            let judgment = Judgment {
                ty: tx.alloc(types::Shape::Unit)?,
                evaluation: tx.concrete(
                    [],
                    Origin {
                        source: revision,
                        span: 0..0,
                    },
                )?,
            };
            Some((bytes, judgment, shadows_some))
        } else {
            None
        };
        let mut pending = Vec::new();
        let tx = tx.prepare(|graph, work| {
            let (judgment, effect) = match parsed.root() {
                Phrase::Types(_) => {
                    let judgment = type_result.as_ref().ok_or(Error::InvalidHandle)?.1;
                    (judgment, judgment.evaluation.into())
                }
                Phrase::Expression(expr) => {
                    let fact = tables.facts[expr.index()].ok_or(Error::InvalidHandle)?;
                    (fact.judgment, fact.effect)
                }
                Phrase::Definition(def) => {
                    let binding = tables.definition().ok_or(Error::InvalidHandle)?;
                    if let Some(name) = &def.binder.value {
                        pending
                            .try_reserve_exact(1)
                            .map_err(|_| Error::Allocation)?;
                        let mut item = Pending::reserve(
                            work,
                            name,
                            binding,
                            &tables,
                            &self.directory.history(),
                            available,
                        )?;
                        if let (BindingKind::Alias(target), Some(links)) =
                            (binding.kind, linked.as_deref())
                        {
                            item.entry.import_alias = modules::resolve_link(
                                dependencies,
                                graph,
                                Some(links),
                                target,
                                work,
                            )
                            .map_err(Rejected::Check)?
                            .is_some();
                        }
                        pending.push(item);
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
                Phrase::Group(group) => {
                    let mut index = self
                        .directory
                        .current
                        .as_ref()
                        .map(|i| i.snapshot(work))
                        .transpose()?;
                    let mut remaining = available;
                    types::charge(work, group.len())?;
                    pending
                        .try_reserve_exact(group.len())
                        .map_err(|_| Error::Allocation)?;
                    // Plan against a private index so later names see earlier
                    // insertions and shadows. Dropping preparation discards all.
                    for (n, def) in group.definitions().enumerate() {
                        let name = def.binder.value.as_deref().ok_or(Error::InvalidHandle)?;
                        let binding = tables
                            .bindings
                            .get(n)
                            .filter(|b| b.top_level && b.recursive)
                            .ok_or(Error::InvalidHandle)?;
                        let history = History {
                            ordinary: &self.directory.ordinary,
                            types: &self.directory.types,
                            imported: &self.directory.imported,
                            entries: &self.directory.entries,
                            slots: index.as_ref().map_or(&[], names::Index::slots),
                            planned: &pending,
                        };
                        let item =
                            Pending::reserve(work, name, binding, &tables, &history, remaining)?;
                        // Charge both the staged write and the eventual publication.
                        history.charge_write(item.position, work)?;
                        names::Index::publish(
                            &mut index,
                            item.position,
                            self.directory.entries.len() + n,
                        );
                        remaining -= name.len();
                        pending.push(item);
                    }
                    let judgment = graph.initializer(pending[0].entry.id)?.0;
                    (judgment, judgment.evaluation.into())
                }
            };
            self.directory
                .entries
                .try_reserve(pending.len())
                .map_err(|_| Error::Allocation)?;
            self.directory
                .values
                .try_reserve(pending.len())
                .map_err(|_| Error::Allocation)?;
            let view = Checked {
                parsed,
                revision,
                graph,
                judgment,
                effect,
                target: pending.first().map(|b| b.entry.id),
                pending: &pending,
                tables: &tables,
                dependencies,
                linked: linked.as_deref(),
                directory: &self.directory,
            };
            admit(&view, work).map_err(Rejected::Admission)
        })?;
        self.active = true;
        Ok(Prepared {
            sources: imports::Batch::default(),
            imported,
            import_bytes,
            tx,
            evaluation: Evaluation {
                directory: &mut self.directory,
                pending,
                types: type_result.map(|(bytes, _, shadows_some)| PendingTypes {
                    declarations: tables.types,
                    bytes,
                    shadows_some,
                }),
                _active: Active(&mut self.active),
            },
        })
    }
}

#[cfg(test)]
mod tests;
