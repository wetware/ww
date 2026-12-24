//! Read checked pinned collection applications, ordered arguments, exact
//! invocation joins, callback schemas and static callback effect sites.
use super::{
    Application, BindingKind, Detail, Fact, OperationUse, ParameterFact, Pinned, PinnedKind, Tables,
};
use crate::types::{
    BindingId, Graph, InstanceId, Join, JoinOperand, JoinSource, Judgment, Origin, Row, Shape, Ty,
};
use crate::{Definition, Expr, Expression, Parameter, Span};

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
    Named {
        expression: Expr<'a>,
        span: Span,
        instance: InstanceId,
        binding: BindingId,
        declaration: BindingId,
        origin: &'a Origin,
        body: Option<Expr<'a>>,
        parameters: CallbackParameters<'a>,
    },
    Unsupported(CallbackTargetIssue),
}

/// One static operation occurrence inside the callback latent body.
pub struct CallbackEffectSite<'a> {
    pub expression: Expr<'a>,
    pub span: Span,
    /// Exact operation-effect occurrence (`OperationUse.effect`).
    pub effect: JoinOperand,
    /// The join record at this operation occurrence.
    pub join: &'a Join,
    /// The exact operation occurrence.
    pub operation: &'a OperationUse,
    /// Exact body effect occurrence covering static occurrences through this
    /// site in checker join order.
    pub prefix: JoinOperand,
}

/// Allocation-free ordered view of static callback body operation sites.
#[derive(Clone)]
pub struct CallbackEffectSites<'a> {
    outer: Expr<'a>,
    body: Option<Expr<'a>>,
    facts: &'a [Option<Fact>],
    uses: Option<&'a [OperationUse]>,
    joins: &'a [Join],
    revision: u32,
    count: usize,
    remaining: std::ops::Range<usize>,
}

impl<'a> CallbackEffectSites<'a> {
    fn new(
        outer: Expr<'a>,
        body: Option<Expr<'a>>,
        facts: &'a [Option<Fact>],
        uses: Option<&'a [OperationUse]>,
        joins: &'a [Join],
        revision: u32,
    ) -> Self {
        let mut sites = Self {
            outer,
            body,
            facts,
            uses,
            joins,
            revision,
            count: 0,
            remaining: 0..0,
        };
        sites.count = sites.count_sites();
        sites.remaining = 0..sites.count;
        sites
    }

    fn hidden_in_nested_function(&self, body: Span, span: &Span) -> bool {
        self.outer.arena_expressions().any(|candidate| {
            if !matches!(candidate.kind(), Expression::Func(..)) {
                return false;
            }
            let candidate = candidate.span();
            candidate.start >= body.start
                && candidate.end <= body.end
                && candidate.start <= span.start
                && candidate.end >= span.end
        })
    }

    fn valid_site(
        &self,
        use_index: usize,
        operation: &OperationUse,
    ) -> Option<(Expr<'a>, &'a Join)> {
        let body = self.body?.span();
        if operation.span.start < body.start || operation.span.end > body.end {
            return None;
        }
        if self.hidden_in_nested_function(body.clone(), &operation.span) {
            return None;
        }
        let expression = self.outer.arena_expressions().find(|expression| {
            if expression.span() != operation.span {
                return false;
            }
            self.facts
                .get(expression.index())
                .and_then(|fact| fact.as_ref())
                .is_some_and(
                    |fact| matches!(fact.detail, Detail::Perform(index) if index == use_index),
                )
        })?;
        let fact = self.facts.get(expression.index())?.as_ref()?;
        if fact.effect != operation.effect || fact.judgment != operation.result {
            return None;
        }
        let JoinSource::Join { index, .. } = operation.effect.source() else {
            return None;
        };
        let join = self.joins.get(index as usize)?;
        if join.result != operation.effect
            || join.origin.source != self.revision
            || join.origin.span != operation.span
            || join.result.row() != fact.judgment.evaluation
        {
            return None;
        }
        Some((expression, join))
    }

    fn nth_valid(&self, wanted: usize) -> Option<(usize, &'a OperationUse, Expr<'a>, &'a Join)> {
        let uses = self.uses?;
        let mut found = 0;
        for (use_index, operation) in uses.iter().enumerate() {
            let Some((expression, join)) = self.valid_site(use_index, operation) else {
                continue;
            };
            if found == wanted {
                return Some((use_index, operation, expression, join));
            }
            found += 1;
        }
        None
    }

    fn count_sites(&self) -> usize {
        let Some(uses) = self.uses else {
            return 0;
        };
        let mut count = 0;
        for (use_index, operation) in uses.iter().enumerate() {
            if self.valid_site(use_index, operation).is_some() {
                count += 1;
            }
        }
        count
    }

