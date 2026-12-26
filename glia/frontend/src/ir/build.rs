mod bytes;

use super::{
    Definition, Failure, Id, Initializer, Local, Node, Op, PipeInput, PipeStage, Program, Step,
};
use crate::analysis::{
    Analysis, Application, ArithmeticOperand, ArithmeticOperator, Binding, BindingKind, Ordinary,
    PipeOperand,
};
use crate::syntax::PipeStages;
use crate::types::{BindingId, Graph, Join, JoinOperand, JoinSource, Judgment, Origin};
use crate::{Expr, Expression, Parameter, Span};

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

impl<'a> Program<'a> {
    pub fn build(analysis: &'a Analysis<'_>, work: &mut u32) -> Result<Self, Failure> {
        Self::build_with(analysis, work, |id| {
            analysis.ordinary(id).map(|d| (d.id, d.origin))
        })
    }

    #[cfg(test)]
    pub(crate) fn build_with_external(
        analysis: &'a Analysis<'_>,
        work: &mut u32,
        declaration: (BindingId, &Origin),
    ) -> Result<Self, Failure> {
        Self::build_with(analysis, work, |_| Some(declaration))
    }

    fn build_with<'d>(
        analysis: &'a Analysis<'_>,
        work: &mut u32,
        external: impl Fn(BindingId) -> Option<(BindingId, &'d Origin)>,
    ) -> Result<Self, Failure> {
        let expressions = analysis.file().expressions();
        // Prepay both linear passes, including the binding scan hidden by
        // definitions(). Each definition has a binding, parameters included
        // in the upper bound. Pair edges, arithmetic steps, fold stages,
        // scratch growth and the operation profile comparison pay separately.
        let bindings = analysis.bindings().len();
        charge(work, bindings + expressions.len())?;
        // Observe each expression once and retain only disjoint outer call
        // spans; guarded expressions then use logarithmic lookup instead of
        // rescanning the arena or re-observing collection calls.
        let collection_spans = collection_call_spans(analysis, work)?;
        if !collection_spans.is_empty() {
            let lookup_bits =
                usize::BITS as usize - collection_spans.len().leading_zeros() as usize;
            charge(work, expressions.len().saturating_mul(lookup_bits))?;
        }

        let mut definitions = reserve(bindings)?;
        let mut nodes = reserve(expressions.len())?;
        let mut steps = Vec::new();
        let mut first_pair = None;
        let mut first_byte = None;
        let mut folds = Vec::new();
        let mut pipes = Vec::new();
        let mut operations = None;
        let mut callbacks = Vec::new();
        let revision = analysis.source_key();
        let graph = analysis.graph();
        let binding_at = |id, span: Span| {
            let site = Origin {
                source: revision,
                span,
            };
            let Ok((_, origin, _)) = graph.initializer(id) else {
                return Err(Failure::InconsistentAnalysis(site));
            };
            // Absence from the source table is not proof of external ownership.
            match analysis.binding(id) {
                Some(b) if origin.source == revision && origin.span == b.span => Ok(None),
                None if external(id) == Some((id, origin)) => bytes::ordinary(analysis, id)
                    .map(Some)
                    .ok_or(Failure::Unsupported(site)),
                None if analysis
                    .pinned(id)
                    .is_some_and(|p| p.id == id && p.origin == origin) =>
                {
                    Err(Failure::Unsupported(site))
                }
                _ => Err(Failure::InconsistentAnalysis(site)),
            }
        };
        for (def, binding) in analysis.definitions() {
            definitions.push(definition(analysis, def, binding, &binding_at)?);
        }
        let top_level = definitions.len();
        for expr in expressions {
            let site = || Origin {
                source: revision,
                span: expr.span(),
            };
            let inconsistent = || Failure::InconsistentAnalysis(site());
            let fact = analysis.fact(expr).ok_or_else(inconsistent)?;
            if let Some(span) = enclosing_collection_span(&collection_spans, &expr.span()) {
                return Err(Failure::Unsupported(Origin {
                    source: revision,
                    span,
                }));
            }
            let op = match expr.kind() {
                Expression::Map(..)
                | Expression::List(..)
                | Expression::OptionSome(_)
                | Expression::OptionNone
                | Expression::Match(..)
                | Expression::Destructure(..) => {
                    return Err(Failure::Unsupported(site()));
                }
                Expression::Pipe(first, links) => pipe(
                    analysis,
                    expr,
                    first,
                    links,
                    fact.judgment,
                    &nodes,
                    &mut callbacks,
                    &mut pipes,
                    work,
                )?,
                Expression::Bool(value) => Op::Bool(value),
                Expression::Compare(left, op, right) => {
                    charge(work, 2)?;
                    let effect = analysis.effect(expr).ok_or_else(inconsistent)?;
                    if effect.row() != fact.judgment.evaluation
                        || left.index() >= nodes.len()
                        || right.index() >= nodes.len()
                    {
                        return Err(inconsistent());
                    }
                    let left_fact = analysis.fact(left).ok_or_else(inconsistent)?;
                    let right_fact = analysis.fact(right).ok_or_else(inconsistent)?;
                    let left_effect = analysis.effect(left).ok_or_else(inconsistent)?;
                    let right_effect = analysis.effect(right).ok_or_else(inconsistent)?;
                    if left_fact.judgment.evaluation != left_effect.row()
                        || right_fact.judgment.evaluation != right_effect.row()
                    {
                        return Err(inconsistent());
                    }
                    let origin = site();
                    let join = checked_join(graph, effect, &origin, fact.judgment.evaluation)
                        .ok_or_else(inconsistent)?;
                    if join.left != left_effect || join.right != right_effect {
                        return Err(inconsistent());
                    }
                    Op::Compare {
                        left: index(left),
                        right: index(right),
                        comparison: op.value,
                        operator_start: op.span.start,
                        operator_end: op.span.end,
                        join,
                    }
                }
                Expression::ShortCircuit(left, op, right) => {
                    charge(work, 2)?;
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
                        || left.index() >= nodes.len()
                        || right.index() >= nodes.len()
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
                    let origin = site();
                    let join = checked_join(graph, effect, &origin, fact.judgment.evaluation)
                        .ok_or_else(inconsistent)?;
                    if !std::ptr::eq(step.join, join)
                        || join.left != left_effect
                        || join.right != right_effect
                    {
                        return Err(inconsistent());
                    }
                    Op::ShortCircuit {
                        left: index(left),
                        right: index(right),
                        operator: step.kind,
                        operator_start: step.operator_span.start,
                        operator_end: step.operator_span.end,
                        join: step.join,
                    }
                }
                Expression::If(condition, yes, no) => {
                    charge(work, 3)?;
                    let effect = analysis.effect(expr).ok_or_else(inconsistent)?;
                    if effect.row() != fact.judgment.evaluation
                        || condition.index() >= nodes.len()
                        || yes.index() >= nodes.len()
                        || no.index() >= nodes.len()
                    {
                        return Err(inconsistent());
                    }
                    let condition_fact = analysis.fact(condition).ok_or_else(inconsistent)?;
                    let yes_fact = analysis.fact(yes).ok_or_else(inconsistent)?;
                    let no_fact = analysis.fact(no).ok_or_else(inconsistent)?;
                    let condition_effect = analysis.effect(condition).ok_or_else(inconsistent)?;
                    let yes_effect = analysis.effect(yes).ok_or_else(inconsistent)?;
                    let no_effect = analysis.effect(no).ok_or_else(inconsistent)?;
                    if condition_fact.judgment.evaluation != condition_effect.row()
                        || yes_fact.judgment.evaluation != yes_effect.row()
                        || no_fact.judgment.evaluation != no_effect.row()
                    {
                        return Err(inconsistent());
                    }
                    let origin = site();
                    let outer = checked_join(graph, effect, &origin, fact.judgment.evaluation)
                        .ok_or_else(inconsistent)?;
                    if outer.right != no_effect {
                        return Err(inconsistent());
                    }
                    let JoinSource::Join { index: slot, .. } = outer.left.source() else {
                        return Err(inconsistent());
                    };
                    let prefix = graph.joins().get(slot as usize).ok_or_else(inconsistent)?;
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
                        return Err(inconsistent());
                    }
                    Op::If {
                        condition: index(condition),
                        yes: index(yes),
                        no: index(no),
                        prefix,
                        join: outer,
                    }
                }
                Expression::Unit => Op::Unit,
                Expression::Integer(i) => Op::Integer(i),
                Expression::String(s) => Op::String(s),
                Expression::Name(name) => {
                    let id = fact.reference.ok_or_else(inconsistent)?;
                    let instance = graph.instance(id).map_err(|_| inconsistent())?;
                    match binding_at(instance.binding, expr.span())? {
                        Some(declaration) => {
                            if instance.origin != site() || instance.ty != fact.judgment.ty {
                                return Err(inconsistent());
                            }
                            first_byte.get_or_insert(index(expr));
                            Op::Ordinary {
                                instance,
                                declaration,
                            }
                        }
                        None if name.module.is_some() => return Err(Failure::Unsupported(site())),
                        None => Op::Reference(instance),
                    }
                }
                Expression::Group(child) => Op::Group(index(child)),
                Expression::Pair(_, _) => {
                    charge(work, 2)?;
                    let pair = analysis.pair(expr).ok_or_else(inconsistent)?;
                    let JoinSource::Join { index: slot, .. } = pair.effect.source() else {
                        return Err(inconsistent());
                    };
                    // The slot locates a candidate. Compare the entire occurrence,
                    // including its birth, even when both fields share a row.
                    let join = graph.joins().get(slot as usize).ok_or_else(inconsistent)?;
                    if join.result != pair.effect
                        || join.origin.source != revision
                        || join.origin.span != pair.span
                        || join.result.row() != pair.judgment.evaluation
                    {
                        return Err(inconsistent());
                    }
                    for (field, operand) in [(pair.left, join.left), (pair.right, join.right)] {
                        if field.expr.index() >= nodes.len()
                            || field.effect != operand
                            || field.judgment.evaluation != operand.row()
                        {
                            return Err(inconsistent());
                        }
                    }
                    first_pair.get_or_insert(&join.origin);
                    Op::Pair {
                        left: index(pair.left.expr),
                        right: index(pair.right.expr),
                        join,
                    }
                }
                Expression::Negate(_, first) | Expression::Infix(first, _) => {
                    arithmetic(analysis, expr, first, fact.judgment, &mut steps, work)?
                }
                Expression::Let(def, tail) => {
                    let binding = fact
                        .binding
                        .and_then(|id| analysis.binding(id))
                        .ok_or_else(inconsistent)?;
                    let local = Local(definitions.len());
                    definitions.push(definition(analysis, def, binding, &binding_at)?);
                    Op::Let(local, index(tail))
                }
                Expression::Perform(name, argument) => {
                    first_byte.get_or_insert(index(expr));
                    let selected = match &operations {
                        Some(ids) => ids,
                        None => {
                            operations.insert(bytes::Operations::select(analysis, site(), work)?)
                        }
                    };
                    selected.perform(analysis, expr, name, argument, fact.judgment)?
                }
                Expression::Func(params, body) => {
                    let op = bytes::callback(analysis, expr, params, body)?;
                    bytes::append(&mut callbacks, index(expr), work)?;
                    op
                }
                Expression::Apply(callee, _) => {
                    let mut stages = analysis.stages(expr).ok_or_else(inconsistent)?;
                    match stages.len() {
                        0 => return Err(inconsistent()),
                        1 => {
                            let (argument, stage) = stages.next().ok_or_else(inconsistent)?;
                            Op::Apply {
                                callee: index(callee),
                                argument: index(argument),
                                latent: &stage.latent,
                                effect: &stage.effect,
                            }
                        }
                        3 => {
                            let (declaration, calls) =
                                bytes::fold(analysis, expr, callee, &nodes, stages, work)?;
                            // Postorder closes any folds in the option before this
                            // one. Each literal belongs to exactly one argument.
                            let callback = bytes::ungroup(&nodes, calls[1].argument, work)?;
                            if Some(callback) != callbacks.pop() {
                                return Err(Failure::Unsupported(site()));
                            }
                            let stages = folds.len();
                            bytes::append(&mut folds, calls, work)?;
                            Op::Fold {
                                callee: index(callee),
                                declaration,
                                stages,
                            }
                        }
                        _ => return Err(Failure::Unsupported(site())),
                    }
                }
            };
            nodes.push(Node {
                span: expr.span(),
                scope: fact.scope,
                judgment: fact.judgment,
                op,
            });
        }
        if let Some(id) = callbacks.first() {
            return Err(Failure::Unsupported(Origin {
                source: revision,
                span: nodes[id.0].span.clone(),
            }));
        }
        Ok(Self {
            folds,
            first_byte,
            source: analysis.source(),
            revision,
            graph,
            entry: analysis.entry(),
            definitions,
            top_level,
            nodes,
            steps,
            pipes,
            first_pair,
        })
    }
}

