//! Read checked arithmetic in evaluation order. The syntax owns operand and
//! operator spans. The graph owns each ordered join, including identity folds.
use super::{Analysis, Detail, Fact, Tables};
use crate::numeric::{ArithmeticOp, IntegerKind};
use crate::types::{Error, Graph, Join, JoinOperand, Judgment, Shape};
use crate::{Expr, Expression, Operator, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithmeticOperator {
    Negate,
    Infix(Operator),
}

/// The first input is an arena expression. Later steps consume the previous
/// result of this same expression, identified by its zero-based step index.
#[derive(Clone, Copy)]
pub enum ArithmeticOperand<'a> {
    Expression(Expr<'a>),
    Previous(usize),
}

pub struct ArithmeticStep<'a> {
    pub operator: ArithmeticOperator,
    pub operator_span: Span,
    /// From the start of this prefix through its last evaluated operand.
    pub span: Span,
    pub operand: ArithmeticOperand<'a>,
    /// Present only for binary operators.
    pub right: Option<Expr<'a>>,
    pub result: Judgment,
    pub effect: JoinOperand,
}

impl ArithmeticStep<'_> {
    /// Resolve the source kind in the graph that produced this step. Both
    /// command and phrase consumers retain operand order and operator spans.
    pub fn integer_operation(
        &self,
        graph: &Graph,
        work: &mut u32,
    ) -> Result<(IntegerKind, ArithmeticOp), Error> {
        let Shape::Integer(kind) = graph.resolve(self.result.ty, work)?.1 else {
            return Err(Error::InvalidHandle);
        };
        Ok((kind, self.operator.integer_op()))
    }
}

impl ArithmeticOperator {
    pub(crate) fn integer_op(self) -> ArithmeticOp {
        match self {
            Self::Negate => ArithmeticOp::Neg,
            Self::Infix(Operator::Add) => ArithmeticOp::Add,
            Self::Infix(Operator::Subtract) => ArithmeticOp::Sub,
            Self::Infix(Operator::Multiply) => ArithmeticOp::Mul,
        }
    }
}

/// One flat precedence level, or a run of prefix signs. Nested arithmetic
/// retains its own sequence and is reached through the original operands.
pub struct ArithmeticSteps<'a> {
    expr: Expr<'a>,
    fact: &'a Fact,
    indices: &'a [u32],
    joins: &'a [Join],
    remaining: std::ops::Range<usize>,
}

impl Analysis<'_> {
    /// Returns None for unrelated syntax and expressions from another parse.
    /// A sign absorbed by a decimal belongs to the integer literal.
    pub fn arithmetic<'a>(&'a self, expr: Expr<'a>) -> Option<ArithmeticSteps<'a>> {
        self.tables
            .arithmetic(expr, self.fact(expr)?, self.graph.joins())
    }
}

impl Tables {
    pub(super) fn arithmetic<'a>(
        &'a self,
        expr: Expr<'a>,
        fact: &'a Fact,
        joins: &'a [Join],
    ) -> Option<ArithmeticSteps<'a>> {
        let (count, indices) = match (expr.kind(), fact.detail) {
            (Expression::Negate(signs, _), _) => (signs.len(), &[][..]),
            (Expression::Infix(_, terms), Detail::Infix(start)) => {
                let n = terms.iter().len();
                (n, &self.join_indices[start..start + n])
            }
            _ => return None,
        };
        Some(ArithmeticSteps {
            expr,
            fact,
            indices,
            joins,
            remaining: 0..count,
        })
    }
}

impl<'a> ArithmeticSteps<'a> {
    /// Constant-time access by absolute step index, independent of iteration.
    pub fn get(&self, index: usize) -> Option<ArithmeticStep<'a>> {
        let (operator, operator_span, span, first, right, effect) = match self.expr.kind() {
            Expression::Negate(signs, child) => {
                if index >= signs.len() {
                    return None;
                }
                let sign = &signs[signs.len() - 1 - index];
                (
                    ArithmeticOperator::Negate,
                    sign.clone(),
                    sign.start..self.expr.span().end,
                    child,
                    None,
                    self.fact.effect,
                )
            }
            Expression::Infix(first, terms) => {
                let (op, right) = terms.get(index)?;
                let join = &self.joins[self.indices[index] as usize];
                (
                    ArithmeticOperator::Infix(op.value),
                    op.span.clone(),
                    join.origin.span.clone(),
                    first,
                    Some(right),
                    join.result,
                )
            }
            _ => unreachable!(),
        };
        // All steps at this level were constrained to the same checked integer type.
        Some(ArithmeticStep {
            operator,
            operator_span,
            span,
            right,
            effect,
            operand: match index.checked_sub(1) {
                Some(i) => ArithmeticOperand::Previous(i),
                None => ArithmeticOperand::Expression(first),
            },
            result: Judgment {
                ty: self.fact.judgment.ty,
                evaluation: effect.row(),
            },
        })
    }
}

impl<'a> Iterator for ArithmeticSteps<'a> {
    type Item = ArithmeticStep<'a>;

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

impl DoubleEndedIterator for ArithmeticSteps<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth_back(n)?;
        self.get(index)
    }
}

impl ExactSizeIterator for ArithmeticSteps<'_> {}