    fn prefix_for(&self, index: usize) -> Option<JoinOperand> {
        let body = self.body?;
        let body_span = body.span();
        let mut best_without_later: Option<(usize, Span, JoinOperand)> = None;
        let mut best_any: Option<(usize, Span, JoinOperand)> = None;
        for candidate in self.outer.arena_expressions() {
            let span = candidate.span();
            if span.start < body_span.start || span.end > body_span.end {
                continue;
            }
            if matches!(candidate.kind(), Expression::Func(..)) {
                continue;
            }
            let mut contains = true;
            for site in 0..=index {
                let Some((_, _, expression, _)) = self.nth_valid(site) else {
                    contains = false;
                    break;
                };
                let site_span = expression.span();
                if span.start > site_span.start || span.end < site_span.end {
                    contains = false;
                    break;
                }
            }
            if !contains {
                continue;
            }
            let Some(fact) = self.facts.get(candidate.index()).and_then(|f| f.as_ref()) else {
                continue;
            };
            let mut later = false;
            for site in index + 1..self.count {
                let Some((_, _, expression, _)) = self.nth_valid(site) else {
                    continue;
                };
                let site_span = expression.span();
                if span.start <= site_span.start && span.end >= site_span.end {
                    later = true;
                    break;
                }
            }
            let length = span.end - span.start;
            if !later
                && best_without_later
                    .as_ref()
                    .is_none_or(|(best_len, _, _)| length < *best_len)
            {
                best_without_later = Some((length, span.clone(), fact.effect));
            }
            if best_any
                .as_ref()
                .is_none_or(|(best_len, _, _)| length < *best_len)
            {
                best_any = Some((length, span, fact.effect));
            }
        }
        best_without_later.or(best_any).map(|(_, _, effect)| effect)
    }

