//! Read checked pinned collection applications, ordered arguments, exact
//! invocation joins, callback schemas and static callback effect sites.
use super::{
    Application, BindingKind, CallbackCache, CollectionEntry, Detail, EffectSite, Fact,
    NamedCallbackCache, OperationUse, ParameterFact, Parameters, Pinned, PinnedKind, SyntaxCache,
    Tables,
};
use crate::types::{
    BindingId, Error, Graph, InstanceId, Join, JoinOperand, JoinSource, Judgment, Origin, Row,
    Shape, Transaction, Ty,
};
use crate::{Expr, Expression, Parameter, Span};

/// Kind of callback carried by a pinned collection declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackKind {
    Map,
    Fold,
    Update,
}

/// Deterministic traversal order of the callback invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackOrder {
    ListHeadFirst,
    UpdateOnce,
}

/// Invocation cardinality; a future stopping fold uses `UntilStop` with
/// `CallbackStop::ContinueOrStop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackCount {
    ZeroWhenEmpty,
    ExactlyOnceIncludingAbsence,
    UntilStop,
}

/// Early-stop policy. Current operations never stop early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackStop {
    None,
    ContinueOrStop,
}

/// Positional role of one callback formal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackArgumentRole {
    Item,
    Accumulator,
    Element,
    UpdateOld,
}

/// Explicit reason a callback target is not represented as a literal or named
/// function. Construction, latent row, result and available sites remain on
/// the enclosing schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackTargetIssue {
    PartialApplication,
    Computed,
    Capture,
    Other,
}

impl CallbackKind {
    pub(super) fn roles(self) -> &'static [CallbackArgumentRole] {
        match self {
            Self::Map => &[CallbackArgumentRole::Item],
            Self::Fold => &[
                CallbackArgumentRole::Accumulator,
                CallbackArgumentRole::Element,
            ],
            Self::Update => &[CallbackArgumentRole::UpdateOld],
        }
    }
}

fn arity(kind: PinnedKind) -> usize {
    match kind {
        PinnedKind::ListMap | PinnedKind::MapGet => 2,
        PinnedKind::ListFold | PinnedKind::MapUpdate => 3,
    }
}

fn callback_index(kind: PinnedKind) -> Option<usize> {
    match kind {
        PinnedKind::MapGet => None,
        PinnedKind::ListMap | PinnedKind::ListFold => Some(0),
        PinnedKind::MapUpdate => Some(1),
    }
}

fn policy(kind: PinnedKind) -> Option<(CallbackKind, CallbackOrder, CallbackCount, CallbackStop)> {
    Some(match kind {
        PinnedKind::MapGet => return None,
        PinnedKind::ListMap => (
            CallbackKind::Map,
            CallbackOrder::ListHeadFirst,
            CallbackCount::ZeroWhenEmpty,
            CallbackStop::None,
        ),
        PinnedKind::ListFold => (
            CallbackKind::Fold,
            CallbackOrder::ListHeadFirst,
            CallbackCount::ZeroWhenEmpty,
            CallbackStop::None,
        ),
        PinnedKind::MapUpdate => (
            CallbackKind::Update,
            CallbackOrder::UpdateOnce,
            CallbackCount::ExactlyOnceIncludingAbsence,
            CallbackStop::None,
        ),
    })
}

/// One source argument occurrence paired with its existing application stage.
pub struct CollectionArgument<'a> {
    pub expression: Expr<'a>,
    pub span: Span,
    pub judgment: Judgment,
    pub effect: JoinOperand,
    /// Cumulative evaluation through this stage (`application.effect`).
    pub prefix: JoinOperand,
    pub application: &'a Application,
}

/// Allocation-free, source-ordered argument view with constant-time indexed
/// access and exact remaining length.
#[derive(Clone)]
pub struct CollectionArguments<'a> {
    expr: Expr<'a>,
    args: crate::syntax::Arguments<'a>,
    facts: &'a [Option<Fact>],
    stages: &'a [Application],
    joins: &'a [Join],
    revision: u32,
    remaining: std::ops::Range<usize>,
}

impl<'a> CollectionArguments<'a> {
    /// Constant-time access by absolute argument index, independent of iteration.
    pub fn get(&self, index: usize) -> Option<CollectionArgument<'a>> {
        let expression = self.args.get(index)?;
        let fact = self.facts.get(expression.index())?.as_ref()?;
        let stage = fact.stage?;
        let application = self.stages.get(stage)?;
        if application.argument != fact.judgment
            || fact.judgment.evaluation != fact.effect.row()
            || application.effect.row() != application.result.evaluation
        {
            return None;
        }
        let Expression::Apply(callee, _) = self.expr.kind() else {
            return None;
        };
        let start = if index == 0 {
            callee.span().start
        } else {
            let previous = self.args.get(index - 1)?;
            let previous = self.facts.get(previous.index())?.as_ref()?;
            let previous = self.stages.get(previous.stage?)?;
            previous.span.start
        };
        if application.span != (start..expression.span().end) {
            return None;
        }
        let JoinSource::Join {
            index: outer_index, ..
        } = application.effect.source()
        else {
            return None;
        };
        let outer = self.joins.get(outer_index as usize)?;
        if outer.result != application.effect
            || outer.origin.source != self.revision
            || outer.origin.span != application.span
            || outer.result.row() != application.result.evaluation
            || outer.right.row() != application.latent
        {
            return None;
        }
        let JoinSource::Join {
            index: inner_index, ..
        } = outer.left.source()
        else {
            return None;
        };
        let inner = self.joins.get(inner_index as usize)?;
        let expected_left = if index == 0 {
            self.facts.get(callee.index())?.as_ref()?.effect
        } else {
            let previous = self.args.get(index - 1)?;
            let previous = self.facts.get(previous.index())?.as_ref()?;
            self.stages.get(previous.stage?)?.effect
        };
        if inner.result != outer.left
            || inner.origin != outer.origin
            || inner.left != expected_left
            || inner.right != fact.effect
            || inner.result.row() != outer.left.row()
        {
            return None;
        }
        Some(CollectionArgument {
            expression,
            span: expression.span(),
            judgment: fact.judgment,
            effect: fact.effect,
            prefix: application.effect,
            application,
        })
    }
}

impl<'a> Iterator for CollectionArguments<'a> {
    type Item = CollectionArgument<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth(n)?;
        self.get(index)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}

impl DoubleEndedIterator for CollectionArguments<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth_back(n)?;
        self.get(index)
    }
}

