//! Normalize checked session or producer facts into the same arena used by
//! command specialization. Never resolve a constructor from its spelling.
use super::*;
use crate::ir::{Algebraic, ConstructorUse, MatchArmIr, PatternIr, PatternKindIr, TupleField};
use crate::types::{ConstructorId, Shape};
use crate::{Pattern, PatternKind};
use Failure::InconsistentAnalysis as Invalid;

#[derive(Default)]
pub(super) struct Arena<'a> {
    pub data: Algebraic<'a>,
    pub patterns: Vec<PatternIr>,
    pub arms: Vec<MatchArmIr>,
}

impl Arena<'_> {
    pub fn constructor(
        &mut self,
        graph: &Graph,
        id: ConstructorId,
        ty: Ty,
        budget: &mut Budget<'_>,
    ) -> Result<u32, Failure> {
        let shape = match graph.resolve(ty, budget.work)?.1 {
            Shape::Arrow { result, .. } => graph.resolve(result, budget.work)?.1,
            shape => shape,
        };
        let Shape::Nominal {
            declaration,
            arguments,
        } = shape
        else {
            return Err(Invalid);
        };
        if declaration != id.declaration() || graph.arguments(arguments).is_none() {
            return Err(Invalid);
        }
        let site = self.data.constructors.len() as u32;
        budget.push(
            &mut self.data.constructors,
            ConstructorUse { id, arguments },
        )?;
        Ok(site)
    }

    pub fn pattern<V>(
        &mut self,
        input: &Input<'_, V>,
        root: Pattern<'_>,
        budget: &mut Budget<'_>,
    ) -> Result<u32, Failure> {
        let mut stack = Vec::new();
        let mut results = Vec::new();
        budget.enqueue(&mut stack, (root, false))?;
        while let Some((pattern, finish)) = stack.pop() {
            let fact = input.pattern(pattern).ok_or(Invalid)?;
            let span = pattern.span();
            let kind = match pattern.kind() {
                PatternKind::Tuple(fields) if !finish => {
                    budget.enqueue(&mut stack, (pattern, true))?;
                    for child in fields.iter().rev() {
                        budget.enqueue(&mut stack, (child, false))?;
                    }
                    continue;
                }
                PatternKind::Pair(left, right) if !finish => {
                    budget.enqueue(&mut stack, (pattern, true))?;
                    budget.enqueue(&mut stack, (right, false))?;
                    budget.enqueue(&mut stack, (left, false))?;
                    continue;
                }
                PatternKind::Constructor(_, Some(child)) | PatternKind::Some(child) if !finish => {
                    budget.enqueue(&mut stack, (pattern, true))?;
                    budget.enqueue(&mut stack, (child, false))?;
                    continue;
                }
                PatternKind::Tuple(fields) => {
                    let len = fields.iter().len();
                    let first = results.len().checked_sub(len).ok_or(Invalid)?;
                    let start = self.data.patterns.len() as u32;
                    for child in results.drain(first..) {
                        budget.push(&mut self.data.patterns, child)?;
                    }
                    PatternKindIr::Tuple {
                        start,
                        len: len as u32,
                    }
                }
                PatternKind::Pair(..) => {
                    let right = results.pop().ok_or(Invalid)?;
                    PatternKindIr::Pair(results.pop().ok_or(Invalid)?, right)
                }
                PatternKind::Bind(binder) => PatternKindIr::Bind {
                    named: binder.value.is_some(),
                },
                PatternKind::Bool(expected) => PatternKindIr::Bool(expected),
                _ if fact.constructor.is_some() => {
                    let site = self.constructor(
                        input.graph,
                        fact.constructor.ok_or(Invalid)?,
                        fact.ty,
                        budget,
                    )?;
                    let payload = if finish {
                        Some(results.pop().ok_or(Invalid)?)
                    } else {
                        None
                    };
                    PatternKindIr::Constructor { site, payload }
                }
                _ => {
                    return Err(Failure::Unsupported(Origin {
                        source: input.revision,
                        span,
                    }))
                }
            };
            if matches!(kind, PatternKindIr::Bind { named: true }) != fact.binding.is_some()
                || fact.binding.is_some_and(|id| !input.is_local(id))
            {
                return Err(Invalid);
            }
            let index = self.patterns.len() as u32;
            budget.push(
                &mut self.patterns,
                PatternIr {
                    span,
                    ty: fact.ty,
                    binding: fact.binding,
                    kind,
                },
            )?;
            budget.push(&mut results, index)?;
        }
        let [root] = results[..] else {
            return Err(Invalid);
        };
        Ok(root)
    }

    pub fn operation<'a, V>(
        &mut self,
        input: &Input<'a, V>,
        expr: crate::Expr<'a>,
        budget: &mut Budget<'_>,
    ) -> Result<Op<'a>, Failure> {
        let span = expr.span();
        let origin = |end| Origin {
            source: input.revision,
            span: span.start..end,
        };
        let effect = |child| input.effect(child).ok_or(Invalid);
        let join = |prefix: JoinOperand, end| {
            checked_join(input.graph, prefix, &origin(end), prefix.row()).ok_or(Invalid)
        };
        let fact = input.fact(expr).ok_or(Invalid)?;
        Ok(match expr.kind() {
            Expression::Let(def, tail) if fact.constructor.is_some() => {
                let pattern = expr.let_pattern().ok_or(Invalid)?;
                if input.pattern(pattern).and_then(|p| p.constructor) != fact.constructor
                    || def.body.index() >= expr.index()
                    || tail.index() >= expr.index()
                {
                    return Err(Invalid);
                }
                Op::Destructure {
                    pattern: self.pattern(input, pattern, budget)?,
                    value: Id(def.body.index()),
                    body: Id(tail.index()),
                }
            }
            Expression::Bool(b) => Op::Bool(b),
            Expression::Pair(left, right) => {
                let j = join(effect(expr)?, span.end)?;
                if j.left != effect(left)? || j.right != effect(right)? {
                    return Err(Invalid);
                }
                Op::Pair {
                    left: Id(left.index()),
                    right: Id(right.index()),
                    join: j,
                }
            }
            Expression::Tuple(fields) => {
                let start = self.data.fields.len();
                let mut prefix = effect(expr)?;
                for (i, child) in fields.iter().enumerate().rev() {
                    budget.push(
                        &mut self.data.fields,
                        TupleField {
                            expr: Id(child.index()),
                            prefix,
                        },
                    )?;
                    if i == 0 {
                        if prefix != effect(child)? {
                            return Err(Invalid);
                        }
                    } else {
                        let j = join(prefix, child.span().end)?;
                        if j.right != effect(child)? {
                            return Err(Invalid);
                        }
                        prefix = j.left;
                    }
                }
                self.data.fields[start..].reverse();
                Op::Tuple {
                    start: start as u32,
                    len: fields.iter().len() as u32,
                }
            }
            Expression::Destructure(pattern, value, body) => Op::Destructure {
                pattern: self.pattern(input, pattern, budget)?,
                value: Id(value.index()),
                body: Id(body.index()),
            },
            Expression::Match(subject, arms) => {
                let start = self.arms.len();
                let len = arms.iter().len();
                let mut prefix = effect(subject)?;
                for (i, (pattern, body)) in arms.iter().enumerate() {
                    let arm = input
                        .pattern(pattern)
                        .and_then(|f| f.arm_effect)
                        .ok_or(Invalid)?;
                    let j = join(
                        arm,
                        if i + 1 == len {
                            span.end
                        } else {
                            body.span().end
                        },
                    )?;
                    if j.left != prefix || j.right != effect(body)? {
                        return Err(Invalid);
                    }
                    prefix = arm;
                    let pattern = self.pattern(input, pattern, budget)?;
                    budget.push(
                        &mut self.arms,
                        MatchArmIr {
                            pattern,
                            effect: arm,
                            body: Id(body.index()),
                        },
                    )?;
                }
                if prefix != effect(expr)? {
                    return Err(Invalid);
                }
                Op::Match {
                    subject: Id(subject.index()),
                    arms_start: start as u32,
                    arms_len: len as u32,
                }
            }
            _ => {
                let site = self.constructor(
                    input.graph,
                    fact.constructor.ok_or(Invalid)?,
                    fact.judgment.ty,
                    budget,
                )?;
                let payload = match expr.kind() {
                    Expression::OptionSome(child) if effect(child)? == effect(expr)? => {
                        Some(Id(child.index()))
                    }
                    Expression::OptionNone | Expression::Name(_) => None,
                    _ => return Err(Invalid),
                };
                Op::Constructor { site, payload }
            }
        })
    }
}
