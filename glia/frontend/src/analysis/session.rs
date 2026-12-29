//! Check one already parsed submission against a session's published bindings.
//! The caller owns source revisions, runtime storage and the evaluation decision.
//! Keep one session per submission owner. Never recover by replaying input.
mod names;

use super::{
    check, Application, ArithmeticSteps, Binding, BindingKind, CollectionCall, Detail, Fact,
    Failure, MapItems, PairConstruction, ParameterFact, PipeSteps, ShortCircuitSteps, Tables,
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
}

pub(super) struct History<'a> {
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

impl<V> Session<V> {
    /// Authoritative read-only candidate discovery for the shell Cell. It
    /// never calls `prepare`, advances a revision, publishes a binding,
    /// replays an initializer or runs inference on the live graph. Every
    /// visible definition is eligible regardless of age; shadowing keeps the
    /// newest publication, and bounds limit only the returned answer.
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
        let mut projected = 0usize;
        let mut truncated = false;
        for entry in self.directory.entries.iter().rev() {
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
        Completion {
            range,
            prefix,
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
        Ok(Some(Published {
            name: &entry.name,
            value: &self.directory.values[i],
            parameters: entry.parameters.as_deref(),
        }))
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
    pending: Vec<Pending>,
    _active: Active<'a>,
}

impl<V> Evaluation<'_, V> {
    pub fn target(&self) -> Option<BindingId> {
        self.pending.first().map(|b| b.entry.id)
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
        if self.active || self.revision.is_some_and(|last| revision <= last) {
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
        let mut pending = Vec::new();
        let tx = tx.prepare(|graph, work| {
            let (judgment, effect) = match parsed.root() {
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
                        pending.push(Pending::reserve(
                            work,
                            name,
                            binding,
                            &tables,
                            &self.directory.history(),
                            MAX_NAME_BYTES - self.directory.bytes,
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
                Phrase::Group(group) => {
                    let mut index = self
                        .directory
                        .current
                        .as_ref()
                        .map(|i| i.snapshot(work))
                        .transpose()?;
                    let mut available = MAX_NAME_BYTES - self.directory.bytes;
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
                            entries: &self.directory.entries,
                            slots: index.as_ref().map_or(&[], names::Index::slots),
                            planned: &pending,
                        };
                        let item =
                            Pending::reserve(work, name, binding, &tables, &history, available)?;
                        // Charge both the staged write and the eventual publication.
                        history.charge_write(item.position, work)?;
                        names::Index::publish(
                            &mut index,
                            item.position,
                            self.directory.entries.len() + n,
                        );
                        available -= name.len();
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
                directory: &self.directory,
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