impl ExactSizeIterator for CollectionArguments<'_> {}

/// Exact final-stage invocation chain for a saturated collection call.
#[derive(Clone, Copy)]
pub struct CollectionInvocation<'a> {
    pub application: &'a Application,
    pub join: &'a Join,
    pub latent_effect: JoinOperand,
    pub prefix: JoinOperand,
}

/// One ordered static callback parameter. Types are call-specific arrow
/// parameter types; formal bindings and spans are available for literal or
/// source-declared functions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackParameter {
    pub role: CallbackArgumentRole,
    pub ty: Ty,
    pub formal: Option<BindingId>,
    pub span: Option<Span>,
}

/// Allocation-free ordered view of callback parameters with indexed access.
#[derive(Clone)]
pub struct CallbackParameters<'a> {
    ty: Ty,
    kind: CallbackKind,
    graph: &'a Graph,
    formals: Option<&'a [ParameterFact]>,
    syntax: Option<&'a [Parameter]>,
    remaining: std::ops::Range<usize>,
}

impl<'a> CallbackParameters<'a> {
    pub fn get(&self, index: usize) -> Option<CallbackParameter> {
        let role = *self.kind.roles().get(index)?;
        let mut ty = self.ty;
        for step in 0..=index {
            let Shape::Arrow {
                argument, result, ..
            } = self.graph.shape(ty)?
            else {
                return None;
            };
            if step == index {
                let formal = self
                    .formals
                    .and_then(|facts| facts.get(index))
                    .and_then(|fact| fact.binding);
                let span = self
                    .syntax
                    .and_then(|params| params.get(index))
                    .map(|p| match p {
                        Parameter::Bind(binder) => binder.span.clone(),
                        Parameter::Unit(span) => span.clone(),
                    });
                return Some(CallbackParameter {
                    role,
                    ty: argument,
                    formal,
                    span,
                });
            }
            ty = result;
        }
        None
    }
}

impl<'a> Iterator for CallbackParameters<'a> {
    type Item = CallbackParameter;

    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth(n)?;
        self.get(index)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}

impl DoubleEndedIterator for CallbackParameters<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth_back(n)?;
        self.get(index)
    }
}

impl ExactSizeIterator for CallbackParameters<'_> {}

/// Callback argument construction, separate from the latent callback body.
#[derive(Clone, Copy)]
pub struct CallbackConstruction<'a> {
    pub expression: Expr<'a>,
    pub judgment: Judgment,
    pub effect: JoinOperand,
    pub prefix: JoinOperand,
    pub application: &'a Application,
}

/// Callback target evidence. Exact callback expression/span is also exposed
/// on the enclosing schema; literal/named forms retain their own body/formals.
pub enum CallbackTarget<'a> {
    Literal {
        expression: Expr<'a>,
        span: Span,
        body: Expr<'a>,
        parameters: CallbackParameters<'a>,
    },
    Reference {
        expression: Expr<'a>,
        instance: InstanceId,
        binding: BindingId,
        declaration: BindingId,
        origin: &'a Origin,
        formals: Option<&'a [ParameterFact]>,
        body: Option<Expr<'a>>,
        parameters: CallbackParameters<'a>,
    },
    Unsupported {
        expression: Expr<'a>,
        reason: CallbackTargetIssue,
    },
}

/// One static callback-body effect occurrence. `operation` is present only
/// for direct source `Perform` occurrences; helper calls and compound
/// effect-bearing expressions retain None.
pub struct CallbackEffectSite<'a> {
    pub expression: Expr<'a>,
    pub span: Span,
    /// Exact expression-effect occurrence and its ordered join.
    pub effect: JoinOperand,
    pub join: &'a Join,
    pub operation: Option<&'a OperationUse>,
    /// Exact cumulative checker join occurrence through this site.
    pub prefix: JoinOperand,
}

/// Allocation-free indexed view of static callback-body effect occurrences,
/// backed by a compact checker-built site index.
#[derive(Clone)]
pub struct CallbackEffectSites<'a> {
    outer: Expr<'a>,
    body: Option<Expr<'a>>,
    sites: &'a [EffectSite],
    facts: &'a [Option<Fact>],
    uses: Option<&'a [OperationUse]>,
    joins: &'a [Join],
    revision: u32,
    remaining: std::ops::Range<usize>,
}

impl<'a> CallbackEffectSites<'a> {
    fn new(
        outer: Expr<'a>,
        body: Option<Expr<'a>>,
        sites: &'a [EffectSite],
        facts: &'a [Option<Fact>],
        uses: Option<&'a [OperationUse]>,
        joins: &'a [Join],
        revision: u32,
    ) -> Self {
        Self {
            outer,
            body,
            sites,
            facts,
            uses,
            joins,
            revision,
            remaining: 0..sites.len(),
        }
    }

    /// Constant-time indexed access, independent of iteration.
    pub fn get(&self, index: usize) -> Option<CallbackEffectSite<'a>> {
        let site = self.sites.get(index)?;
        let body = self.body?;
        let body_span = body.span();
        if site.owner != body.index() as u32 {
            return None;
        }
        let expression = self.outer.arena_expr(site.expression as usize)?;
        let fact = self.facts.get(expression.index())?.as_ref()?;
        let join = self.joins.get(site.join as usize)?;
        let JoinSource::Join {
            index: join_index, ..
        } = fact.effect.source()
        else {
            return None;
        };
        if join_index != site.join
            || join.result != fact.effect
            || join.origin.source != self.revision
            || join.origin.span != expression.span()
            || join.result.row() != fact.judgment.evaluation
        {
            return None;
        }
        let operation = match (site.operation, &fact.detail) {
            (u32::MAX, Detail::Perform(_)) => return None,
            (u32::MAX, _) => None,
            (use_index, Detail::Perform(actual)) if use_index as usize == *actual => {
                let operation = self.uses?.get(*actual)?;
                if operation.span != expression.span()
                    || operation.effect != fact.effect
                    || operation.result != fact.judgment
                    || operation.result.evaluation != join.result.row()
                {
                    return None;
                }
                Some(operation)
            }
            _ => return None,
        };
        let prefix_join = self.joins.get(site.prefix as usize)?;
        let expected = site.prefix_result?;
        let JoinSource::Join {
            index: prefix_index,
            ..
        } = prefix_join.result.source()
        else {
            return None;
        };
        if prefix_index != site.prefix
            || prefix_join.origin.source != self.revision
            || prefix_join.origin.span != site.prefix_span
            || prefix_join.result != expected
            || prefix_join.origin.span.start < body_span.start
            || prefix_join.origin.span.end > body_span.end
        {
            return None;
        }
        Some(CallbackEffectSite {
            expression,
            span: expression.span(),
            effect: fact.effect,
            join,
            operation,
            prefix: prefix_join.result,
        })
    }
}