fn collection_call_spans(analysis: &Analysis<'_>, work: &mut u32) -> Result<Vec<Span>, Failure> {
    let expressions = analysis.file().expressions();
    charge(work, expressions.len())?;
    let collection_bits = analysis.collection_lookup_bits();
    if collection_bits > 0 {
        charge(work, expressions.len().saturating_mul(collection_bits))?;
    }
    let mut spans = Vec::new();
    for candidate in expressions {
        if let Some(call) = analysis.collection(candidate) {
            // Indexed observation work is bounded by the call's arity.
            charge(work, 1 + call.arguments.len())?;
            spans.try_reserve(1).map_err(|_| Failure::Allocation)?;
            spans.push(call.span);
        }
    }
    let count = spans.len();
    if count > 1 {
        let bits = usize::BITS as usize - count.leading_zeros() as usize;
        charge(work, count.saturating_mul(bits.saturating_add(1)))?;
        spans.sort_unstable_by(|a, b| a.start.cmp(&b.start).then_with(|| b.end.cmp(&a.end)));
        let mut kept = 0usize;
        let mut max_end = 0usize;
        for index in 0..count {
            let span = spans[index].clone();
            if span.end > max_end {
                max_end = span.end;
                spans[kept] = spans[index].clone();
                kept += 1;
            }
        }
        spans.truncate(kept);
    }
    Ok(spans)
}

