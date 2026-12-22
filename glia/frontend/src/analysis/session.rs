//! Check one already parsed submission against a session's published bindings.
//! The caller owns source revisions, runtime storage and the evaluation decision.
//! Keep one session per submission owner. Never recover by replaying input.
use super::{
    check, Application, ArithmeticSteps, Binding, BindingKind, Detail, Fact, Failure,
    PairConstruction, ParameterFact, Tables,
};
use crate::types::{self, BindingId, Error, Graph, JoinOperand, Judgment, Origin, Planning};
use crate::{Expr, ParsedPhrase, Phrase};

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

pub(super) struct Entry {
    pub id: BindingId,
    pub parent: Option<BindingId>,
    pub name: String,
    parameters: Option<Vec<ParameterFact>>,
}

// Same publication order. The checker only needs the lexical entries.
// Both slots are reserved before admission and filled under one exclusive borrow.
struct Directory<V> {
    entries: Vec<Entry>,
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
                values: Vec::new(),
                bytes: 0,
            },
            revision: None,
            active: false,
            planning: Planning::Guarded,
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

    pub fn arithmetic<'a>(&'a self, expr: Expr<'a>) -> Option<ArithmeticSteps<'a>> {
        self.tables
            .arithmetic(expr, self.fact(expr)?, self.graph.joins())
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
        Ok((entry.id == id).then(|| Published {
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
    fn reserve(
        &mut self,
        work: &mut u32,
        name: &str,
        binding: &Binding,
        tables: &Tables,
    ) -> Result<Entry, Error> {
        let parameters = match binding.kind {
            BindingKind::Function { parameters } => Some(&tables.parameters[parameters.range()]),
            _ => None,
        };
        types::charge(work, 1 + name.len() + parameters.map_or(0, <[_]>::len))?;
        if name.len() > MAX_NAME_BYTES - self.bytes {
            return Err(Error::SchemeLimit);
        }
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
        Ok(Entry {
            id: binding.id,
            parent: binding.parent,
            name: owned,
            parameters,
        })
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
    pending: Option<Entry>,
    _active: Active<'a>,
}

impl<V> Evaluation<'_, V> {
    pub fn target(&self) -> Option<BindingId> {
        self.pending.as_ref().map(|b| b.id)
    }

    /// Publish once after successful evaluation. Return the value unchanged
    /// for an expression or discard. No allocation or user callback intervenes.
    pub fn publish(self, value: V) -> Result<BindingId, V> {
        let Some(entry) = self.pending else {
            return Err(value);
        };
        let id = entry.id;
        self.directory.bytes += entry.name.len();
        self.directory.entries.push(entry);
        self.directory.values.push(value);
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
            &self.directory.entries,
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
                        pending = Some(self.directory.reserve(work, name, binding, &tables)?);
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
                target: pending.as_ref().map(|b| b.id),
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