impl<'a> Iterator for CallbackEffectSites<'a> {
    type Item = CallbackEffectSite<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth(n)?;
        self.get(index)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}

impl DoubleEndedIterator for CallbackEffectSites<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth_back(n)?;
        self.get(index)
    }
}

impl ExactSizeIterator for CallbackEffectSites<'_> {}

/// One static callback schema per pinned collection call, not unrolled by
/// collection length.
pub struct CallbackSchema<'a> {
    pub kind: CallbackKind,
    pub order: CallbackOrder,
    pub count: CallbackCount,
    pub stop: CallbackStop,
    pub expression: Expr<'a>,
    pub span: Span,
    pub target: CallbackTarget<'a>,
    pub construction: CallbackConstruction<'a>,
    pub parameters: CallbackParameters<'a>,
    pub result: Judgment,
    pub latent: Row,
    pub sites: CallbackEffectSites<'a>,
}

/// One checked pinned collection application, partial or saturated.
pub struct CollectionCall<'a> {
    pub expr: Expr<'a>,
    pub span: Span,
    pub declaration: Pinned<'a>,
    pub arguments: CollectionArguments<'a>,
    pub prefix: JoinOperand,
    pub invocation: Option<CollectionInvocation<'a>>,
    pub callback: Option<CallbackSchema<'a>>,
}

/// Sorted binder-span lookup for definition metadata. No observation-time scan.
#[derive(Clone, Copy)]
struct DefinitionIndex {
    start: usize,
    end: usize,
    index: u32,
}

/// Owned callback argument facts copied out before releasing graph borrows.
struct CallbackArgumentData {
    expression: u32,
    judgment: Judgment,
}

impl Tables {
    /// Precompute compact collection observations and direct callback-body
    /// effect sites once after checking, charging scanning, sorting,
    /// validation and storage work.
    pub(super) fn finish_collection_sites(
        &mut self,
        tx: &mut Transaction<'_>,
        anchor: Expr<'_>,
        revision: u32,
    ) -> Result<(), Error> {
        if self.pinned.is_empty() {
            return Ok(());
        }
        self.finish_pinned_collection_sites(tx, anchor, revision)
    }

    #[inline(never)]
    fn finish_pinned_collection_sites(
        &mut self,
        tx: &mut Transaction<'_>,
        anchor: Expr<'_>,
        revision: u32,
    ) -> Result<(), Error> {
        self.build_pinned_effect_sites(tx, anchor, revision)?;
        self.build_collection_metadata(tx, anchor, revision)
    }

