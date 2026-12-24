//! Read checked short-circuit Boolean operators with their source form,
//! operand identities, ordered joins and exact effect occurrences.
use super::{Detail, Fact, Tables};
use crate::types::{Join, JoinOperand, JoinSource, Judgment};
use crate::{Expr, Expression, ShortCircuitOperator, Span};

/// One binary short-circuit operator occurrence. A chain is represented by
/// nested nodes, each with its own record and original operand handles.
pub struct ShortCircuitStep<'a> {
    pub expr: Expr<'a>,
    /// Full enclosing expression span, matching the join origin.
    pub span: Span,
    pub kind: ShortCircuitOperator,
    pub operator_span: Span,
    pub left: Expr<'a>,
    pub right: Expr<'a>,
    pub left_judgment: Judgment,
    pub right_judgment: Judgment,
    /// Result judgment; its type is `bool`.
    pub result: Judgment,
    pub left_effect: JoinOperand,
    pub right_effect: JoinOperand,
    /// The ordered left-then-right join occurrence.
    pub join: &'a Join,
    /// Cumulative effect through this operator, equal to `Analysis::effect(expr)`.
    pub prefix: JoinOperand,
}

/// Allocation-free view of one checked short-circuit operator occurrence.
pub struct ShortCircuitSteps<'a> {
    expr: Expr<'a>,
    kind: ShortCircuitOperator,
    operator_span: Span,
    left: Expr<'a>,
    right: Expr<'a>,
    left_judgment: Judgment,
    right_judgment: Judgment,
    result: Judgment,
    left_effect: JoinOperand,
    right_effect: JoinOperand,
    join: &'a Join,
    remaining: std::ops::Range<usize>,
}

impl Tables {
    pub(super) fn short_circuit<'a>(
        &'a self,
        expr: Expr<'a>,
        fact: &'a Fact,
        joins: &'a [Join],
    ) -> Option<ShortCircuitSteps<'a>> {
        if !matches!(fact.detail, Detail::ShortCircuit) {
            return None;
        }
        let Expression::ShortCircuit(left, op, right) = expr.kind() else {
            return None;
        };
        let left_fact = self.facts.get(left.index())?.as_ref()?;
        let right_fact = self.facts.get(right.index())?.as_ref()?;
        let JoinSource::Join { index, .. } = fact.effect.source() else {
            return None;
        };
        let join = joins.get(index as usize)?;
        if join.result != fact.effect
            || join.left != left_fact.effect
            || join.right != right_fact.effect
            || join.origin.span != expr.span()
            || join.result.row() != fact.judgment.evaluation
            || join.left.row() != left_fact.judgment.evaluation
            || join.right.row() != right_fact.judgment.evaluation
        {
            return None;
        }
        Some(ShortCircuitSteps {
            expr,
            kind: op.value,
            operator_span: op.span,
            left,
            right,
            left_judgment: left_fact.judgment,
            right_judgment: right_fact.judgment,
            result: fact.judgment,
            left_effect: left_fact.effect,
            right_effect: right_fact.effect,
            join,
            remaining: 0..1,
        })
    }
}

impl<'a> ShortCircuitSteps<'a> {
    /// Constant-time access by absolute index. A binary occurrence has one
    /// record; nested nodes are reached through its original operands.
    pub fn get(&self, index: usize) -> Option<ShortCircuitStep<'a>> {
        if index != 0 {
            return None;
        }
        Some(ShortCircuitStep {
            expr: self.expr,
            span: self.expr.span(),
            kind: self.kind,
            operator_span: self.operator_span.clone(),
            left: self.left,
            right: self.right,
            left_judgment: self.left_judgment,
            right_judgment: self.right_judgment,
            result: self.result,
            left_effect: self.left_effect,
            right_effect: self.right_effect,
            join: self.join,
            prefix: self.join.result,
        })
    }
}

impl<'a> Iterator for ShortCircuitSteps<'a> {
    type Item = ShortCircuitStep<'a>;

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

impl DoubleEndedIterator for ShortCircuitSteps<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth_back(n)?;
        self.get(index)
    }
}

impl ExactSizeIterator for ShortCircuitSteps<'_> {}
