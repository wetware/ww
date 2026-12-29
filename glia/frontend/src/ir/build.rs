//! Build the shared checked IR once from committed analysis facts. Only this
//! builder reads syntax and analysis views; planning and emission consume the
//! normalized IR and never re-infer types or effects.
mod algebraic;
mod linked;
use super::{
    resolve_alias, CallbackIr, Definition, DefinitionKind, Failure, Id, Local, MatchArmIr, Node,
    Op, ParamIr, ParamRange, PatternIr, PatternKindIr, PipeInput, PipeStage, Program, Stage, Step,
};
use crate::analysis::{
    Analysis, Application, ArithmeticOperand, ArithmeticOperator, BindingKind, CallbackTarget,
    CallbackTargetIssue, CollectionCall, OrdinaryKind, PinnedKind, PipeOperand,
};
use crate::syntax::PipeStages;
use crate::types::{BindingId, Graph, Join, JoinOperand, JoinSource, Judgment, Origin, Row};
use crate::{Expr, Expression, Parameter, Pattern, PatternKind, Span};
use std::collections::HashSet;

fn reserve<T>(count: usize) -> Result<Vec<T>, Failure> {
    let mut table = Vec::new();
    table
        .try_reserve_exact(count)
        .map_err(|_| Failure::Allocation)?;
    Ok(table)
}

fn charge(work: &mut u32, cost: usize) -> Result<(), Failure> {
    if cost > *work as usize {
        *work = 0;
        return Err(Failure::WorkLimit);
    }
    *work -= cost as u32;
    Ok(())
}

fn push<T>(work: &mut u32, values: &mut Vec<T>, value: T) -> Result<(), Failure> {
    charge(work, 1)?;
    if values.len() == values.capacity() {
        charge(work, values.len())?;
        let count = values
            .len()
            .checked_mul(2)
            .ok_or(Failure::Allocation)?
            .max(4);
        values
            .try_reserve_exact(count - values.len())
            .map_err(|_| Failure::Allocation)?;
    }
    values.push(value);
    Ok(())
}

fn fallible_push<T>(values: &mut Vec<T>, value: T) -> Result<(), Failure> {
    if values.len() == values.capacity() {
        values.try_reserve(1).map_err(|_| Failure::Allocation)?;
    }
    values.push(value);
    Ok(())
}

fn callback_expr_supported(expr: Expr<'_>) -> bool {
    let mut current = expr;
    let mut constructed = false;
    loop {
        while let Expression::Group(child) = current.kind() {
            current = child;
        }
        match current.kind() {
            Expression::Let(def, tail) if def.binder.value.is_none() => {
                constructed = true;
                current = tail;
            }
            Expression::Func(..) | Expression::Name(_) => return constructed,
            _ => return false,
        }
    }
}

fn callback_schema_supported(callback: &crate::analysis::CallbackSchema<'_>) -> bool {
    match &callback.target {
        CallbackTarget::Literal { .. } | CallbackTarget::Reference { .. } => true,
        CallbackTarget::Unsupported {
            expression,
            reason: CallbackTargetIssue::Computed | CallbackTargetIssue::Other,
        } => callback_expr_supported(*expression),
        CallbackTarget::Unsupported { .. } => false,
    }
}

fn ordinary_declaration_valid(
    analysis: &Analysis<'_>,
    ordinary: crate::analysis::Ordinary<'_>,
) -> bool {
    if let Some(sources) = analysis.sources() {
        let (namespace, member) = ordinary.kind.name();
        ordinary.origin.source != analysis.source_key()
            && sources
                .get(ordinary.origin.source)
                .is_some_and(|source| source.module.is_none())
            && analysis
                .source_text(ordinary.origin)
                .is_some_and(|text| crate::source::scheme_matches(text, namespace, member))
    } else {
        true
    }
}

fn pinned_declaration_valid(analysis: &Analysis<'_>, pinned: crate::analysis::Pinned<'_>) -> bool {
    if let Some(sources) = analysis.sources() {
        let (namespace, member) = pinned.kind.name();
        pinned.origin.source != analysis.source_key()
            && sources
                .get(pinned.origin.source)
                .is_some_and(|source| source.module.is_none())
            && analysis
                .source_text(pinned.origin)
                .is_some_and(|text| crate::source::scheme_matches(text, namespace, member))
    } else {
        true
    }
}

fn collection_supported(call: &CollectionCall<'_>) -> bool {
    matches!(
        call.declaration.kind,
        PinnedKind::ListMap | PinnedKind::ListFold
    ) && call.invocation.is_some()
        && call
            .callback
            .as_ref()
            .is_some_and(callback_schema_supported)
}

// A used alias and a separate unused alias may resolve to the same primitive.
// Preserve both obligations, including the consumer site for a rejection.
#[derive(Clone)]
enum AliasUse {
    Call(Option<usize>),
    Unused(Origin),
}

struct Builder<'a, 's, 'w> {
    first_site: &'w mut Option<Origin>,
    algebraic: super::Algebraic<'a>,
    analysis: &'a Analysis<'s>,
    work: &'w mut u32,
    revision: u32,
    definitions: Vec<Definition>,
    nodes: Vec<Node<'a>>,
    steps: Vec<Step>,
    stages: Vec<Stage<'a>>,
    pipes: Vec<PipeStage<'a>>,
    parameters: Vec<ParamIr>,
    callbacks: Vec<CallbackIr>,
    patterns: Vec<PatternIr>,
    match_arms: Vec<MatchArmIr>,
    list_items: Vec<Id>,
    collections: Vec<CollectionCall<'a>>,
    ordinary_bindings: Vec<(BindingId, OrdinaryKind)>,
    pinned_bindings: Vec<(BindingId, PinnedKind)>,
    allowed_pinned_callees: HashSet<usize>,
    allowed_ordinary_callees: HashSet<usize>,
    used_ordinary_aliases: HashSet<BindingId>,
}

impl<'a> Program<'a> {
    pub fn build(analysis: &'a Analysis<'_>, work: &mut u32) -> Result<Self, Failure> {
        // A later unsupported form must not mask an earlier checked form
        // awaiting specialization. Keep the existing consumer-first order.
        let mut first_site = None;
        let result = if analysis.dependencies().is_empty() {
            Builder::new(analysis, work, &mut first_site).build(None, &mut [])
        } else {
            linked::build(analysis, work, &mut first_site)
        };
        match (result, first_site) {
            (Ok(mut program), site) => {
                program.algebraic.first_site = site;
                Ok(program)
            }
            (Err(Failure::Unsupported(_)), Some(site)) => Err(Failure::Unsupported(site)),
            (Err(error), _) => Err(error),
        }
    }
}