    #[inline(never)]
    fn build_pinned_effect_sites(
        &mut self,
        tx: &mut Transaction<'_>,
        anchor: Expr<'_>,
        revision: u32,
    ) -> Result<(), Error> {
        #[derive(Clone, Copy)]
        struct Sweep {
            start: usize,
            end: usize,
            boundary: bool,
            value: u32,
        }

        let expression_count = anchor.arena_expressions().len();
        let definition_count = anchor.arena_definitions().len();
        tx.charge(expression_count)?;
        for expression in anchor.arena_expressions() {
            let expression_index = expression.index();
            let Some(fact) = self
                .facts
                .get(expression_index)
                .and_then(|fact| fact.as_ref())
            else {
                continue;
            };
            let JoinSource::Join { index, .. } = fact.effect.source() else {
                continue;
            };
            let span = expression.span();
            let (row, valid) = {
                let Some(join) = tx.joins().get(index as usize) else {
                    continue;
                };
                (
                    join.result.row(),
                    join.result == fact.effect
                        && join.origin.source == revision
                        && join.origin.span == span
                        && join.result.row() == fact.judgment.evaluation,
                )
            };
            if !valid || tx.row_is_empty(row) {
                continue;
            }
            let operation = match fact.detail {
                Detail::Perform(use_index) => {
                    let Some(operation) = self
                        .operations
                        .as_ref()
                        .and_then(|operations| operations.uses.get(use_index))
                    else {
                        continue;
                    };
                    if operation.span != span
                        || operation.effect != fact.effect
                        || operation.result != fact.judgment
                    {
                        continue;
                    }
                    use_index as u32
                }
                _ => u32::MAX,
            };
            tx.charge(1)?;
            self.effect_sites
                .try_reserve(1)
                .map_err(|_| Error::Allocation)?;
            self.effect_sites.push(EffectSite {
                owner: u32::MAX,
                expression: expression_index as u32,
                join: index,
                operation,
                prefix: u32::MAX,
                prefix_span: 0..0,
                prefix_result: None,
            });
        }
        if self.effect_sites.is_empty() {
            return Ok(());
        }
        tx.charge(expression_count.saturating_add(definition_count))?;
        let mut sweep = Vec::new();
        for definition in anchor.arena_definitions() {
            if !definition.parameters.is_empty() {
                let span = definition.body.span();
                tx.charge(1)?;
                sweep.try_reserve(1).map_err(|_| Error::Allocation)?;
                sweep.push(Sweep {
                    start: span.start,
                    end: span.end,
                    boundary: true,
                    value: definition.body.index() as u32,
                });
            }
        }
        for expression in anchor.arena_expressions() {
            if let Expression::Func(_, body) = expression.kind() {
                let span = body.span();
                tx.charge(1)?;
                sweep.try_reserve(1).map_err(|_| Error::Allocation)?;
                sweep.push(Sweep {
                    start: span.start,
                    end: span.end,
                    boundary: true,
                    value: body.index() as u32,
                });
            }
        }
        for (site_index, site) in self.effect_sites.iter().enumerate() {
            let expression = anchor
                .arena_expr(site.expression as usize)
                .ok_or(Error::InvalidHandle)?;
            let span = expression.span();
            tx.charge(1)?;
            sweep.try_reserve(1).map_err(|_| Error::Allocation)?;
            sweep.push(Sweep {
                start: span.start,
                end: span.end,
                boundary: false,
                value: site_index as u32,
            });
        }
        if !sweep.is_empty() {
            let bits = usize::BITS as usize - sweep.len().leading_zeros() as usize;
            tx.charge(sweep.len().saturating_mul(bits.saturating_add(2)))?;
            sweep.sort_unstable_by(|a, b| {
                a.start
                    .cmp(&b.start)
                    .then_with(|| b.end.cmp(&a.end))
                    .then_with(|| b.boundary.cmp(&a.boundary))
            });
            let mut active: Vec<(usize, u32)> = Vec::new();
            for entry in sweep {
                while active.last().is_some_and(|&(end, _)| end <= entry.start) {
                    active.pop();
                }
                if entry.boundary {
                    tx.charge(1)?;
                    active.try_reserve(1).map_err(|_| Error::Allocation)?;
                    active.push((entry.end, entry.value));
                } else if let Some(&(_, owner)) = active.last() {
                    self.effect_sites[entry.value as usize].owner = owner;
                }
            }
        }
        self.effect_sites.retain(|site| site.owner != u32::MAX);
        let count = self.effect_sites.len();
        tx.charge(count)?;
        if count == 0 {
            return Ok(());
        }
        let bits = usize::BITS as usize - count.leading_zeros() as usize;
        tx.charge(count.saturating_mul(bits.saturating_add(2)))?;
        self.effect_sites
            .sort_unstable_by_key(|site| (site.owner, site.join));
        let join_count = tx.joins().len();
        tx.charge(count.saturating_add(join_count.saturating_mul(2)))?;
        let mut join_site = Vec::new();
        join_site
            .try_reserve_exact(join_count)
            .map_err(|_| Error::Allocation)?;
        join_site.resize(join_count, u32::MAX);
        for (rank, site) in self.effect_sites.iter().enumerate() {
            let slot = join_site
                .get_mut(site.join as usize)
                .ok_or(Error::InvalidHandle)?;
            if *slot != u32::MAX {
                return Err(Error::InvalidHandle);
            }
            *slot = rank as u32;
        }
        let mut ranges = Vec::new();
        ranges
            .try_reserve_exact(join_count)
            .map_err(|_| Error::Allocation)?;
        ranges.resize(join_count, (u32::MAX, u32::MAX));
        {
            let joins = tx.joins();
            for (index, join) in joins.iter().enumerate() {
                let mut lo = u32::MAX;
                let mut hi = 0u32;
                let own = join_site[index];
                if own != u32::MAX {
                    lo = own;
                    hi = own;
                }
                for operand in [join.left, join.right] {
                    if let JoinSource::Join { index: child, .. } = operand.source() {
                        let Some(&(clo, chi)) = ranges.get(child as usize) else {
                            continue;
                        };
                        if clo != u32::MAX {
                            lo = lo.min(clo);
                            hi = hi.max(chi);
                        }
                    }
                }
                ranges[index] = (lo, hi);
            }
        }
        for (join_index, (lo, hi)) in ranges.iter().copied().enumerate() {
            if lo == u32::MAX {
                continue;
            }
            let owner = self
                .effect_sites
                .get(lo as usize)
                .ok_or(Error::InvalidHandle)?
                .owner;
            let group_start = self.effect_sites.partition_point(|site| site.owner < owner);
            let group_end = group_start
                + self.effect_sites[group_start..].partition_point(|site| site.owner == owner);
            if lo != group_start as u32 || hi >= group_end as u32 {
                continue;
            }
            if self
                .effect_sites
                .get(hi as usize)
                .is_none_or(|site| site.owner != owner)
            {
                continue;
            }
            let bits = if self.effect_sites.is_empty() {
                0
            } else {
                usize::BITS as usize - self.effect_sites.len().leading_zeros() as usize
            };
            tx.charge(1 + bits.saturating_mul(3))?;
            let assigned = self.effect_sites[group_start..group_end]
                .partition_point(|site| site.prefix != u32::MAX);
            let first = group_start + assigned;
            if first > hi as usize {
                continue;
            }
            tx.charge(hi as usize - first + 1)?;
            for site_index in first..=hi as usize {
                self.effect_sites[site_index].prefix = join_index as u32;
            }
        }
        let count = self.effect_sites.len();
        tx.charge(count)?;
        for site in &mut self.effect_sites {
            if site.prefix == u32::MAX {
                return Err(Error::InvalidHandle);
            }
            let join = tx
                .joins()
                .get(site.prefix as usize)
                .ok_or(Error::InvalidHandle)?;
            site.prefix_span = join.origin.span.clone();
            site.prefix_result = Some(join.result);
        }
        Ok(())
    }

