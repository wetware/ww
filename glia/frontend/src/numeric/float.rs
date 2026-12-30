//! Floating-point values with explicit structural and IEEE 754 semantics.

use super::NumericKind;

const F32_CANONICAL_NAN: u32 = 0x7fc0_0000;

const F64_CANONICAL_NAN: u64 = 0x7ff8_0000_0000_0000;
/// Closed set of fixed-width floating-point values with raw IEEE 754 bits.
///
/// Storage preserves the supplied bits, including signed zeros and NaN
/// payloads. Structural equality, IEEE equality, and normalized bits are
/// explicit methods; `Float` does not implement `Eq`, `PartialEq`, or `Hash`.
#[derive(Clone, Copy, Debug)]
pub enum Float {
    /// 32-bit floating-point raw bits.
    F32(u32),
    /// 64-bit floating-point raw bits.
    F64(u64),
}

impl Float {
    /// Returns the numeric kind of this float.
    pub fn kind(self) -> NumericKind {
        match self {
            Self::F32(_) => NumericKind::F32,
            Self::F64(_) => NumericKind::F64,
        }
    }

    /// Compares two floats structurally.
    ///
    /// Floats of different kinds are not equal. Within one kind, NaNs compare
    /// equal regardless of payload or sign, and both zeros compare equal.
    pub fn structural_eq(self, other: Self) -> bool {
        self.kind() == other.kind() && self.normalized_bits() == other.normalized_bits()
    }

    /// Compares two floats with IEEE 754 equality semantics.
    ///
    /// Floats of different kinds are not equal. Within one kind, NaNs are not
    /// equal to any float, including themselves, and both zeros compare equal.
    pub fn ieee_eq(self, other: Self) -> bool {
        match (self, other) {
            (Self::F32(left), Self::F32(right)) => f32::from_bits(left) == f32::from_bits(right),
            (Self::F64(left), Self::F64(right)) => f64::from_bits(left) == f64::from_bits(right),
            _ => false,
        }
    }

    /// Returns canonical bits for structural hashing and equality.
    ///
    /// `F32` bits are zero-extended to `u64`. Both zeros normalize to positive
    /// zero, and every NaN normalizes to the positive quiet NaN `0x7fc0_0000`
    /// or `0x7ff8_0000_0000_0000`.
    pub fn normalized_bits(self) -> u64 {
        match self.canonical_result() {
            Self::F32(bits) if f32::from_bits(bits) == 0.0 => 0,
            Self::F64(bits) if f64::from_bits(bits) == 0.0 => 0,
            Self::F32(bits) => u64::from(bits),
            Self::F64(bits) => bits,
        }
    }

    // Only arithmetic results use this path. Do not lose the sign of zero.
    pub(super) fn canonical_result(self) -> Self {
        match self {
            Self::F32(_) if self.is_nan() => Self::F32(F32_CANONICAL_NAN),
            Self::F64(_) if self.is_nan() => Self::F64(F64_CANONICAL_NAN),
            _ => self,
        }
    }

    /// Reports whether this float is a NaN.
    pub fn is_nan(self) -> bool {
        match self {
            Self::F32(bits) => f32::from_bits(bits).is_nan(),
            Self::F64(bits) => f64::from_bits(bits).is_nan(),
        }
    }

    /// Reports whether this float is finite.
    pub fn is_finite(self) -> bool {
        match self {
            Self::F32(bits) => f32::from_bits(bits).is_finite(),
            Self::F64(bits) => f64::from_bits(bits).is_finite(),
        }
    }

    /// Reports whether this float is infinite.
    pub fn is_infinite(self) -> bool {
        match self {
            Self::F32(bits) => f32::from_bits(bits).is_infinite(),
            Self::F64(bits) => f64::from_bits(bits).is_infinite(),
        }
    }
}

/// Closed set of floating-point arithmetic operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatOp {
    /// Addition.
    Add,
    /// Subtraction.
    Sub,
    /// Multiplication.
    Mul,
    /// Division.
    Div,
    /// Unary negation.
    Neg,
}

impl FloatOp {
    /// Evaluates this operation on floating-point operands.
    ///
    /// `Add`, `Sub`, `Mul`, and `Div` require `first` and `second` with the same
    /// kind and return that kind. `Neg` requires `first` with no second operand.
    /// Division by zero produces an infinity or NaN according to IEEE 754 and
    /// has no separate failure. Arithmetic preserves signed zeros and
    /// infinities. Every NaN result, including from `Neg`, is the canonical
    /// positive quiet NaN.
    ///
    /// Returns `None` only for invalid arity or mixed operand kinds.
    pub fn eval(self, first: Float, second: Option<Float>) -> Option<Float> {
        // Keep each intermediate in its source width, including binary32.
        macro_rules! evaluate {
            ($ty:ident, $first:expr, $second:expr) => {{
                let lhs = $ty::from_bits($first);
                let rhs = $second.map($ty::from_bits);
                match (self, rhs) {
                    (Self::Add, Some(r)) => lhs + r,
                    (Self::Sub, Some(r)) => lhs - r,
                    (Self::Mul, Some(r)) => lhs * r,
                    (Self::Div, Some(r)) => lhs / r,
                    (Self::Neg, None) => -lhs,
                    _ => return None,
                }
            }};
        }
        let result = match (first, second) {
            (Float::F32(a), None) => Float::F32(evaluate!(f32, a, None).to_bits()),
            (Float::F64(a), None) => Float::F64(evaluate!(f64, a, None).to_bits()),
            (Float::F32(a), Some(Float::F32(b))) => {
                Float::F32(evaluate!(f32, a, Some(b)).to_bits())
            }
            (Float::F64(a), Some(Float::F64(b))) => {
                Float::F64(evaluate!(f64, a, Some(b)).to_bits())
            }
            _ => return None,
        };
        Some(result.canonical_result())
    }
}