impl<'a, 's: 'a, 'w> Builder<'a, 's, 'w> {
    fn new(
        analysis: &'a Analysis<'s>,
        work: &'w mut u32,
        first_site: &'w mut Option<Origin>,
    ) -> Self {
        Self {
            first_site,
            analysis,
            work,
            revision: analysis.source_key(),
            algebraic: super::Algebraic {
                declarations: analysis.type_declarations(),
                ..Default::default()
            },
            definitions: Vec::new(),
            nodes: Vec::new(),
            steps: Vec::new(),
            stages: Vec::new(),
            pipes: Vec::new(),
            parameters: Vec::new(),
            callbacks: Vec::new(),
            patterns: Vec::new(),
            match_arms: Vec::new(),
            list_items: Vec::new(),
            collections: Vec::new(),
            ordinary_bindings: Vec::new(),
            pinned_bindings: Vec::new(),
            allowed_pinned_callees: HashSet::new(),
            allowed_ordinary_callees: HashSet::new(),
            used_ordinary_aliases: HashSet::new(),
        }
    }

    fn charge(&mut self, units: usize) -> Result<(), Failure> {
        charge(self.work, units)
    }

    fn mark_allowed_pinned(&mut self, index: usize) -> Result<(), Failure> {
        if self.allowed_pinned_callees.contains(&index) {
            return Ok(());
        }
        charge(self.work, 1)?;
        if self.allowed_pinned_callees.len() == self.allowed_pinned_callees.capacity() {
            charge(self.work, self.allowed_pinned_callees.len())?;
        }
        self.allowed_pinned_callees
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        self.allowed_pinned_callees.insert(index);
        Ok(())
    }

    fn mark_allowed_ordinary(&mut self, index: usize) -> Result<(), Failure> {
        if self.allowed_ordinary_callees.contains(&index) {
            return Ok(());
        }
        charge(self.work, 1)?;
        if self.allowed_ordinary_callees.len() == self.allowed_ordinary_callees.capacity() {
            charge(self.work, self.allowed_ordinary_callees.len())?;
        }
        self.allowed_ordinary_callees
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        self.allowed_ordinary_callees.insert(index);
        Ok(())
    }

    fn mark_ordinary_alias(&mut self, binding: BindingId) -> Result<(), Failure> {
        if self.used_ordinary_aliases.contains(&binding) {
            return Ok(());
        }
        charge(self.work, 1)?;
        if self.used_ordinary_aliases.len() == self.used_ordinary_aliases.capacity() {
            charge(self.work, self.used_ordinary_aliases.len())?;
        }
        self.used_ordinary_aliases
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        self.used_ordinary_aliases.insert(binding);
        Ok(())
    }

    fn check_alias_use(
        &mut self,
        binding: BindingId,
        usage: AliasUse,
        selected: Option<&linked::Selection>,
        earlier: &mut [linked::Selection],
    ) -> Result<(), Failure> {
        let analysis = self.analysis;
        let inconsistent = || {
            Failure::InconsistentAnalysis(Origin {
                source: analysis.source_key(),
                span: analysis.binding(binding).map_or(0..0, |b| b.span.clone()),
            })
        };
        let max_steps = analysis.bindings().len();
        let canonical = resolve_alias(
            binding,
            max_steps,
            |current| {
                charge(self.work, 1)?;
                Ok(match analysis.binding(current).map(|info| info.kind) {
                    Some(BindingKind::Alias(next)) => Some(next),
                    _ => None,
                })
            },
            inconsistent,
        )?;
        if let Some(target) = selected.and_then(|s| s.imports.get(&canonical)) {
            let producer = earlier
                .get_mut(target.owner as usize - 1)
                .ok_or_else(inconsistent)?;
            let forwarded = match &usage {
                AliasUse::Call(_) => AliasUse::Call(None),
                AliasUse::Unused(origin) => AliasUse::Unused(origin.clone()),
            };
            push(self.work, &mut producer.uses, (target.binding, forwarded))?;
            if canonical == binding || matches!(usage, AliasUse::Unused(_)) {
                return Ok(());
            }
        } else if analysis.ordinary(canonical).is_none() {
            return Ok(());
        } else if let AliasUse::Unused(origin) = usage {
            return Err(Failure::Unsupported(origin));
        } else if canonical == binding {
            let AliasUse::Call(Some(site)) = usage else {
                return Err(inconsistent());
            };
            return self.mark_allowed_ordinary(site);
        }
        resolve_alias(
            binding,
            max_steps,
            |current| {
                charge(self.work, 1)?;
                if let Some(BindingKind::Alias(next)) =
                    analysis.binding(current).map(|info| info.kind)
                {
                    self.mark_ordinary_alias(current)?;
                    Ok(Some(next))
                } else {
                    Ok(None)
                }
            },
            inconsistent,
        )?;
        Ok(())
    }

    fn build(
        mut self,
        selection: Option<linked::Selection>,
        earlier: &mut [linked::Selection],
    ) -> Result<Program<'a>, Failure> {
        let analysis = self.analysis;
        let revision = self.revision;
        let selected = selection.as_ref();
        if let Some(s) = selected {
            for (binding, usage) in &s.uses {
                self.check_alias_use(*binding, usage.clone(), selected, earlier)?;
            }
        }
        let expressions = || linked::expressions(analysis, selected);
        let count = selected.map_or_else(
            || analysis.file().expression_count(),
            |s| s.expression_count(),
        );
        charge(self.work, analysis.bindings().len() + count)?;
        let mut positions = std::collections::HashMap::new();
        if count < analysis.file().expression_count() {
            charge(self.work, count)?;
            positions
                .try_reserve(count)
                .map_err(|_| Failure::Allocation)?;
        }

        // Record direct callees of supported collection calls and ordinary
        // primitive aliases before rejecting standalone references. Collection
        // lowering consumes the pinned declaration identity; it is not
        // evaluated as a value. Ordinary primitives are callable directly or
        // through checked alias chains, but never as first-class values.
        for expr in expressions() {
            let Expression::Apply(callee, _) = expr.kind() else {
                continue;
            };
            if let Some(call) = analysis.collection(expr) {
                if !collection_supported(&call) {
                    continue;
                }
                let mut inner = callee;
                while let Expression::Group(child) = inner.kind() {
                    inner = child;
                }
                if let Expression::Name(_) = inner.kind() {
                    let Some(fact) = analysis.fact(inner) else {
                        continue;
                    };
                    let Some(reference) = fact.reference else {
                        continue;
                    };
                    let Ok(instance) = analysis.graph().instance(reference) else {
                        continue;
                    };
                    if analysis.pinned(instance.binding).is_some() {
                        self.mark_allowed_pinned(inner.index())?;
                    }
                }
                continue;
            }
            let mut inner = callee;
            while let Expression::Group(child) = inner.kind() {
                inner = child;
            }
            if !matches!(inner.kind(), Expression::Name(_)) {
                continue;
            }
            let Some(fact) = analysis.fact(inner) else {
                continue;
            };
            let Some(reference) = fact.reference else {
                continue;
            };
            let Ok(instance) = analysis.graph().instance(reference) else {
                continue;
            };
            self.check_alias_use(
                instance.binding,
                AliasUse::Call(Some(inner.index())),
                selected,
                earlier,
            )?;
        }

        let analysis = self.analysis;
        for (def, binding) in analysis.definitions() {
            if selected.is_some_and(|s| !s.roots.contains(&binding.id)) {
                continue;
            }
            let definition = self.definition(def, binding.id, binding.group)?;
            push(self.work, &mut self.definitions, definition)?;
        }
        let top_level = self.definitions.len();

        for expr in expressions() {
            if count < analysis.file().expression_count() {
                positions.insert(expr.index(), self.nodes.len());
            }
            let span = expr.span();
            let fact = *analysis.fact(expr).ok_or_else(|| {
                Failure::InconsistentAnalysis(Origin {
                    source: revision,
                    span: span.clone(),
                })
            })?;
            let inconsistent = || {
                Failure::InconsistentAnalysis(Origin {
                    source: revision,
                    span: span.clone(),
                })
            };
            let unsupported = || {
                Failure::Unsupported(Origin {
                    source: revision,
                    span: span.clone(),
                })
            };
            if fact.constructor.is_some() || matches!(expr.kind(), Expression::Tuple(_)) {
                self.first_site.get_or_insert_with(|| Origin {
                    source: revision,
                    span: span.clone(),
                });
            }
            let op = match expr.kind() {
                Expression::Name(_) | Expression::OptionNone if fact.constructor.is_some() => {
                    let id = fact.constructor.ok_or_else(inconsistent)?;
                    let site = self.constructor(id, fact.judgment.ty, None, &span)?;
                    Op::Constructor {
                        site,
                        payload: None,
                    }
                }
                Expression::Tuple(fields) => self.tuple(expr, fields)?,
                Expression::Map(..) => return Err(unsupported()),
                Expression::List(items, tail) => {
                    let Some(observed) = analysis.list(expr) else {
                        return Err(inconsistent());
                    };
                    let count = items.iter().len();
                    self.charge(1 + count + usize::from(tail.is_some()))?;
                    if observed.len() != count + usize::from(tail.is_some()) {
                        return Err(inconsistent());
                    }
                    let start = self.list_items.len() as u32;
                    for item in items.iter() {
                        if item.index() >= expr.index() {
                            return Err(inconsistent());
                        }
                        if analysis.fact(item).is_none() {
                            return Err(inconsistent());
                        }
                        push(self.work, &mut self.list_items, Id(item.index()))?;
                    }
                    if let Some(tail) = tail {
                        if tail.index() >= expr.index() || analysis.fact(tail).is_none() {
                            return Err(inconsistent());
                        }
                    }
                    Op::List {
                        start,
                        len: count as u32,
                        tail: tail.map(|tail| Id(tail.index())),
                    }
                }
                Expression::OptionNone => Op::OptionNone,
                Expression::OptionSome(child) => {
                    if child.index() >= expr.index() || analysis.fact(child).is_none() {
                        return Err(inconsistent());
                    }
                    if let Some(id) = fact.constructor {
                        if analysis.effect(child) != analysis.effect(expr) {
                            return Err(inconsistent());
                        }
                        let site = self.constructor(id, fact.judgment.ty, Some(true), &span)?;
                        Op::Constructor {
                            site,
                            payload: Some(Id(child.index())),
                        }
                    } else {
                        Op::OptionSome(Id(child.index()))
                    }
                }
                Expression::Match(subject, arms) => {
                    if subject.index() >= expr.index() || analysis.fact(subject).is_none() {
                        return Err(inconsistent());
                    }
                    let start = self.match_arms.len() as u32;
                    let len = arms.iter().len();
                    self.charge(len + 1)?;
                    let mut prefix = analysis.effect(subject).ok_or_else(inconsistent)?;
                    for (index, (pattern, body)) in arms.iter().enumerate() {
                        if body.index() >= expr.index() || analysis.fact(body).is_none() {
                            return Err(inconsistent());
                        }
                        let effect = analysis
                            .pattern(pattern)
                            .and_then(|p| p.arm_effect)
                            .ok_or_else(inconsistent)?;
                        let end = if index + 1 == len {
                            span.end
                        } else {
                            body.span().end
                        };
                        let site = Origin {
                            source: revision,
                            span: span.start..end,
                        };
                        let join = checked_join(analysis.graph(), effect, &site, effect.row())
                            .ok_or_else(inconsistent)?;
                        if join.left != prefix || Some(join.right) != analysis.effect(body) {
                            return Err(inconsistent());
                        }
                        prefix = effect;
                        let pattern = self.build_pattern(pattern)?;
                        push(
                            self.work,
                            &mut self.match_arms,
                            MatchArmIr {
                                effect,
                                pattern,
                                body: Id(body.index()),
                            },
                        )?;
                    }
                    if Some(prefix) != analysis.effect(expr) {
                        return Err(inconsistent());
                    }
                    Op::Match {
                        subject: Id(subject.index()),
                        arms_start: start,
                        arms_len: arms.iter().len() as u32,
                    }
                }
                Expression::Destructure(pattern, value, body) => {
                    if value.index() >= expr.index()
                        || body.index() >= expr.index()
                        || analysis.fact(value).is_none()
                        || analysis.fact(body).is_none()
                    {
                        return Err(inconsistent());
                    }
                    let pattern = self.build_pattern(pattern)?;
                    Op::Destructure {
                        pattern,
                        value: Id(value.index()),
                        body: Id(body.index()),
                    }
                }
                Expression::Name(name) => {
                    let id = fact.reference.ok_or_else(inconsistent)?;
                    let instance = analysis.graph().instance(id).map_err(|_| inconsistent())?;
                    if instance.origin.source != revision
                        || instance.origin.span != span
                        || instance.ty != fact.judgment.ty
                    {
                        return Err(inconsistent());
                    }
                    let Ok((_, origin, _)) = analysis.graph().initializer(instance.binding) else {
                        return Err(inconsistent());
                    };
                    if let Some(binding) = analysis.binding(instance.binding) {
                        if origin.source != self.revision || origin.span != binding.span {
                            return Err(inconsistent());
                        }
                        if name.module.is_some() {
                            return Err(unsupported());
                        }
                        Op::Reference(instance)
                    } else if selected.is_some_and(|s| s.imports.contains_key(&instance.binding)) {
                        Op::Reference(instance)
                    } else if let Some(ordinary) = analysis.ordinary(instance.binding) {
                        if ordinary.id != instance.binding
                            || ordinary.origin != origin
                            || analysis.binding(instance.binding).is_some()
                            || !ordinary_declaration_valid(analysis, ordinary)
                        {
                            return Err(inconsistent());
                        }
                        if !self
                            .ordinary_bindings
                            .iter()
                            .any(|&(id, _)| id == ordinary.id)
                        {
                            push(
                                self.work,
                                &mut self.ordinary_bindings,
                                (ordinary.id, ordinary.kind),
                            )?;
                        }
                        Op::Ordinary {
                            instance,
                            declaration: ordinary.id,
                            kind: ordinary.kind,
                        }
                    } else if let Some(pinned) = analysis.pinned(instance.binding) {
                        if pinned.id != instance.binding
                            || pinned.origin != origin
                            || analysis.binding(instance.binding).is_some()
                            || !pinned_declaration_valid(analysis, pinned)
                        {
                            return Err(inconsistent());
                        }
                        if !self.pinned_bindings.iter().any(|&(id, _)| id == pinned.id) {
                            push(
                                self.work,
                                &mut self.pinned_bindings,
                                (pinned.id, pinned.kind),
                            )?;
                        }
                        Op::Pinned(instance)
                    } else {
                        return Err(inconsistent());
                    }
                }
                Expression::Perform(name, argument) => {
                    if argument.index() >= expr.index() {
                        return Err(inconsistent());
                    }
                    let op = self.perform(expr, name, argument, fact.judgment, &span)?;
                    self.charge(1)?;
                    op
                }
                Expression::Func(params, body) => {
                    if body.index() >= expr.index() || analysis.fact(body).is_none() {
                        return Err(inconsistent());
                    }
                    let Some(facts) = analysis.literal_parameters(expr) else {
                        return Err(inconsistent());
                    };
                    if facts.len() != params.len() {
                        return Err(inconsistent());
                    }
                    let start = self.parameters.len() as u32;
                    self.charge(params.len() + 1)?;
                    for (param, fact) in params.iter().zip(facts.iter()) {
                        self.parameter(param, fact)?;
                    }
                    let index = self.callbacks.len() as u32;
                    push(
                        self.work,
                        &mut self.callbacks,
                        CallbackIr {
                            params: ParamRange {
                                start,
                                len: params.len() as u32,
                            },
                            span: span.clone(),
                            body: Id(body.index()),
                        },
                    )?;
                    Op::Callback(index)
                }
                Expression::Group(child) => {
                    if child.index() >= expr.index() {
                        return Err(inconsistent());
                    }
                    Op::Group(Id(child.index()))
                }
                Expression::Pair(_, _) => {
                    self.charge(2)?;
                    let pair = analysis.pair(expr).ok_or_else(inconsistent)?;
                    let JoinSource::Join { index: slot, .. } = pair.effect.source() else {
                        return Err(inconsistent());
                    };
                    let join = analysis
                        .graph()
                        .joins()
                        .get(slot as usize)
                        .ok_or_else(inconsistent)?;
                    if join.result != pair.effect
                        || join.origin.source != self.revision
                        || join.origin.span != pair.span
                        || join.result.row() != pair.judgment.evaluation
                    {
                        return Err(inconsistent());
                    }
                    for (field, operand) in [(pair.left, join.left), (pair.right, join.right)] {
                        if field.expr.index() >= expr.index()
                            || field.effect != operand
                            || field.judgment.evaluation != operand.row()
                        {
                            return Err(inconsistent());
                        }
                    }
                    Op::Pair {
                        left: Id(pair.left.expr.index()),
                        right: Id(pair.right.expr.index()),
                        join,
                    }
                }
                Expression::Compare(..) | Expression::If(..) => {
                    let cost = if matches!(expr.kind(), Expression::If(..)) {
                        3
                    } else {
                        2
                    };
                    self.charge(cost)?;
                    checked_control(analysis.graph(), revision, expr, |e| {
                        Some((*analysis.fact(e)?, analysis.effect(e)?))
                    })
                    .ok_or_else(inconsistent)?
                }
                Expression::ShortCircuit(left, op, right) => {
                    self.charge(2)?;
                    let effect = analysis.effect(expr).ok_or_else(inconsistent)?;
                    let observed = analysis.short_circuit(expr).ok_or_else(inconsistent)?;
                    if observed.len() != 1 {
                        return Err(inconsistent());
                    }
                    let step = observed.get(0).ok_or_else(inconsistent)?;
                    if step.expr.index() != expr.index()
                        || step.expr.span() != expr.span()
                        || step.span != expr.span()
                        || step.kind != op.value
                        || step.operator_span != op.span
                        || step.left.index() != left.index()
                        || step.right.index() != right.index()
                        || step.result != fact.judgment
                        || step.prefix != effect
                        || effect.row() != fact.judgment.evaluation
                        || left.index() >= expr.index()
                        || right.index() >= expr.index()
                        || op.span.start >= op.span.end
                        || op.span.start < expr.span().start
                        || op.span.end > expr.span().end
                        || analysis.source().get(op.span.clone()) != Some(op.value.spelling())
                    {
                        return Err(inconsistent());
                    }
                    let left_fact = analysis.fact(left).ok_or_else(inconsistent)?;
                    let right_fact = analysis.fact(right).ok_or_else(inconsistent)?;
                    let left_effect = analysis.effect(left).ok_or_else(inconsistent)?;
                    let right_effect = analysis.effect(right).ok_or_else(inconsistent)?;
                    if step.left_judgment != left_fact.judgment
                        || step.right_judgment != right_fact.judgment
                        || step.left_effect != left_effect
                        || step.right_effect != right_effect
                        || left_fact.judgment.evaluation != left_effect.row()
                        || right_fact.judgment.evaluation != right_effect.row()
                        || left_fact.scope != fact.scope
                        || right_fact.scope != fact.scope
                    {
                        return Err(inconsistent());
                    }
                    let origin = Origin {
                        source: revision,
                        span: span.clone(),
                    };
                    let join =
                        checked_join(analysis.graph(), effect, &origin, fact.judgment.evaluation)
                            .ok_or_else(inconsistent)?;
                    if !std::ptr::eq(step.join, join)
                        || join.left != left_effect
                        || join.right != right_effect
                    {
                        return Err(inconsistent());
                    }
                    Op::ShortCircuit {
                        left: Id(left.index()),
                        right: Id(right.index()),
                        operator: step.kind,
                        operator_start: step.operator_span.start,
                        operator_end: step.operator_span.end,
                        join: step.join,
                    }
                }
                Expression::Unit => Op::Unit,
                Expression::Integer(i) => Op::Integer(i),
                Expression::Bool(value) => Op::Bool(value),
                Expression::String(s) => Op::String(s),
                Expression::Negate(_, first) | Expression::Infix(first, _) => {
                    self.arithmetic(expr, first, fact.judgment)?
                }
                Expression::Let(def, tail) if fact.constructor.is_some() => {
                    let pattern = expr.let_pattern().ok_or_else(inconsistent)?;
                    if analysis.pattern(pattern).and_then(|p| p.constructor) != fact.constructor
                        || def.body.index() >= expr.index()
                        || tail.index() >= expr.index()
                        || analysis.fact(def.body).is_none()
                        || analysis.fact(tail).is_none()
                    {
                        return Err(inconsistent());
                    }
                    Op::Destructure {
                        pattern: self.build_pattern(pattern)?,
                        value: Id(def.body.index()),
                        body: Id(tail.index()),
                    }
                }
                Expression::Let(def, tail) => {
                    if tail.index() >= expr.index() {
                        return Err(inconsistent());
                    }
                    let binding = fact.binding.ok_or_else(inconsistent)?;
                    let local = Local {
                        start: self.definitions.len(),
                        len: 1,
                    };
                    let group = def.recursive.then_some(binding);
                    let definition = self.definition(def, binding, group)?;
                    push(self.work, &mut self.definitions, definition)?;
                    Op::Let(local, Id(tail.index()))
                }
                Expression::LetGroup(group, tail) => {
                    let ids = analysis.let_group_bindings(expr).ok_or_else(inconsistent)?;
                    if tail.index() >= expr.index()
                        || !group.recursive()
                        || group.len() != ids.len()
                    {
                        return Err(inconsistent());
                    }
                    let local = Local {
                        start: self.definitions.len(),
                        len: ids.len(),
                    };
                    for (def, &id) in group.definitions().zip(ids) {
                        if def.body.index() >= expr.index() {
                            return Err(inconsistent());
                        }
                        let definition = self.definition(def, id, ids.first().copied())?;
                        push(self.work, &mut self.definitions, definition)?;
                    }
                    Op::Let(local, Id(tail.index()))
                }
                Expression::Pipe(first, links) => self.pipe(expr, first, links, fact.judgment)?,
                Expression::Apply(callee, args) => {
                    if let Some(call) = analysis.collection(expr) {
                        if !collection_supported(&call) {
                            return Err(unsupported());
                        }
                        let index = self.collections.len() as u32;
                        self.charge(1 + call.arguments.len())?;
                        push(self.work, &mut self.collections, call)?;
                        Op::Collection { index }
                    } else {
                        if callee.index() >= expr.index() {
                            return Err(inconsistent());
                        }
                        let mut inner = callee;
                        while let Expression::Group(child) = inner.kind() {
                            inner = child;
                        }
                        if let Expression::Name(_) = inner.kind() {
                            if let Some(reference) =
                                analysis.fact(inner).and_then(|fact| fact.reference)
                            {
                                if let Ok(instance) = analysis.graph().instance(reference) {
                                    if analysis.ordinary(instance.binding).is_some() {
                                        self.mark_allowed_ordinary(inner.index())?;
                                    }
                                }
                            }
                        }
                        let observed = analysis.stages(expr).ok_or_else(inconsistent)?;
                        let observed_len = observed.len();
                        let args_len = args.iter().len();
                        if observed_len == 0 || observed_len != args_len {
                            return Err(inconsistent());
                        }
                        let start = self.stages.len() as u32;
                        self.charge(observed_len + 1)?;
                        let mut previous = analysis.fact(callee).ok_or_else(inconsistent)?.judgment;
                        for (arg, app) in observed {
                            let arg_fact = analysis.fact(arg).ok_or_else(inconsistent)?;
                            if arg.index() >= expr.index()
                                || app.argument != arg_fact.judgment
                                || app.callee != previous
                                || app.result.evaluation != app.effect.row()
                            {
                                return Err(inconsistent());
                            }
                            let origin = Origin {
                                source: revision,
                                span: app.span.clone(),
                            };
                            checked_join(
                                analysis.graph(),
                                app.effect,
                                &origin,
                                app.result.evaluation,
                            )
                            .ok_or_else(inconsistent)?;
                            previous = app.result;
                            push(
                                self.work,
                                &mut self.stages,
                                Stage {
                                    argument: Id(arg.index()),
                                    call: app,
                                },
                            )?;
                        }
                        if previous != fact.judgment {
                            return Err(inconsistent());
                        }
                        Op::Apply {
                            callee: Id(callee.index()),
                            start,
                            len: args_len as u32,
                        }
                    }
                }
            };
            let node = Node {
                span,
                scope: fact.scope,
                judgment: fact.judgment,
                op,
            };
            push(self.work, &mut self.nodes, node)?;
        }

        let position = |id: Id| positions.get(&id.0).copied().unwrap_or(id.0);
        let definition_count = self.definitions.len();
        for index in 0..definition_count {
            let binding = self.definitions[index].binding;
            let DefinitionKind::Alias(_) = self.definitions[index].kind else {
                continue;
            };
            let body = self.definitions[index].body;
            if self.used_ordinary_aliases.contains(&binding) {
                let mut current = body;
                loop {
                    match self.nodes.get(position(current)).map(|node| &node.op) {
                        Some(Op::Group(child)) => current = *child,
                        Some(Op::Ordinary { .. }) => {
                            self.mark_allowed_ordinary(current.0)?;
                            break;
                        }
                        _ => break,
                    }
                }
                continue;
            }
            let span = self
                .nodes
                .get(position(body))
                .ok_or_else(|| {
                    Failure::InconsistentAnalysis(Origin {
                        source: revision,
                        span: self.definitions[index].span.clone(),
                    })
                })?
                .span
                .clone();
            self.check_alias_use(
                binding,
                AliasUse::Unused(Origin {
                    source: revision,
                    span,
                }),
                selected,
                earlier,
            )?;
        }

        for (expr, node) in expressions().zip(&self.nodes) {
            let index = expr.index();
            if matches!(node.op, Op::Pinned(_)) && !self.allowed_pinned_callees.contains(&index) {
                return Err(Failure::Unsupported(Origin {
                    source: revision,
                    span: node.span.clone(),
                }));
            }
            if matches!(node.op, Op::Ordinary { .. })
                && !self.allowed_ordinary_callees.contains(&index)
            {
                return Err(Failure::Unsupported(Origin {
                    source: revision,
                    span: node.span.clone(),
                }));
            }
        }

        let linked::Selection { owner, imports, .. } = selection.unwrap_or_default();
        Ok(Program {
            algebraic: self.algebraic,
            owner,
            modules: Vec::new(),
            imports,
            positions,
            node_base: 0,
            source: analysis.source(),
            revision: self.revision,
            graph: analysis.graph(),
            entry: (owner == 0).then(|| analysis.entry()),
            definitions: self.definitions,
            top_level,
            nodes: self.nodes,
            steps: self.steps,
            stages: self.stages,
            pipes: self.pipes,
            parameters: self.parameters,
            callbacks: self.callbacks,
            patterns: self.patterns,
            match_arms: self.match_arms,
            list_items: self.list_items,
            collections: self.collections,
            ordinary_bindings: self.ordinary_bindings,
            pinned_bindings: self.pinned_bindings,
        })
    }

    fn parameter(
        &mut self,
        param: &Parameter,
        fact: &crate::analysis::ParameterFact,
    ) -> Result<(), Failure> {
        let span = match param {
            Parameter::Bind(binder) => binder.span.clone(),
            Parameter::Unit(span) => span.clone(),
        };
        let valid = match param {
            Parameter::Bind(_) => fact
                .binding
                .and_then(|id| self.analysis.binding(id))
                .is_some_and(|b| b.kind == BindingKind::Parameter && b.span == span),
            Parameter::Unit(_) => fact.binding.is_none(),
        };
        if !valid {
            return Err(Failure::InconsistentAnalysis(Origin {
                source: self.revision,
                span,
            }));
        }
        push(
            self.work,
            &mut self.parameters,
            ParamIr {
                binding: fact.binding,
                ty: fact.ty,
                span,
            },
        )
    }

    fn definition(
        &mut self,
        def: crate::Definition<'a>,
        binding: BindingId,
        group: Option<BindingId>,
    ) -> Result<Definition, Failure> {
        let analysis = self.analysis;
        let revision = self.revision;
        let span = def.span.clone();
        let discard = def.binder.value.is_none();
        let inconsistent = || {
            Failure::InconsistentAnalysis(Origin {
                source: revision,
                span: def.span.clone(),
            })
        };
        let info = analysis.binding(binding).ok_or_else(inconsistent)?;
        if (def.recursive && def.binder.span != info.span)
            || def.recursive != group.is_some()
            || info.group != group
            || (def.recursive && (discard || !matches!(info.kind, BindingKind::Function { .. })))
        {
            return Err(inconsistent());
        }
        let (definition_kind, body) = match info.kind {
            BindingKind::Parameter => return Err(inconsistent()),
            BindingKind::Alias(target) => {
                if !matches!(
                    analysis.graph().initializer(binding),
                    Ok((_, _, Some(id))) if id == target
                ) {
                    return Err(inconsistent());
                }
                (DefinitionKind::Alias(target), Id(def.body.index()))
            }
            BindingKind::Value => (DefinitionKind::Value, Id(def.body.index())),
            BindingKind::Function { .. } => {
                let facts = analysis.parameters(binding).ok_or_else(inconsistent)?;
                let (params, body) = if !def.parameters.is_empty() {
                    (def.parameters, def.body)
                } else {
                    let mut inner = def.body;
                    loop {
                        match inner.kind() {
                            Expression::Group(child) => inner = child,
                            Expression::Func(params, body) => break (params, body),
                            _ => return Err(inconsistent()),
                        }
                    }
                };
                if facts.len() != params.len() {
                    return Err(inconsistent());
                }
                let start = self.parameters.len() as u32;
                self.charge(params.len() + 1)?;
                for (param, fact) in params.iter().zip(facts.iter()) {
                    self.parameter(param, fact)?;
                }
                (
                    DefinitionKind::Function(ParamRange {
                        start,
                        len: params.len() as u32,
                    }),
                    Id(body.index()),
                )
            }
        };
        Ok(Definition {
            binding,
            span,
            discard,
            recursive: def.recursive,
            kind: definition_kind,
            body,
        })
    }

    fn build_pattern(&mut self, pattern: Pattern<'a>) -> Result<u32, Failure> {
        enum PatternTask<'a> {
            Visit(Pattern<'a>),
            Finish(Pattern<'a>),
        }
        let analysis = self.analysis;
        let revision = self.revision;
        let mut tasks: Vec<PatternTask<'a>> = Vec::new();
        let mut results: Vec<u32> = Vec::new();
        fallible_push(&mut tasks, PatternTask::Visit(pattern))?;
        while let Some(task) = tasks.pop() {
            match task {
                PatternTask::Visit(pattern) => {
                    let fact = analysis.pattern(pattern).ok_or_else(|| {
                        Failure::InconsistentAnalysis(Origin {
                            source: revision,
                            span: pattern.span(),
                        })
                    })?;
                    let span = pattern.span();
                    self.charge(1)?;
                    if fact.constructor.is_some() || matches!(pattern.kind(), PatternKind::Tuple(_))
                    {
                        self.first_site.get_or_insert_with(|| Origin {
                            source: revision,
                            span: span.clone(),
                        });
                    }
                    let leaf = match pattern.kind() {
                        PatternKind::Tuple(fields) => {
                            self.charge(fields.iter().len())?;
                            fallible_push(&mut tasks, PatternTask::Finish(pattern))?;
                            for field in fields.iter().rev() {
                                fallible_push(&mut tasks, PatternTask::Visit(field))?;
                            }
                            None
                        }
                        PatternKind::Constructor(_, Some(child)) | PatternKind::Some(child) => {
                            fallible_push(&mut tasks, PatternTask::Finish(pattern))?;
                            fallible_push(&mut tasks, PatternTask::Visit(child))?;
                            None
                        }
                        PatternKind::Constructor(_, None) | PatternKind::None
                            if fact.constructor.is_some() =>
                        {
                            let id = fact.constructor.ok_or_else(|| {
                                Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span: span.clone(),
                                })
                            })?;
                            let site = self.constructor(id, fact.ty, Some(false), &span)?;
                            Some(PatternKindIr::Constructor {
                                site,
                                payload: None,
                            })
                        }
                        PatternKind::Constructor(..) => {
                            return Err(Failure::InconsistentAnalysis(Origin {
                                source: revision,
                                span,
                            }))
                        }
                        PatternKind::Bind(binder) => Some(PatternKindIr::Bind {
                            named: binder.value.is_some(),
                        }),
                        PatternKind::Bool(value) => Some(PatternKindIr::Bool(value)),
                        PatternKind::None => Some(PatternKindIr::None),
                        PatternKind::EmptyList => Some(PatternKindIr::EmptyList),
                        PatternKind::Pair(left, right) => {
                            fallible_push(&mut tasks, PatternTask::Finish(pattern))?;
                            fallible_push(&mut tasks, PatternTask::Visit(right))?;
                            fallible_push(&mut tasks, PatternTask::Visit(left))?;
                            None
                        }
                        PatternKind::Cons(head, tail) => {
                            fallible_push(&mut tasks, PatternTask::Finish(pattern))?;
                            fallible_push(&mut tasks, PatternTask::Visit(tail))?;
                            fallible_push(&mut tasks, PatternTask::Visit(head))?;
                            None
                        }
                    };
                    if let Some(kind) = leaf {
                        let valid = match kind {
                            PatternKindIr::Bind { named: true } => fact
                                .binding
                                .and_then(|id| analysis.binding(id))
                                .is_some_and(|b| b.kind == BindingKind::Value && b.span == span),
                            _ => fact.binding.is_none(),
                        };
                        if !valid {
                            return Err(Failure::InconsistentAnalysis(Origin {
                                source: revision,
                                span,
                            }));
                        }
                        let index = self.patterns.len() as u32;
                        push(
                            self.work,
                            &mut self.patterns,
                            PatternIr {
                                span,
                                ty: fact.ty,
                                binding: fact.binding,
                                kind,
                            },
                        )?;
                        fallible_push(&mut results, index)?;
                    }
                }
                PatternTask::Finish(pattern) => {
                    let fact = analysis.pattern(pattern).ok_or_else(|| {
                        Failure::InconsistentAnalysis(Origin {
                            source: revision,
                            span: pattern.span(),
                        })
                    })?;
                    let span = pattern.span();
                    let kind = match pattern.kind() {
                        PatternKind::Tuple(fields) => {
                            let len = fields.iter().len();
                            let start = self.algebraic.patterns.len() as u32;
                            let first = results.len().checked_sub(len).ok_or_else(|| {
                                Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span: span.clone(),
                                })
                            })?;
                            for child in results.drain(first..) {
                                push(self.work, &mut self.algebraic.patterns, child)?;
                            }
                            PatternKindIr::Tuple {
                                start,
                                len: len as u32,
                            }
                        }
                        PatternKind::Constructor(_, Some(_)) | PatternKind::Some(_) => {
                            let child = results.pop().ok_or_else(|| {
                                Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span: span.clone(),
                                })
                            })?;
                            if let Some(id) = fact.constructor {
                                let site = self.constructor(id, fact.ty, Some(true), &span)?;
                                PatternKindIr::Constructor {
                                    site,
                                    payload: Some(child),
                                }
                            } else if matches!(pattern.kind(), PatternKind::Some(_)) {
                                PatternKindIr::Some(child)
                            } else {
                                return Err(Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span,
                                }));
                            }
                        }
                        PatternKind::Pair(..) => {
                            let right = results.pop().ok_or_else(|| {
                                Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span: pattern.span(),
                                })
                            })?;
                            let left = results.pop().ok_or_else(|| {
                                Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span: pattern.span(),
                                })
                            })?;
                            PatternKindIr::Pair(left, right)
                        }
                        PatternKind::Cons(..) => {
                            let tail = results.pop().ok_or_else(|| {
                                Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span: pattern.span(),
                                })
                            })?;
                            let head = results.pop().ok_or_else(|| {
                                Failure::InconsistentAnalysis(Origin {
                                    source: revision,
                                    span: pattern.span(),
                                })
                            })?;
                            PatternKindIr::Cons(head, tail)
                        }
                        _ => {
                            return Err(Failure::InconsistentAnalysis(Origin {
                                source: revision,
                                span,
                            }))
                        }
                    };
                    let index = self.patterns.len() as u32;
                    push(
                        self.work,
                        &mut self.patterns,
                        PatternIr {
                            span,
                            ty: fact.ty,
                            binding: fact.binding,
                            kind,
                        },
                    )?;
                    fallible_push(&mut results, index)?;
                }
            }
        }
        let root = results.pop().ok_or_else(|| {
            Failure::InconsistentAnalysis(Origin {
                source: revision,
                span: pattern.span(),
            })
        })?;
        if !tasks.is_empty() || !results.is_empty() {
            return Err(Failure::InconsistentAnalysis(Origin {
                source: revision,
                span: pattern.span(),
            }));
        }
        Ok(root)
    }

    fn perform(
        &mut self,
        expr: Expr<'a>,
        name: &'a crate::Name,
        argument: Expr<'a>,
        result: Judgment,
        span: &Span,
    ) -> Result<Op<'a>, Failure> {
        let analysis = self.analysis;
        let revision = self.revision;
        let site = Origin {
            source: revision,
            span: span.clone(),
        };
        let inconsistent = || Failure::InconsistentAnalysis(site.clone());
        if let Some(sources) = analysis.sources() {
            let prelude = analysis.prelude().ok_or_else(inconsistent)?;
            if prelude.revision == analysis.source_key()
                || sources
                    .get(prelude.revision)
                    .is_none_or(|source| source.module.is_some())
            {
                return Err(Failure::Unsupported(site));
            }
        }
        let occurrence = analysis.performed(expr).ok_or_else(inconsistent)?;
        let signature = analysis
            .operation(occurrence.declaration)
            .ok_or_else(inconsistent)?;
        let kind = analysis
            .operation_kind(occurrence.declaration)
            .ok_or_else(|| Failure::Unsupported(site.clone()))?;
        let operation = kind;
        let argument_judgment = analysis.fact(argument).ok_or_else(inconsistent)?.judgment;
        if name.module.as_ref().map(|m| &m.value)
            != signature.name.module.as_ref().map(|m| &m.value)
            || name.member.value != signature.name.member.value
            || occurrence.span != site.span
            || occurrence.result != result
            || occurrence.argument != argument_judgment
        {
            return Err(inconsistent());
        }
        let JoinSource::Join { index: slot, .. } = occurrence.effect.source() else {
            return Err(inconsistent());
        };
        let ordered = analysis
            .graph()
            .joins()
            .get(slot as usize)
            .filter(|join| {
                join.result == occurrence.effect
                    && join.origin == site
                    && join.left.row() == occurrence.argument.evaluation
                    && join.right == occurrence.declared.into()
                    && join.result.row() == result.evaluation
            })
            .ok_or_else(inconsistent)?;
        if ordered.left.row() != occurrence.argument.evaluation
            || ordered.right != occurrence.declared.into()
            || ordered.result.row() != result.evaluation
        {
            return Err(inconsistent());
        }
        let crate::types::RowExpr::Fixed(labels, origin) = analysis
            .graph()
            .inspect(occurrence.declared, self.work)
            .map_err(|error| match error {
                crate::types::Error::WorkLimit => Failure::WorkLimit,
                crate::types::Error::Allocation => Failure::Allocation,
                _ => inconsistent(),
            })?
        else {
            return Err(inconsistent());
        };
        let (_, _, _, _, expected) = operation.contract();
        let mut flags = 0usize;
        let mut count = 0usize;
        for label in labels {
            let Some(index) = expected
                .iter()
                .position(|&(name, argument)| label.name() == name && label.argument() == argument)
            else {
                return Err(Failure::Unsupported(Origin {
                    source: revision,
                    span: span.clone(),
                }));
            };
            let bit = 1usize.checked_shl(index as u32).ok_or_else(inconsistent)?;
            if flags & bit != 0 {
                return Err(Failure::Unsupported(Origin {
                    source: revision,
                    span: span.clone(),
                }));
            }
            flags |= bit;
            count += 1;
        }
        if flags != (1usize << expected.len()) - 1
            || count != expected.len()
            || origin.source != self.revision
            || origin.span != *span
        {
            return Err(inconsistent());
        }
        Ok(Op::Perform {
            argument: Id(argument.index()),
            occurrence,
            signature,
            operation,
        })
    }

    fn pipe(
        &mut self,
        expr: Expr<'a>,
        first: Expr<'a>,
        links: PipeStages<'a>,
        judgment: Judgment,
    ) -> Result<Op<'a>, Failure> {
        let analysis = self.analysis;
        let revision = self.revision;
        let span = expr.span();
        let invalid = || {
            Failure::InconsistentAnalysis(Origin {
                source: revision,
                span: span.clone(),
            })
        };
        let count = links.len();
        let observed = analysis.pipe(expr).ok_or_else(invalid)?;
        if count == 0 || observed.len() != count || first.index() >= expr.index() {
            return Err(invalid());
        }
        let start = self.pipes.len() as u32;
        let end = start.checked_add(count as u32).ok_or(Failure::Allocation)?;
        let validation = count.checked_mul(3).ok_or(Failure::Allocation)?;
        let cost = if (end as usize) > self.pipes.capacity() {
            validation
                .checked_add(end as usize)
                .ok_or(Failure::Allocation)?
        } else {
            validation
        };
        self.charge(cost)?;
        self.pipes
            .try_reserve(count)
            .map_err(|_| Failure::Allocation)?;
        let first_fact = analysis.fact(first).ok_or_else(invalid)?;
        let first_effect = analysis.effect(first).ok_or_else(invalid)?;
        if first_fact.judgment.evaluation != first_effect.row() {
            return Err(invalid());
        }
        let mut previous: Option<&'a Application> = None;
        let mut previous_effect = None;
        let mut ast = links.iter();
        for (index, step) in observed.enumerate() {
            let (pipe_span, stage_expr) = ast.next().ok_or_else(invalid)?;
            if step.pipe != pipe_span
                || step.stage.span() != stage_expr.span()
                || step.stage.index() != stage_expr.index()
                || stage_expr.index() >= expr.index()
                || step.span != (expr.span().start..stage_expr.span().end)
                || step.application.span != step.span
            {
                return Err(invalid());
            }
            let input = match (index, step.input) {
                (0, PipeOperand::Expression(input_expr)) if input_expr.index() == first.index() => {
                    PipeInput::First(Id(first.index()))
                }
                (i, PipeOperand::Previous(previous)) if i > 0 && previous + 1 == i => {
                    PipeInput::Previous(previous)
                }
                _ => return Err(invalid()),
            };
            let stage_effect = analysis.effect(stage_expr).ok_or_else(invalid)?;
            let input_judgment = if index == 0 {
                first_fact.judgment
            } else {
                previous.ok_or_else(invalid)?.result
            };
            let input_effect = if index == 0 {
                first_effect
            } else {
                previous_effect.ok_or_else(invalid)?
            };
            let stage_fact = analysis.fact(stage_expr).ok_or_else(invalid)?;
            let application = step.application;
            if application.argument != input_judgment
                || application.result.evaluation != application.effect.row()
                || input_judgment.evaluation != input_effect.row()
                || stage_fact.judgment.evaluation != stage_effect.row()
            {
                return Err(invalid());
            }
            let origin = Origin {
                source: revision,
                span: step.span.clone(),
            };
            let outer = checked_join(
                analysis.graph(),
                application.effect,
                &origin,
                application.result.evaluation,
            )
            .ok_or_else(invalid)?;
            if outer.right.row() != application.latent {
                return Err(invalid());
            }
            match stage_fact.reference {
                Some(reference) => {
                    let instance = analysis
                        .graph()
                        .instance(reference)
                        .map_err(|_| invalid())?;
                    if outer.right.source() != JoinSource::Call(instance.id) {
                        return Err(invalid());
                    }
                }
                None => {
                    if outer.right.source() != JoinSource::Row {
                        return Err(invalid());
                    }
                }
            }
            let JoinSource::Join { index: slot, .. } = outer.left.source() else {
                return Err(invalid());
            };
            let inner = analysis
                .graph()
                .joins()
                .get(slot as usize)
                .ok_or_else(invalid)?;
            if inner.result != outer.left
                || inner.origin != origin
                || inner.result.row() != outer.left.row()
                || inner.left != input_effect
                || inner.right != stage_effect
                || inner.left.row() != application.argument.evaluation
                || inner.right.row() != stage_fact.judgment.evaluation
            {
                return Err(invalid());
            }
            self.pipes.push(PipeStage {
                owner: Id(expr.index()),
                pipe: step.pipe,
                span: step.span,
                stage: Id(stage_expr.index()),
                input,
                application,
                inner,
                outer,
            });
            previous = Some(application);
            previous_effect = Some(application.effect);
        }
        if ast.next().is_some() {
            return Err(invalid());
        }
        let last = previous.ok_or_else(invalid)?;
        if last.result != judgment
            || previous_effect != Some(analysis.effect(expr).ok_or_else(invalid)?)
        {
            return Err(invalid());
        }
        Ok(Op::Pipe {
            first: Id(first.index()),
            start,
            end: self.pipes.len() as u32,
        })
    }

    fn arithmetic(
        &mut self,
        expr: Expr<'a>,
        first: Expr<'a>,
        judgment: Judgment,
    ) -> Result<Op<'a>, Failure> {
        let analysis = self.analysis;
        let revision = self.revision;
        let inconsistent = || {
            Failure::InconsistentAnalysis(Origin {
                source: revision,
                span: expr.span(),
            })
        };
        let observed = analysis.arithmetic(expr).ok_or_else(inconsistent)?;
        let start = self.steps.len() as u32;
        let count = observed.len();
        let end = start.checked_add(count as u32).ok_or(Failure::Allocation)?;
        let cost = if (end as usize) > self.steps.capacity() {
            end as usize
        } else {
            count
        };
        self.charge(cost)?;
        self.steps
            .try_reserve(count)
            .map_err(|_| Failure::Allocation)?;
        for step in checked_steps(expr, first, judgment, observed, |x| analysis.file().owns(x)) {
            self.steps.push(step.ok_or_else(inconsistent)?);
        }
        if count == 0 || self.steps.len() != end as usize {
            return Err(inconsistent());
        }
        Ok(Op::Arithmetic {
            first: Id(first.index()),
            start,
            end: self.steps.len() as u32,
        })
    }
}

