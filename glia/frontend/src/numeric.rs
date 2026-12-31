//! Closed, compiler-owned fixed-width numeric primitives.

mod arithmetic;
mod conversion;
mod decimal;
mod float;
mod utility;
pub use arithmetic::{ArithmeticError, ArithmeticOp, OverflowMode};
pub use conversion::FloatKind;
pub use float::{Float, FloatOp};

/// Recoverable numeric failures. Malformed compiler operands are separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumericFailure {
    Overflow,
    DivisionByZero,
    PrecisionLoss,
    InvalidInteger,
    InvalidBounds,
}

/// Compiler-owned numeric kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NumericKind {
    /// Fixed-width integer kind.
    Integer(IntegerKind),
    /// IEEE 754 binary32.
    F32,
    /// IEEE 754 binary64.
    F64,
}

impl NumericKind {
    /// Compatibility spelling. Byte and u8 have a single numeric identity.
    #[allow(non_upper_case_globals)]
    pub const Byte: Self = Self::Integer(IntegerKind::U8);
}

/// Closed set of fixed-width integer kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntegerKind {
    U8,
    /// 32-bit signed integer.
    I32,
    /// 32-bit unsigned integer.
    U32,
    /// 64-bit signed integer.
    I64,
    /// 64-bit unsigned integer.
    U64,
}

impl IntegerKind {
    /// Whether the high bit represents a negative value.
    pub const fn is_signed(self) -> bool {
        match self {
            Self::I32 | Self::I64 => true,
            Self::U8 | Self::U32 | Self::U64 => false,
        }
    }

    /// The logical width, independent of the execution lane.
    pub const fn width(self) -> u32 {
        match self {
            Self::U8 => 8,
            Self::I32 | Self::U32 => 32,
            Self::I64 | Self::U64 => 64,
        }
    }

    /// Returns the canonical source name of this integer kind.
    pub const fn name(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::I32 => "i32",
            Self::U32 => "u32",
            Self::I64 => "i64",
            Self::U64 => "u64",
        }
    }
}

/// Closed set of fixed-width integer values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Integer {
    U8(u8),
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
            Self::U8(_) => IntegerKind::U8,
            Self::I32(_) => IntegerKind::I32,
            Self::U32(_) => IntegerKind::U32,
            Self::I64(_) => IntegerKind::I64,
            Self::U64(_) => IntegerKind::U64,
        }
    }

    /// Returns the bit pattern of this integer zero-extended to `u64`.
    ///
    /// Bits above the logical width are zero.
    pub fn bits(self) -> u64 {
        match self {
            Self::U8(value) => u64::from(value),
            Self::I32(value) => u64::from(value as u32),
            Self::U32(value) => u64::from(value),
            Self::I64(value) => value as u64,
            Self::U64(value) => value,
        }
    }

    /// Builds an integer of `kind` from its bit pattern.
    ///
    /// Returns `None` when any bit above the logical width is set.
    pub fn from_bits(kind: IntegerKind, bits: u64) -> Option<Self> {
        match kind {
            IntegerKind::U8 => u8::try_from(bits).ok().map(Self::U8),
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
        if negative && !kind.is_signed() {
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
        from_i128(target, self.mathematical_value())
    }

    fn mathematical_value(self) -> i128 {
        match self {
            Self::U8(value) => i128::from(value),
            Self::I32(value) => i128::from(value),
            Self::U32(value) => i128::from(value),
            Self::I64(value) => i128::from(value),
            Self::U64(value) => i128::from(value),
        }
    }
}

/// Builds an integer of `kind` when `value` is in range.
fn from_i128(kind: IntegerKind, value: i128) -> Option<Integer> {
    match kind {
        IntegerKind::U8 => u8::try_from(value).ok().map(Integer::U8),
        IntegerKind::I32 => i32::try_from(value).ok().map(Integer::I32),
        IntegerKind::U32 => u32::try_from(value).ok().map(Integer::U32),
        IntegerKind::I64 => i64::try_from(value).ok().map(Integer::I64),
        IntegerKind::U64 => u64::try_from(value).ok().map(Integer::U64),
    }
}

/// Closed numeric value accepted by scalar storage helpers.
///
/// Storage preserves raw bits without wire discriminants or normalization.
/// Use [`Self::structural_key`] for structural equality and hash input.
#[derive(Clone, Copy, Debug)]
pub enum NumericValue {
    /// Fixed-width integer value.
    Integer(Integer),
    /// IEEE 754 floating-point value with raw bits.
    Float(Float),
}

impl NumericValue {
    /// Returns the numeric kind of this value.
    pub fn kind(self) -> NumericKind {
        match self {
            Self::Integer(value) => NumericKind::Integer(value.kind()),
            Self::Float(value) => value.kind(),
        }
    }

    /// Returns the raw bit pattern zero-extended to `u64`.
    ///
    /// Bits above the logical width are zero. Signed zeros and NaN sign and
    /// payload bits are preserved.
    pub fn bits(self) -> u64 {
        match self {
            Self::Integer(value) => value.bits(),
            Self::Float(Float::F32(bits)) => u64::from(bits),
            Self::Float(Float::F64(bits)) => bits,
        }
    }

    /// Returns the typed input to structural comparison and hashing.
    ///
    /// Equal keys have the same kind and normalized bits. Retain the supplied
    /// value separately for arithmetic, storage and enumeration. In particular,
    /// replacing an equal map key retains the latest signed zero or NaN payload.
    pub fn structural_key(self) -> (NumericKind, u64) {
        let bits = match self {
            Self::Integer(value) => value.bits(),
            Self::Float(value) => value.normalized_bits(),
        };
        (self.kind(), bits)
    }

    /// Decodes raw storage bits when storage reports `expected` as its kind.
    ///
    /// Returns `None` when `stored` is `None`, when `stored` differs from
    /// `expected`, or when `bits` contains nonzero bits above the logical
    /// width of `expected`. Valid bits are preserved without normalization.
    pub fn from_storage(
        expected: NumericKind,
        stored: Option<NumericKind>,
        bits: u64,
    ) -> Option<Self> {
        if stored != Some(expected) {
            return None;
        }
        match expected {
            NumericKind::Integer(kind) => Integer::from_bits(kind, bits).map(Self::Integer),
            NumericKind::F32 => u32::try_from(bits)
                .ok()
                .map(|bits| Self::Float(Float::F32(bits))),
            NumericKind::F64 => Some(Self::Float(Float::F64(bits))),
        }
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
                let data_width = data.kind().width();
                let shift = (count as u32) % data_width;
                let mask = u64::MAX >> (64 - data_width);
                Integer::from_bits(data.kind(), (data.bits() << shift) & mask)
            }
            (Self::Shr, Integer::I32(count), Some(data)) => {
                let shift = (count as u32) % data.kind().width();
                Integer::from_bits(data.kind(), data.bits() >> shift)
            }
            (Self::Popcount, first, None) => Some(Integer::I32(first.bits().count_ones() as i32)),
            _ => None,
        }
    }
}