fn enclosing_collection_span(spans: &[Span], span: &Span) -> Option<Span> {
    let index = spans.partition_point(|candidate| candidate.start <= span.start);
    if index == 0 {
        return None;
    }
    let candidate = &spans[index - 1];
    (candidate.end >= span.end).then(|| candidate.clone())
}

fn checked_join<'a>(
    graph: &'a Graph,
    effect: JoinOperand,
    site: &Origin,
    row: crate::types::Row,
) -> Option<&'a Join> {
    let JoinSource::Join { index, .. } = effect.source() else {
        return None;
    };
    graph
        .joins()
        .get(index as usize)
        .filter(|join| join.result == effect && join.origin == *site && join.result.row() == row)
}

#[allow(clippy::too_many_arguments)]
fn pipe<'a>(
    analysis: &'a Analysis<'_>,
    expr: Expr<'a>,
    first: Expr<'_>,
    links: PipeStages<'_>,
    judgment: Judgment,
    nodes: &[Node<'a>],
    callbacks: &mut Vec<Id>,
    pipes: &mut Vec<PipeStage<'a>>,
    work: &mut u32,
) -> Result<Op<'a>, Failure> {
    let revision = analysis.source_key();
    let invalid = || {
        Failure::InconsistentAnalysis(Origin {
            source: revision,
            span: expr.span(),
        })
    };
    let count = links.len();
    let observed = analysis.pipe(expr).ok_or_else(invalid)?;
    if count == 0 || observed.len() != count || first.index() >= nodes.len() {
        return Err(invalid());
    }
    let start = pipes.len();
    let end = start.checked_add(count).ok_or(Failure::Allocation)?;
    let validation = count.checked_mul(3).ok_or(Failure::Allocation)?;
    let cost = if end > pipes.capacity() {
        validation.checked_add(end).ok_or(Failure::Allocation)?
    } else {
        validation
    };
    charge(work, cost)?;
    pipes.try_reserve(count).map_err(|_| Failure::Allocation)?;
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
            || stage_expr.index() >= nodes.len()
            || step.span != (expr.span().start..stage_expr.span().end)
            || step.application.span != step.span
        {
            return Err(invalid());
        }
        let input = match (index, step.input) {
            (0, PipeOperand::Expression(expr)) if expr.index() == first.index() => {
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
        let stage_node = &nodes[stage_expr.index()];
        let stage_fact = analysis.fact(stage_expr).ok_or_else(invalid)?;
        let application = step.application;
        if application.argument != input_judgment
            || application.callee != stage_node.judgment
            || application.result.evaluation != application.effect.row()
            || input_judgment.evaluation != input_effect.row()
            || stage_node.judgment.evaluation != stage_effect.row()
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
            || inner.right.row() != stage_node.judgment.evaluation
        {
            return Err(invalid());
        }
        pipes.push(PipeStage {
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
    for offset in (0..count).rev() {
        let stage = &pipes[start + offset];
        let mut id = stage.stage;
        loop {
            match nodes[id.0].op {
                Op::Group(next) => id = next,
                Op::Let(_, next) => id = next,
                _ => break,
            }
        }
        if matches!(nodes[id.0].op, Op::Callback { .. }) {
            if callbacks.last() != Some(&id) {
                return Err(Failure::Unsupported(Origin {
                    source: revision,
                    span: nodes[id.0].span.clone(),
                }));
            }
            callbacks.pop();
        }
    }
    Ok(Op::Pipe {
        first: index(first),
        start,
        end: pipes.len(),
    })
}

fn arithmetic<'a>(
    analysis: &'a Analysis<'_>,
    expr: Expr<'_>,
    first: Expr<'_>,
    judgment: Judgment,
    steps: &mut Vec<Step>,
    work: &mut u32,
) -> Result<Op<'a>, Failure> {
    let inconsistent = || {
        Failure::InconsistentAnalysis(Origin {
            source: analysis.source_key(),
            span: expr.span(),
        })
    };
    let observed = analysis.arithmetic(expr).ok_or_else(inconsistent)?;
    let start = steps.len();
    let count = observed.len();
    let end = start.checked_add(count).ok_or(Failure::Allocation)?;
    // Charge each step once and all live entries on a potential move.
    // Amortized growth avoids copying the table for each small expression.
    let cost = if end > steps.capacity() { end } else { count };
    charge(work, cost)?;
    steps.try_reserve(count).map_err(|_| Failure::Allocation)?;
    let child = |x: Expr<'_>| analysis.file().owns(x) && x.index() < expr.index();
    for (i, step) in observed.enumerate() {
        match step.operand {
            ArithmeticOperand::Expression(x)
                if i == 0 && child(x) && x.index() == first.index() => {}
            ArithmeticOperand::Previous(j) if i.checked_sub(1) == Some(j) => {}
            _ => return Err(inconsistent()),
        }
        match (step.operator, step.right) {
            (ArithmeticOperator::Negate, None) => {}
            (ArithmeticOperator::Infix(_), Some(rhs)) if child(rhs) => {}
            _ => return Err(inconsistent()),
        }
        if i >= count
            || step.result.ty != judgment.ty
            || step.result.evaluation != step.effect.row()
        {
            return Err(inconsistent());
        }
        steps.push(Step {
            owner: index(expr),
            operator: step.operator,
            operator_span: step.operator_span,
            span: step.span,
            right: step.right.map(index),
            result: step.result,
            effect: step.effect,
        });
    }
    if count == 0 || steps.len() != end || steps[end - 1].result != judgment {
        return Err(inconsistent());
    }
    Ok(Op::Arithmetic {
        first: index(first),
        start,
        end,
    })
}

fn index(expr: Expr<'_>) -> Id {
    Id(expr.index())
}

fn definition<'a>(
    analysis: &'a Analysis<'_>,
    def: crate::Definition<'_>,
    binding: &Binding,
    binding_at: &impl Fn(BindingId, Span) -> Result<Option<Ordinary<'a>>, Failure>,
) -> Result<Definition, Failure> {
    let site = || Origin {
        source: analysis.source_key(),
        span: def.span.clone(),
    };
    if def.pure.is_some() || def.parameters.len() > 1 {
        return Err(Failure::Unsupported(site()));
    }
    let kind = match (binding.kind, def.parameters) {
        (BindingKind::Function { .. }, [param]) => {
            let Some([formal]) = analysis.parameters(binding.id) else {
                return Err(Failure::InconsistentAnalysis(site()));
            };
            let span = match (param, formal.binding) {
                (Parameter::Unit(span), None) => span,
                (Parameter::Bind(binder), Some(_)) => &binder.span,
                _ => return Err(Failure::InconsistentAnalysis(site())),
            };
            Initializer::Function {
                parameter: formal.binding,
                span: span.clone(),
            }
        }
        // Direct literals generalize like explicit functions. Groups
        // preserve the literal facts even with no written formals here.
        (BindingKind::Function { .. }, []) if analysis.literal_parameters(def.body).is_some() => {
            return Err(Failure::Unsupported(site()));
        }
        (BindingKind::Alias(target), []) => {
            // Check every immediate edge once, even in unused definitions.
            // Specialization can inspect the target without evaluating the RHS.
            binding_at(target, def.body.span())?;
            if !matches!(analysis.graph().initializer(binding.id), Ok((_, _, Some(id))) if id == target)
            {
                return Err(Failure::InconsistentAnalysis(Origin {
                    source: analysis.source_key(),
                    span: def.body.span(),
                }));
            }
            Initializer::Alias(target)
        }
        (BindingKind::Value, []) => Initializer::Value,
        _ => return Err(Failure::InconsistentAnalysis(site())),
    };
    Ok(Definition {
        binding: binding.id,
        span: def.span,
        discard: def.binder.value.is_none(),
        kind,
        body: index(def.body),
    })
}