/// Validate the same occurrence chain for a file or a prepared phrase.
pub(super) fn checked_steps<'a>(
    expr: Expr<'a>,
    first: Expr<'a>,
    judgment: Judgment,
    observed: crate::analysis::ArithmeticSteps<'a>,
    owns: impl Fn(Expr<'a>) -> bool + 'a,
) -> impl Iterator<Item = Option<Step>> + 'a {
    let count = observed.len();
    let child = move |x: Expr<'a>| owns(x) && x.index() < expr.index();
    observed.enumerate().map(move |(i, step)| {
        if i + 1 == count && step.result != judgment {
            return None;
        }
        match step.operand {
            ArithmeticOperand::Expression(x)
                if i == 0 && child(x) && x.index() == first.index() => {}
            ArithmeticOperand::Previous(j) if i.checked_sub(1) == Some(j) => {}
            _ => return None,
        }
        match (step.operator, step.right) {
            (ArithmeticOperator::Negate, None) => {}
            (ArithmeticOperator::Infix(_), Some(rhs)) if child(rhs) => {}
            _ => return None,
        }
        if step.result.ty != judgment.ty || step.result.evaluation != step.effect.row() {
            return None;
        }
        Some(Step {
            owner: Id(expr.index()),
            operator: step.operator,
            operator_span: step.operator_span,
            span: step.span,
            right: step.right.map(|right| Id(right.index())),
            result: step.result,
            effect: step.effect,
        })
    })
}