    #[inline(never)]
    fn build_collection_metadata(
        &mut self,
        tx: &mut Transaction<'_>,
        anchor: Expr<'_>,
        revision: u32,
    ) -> Result<(), Error> {
        let expression_count = anchor.arena_expressions().len();
        tx.charge(expression_count)?;
        let mut candidates: Vec<u32> = Vec::new();
        for expression in anchor.arena_expressions() {
            if !matches!(expression.kind(), Expression::Apply(..)) {
                continue;
            }
            let recognized = {
                let graph = tx.graph();
                self.collection_base(expression, graph, revision).is_some()
            };
            if recognized {
                tx.charge(1)?;
                candidates.try_reserve(1).map_err(|_| Error::Allocation)?;
                candidates.push(expression.index() as u32);
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        let (definitions, capture_flags) = self.build_collection_discovery(tx, anchor)?;
        let mut entries: Vec<CollectionEntry> = Vec::new();
        entries
            .try_reserve_exact(candidates.len())
            .map_err(|_| Error::Allocation)?;
        tx.charge(candidates.len())?;
        for &expression_index in &candidates {
            let expression = anchor
                .arena_expr(expression_index as usize)
                .ok_or(Error::InvalidHandle)?;
            let Some(entry) = self.build_collection_entry(
                tx,
                anchor,
                expression,
                &definitions,
                &capture_flags,
                revision,
            )?
            else {
                continue;
            };
            entries.push(entry);
        }
        if entries.is_empty() {
            return Ok(());
        }
        self.collection_entries = entries;
        Ok(())
    }

    #[inline(never)]
    fn build_collection_discovery(
        &mut self,
        tx: &mut Transaction<'_>,
        anchor: Expr<'_>,
    ) -> Result<(Vec<DefinitionIndex>, Vec<u8>), Error> {
        #[derive(Clone, Copy)]
        enum EventKind {
            Boundary {
                body: u32,
                func_start: usize,
                func_end: usize,
            },
            Name {
                binding_start: usize,
                binding_end: usize,
            },
        }
        #[derive(Clone, Copy)]
        struct Event {
            start: usize,
            end: usize,
            kind: EventKind,
            order: u32,
        }
        impl Event {
            fn is_boundary(self) -> bool {
                matches!(self.kind, EventKind::Boundary { .. })
            }
            fn function_len(self) -> usize {
                match self.kind {
                    EventKind::Boundary {
                        func_start,
                        func_end,
                        ..
                    } => func_end.saturating_sub(func_start),
                    EventKind::Name { .. } => 0,
                }
            }
        }
        #[derive(Clone, Copy)]
        struct NodeInfo {
            body: u32,
            body_end: usize,
            func_start: usize,
            func_end: usize,
            parent: Option<u32>,
        }

        let expression_count = anchor.arena_expressions().len();
        let definition_count = anchor.arena_definitions().len();
        tx.charge(definition_count)?;
        let mut definitions = Vec::new();
        definitions
            .try_reserve_exact(definition_count)
            .map_err(|_| Error::Allocation)?;
        let mut events: Vec<Event> = Vec::new();
        for (index, definition) in anchor.arena_definitions().enumerate() {
            let span = &definition.binder.span;
            definitions.push(DefinitionIndex {
                start: span.start,
                end: span.end,
                index: index as u32,
            });
            if !definition.parameters.is_empty() {
                let body_span = definition.body.span();
                tx.charge(1)?;
                events.try_reserve(1).map_err(|_| Error::Allocation)?;
                events.push(Event {
                    start: body_span.start,
                    end: body_span.end,
                    kind: EventKind::Boundary {
                        body: definition.body.index() as u32,
                        func_start: definition.span.start,
                        func_end: definition.span.end,
                    },
                    order: index as u32,
                });
            }
        }
        if definitions.len() > 1 {
            let bits = usize::BITS as usize - definitions.len().leading_zeros() as usize;
            tx.charge(definitions.len().saturating_mul(bits.saturating_add(1)))?;
            definitions.sort_unstable_by_key(|entry| (entry.start, entry.end, entry.index));
        }
        tx.charge(expression_count)?;
        for expression in anchor.arena_expressions() {
            match expression.kind() {
                Expression::Func(_, body) => {
                    let body_span = body.span();
                    tx.charge(1)?;
                    events.try_reserve(1).map_err(|_| Error::Allocation)?;
                    events.push(Event {
                        start: body_span.start,
                        end: body_span.end,
                        kind: EventKind::Boundary {
                            body: body.index() as u32,
                            func_start: expression.span().start,
                            func_end: expression.span().end,
                        },
                        order: expression.index() as u32,
                    });
                }
                Expression::Name(_) => {
                    let binding_span = {
                        let Some(fact) = self
                            .facts
                            .get(expression.index())
                            .and_then(|fact| fact.as_ref())
                        else {
                            continue;
                        };
                        let Some(reference) = fact.reference else {
                            continue;
                        };
                        let graph = tx.graph();
                        let Ok(instance) = graph.instance(reference) else {
                            continue;
                        };
                        let Some(binding) = self.binding(instance.binding) else {
                            continue;
                        };
                        if binding.top_level {
                            continue;
                        }
                        Some(binding.span.clone())
                    };
                    if let Some(span) = binding_span {
                        tx.charge(1)?;
                        events.try_reserve(1).map_err(|_| Error::Allocation)?;
                        events.push(Event {
                            start: expression.span().start,
                            end: expression.span().end,
                            kind: EventKind::Name {
                                binding_start: span.start,
                                binding_end: span.end,
                            },
                            order: expression.index() as u32,
                        });
                    }
                }
                _ => {}
            }
        }
        if events.len() > 1 {
            let bits = usize::BITS as usize - events.len().leading_zeros() as usize;
            tx.charge(events.len().saturating_mul(bits.saturating_add(2)))?;
            events.sort_unstable_by(|a, b| {
                a.start
                    .cmp(&b.start)
                    .then_with(|| b.end.cmp(&a.end))
                    .then_with(|| b.is_boundary().cmp(&a.is_boundary()))
                    .then_with(|| b.function_len().cmp(&a.function_len()))
                    .then_with(|| a.order.cmp(&b.order))
            });
        }
        tx.charge(expression_count)?;
        let mut capture_flags = Vec::new();
        capture_flags
            .try_reserve_exact(expression_count)
            .map_err(|_| Error::Allocation)?;
        capture_flags.resize(expression_count, 0u8);
        let mut nodes: Vec<NodeInfo> = Vec::new();
        let mut diff: Vec<i64> = Vec::new();
        let mut active: Vec<u32> = Vec::new();
        for event in events {
            while let Some(&node_id) = active.last() {
                if nodes[node_id as usize].body_end <= event.start {
                    active.pop();
                } else {
                    break;
                }
            }
            match event.kind {
                EventKind::Boundary {
                    body,
                    func_start,
                    func_end,
                } => {
                    tx.charge(3)?;
                    let parent = active.last().copied();
                    let id = u32::try_from(nodes.len()).map_err(|_| Error::InvalidHandle)?;
                    nodes.try_reserve(1).map_err(|_| Error::Allocation)?;
                    nodes.push(NodeInfo {
                        body,
                        body_end: event.end,
                        func_start,
                        func_end,
                        parent,
                    });
                    diff.try_reserve(1).map_err(|_| Error::Allocation)?;
                    diff.push(0);
                    active.try_reserve(1).map_err(|_| Error::Allocation)?;
                    active.push(id);
                }
                EventKind::Name {
                    binding_start,
                    binding_end,
                } => {
                    let count = active.len();
                    if count == 0 {
                        continue;
                    }
                    let bits = usize::BITS as usize - count.leading_zeros() as usize;
                    tx.charge(1 + bits)?;
                    let mut lo = 0usize;
                    let mut hi = count;
                    while lo < hi {
                        let mid = (lo + hi) / 2;
                        let node = nodes[active[mid] as usize];
                        let contains =
                            node.func_start <= binding_start && node.func_end >= binding_end;
                        if contains {
                            lo = mid + 1;
                        } else {
                            hi = mid;
                        }
                    }
                    let contained = lo;
                    if contained < count {
                        let u = active[count - 1];
                        diff[u as usize] += 1;
                        if contained > 0 {
                            let w = active[contained - 1];
                            diff[w as usize] -= 1;
                        }
                    }
                }
            }
        }
        tx.charge(nodes.len())?;
        for id in (0..nodes.len()).rev() {
            let value = diff[id];
            if value > 0 {
                capture_flags[nodes[id].body as usize] = 1;
            }
            if let Some(parent) = nodes[id].parent {
                diff[parent as usize] += value;
            }
        }
        Ok((definitions, capture_flags))
    }

    fn lookup_definition(
        &self,
        tx: &mut Transaction<'_>,
        definitions: &[DefinitionIndex],
        span: &Span,
    ) -> Result<Option<u32>, Error> {
        let bits = if definitions.is_empty() {
            0
        } else {
            usize::BITS as usize - definitions.len().leading_zeros() as usize
        };
        tx.charge(1 + bits)?;
        let mut lo = 0usize;
        let mut hi = definitions.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            let entry = definitions[mid];
            if (entry.start, entry.end) < (span.start, span.end) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let Some(entry) = definitions.get(lo).copied() else {
            return Ok(None);
        };
        Ok((entry.start == span.start && entry.end == span.end).then_some(entry.index))
    }

    fn unwrap_group_charged<'a>(
        &self,
        tx: &mut Transaction<'_>,
        mut expression: Expr<'a>,
    ) -> Result<Expr<'a>, Error> {
        while let Expression::Group(child) = expression.kind() {
            tx.charge(1)?;
            expression = child;
        }
        Ok(expression)
    }