    /// Constant-time bounds check; site materialization scans the retained
    /// operation list and arena without allocation.
    pub fn get(&self, index: usize) -> Option<CallbackEffectSite<'a>> {
        if index >= self.count {
            return None;
        }
        let (_, operation, expression, join) = self.nth_valid(index)?;
        let prefix = self.prefix_for(index)?;
        Some(CallbackEffectSite {
            expression,
            span: operation.span.clone(),
            effect: operation.effect,
            join,
            operation,
            prefix,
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

impl Tables {
    pub(super) fn collection<'a>(
        &'a self,
        expr: Expr<'a>,
        graph: &'a Graph,
        revision: u32,
    ) -> Option<CollectionCall<'a>> {
        let Expression::Apply(callee, args) = expr.kind() else {
            return None;
        };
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
        let mut callback = match callback_index(declaration.kind) {
            Some(index) if index < count => Some(self.callback_schema(
                expr,
                &arguments,
                declaration.kind,
                index,
                graph,
                revision,
            )?),
            _ => None,
        };
        if let (Some(invocation), Some(callback)) = (&invocation, &mut callback) {
            // The saturated invocation carries the exact latent row exposed by
            // the declaration's final arrow; the callback arrow row is linked
            // by a checker equality constraint and can be the other winner.
            callback.latent = invocation.latent_effect.row();
            callback.result.evaluation = callback.latent;
        }
        Some(CollectionCall {
            expr,
            span: expr.span(),
            declaration,
            arguments,
            prefix: parent.effect,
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

    fn declaration(&self, graph: &Graph, mut id: BindingId) -> Option<BindingId> {
        let limit = self.bindings.len() + self.pinned.len() + 4;
        for _ in 0..limit {
            let (_, _, alias) = graph.initializer(id).ok()?;
            match alias {
                Some(next) => id = next,
                None => return Some(id),
            }
        }
        None
    }

    fn callback_schema<'a>(
        &'a self,
        outer: Expr<'a>,
        arguments: &CollectionArguments<'a>,
        declaration: PinnedKind,
        callback_index: usize,
        graph: &'a Graph,
        revision: u32,
    ) -> Option<CallbackSchema<'a>> {
        let (kind, order, count, stop) = policy(declaration)?;
        let argument = arguments.get(callback_index)?;
        let mut inner = argument.expression;
        while let Expression::Group(child) = inner.kind() {
            inner = child;
        }
        let mut body = None;
        let mut formals = None;
        let mut syntax = None;
        let mut function_span = None;
        let mut issue = None;
        let mut named = None;
        match inner.kind() {
            Expression::Func(params, body_expr) => {
                body = Some(body_expr);
                syntax = Some(params);
                function_span = Some(inner.span());
                if let Some(fact) = self.facts.get(inner.index()).and_then(|fact| fact.as_ref()) {
                    if let Detail::Literal(parameters) = fact.detail {
                        formals = self.parameters.get(parameters.range());
                    }
                }
            }
            Expression::Name(_) => {
                let fact = self.facts.get(argument.expression.index())?.as_ref()?;
                let instance = graph.instance(fact.reference?).ok()?;
                let binding = instance.binding;
                let declaration = self.declaration(graph, binding)?;
                let origin = graph.initializer(declaration).ok()?.1;
                if let Some(source) = self.binding(declaration) {
                    if let BindingKind::Function { parameters } = source.kind {
                        formals = self.parameters.get(parameters.range());
                        if let Some(definition) = outer
                            .arena_definitions()
                            .find(|definition| definition.binder.span == source.span)
                        {
                            let (params, body_expr, span) = function_parts(definition);
                            syntax = params;
                            body = body_expr;
                            function_span = Some(span);
                        }
                    } else {
                        let definition = outer
                            .arena_definitions()
                            .find(|definition| definition.binder.span == source.span);
                        issue = Some(match definition {
                            Some(definition) => match unwrap_group(definition.body).kind() {
                                Expression::Apply(..) => CallbackTargetIssue::PartialApplication,
                                Expression::If(..) | Expression::Let(..) => {
                                    CallbackTargetIssue::Computed
                                }
                                _ => CallbackTargetIssue::Other,
                            },
                            None => CallbackTargetIssue::Other,
                        });
                    }
                }
                named = Some((
                    argument.expression,
                    argument.span.clone(),
                    instance.id,
                    binding,
                    declaration,
                    origin,
                ));
            }
            Expression::Apply(..) => {
                issue = Some(CallbackTargetIssue::PartialApplication);
            }
            _ => {
                issue = Some(CallbackTargetIssue::Computed);
                if let Some((func, params, body_expr)) = callback_function(inner) {
                    body = Some(body_expr);
                    syntax = Some(params);
                    function_span = Some(func.span());
                    if let Some(fact) = self.facts.get(func.index()).and_then(|fact| fact.as_ref())
                    {
                        if let Detail::Literal(parameters) = fact.detail {
                            formals = self.parameters.get(parameters.range());
                        }
                    }
                }
            }
        }
        if let Some(body_expr) = body {
            self.facts.get(body_expr.index())?.as_ref()?;
        }
        let roles = kind.roles();
        if formals.is_some_and(|facts| facts.len() != roles.len())
            || syntax.is_some_and(|params| params.len() != roles.len())
        {
            return None;
        }
        let capture = match (body, function_span.as_ref()) {
            (Some(body_expr), Some(span)) => {
                self.has_capture(argument.expression, body_expr, span, graph)
            }
            _ => false,
        };
        let (params, result, latent) =
            callback_signature(graph, argument.judgment.ty, kind, formals, syntax)?;
        for index in 0..roles.len() {
            params.get(index)?;
        }
        let target = if let Some(issue) = issue {
            CallbackTarget::Unsupported(if capture {
                CallbackTargetIssue::Capture
            } else {
                issue
            })
        } else if let Some((expr, span, instance, binding, declaration, origin)) = named {
            if capture {
                CallbackTarget::Unsupported(CallbackTargetIssue::Capture)
            } else {
                CallbackTarget::Named {
                    expression: expr,
                    span,
                    instance,
                    binding,
                    declaration,
                    origin,
                    body,
                    parameters: params.clone(),
                }
            }
        } else if capture {
            CallbackTarget::Unsupported(CallbackTargetIssue::Capture)
        } else {
            CallbackTarget::Literal {
                expression: argument.expression,
                span: argument.span.clone(),
                body: body?,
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
        let sites =
            CallbackEffectSites::new(outer, body, &self.facts, uses, graph.joins(), revision);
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

    fn has_capture(
        &self,
        outer: Expr<'_>,
        body: Expr<'_>,
        function_span: &Span,
        graph: &Graph,
    ) -> bool {
        let body_span = body.span();
        outer.arena_expressions().any(|expression| {
            let span = expression.span();
            if span.start < body_span.start || span.end > body_span.end {
                return false;
            }
            if !matches!(expression.kind(), Expression::Name(_)) {
                return false;
            }
            let Some(fact) = self
                .facts
                .get(expression.index())
                .and_then(|fact| fact.as_ref())
            else {
                return false;
            };
            let Some(reference) = fact.reference else {
                return false;
            };
            let Ok(instance) = graph.instance(reference) else {
                return false;
            };
            let Some(binding) = self.binding(instance.binding) else {
                return false;
            };
            if binding.top_level {
                return false;
            }
            !(binding.span.start >= function_span.start && binding.span.end <= function_span.end)
        })
    }
}

fn unwrap_group(mut expression: Expr<'_>) -> Expr<'_> {
    while let Expression::Group(child) = expression.kind() {
        expression = child;
    }
    expression
}

fn callback_function(expr: Expr<'_>) -> Option<(Expr<'_>, &[Parameter], Expr<'_>)> {
    let expression = unwrap_group(expr);
    match expression.kind() {
        Expression::Func(params, body) => Some((expression, params, body)),
        Expression::Let(_, tail) => callback_function(tail),
        _ => None,
    }
}

fn function_parts(definition: Definition<'_>) -> (Option<&[Parameter]>, Option<Expr<'_>>, Span) {
    if !definition.parameters.is_empty() {
        (
            Some(definition.parameters),
            Some(definition.body),
            definition.span.clone(),
        )
    } else {
        let function = unwrap_group(definition.body);
        match function.kind() {
            Expression::Func(params, body) => (Some(params), Some(body), function.span()),
            _ => (None, None, definition.span.clone()),
        }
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