pub(super) fn checked_join<'a>(
    graph: &'a Graph,
    effect: JoinOperand,
    site: &Origin,
    row: Row,
) -> Option<&'a Join> {
    let JoinSource::Join { index, .. } = effect.source() else {
        return None;
    };
    graph
        .joins()
        .get(index as usize)
        .filter(|join| join.result == effect && join.origin == *site && join.result.row() == row)
}

#[allow(dead_code)]
fn _reserved<T>(count: usize) -> Result<Vec<T>, Failure> {
    reserve(count)
}

// Both consumers use the same arena ordering and exact ordered join evidence.
pub(super) fn checked_control<'a>(
    graph: &'a Graph,
    revision: u32,
    expr: Expr<'a>,
    observe: impl Fn(Expr<'a>) -> Option<(crate::analysis::Fact, JoinOperand)>,
) -> Option<Op<'a>> {
    let (fact, effect) = observe(expr)?;
    let span = expr.span();
    Some(match expr.kind() {
        Expression::Compare(left, op, right) => {
            if effect.row() != fact.judgment.evaluation
                || left.index() >= expr.index()
                || right.index() >= expr.index()
            {
                return None;
            }
            let (left_fact, left_effect) = observe(left)?;
            let (right_fact, right_effect) = observe(right)?;

            if left_fact.judgment.evaluation != left_effect.row()
                || right_fact.judgment.evaluation != right_effect.row()
            {
                return None;
            }
            let origin = Origin {
                source: revision,
                span: span.clone(),
            };
            let join = checked_join(graph, effect, &origin, fact.judgment.evaluation)?;
            if join.left != left_effect || join.right != right_effect {
                return None;
            }
            Op::Compare {
                left: Id(left.index()),
                right: Id(right.index()),
                comparison: op.value,
                operator_start: op.span.start,
                operator_end: op.span.end,
                join,
            }
        }
        Expression::If(condition, yes, no) => {
            if effect.row() != fact.judgment.evaluation
                || condition.index() >= expr.index()
                || yes.index() >= expr.index()
                || no.index() >= expr.index()
            {
                return None;
            }
            let (condition_fact, condition_effect) = observe(condition)?;
            let (yes_fact, yes_effect) = observe(yes)?;
            let (no_fact, no_effect) = observe(no)?;

            if condition_fact.judgment.evaluation != condition_effect.row()
                || yes_fact.judgment.evaluation != yes_effect.row()
                || no_fact.judgment.evaluation != no_effect.row()
            {
                return None;
            }
            let origin = Origin {
                source: revision,
                span: span.clone(),
            };
            let outer = checked_join(graph, effect, &origin, fact.judgment.evaluation)?;
            if outer.right != no_effect {
                return None;
            }
            let JoinSource::Join { index: slot, .. } = outer.left.source() else {
                return None;
            };
            let prefix = graph.joins().get(slot as usize)?;
            if prefix.result != outer.left
                || prefix.origin.source != revision
                || prefix.origin.span != (expr.span().start..yes.span().end)
                || prefix.left != condition_effect
                || prefix.right != yes_effect
                || fact.judgment.ty != yes_fact.judgment.ty
                || condition_fact.scope != fact.scope
                || yes_fact.scope != fact.scope
                || no_fact.scope != fact.scope
            {
                return None;
            }
            Op::If {
                condition: Id(condition.index()),
                yes: Id(yes.index()),
                no: Id(no.index()),
                prefix,
                join: outer,
            }
        }
        _ => return None,
    })
}
