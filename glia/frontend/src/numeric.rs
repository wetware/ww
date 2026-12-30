//! Closed, compiler-owned numeric kind and integer primitives.
//!
//! These types carry numeric identities without floating-point values or
//! allocation. `F32` and `F64` identify kinds only; no float equality semantics
//! exist.

mod arithmetic;
pub use arithmetic::{ArithmeticError, ArithmeticOp, OverflowMode};

/// Compiler-owned numeric kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumericKind {
    /// Eight-bit byte kind, distinct from every integer kind.
    Byte,
    /// Fixed-width integer kind.
    Integer(IntegerKind),
    /// 32-bit floating-point kind tag. No float payload or equality is defined.
    F32,
    /// 64-bit floating-point kind tag. No float payload or equality is defined.
    F64,
}

/// Closed set of fixed-width integer kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntegerKind {
    /// 32-bit signed integer.
    I32,
    /// 32-bit unsigned integer.
    U32,
    /// 64-bit signed integer.
    I64,
    /// 64-bit unsigned integer.
    U64,
}

/// Closed set of fixed-width integer values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Integer {
    /// 32-bit signed integer value.
    I32(i32),
    /// 32-bit unsigned integer value.
    U32(u32),
    /// 64-bit signed integer value.
    I64(i64),
    /// 64-bit unsigned integer value.
    U64(u64),
}

impl Integer {
    /// Returns the kind of this integer.
    pub fn kind(self) -> IntegerKind {
        match self {
            Self::I32(_) => IntegerKind::I32,
            Self::U32(_) => IntegerKind::U32,
            Self::I64(_) => IntegerKind::I64,
            Self::U64(_) => IntegerKind::U64,
        }
    }

    /// Returns the bit pattern of this integer zero-extended to `u64`.
    ///
    /// The lower 32 bits hold the pattern for 32-bit kinds; the upper bits are
    /// zero.
    pub fn bits(self) -> u64 {
        match self {
            Self::I32(value) => u64::from(value as u32),
            Self::U32(value) => u64::from(value),
            Self::I64(value) => value as u64,
            Self::U64(value) => value,
        }
    }

    /// Builds an integer of `kind` from its bit pattern.
    ///
    /// Returns `None` when a 32-bit kind receives bits above bit 31.
    pub fn from_bits(kind: IntegerKind, bits: u64) -> Option<Self> {
        match kind {
            IntegerKind::I32 => u32::try_from(bits)
                .ok()
                .map(|value| Self::I32(value as i32)),
            IntegerKind::U32 => u32::try_from(bits).ok().map(Self::U32),
            IntegerKind::I64 => Some(Self::I64(bits as i64)),
            IntegerKind::U64 => Some(Self::U64(bits)),
        }
    }

    /// Builds an integer of `kind` from a sign and magnitude.
    ///
    /// Signed kinds accept magnitudes through their minimum value when
    /// `negative` is true. Unsigned kinds reject every negative value,
    /// including negative zero.
    pub fn from_magnitude(kind: IntegerKind, negative: bool, magnitude: u64) -> Option<Self> {
        if negative && matches!(kind, IntegerKind::U32 | IntegerKind::U64) {
            return None;
        }
        let magnitude = i128::from(magnitude);
        from_i128(kind, if negative { -magnitude } else { magnitude })
    }

    /// Converts this integer to `target` when `target` represents its
    /// mathematical value.
    ///
    /// Returns `None` when the value is out of range for `target`. Signed
    /// values keep their sign, and negative values cannot convert to unsigned
    /// kinds.
    pub fn convert(self, target: IntegerKind) -> Option<Self> {
        let value = match self {
            Self::I32(value) => i128::from(value),
            Self::U32(value) => i128::from(value),
            Self::I64(value) => i128::from(value),
            Self::U64(value) => i128::from(value),
        };
        from_i128(target, value)
    }
}

/// Builds an integer of `kind` when `value` is in range.
fn from_i128(kind: IntegerKind, value: i128) -> Option<Integer> {
    match kind {
        IntegerKind::I32 => i32::try_from(value).ok().map(Integer::I32),
        IntegerKind::U32 => u32::try_from(value).ok().map(Integer::U32),
        IntegerKind::I64 => i64::try_from(value).ok().map(Integer::I64),
        IntegerKind::U64 => u64::try_from(value).ok().map(Integer::U64),
    }
}

/// Returns the bit width of an integer kind.
fn width(kind: IntegerKind) -> u32 {
    match kind {
        IntegerKind::I32 | IntegerKind::U32 => 32,
        IntegerKind::I64 | IntegerKind::U64 => 64,
    }
}

/// Closed set of integer bit operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitOp {
    /// Bitwise AND.
    And,
    /// Bitwise OR.
    Or,
    /// Bitwise XOR.
    Xor,
    /// Logical left shift.
    Shl,
    /// Logical right shift with zero fill.
    Shr,
    /// Population count.
    Popcount,
}

impl BitOp {
    /// Returns the canonical source name of this operation.
    pub fn name(self) -> &'static str {
        match self {
            Self::And => "bit_and",
            Self::Or => "bit_or",
            Self::Xor => "bit_xor",
            Self::Shl => "shl",
            Self::Shr => "shr",
            Self::Popcount => "popcount",
        }
    }

    /// Evaluates this operation on closed integer operands.
    ///
    /// `And`, `Or`, and `Xor` require `first` and `second` with the same kind
    /// and return that kind. `Shl` and `Shr` require `first` to be an `I32`
    /// count and `second` to contain the data value. The count is taken modulo
    /// the data width, including negative counts. Both shifts are logical and
    /// right shifts zero-fill. `Popcount` requires no second operand and
    /// returns an `I32` count of set bits in the operand's width.
    ///
    /// Returns `None` for wrong arity or operand kinds.
    pub fn eval(self, first: Integer, second: Option<Integer>) -> Option<Integer> {
        match (self, first, second) {
            (Self::And, first, Some(second)) if first.kind() == second.kind() => {
                Integer::from_bits(first.kind(), first.bits() & second.bits())
            }
            (Self::Or, first, Some(second)) if first.kind() == second.kind() => {
                Integer::from_bits(first.kind(), first.bits() | second.bits())
            }
            (Self::Xor, first, Some(second)) if first.kind() == second.kind() => {
                Integer::from_bits(first.kind(), first.bits() ^ second.bits())
            }
            (Self::Shl, Integer::I32(count), Some(data)) => {
                let data_width = width(data.kind());
                let shift = (count as u32) % data_width;
                let mask = if data_width == 32 {
                    u64::from(u32::MAX)
                } else {
                    u64::MAX
                };
                Integer::from_bits(data.kind(), (data.bits() << shift) & mask)
            }
            (Self::Shr, Integer::I32(count), Some(data)) => {
                let shift = (count as u32) % width(data.kind());
                Integer::from_bits(data.kind(), data.bits() >> shift)
            }
            (Self::Popcount, first, None) => Some(Integer::I32(first.bits().count_ones() as i32)),
            _ => None,
        }
    }
}
