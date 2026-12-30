//! Numeric instructions for consumers of the owned phrase plan. This view
//! borrows no graph handles and requires no second plan or allocation.
use super::Kind;
use crate::numeric::{ArithmeticError, ArithmeticOp, BitOp, Integer, IntegerKind, OverflowMode};
use crate::Comparison;

/// The kind is the logical operand type, even for comparisons returning bool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericOp {
    Literal(Integer),
    I32Bit(BitOp),
    Arithmetic {
        kind: IntegerKind,
        operator: ArithmeticOp,
        overflow: OverflowMode,
    },
    Compare {
        kind: IntegerKind,
        comparison: Comparison,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericResult {
    Integer(Integer),
    Bool(bool),
}

impl Kind {
    /// Select the compiler's numeric operation for a submission or producer.
    /// Keep the enclosing operation for its judgment, origin and arithmetic
    /// evidence. Comparisons retain their operator span in the control table.
    ///
    /// Specialization admits only i32 for these instructions. Other
    /// equality (including structural equality) uses the separate Equal path.
    pub fn numeric(self) -> Option<NumericOp> {
        match self {
            Self::I32Bit { op, .. } => Some(NumericOp::I32Bit(op)),
            Self::I32(n) => Some(NumericOp::Literal(Integer::I32(n))),
            Self::Arithmetic(op) => Some(NumericOp::Arithmetic {
                kind: IntegerKind::I32,
                operator: op.integer_op(),
                overflow: OverflowMode::Wrap,
            }),
            Self::Compare(comparison) => Some(NumericOp::Compare {
                kind: IntegerKind::I32,
                comparison,
            }),
            _ => None,
        }
    }
}

impl NumericOp {
    /// Number of stack operands consumed. A literal pushes without popping.
    pub fn arity(self) -> usize {
        match self {
            Self::Literal(_) => 0,
            Self::I32Bit(BitOp::Popcount) => 1,
            Self::I32Bit(_) => 2,
            Self::Arithmetic {
                operator: ArithmeticOp::Neg,
                ..
            } => 1,
            Self::Arithmetic { .. } | Self::Compare { .. } => 2,
        }
    }

    /// Supply the last `arity()` operands in evaluation order (left first).
    /// A shape mismatch is an invalid plan or value, never a source failure.
    pub fn eval(self, operands: &[Integer]) -> Result<NumericResult, ArithmeticError> {
        use ArithmeticError::InvalidOperands;
        match (self, operands) {
            (Self::I32Bit(op), [first, rest @ ..])
                if operands.len() == self.arity()
                    && operands.iter().all(|i| i.kind() == IntegerKind::I32) =>
            {
                op.eval(*first, rest.first().copied())
                    .map(NumericResult::Integer)
                    .ok_or(InvalidOperands)
            }
            (Self::Literal(value), []) => Ok(NumericResult::Integer(value)),
            (
                Self::Arithmetic {
                    kind,
                    operator,
                    overflow,
                },
                [first, rest @ ..],
            ) if operands.len() == self.arity() && first.kind() == kind => operator
                .eval(overflow, *first, rest.first().copied())
                .map(NumericResult::Integer),
            (Self::Compare { kind, comparison }, [left, right]) if left.kind() == kind => {
                let order = left.compare(*right).ok_or(InvalidOperands)?;
                Ok(NumericResult::Bool(match comparison {
                    Comparison::Equal => order.is_eq(),
                    Comparison::NotEqual => !order.is_eq(),
                    Comparison::Less => order.is_lt(),
                    Comparison::LessEqual => order.is_le(),
                    Comparison::Greater => order.is_gt(),
                    Comparison::GreaterEqual => order.is_ge(),
                }))
            }
            _ => Err(InvalidOperands),
        }
    }
}