    fn callback_function_charged<'a>(
        &self,
        tx: &mut Transaction<'_>,
        expression: Expr<'a>,
    ) -> Result<Option<(Expr<'a>, Expr<'a>)>, Error> {
        let mut expression = expression;
        loop {
            expression = self.unwrap_group_charged(tx, expression)?;
            match expression.kind() {
                Expression::Func(_, body) => return Ok(Some((expression, body))),
                Expression::Let(_, tail) => {
                    tx.charge(1)?;
                    expression = tail;
                }
                _ => return Ok(None),
            }
        }
    }

    fn build_collection_entry<'a>(
        &'a self,
        tx: &mut Transaction<'_>,
        anchor: Expr<'a>,
        expression: Expr<'a>,
        definitions: &[DefinitionIndex],
        capture_flags: &[u8],
        revision: u32,
    ) -> Result<Option<CollectionEntry>, Error> {
        let base = {
            let graph = tx.graph();
            self.collection_base(expression, graph, revision)
                .map(|(declaration, arguments, _)| {
                    let count = arguments.len();
                    let expected = callback_index(declaration.kind).filter(|&index| index < count);
                    let argument =
                        expected
                            .and_then(|index| arguments.get(index))
                            .map(|argument| CallbackArgumentData {
                                expression: argument.expression.index() as u32,
                                judgment: argument.judgment,
                            });
                    (declaration.kind, expected, argument)
                })
        };
        let Some((kind, expected, argument)) = base else {
            return Ok(None);
        };
        if expected.is_some() {
            let Some(argument) = argument else {
                return Ok(None);
            };
            let Some(cache) =
                self.build_callback_cache(tx, anchor, argument, kind, definitions, capture_flags)?
            else {
                return Ok(None);
            };
            Ok(Some(CollectionEntry {
                expression: expression.index() as u32,
                kind,
                callback: Some(cache),
            }))
        } else {
            Ok(Some(CollectionEntry {
                expression: expression.index() as u32,
                kind,
                callback: None,
            }))
        }
    }

    fn build_callback_cache<'a>(
        &'a self,
        tx: &mut Transaction<'_>,
        anchor: Expr<'a>,
        argument: CallbackArgumentData,
        declaration: PinnedKind,
        definitions: &[DefinitionIndex],
        capture_flags: &[u8],
    ) -> Result<Option<CallbackCache>, Error> {
        let Some((callback_kind, _, _, _)) = policy(declaration) else {
            return Ok(None);
        };
        let argument_expression = anchor
            .arena_expr(argument.expression as usize)
            .ok_or(Error::InvalidHandle)?;
        let mut inner = argument_expression;
        while let Expression::Group(child) = inner.kind() {
            tx.charge(1)?;
            inner = child;
        }
        let mut body: Option<Expr<'a>> = None;
        let mut syntax = SyntaxCache::None;
        let mut function_span: Option<Span> = None;
        let mut issue: Option<CallbackTargetIssue> = None;
        let mut named: Option<NamedCallbackCache> = None;
        let mut formals: Option<Parameters> = None;
        match inner.kind() {
            Expression::Func(_, body_expr) => {
                body = Some(body_expr);
                syntax = SyntaxCache::Func(inner.index() as u32);
                function_span = Some(inner.span());
                if let Some(fact) = self.facts.get(inner.index()).and_then(|fact| fact.as_ref()) {
                    if let Detail::Literal(parameters) = fact.detail {
                        formals = Some(parameters);
                    }
                }
            }
            Expression::Name(_) => {
                let Some(fact) = self
                    .facts
                    .get(argument_expression.index())
                    .and_then(|fact| fact.as_ref())
                else {
                    return Ok(None);
                };
                let Some(reference) = fact.reference else {
                    return Ok(None);
                };
                let resolved = {
                    let graph = tx.graph();
                    let Ok(instance) = graph.instance(reference) else {
                        return Ok(None);
                    };
                    let Some(declaration_id) = self.declaration(graph, instance.binding) else {
                        return Ok(None);
                    };
                    (instance.id, instance.binding, declaration_id)
                };
                named = Some(NamedCallbackCache {
                    instance: resolved.0,
                    binding: resolved.1,
                    declaration: resolved.2,
                });
                if let Some(source) = self.binding(resolved.2) {
                    if let BindingKind::Function { parameters } = source.kind {
                        formals = Some(parameters);
                        if let Some(index) =
                            self.lookup_definition(tx, definitions, &source.span)?
                        {
                            let definition = anchor
                                .arena_definition(index as usize)
                                .ok_or(Error::InvalidHandle)?;
                            if !definition.parameters.is_empty() {
                                syntax = SyntaxCache::Definition(index);
                                body = Some(definition.body);
                                function_span = Some(definition.span);
                            } else {
                                let function = self.unwrap_group_charged(tx, definition.body)?;
                                if let Expression::Func(_, body_expr) = function.kind() {
                                    syntax = SyntaxCache::Func(function.index() as u32);
                                    body = Some(body_expr);
                                    function_span = Some(function.span());
                                }
                            }
                        }
                    } else if let Some(index) =
                        self.lookup_definition(tx, definitions, &source.span)?
                    {
                        let definition = anchor
                            .arena_definition(index as usize)
                            .ok_or(Error::InvalidHandle)?;
                        let body_expr = self.unwrap_group_charged(tx, definition.body)?;
                        issue = Some(match body_expr.kind() {
                            Expression::Apply(..) => CallbackTargetIssue::PartialApplication,
                            Expression::If(..) | Expression::Let(..) => {
                                CallbackTargetIssue::Computed
                            }
                            _ => CallbackTargetIssue::Other,
                        });
                    } else {
                        issue = Some(CallbackTargetIssue::Other);
                    }
                }
            }
            Expression::Apply(..) => {
                issue = Some(CallbackTargetIssue::PartialApplication);
            }
            _ => {
                issue = Some(CallbackTargetIssue::Computed);
                if let Some((function, body_expr)) = self.callback_function_charged(tx, inner)? {
                    body = Some(body_expr);
                    syntax = SyntaxCache::Func(function.index() as u32);
                    function_span = Some(function.span());
                    if let Some(fact) = self
                        .facts
                        .get(function.index())
                        .and_then(|fact| fact.as_ref())
                    {
                        if let Detail::Literal(parameters) = fact.detail {
                            formals = Some(parameters);
                        }
                    }
                }
            }
        }
        if let Some(body_expr) = body {
            if self
                .facts
                .get(body_expr.index())
                .and_then(|fact| fact.as_ref())
                .is_none()
            {
                return Ok(None);
            }
        }
        let roles = callback_kind.roles();
        let formals_slice = match formals {
            Some(parameters) => match self.parameters.get(parameters.range()) {
                Some(slice) => Some(slice),
                None => return Ok(None),
            },
            None => None,
        };
        let syntax_slice = match syntax {
            SyntaxCache::None => None,
            SyntaxCache::Func(index) => {
                let Some(expression) = anchor.arena_expr(index as usize) else {
                    return Ok(None);
                };
                match expression.kind() {
                    Expression::Func(params, _) => Some(params),
                    _ => return Ok(None),
                }
            }
            SyntaxCache::Definition(index) => {
                let Some(definition) = anchor.arena_definition(index as usize) else {
                    return Ok(None);
                };
                if definition.parameters.is_empty() {
                    return Ok(None);
                }
                Some(definition.parameters)
            }
        };
        if formals_slice.is_some_and(|facts| facts.len() != roles.len())
            || syntax_slice.is_some_and(|params| params.len() != roles.len())
        {
            return Ok(None);
        }
        tx.charge(roles.len().saturating_mul(2))?;
        let valid_signature = {
            let graph = tx.graph();
            callback_signature(
                graph,
                argument.judgment.ty,
                callback_kind,
                formals_slice,
                syntax_slice,
            )
            .and_then(|(params, _, _)| {
                for index in 0..roles.len() {
                    params.get(index)?;
                }
                Some(())
            })
            .is_some()
        };
        if !valid_signature {
            return Ok(None);
        }
        let capture = match (body, function_span.as_ref()) {
            (Some(body_expr), Some(_)) => {
                capture_flags.get(body_expr.index()).copied().unwrap_or(0) != 0
            }
            _ => false,
        };
        let (sites_start, sites_len) = match body {
            Some(body_expr) => {
                let owner = body_expr.index() as u32;
                let start = self.effect_sites.partition_point(|site| site.owner < owner);
                let rest = &self.effect_sites[start..];
                let len = rest.partition_point(|site| site.owner == owner);
                let bits = if self.effect_sites.is_empty() {
                    0
                } else {
                    usize::BITS as usize - self.effect_sites.len().leading_zeros() as usize
                };
                tx.charge(1 + bits.saturating_mul(2))?;
                (
                    u32::try_from(start).map_err(|_| Error::InvalidHandle)?,
                    u32::try_from(len).map_err(|_| Error::InvalidHandle)?,
                )
            }
            None => (0, 0),
        };
        Ok(Some(CallbackCache {
            issue,
            named,
            body: body.map(|expression| expression.index() as u32),
            syntax,
            formals,
            capture,
            sites_start,
            sites_len,
        }))
    }

    fn collection_base<'a>(
        &'a self,
        expr: Expr<'a>,
        graph: &'a Graph,
        revision: u32,
    ) -> Option<(
        Pinned<'a>,
        CollectionArguments<'a>,
        Option<CollectionInvocation<'a>>,
    )> {
        let Expression::Apply(callee, args) = expr.kind() else {
            return None;
        };
        if self.pinned.is_empty() {
            return None;
        }
        let parent = self.facts.get(expr.index())?.as_ref()?;
        if parent.judgment.evaluation != parent.effect.row() {
            return None;
        }
        let declaration = self.pinned_callee(graph, callee)?;
        let count = args.iter().len();
        if count == 0 || count > arity(declaration.kind) {
            return None;
        }
        let arguments = CollectionArguments {
            expr,
            args,
            facts: &self.facts,
            stages: &self.stages,
            joins: graph.joins(),
            revision,
            remaining: 0..count,
        };
        for index in 0..count {
            arguments.get(index)?;
        }
        let last = arguments.get(count - 1)?;
        if last.prefix != parent.effect || last.application.result != parent.judgment {
            return None;
        }
        let invocation = if count == arity(declaration.kind) {
            let previous = arguments.get(count - 2)?;
            let JoinSource::Join { index, .. } = last.application.effect.source() else {
                return None;
            };
            let join = graph.joins().get(index as usize)?;
            let latent_effect = join.right;
            let JoinSource::Join {
                index: inner_index, ..
            } = join.left.source()
            else {
                return None;
            };
            let inner = graph.joins().get(inner_index as usize)?;
            if join.result != last.application.effect
                || join.result != parent.effect
                || join.result.row() != last.application.result.evaluation
                || join.origin.source != revision
                || join.origin.span != last.application.span
                || last.application.span != expr.span()
                || last.application.result != parent.judgment
                || join.right.row() != last.application.latent
                || inner.result != join.left
                || inner.origin != join.origin
                || inner.left != previous.prefix
                || inner.right != last.effect
                || inner.result.row() != join.left.row()
            {
                return None;
            }
            Some(CollectionInvocation {
                application: last.application,
                join,
                latent_effect,
                prefix: join.result,
            })
        } else {
            None
        };
        Some((declaration, arguments, invocation))
    }

    pub(super) fn collection<'a>(
        &'a self,
        expr: Expr<'a>,
        graph: &'a Graph,
        revision: u32,
    ) -> Option<CollectionCall<'a>> {
        let slot = self
            .collection_entries
            .binary_search_by_key(&(expr.index() as u32), |entry| entry.expression)
            .ok()?;
        let entry = self.collection_entries.get(slot)?;
        let (declaration, arguments, invocation) = self.collection_base(expr, graph, revision)?;
        if entry.kind != declaration.kind {
            return None;
        }
        let count = arguments.len();
        let mut callback = match callback_index(declaration.kind) {
            Some(index) if index < count => {
                let cache = entry.callback.as_ref()?;
                Some(self.callback_schema_cached(
                    expr,
                    &arguments,
                    declaration.kind,
                    index,
                    graph,
                    revision,
                    cache,
                )?)
            }
            _ => None,
        };
        if let (Some(invocation), Some(callback)) = (&invocation, &mut callback) {
            callback.latent = invocation.latent_effect.row();
            callback.result.evaluation = callback.latent;
        }
        Some(CollectionCall {
            expr,
            span: expr.span(),
            declaration,
            arguments,
            prefix: self.facts.get(expr.index())?.as_ref()?.effect,
            invocation,
            callback,
        })
    }

    fn pinned_callee<'a>(&'a self, graph: &Graph, callee: Expr<'_>) -> Option<Pinned<'a>> {
        let fact = self.facts.get(callee.index())?.as_ref()?;
        let instance = graph.instance(fact.reference?).ok()?;
        let declaration = self.declaration(graph, instance.binding)?;
        let registered = self.pinned.get(declaration.index as usize)?;
        let (_, origin, _) = graph.initializer(declaration).ok()?;
        if registered.id == declaration && registered.declaration.origin == *origin {
            Some(Pinned {
                id: registered.id,
                kind: registered.declaration.kind,
                origin: &registered.declaration.origin,
            })
        } else {
            None
        }
    }

    fn declaration(&self, graph: &Graph, id: BindingId) -> Option<BindingId> {
        graph.original(id).ok()
    }

    #[allow(clippy::too_many_arguments)]
    fn callback_schema_cached<'a>(
        &'a self,
        outer: Expr<'a>,
        arguments: &CollectionArguments<'a>,
        declaration: PinnedKind,
        callback_index: usize,
        graph: &'a Graph,
        revision: u32,
        cache: &CallbackCache,
    ) -> Option<CallbackSchema<'a>> {
        let (kind, order, count, stop) = policy(declaration)?;
        let argument = arguments.get(callback_index)?;
        let formals = match cache.formals {
            Some(parameters) => Some(self.parameters.get(parameters.range())?),
            None => None,
        };
        let syntax: Option<&'a [Parameter]> = match cache.syntax {
            SyntaxCache::None => None,
            SyntaxCache::Func(index) => {
                let expression = outer.arena_expr(index as usize)?;
                let Expression::Func(params, body) = expression.kind() else {
                    return None;
                };
                if cache.body != Some(body.index() as u32) {
                    return None;
                }
                Some(params)
            }
            SyntaxCache::Definition(index) => {
                let definition = outer.arena_definition(index as usize)?;
                if definition.parameters.is_empty()
                    || cache.body != Some(definition.body.index() as u32)
                {
                    return None;
                }
                Some(definition.parameters)
            }
        };
        let body_expr = match cache.body {
            Some(index) => {
                let expression = outer.arena_expr(index as usize)?;
                self.facts.get(expression.index())?.as_ref()?;
                Some(expression)
            }
            None => None,
        };
        let roles = kind.roles();
        if formals.is_some_and(|facts| facts.len() != roles.len())
            || syntax.is_some_and(|params| params.len() != roles.len())
        {
            return None;
        }
        let capture = cache.capture;
        let (params, result, latent) =
            callback_signature(graph, argument.judgment.ty, kind, formals, syntax)?;
        for index in 0..roles.len() {
            params.get(index)?;
        }
        let target = if let Some(issue) = cache.issue {
            CallbackTarget::Unsupported {
                expression: argument.expression,
                reason: if capture {
                    CallbackTargetIssue::Capture
                } else {
                    issue
                },
            }
        } else if let Some(named) = cache.named {
            let fact = self.facts.get(argument.expression.index())?.as_ref()?;
            let instance = graph.instance(fact.reference?).ok()?;
            if instance.id != named.instance || instance.binding != named.binding {
                return None;
            }
            let declaration = self.declaration(graph, instance.binding)?;
            if declaration != named.declaration {
                return None;
            }
            let origin = graph.initializer(declaration).ok()?.1;
            if capture {
                CallbackTarget::Unsupported {
                    expression: argument.expression,
                    reason: CallbackTargetIssue::Capture,
                }
            } else {
                CallbackTarget::Reference {
                    expression: argument.expression,
                    instance: named.instance,
                    binding: named.binding,
                    declaration,
                    origin,
                    formals,
                    body: body_expr,
                    parameters: params.clone(),
                }
            }
        } else if capture {
            CallbackTarget::Unsupported {
                expression: argument.expression,
                reason: CallbackTargetIssue::Capture,
            }
        } else {
            CallbackTarget::Literal {
                expression: argument.expression,
                span: argument.span.clone(),
                body: body_expr?,
                parameters: params.clone(),
            }
        };
        let construction = CallbackConstruction {
            expression: argument.expression,
            judgment: argument.judgment,
            effect: argument.effect,
            prefix: argument.prefix,
            application: argument.application,
        };
        let uses = self
            .operations
            .as_ref()
            .map(|operations| operations.uses.as_slice());
        let start = cache.sites_start as usize;
        let end = start.checked_add(cache.sites_len as usize)?;
        let sites = self.effect_sites.get(start..end)?;
        let sites = CallbackEffectSites::new(
            outer,
            body_expr,
            sites,
            &self.facts,
            uses,
            graph.joins(),
            revision,
        );
        Some(CallbackSchema {
            kind,
            order,
            count,
            stop,
            expression: argument.expression,
            span: argument.span,
            target,
            construction,
            parameters: params,
            result,
            latent,
            sites,
        })
    }
}

fn callback_signature<'a>(
    graph: &'a Graph,
    ty: Ty,
    kind: CallbackKind,
    formals: Option<&'a [ParameterFact]>,
    syntax: Option<&'a [Parameter]>,
) -> Option<(CallbackParameters<'a>, Judgment, Row)> {
    let roles = kind.roles();
    let mut current = ty;
    let mut last = None;
    for _ in roles {
        let Shape::Arrow { latent, result, .. } = graph.shape(current)? else {
            return None;
        };
        last = Some((latent, result));
        current = result;
    }
    let (latent, result_ty) = last?;
    Some((
        CallbackParameters {
            ty,
            kind,
            graph,
            formals,
            syntax,
            remaining: 0..roles.len(),
        },
        Judgment {
            ty: result_ty,
            evaluation: latent,
        },
        latent,
    ))
}
