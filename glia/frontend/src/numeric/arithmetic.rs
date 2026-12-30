//! Fixed-width integer arithmetic with explicit overflow handling.

use super::Integer;

/// Closed set of integer arithmetic operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArithmeticOp {
    /// Addition.
    Add,
    /// Subtraction.
    Sub,
    /// Multiplication.
    Mul,
    /// Signed unary negation.
    Neg,
    /// Truncating division.
    Div,
    /// Truncating remainder.
    Rem,
}

/// Overflow handling for arithmetic operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverflowMode {
    /// Wraps results modulo the operand width.
    Wrap,
    /// Reports [`ArithmeticError::Overflow`] when the result is not
    /// representable.
    Checked,
}

/// Reason an arithmetic operation did not produce a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArithmeticError {
    /// The result is out of range for [`OverflowMode::Checked`].
    Overflow,
    /// The divisor is zero.
    ZeroDivisor,
    /// The operator does not accept the operand count or operand kinds.
    InvalidOperands,
}

impl ArithmeticOp {
    /// Evaluates this operation on closed integer operands.
    ///
    /// `Add`, `Sub`, `Mul`, `Div`, and `Rem` require `first` and `second` with
    /// the same kind and return that kind. `Neg` requires `first` to be a
    /// signed integer and `second` to be `None`.
    ///
    /// [`OverflowMode::Wrap`] wraps overflow at the operand width.
    /// [`OverflowMode::Checked`] reports [`ArithmeticError::Overflow`] on
    /// overflow. `MIN / -1` wraps to `MIN` or reports overflow. `MIN % -1`
    /// returns zero in both modes. Division or remainder by zero reports
    /// [`ArithmeticError::ZeroDivisor`]. Invalid arity or operand kinds report
    /// [`ArithmeticError::InvalidOperands`].
    pub fn eval(
        self,
        mode: OverflowMode,
        first: Integer,
        second: Option<Integer>,
    ) -> Result<Integer, ArithmeticError> {
        macro_rules! binary {
            ($op:expr, $kind:ident, $left:expr, $right:expr) => {{
                if matches!($op, Self::Div | Self::Rem) && $right == 0 {
                    Err(ArithmeticError::ZeroDivisor)
                } else {
                    match $op {
                        Self::Add => {
                            let (result, overflow) = $left.overflowing_add($right);
                            finish(Integer::$kind(result), overflow, mode)
                        }
                        Self::Sub => {
                            let (result, overflow) = $left.overflowing_sub($right);
                            finish(Integer::$kind(result), overflow, mode)
                        }
                        Self::Mul => {
                            let (result, overflow) = $left.overflowing_mul($right);
                            finish(Integer::$kind(result), overflow, mode)
                        }
                        Self::Div => {
                            let (result, overflow) = $left.overflowing_div($right);
                            finish(Integer::$kind(result), overflow, mode)
                        }
                        Self::Rem => {
                            let (result, _) = $left.overflowing_rem($right);
                            Ok(Integer::$kind(result))
                        }
                        Self::Neg => Err(ArithmeticError::InvalidOperands),
                    }
                }
            }};
        }

        match (self, first, second) {
            (Self::Neg, Integer::I32(value), None) => {
                let (result, overflow) = value.overflowing_neg();
                finish(Integer::I32(result), overflow, mode)
            }
            (Self::Neg, Integer::I64(value), None) => {
                let (result, overflow) = value.overflowing_neg();
                finish(Integer::I64(result), overflow, mode)
            }
            (op, Integer::U8(left), Some(Integer::U8(right))) => binary!(op, U8, left, right),
            (op, Integer::I32(left), Some(Integer::I32(right))) => binary!(op, I32, left, right),
            (op, Integer::U32(left), Some(Integer::U32(right))) => binary!(op, U32, left, right),
            (op, Integer::I64(left), Some(Integer::I64(right))) => binary!(op, I64, left, right),
            (op, Integer::U64(left), Some(Integer::U64(right))) => binary!(op, U64, left, right),
            _ => Err(ArithmeticError::InvalidOperands),
        }
    }
}

/// Returns `result`, or reports overflow when `mode` is [`OverflowMode::Checked`].
fn finish(result: Integer, overflow: bool, mode: OverflowMode) -> Result<Integer, ArithmeticError> {
    if overflow && matches!(mode, OverflowMode::Checked) {
        Err(ArithmeticError::Overflow)
    } else {
        Ok(result)
    }
}

impl ArithmeticError {
    /// The two arithmetic failures that a source handler can observe.
    /// A malformed compiler invocation is never a recoverable source error.
    pub fn failure(self) -> Option<super::NumericFailure> {
        use super::NumericFailure;
        match self {
            Self::InvalidOperands => None,
            Self::ZeroDivisor => Some(NumericFailure::DivisionByZero),
            Self::Overflow => Some(NumericFailure::Overflow),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::numeric::NumericFailure;

    #[test]
    fn only_source_failures_are_recoverable() {
        let eval = |op: ArithmeticOp, y| {
            op.eval(OverflowMode::Checked, Integer::I32(i32::MIN), y)
                .unwrap_err()
                .failure()
        };
        assert_eq!(
            eval(ArithmeticOp::Div, Some(Integer::I32(0))),
            Some(NumericFailure::DivisionByZero)
        );
        assert_eq!(
            eval(ArithmeticOp::Div, Some(Integer::I32(-1))),
            Some(NumericFailure::Overflow)
        );
        assert_eq!(
            eval(ArithmeticOp::Neg, None),
            Some(NumericFailure::Overflow)
        );
        assert_eq!(eval(ArithmeticOp::Add, Some(Integer::U32(1))), None);
    }
}
