//! Integer bounds, ordering, absolute value, rotations and bit utilities.

use super::{
    ArithmeticError, ArithmeticOp, BitOp, Integer, IntegerKind, NumericFailure, OverflowMode,
};
use core::cmp::Ordering;

impl IntegerKind {
    /// Returns the smallest value representable by this integer kind.
    pub fn min_value(self) -> Integer {
        let bits = if self.is_signed() {
            1_u64 << (self.width() - 1)
        } else {
            0
        };
        Integer::from_bits(self, bits).expect("integer bounds fit their kind")
    }

    /// Returns the largest value representable by this integer kind.
    pub fn max_value(self) -> Integer {
        let bits = if self.is_signed() {
            (1_u64 << (self.width() - 1)) - 1
        } else {
            u64::MAX >> (64 - self.width())
        };
        Integer::from_bits(self, bits).expect("integer bounds fit their kind")
    }
}

impl Integer {
    /// Compares two integers of the same kind by mathematical value.
    ///
    /// Signed kinds compare as two's-complement signed values. Unsigned kinds
    /// compare as unsigned values. Returns `None` for mixed kinds.
    pub fn compare(self, other: Integer) -> Option<Ordering> {
        if self.kind() != other.kind() {
            return None;
        }
        Some(self.mathematical_value().cmp(&other.mathematical_value()))
    }

    /// Returns the smaller of two integers of the same kind.
    ///
    /// Returns `None` for mixed kinds.
    pub fn min(self, other: Integer) -> Option<Integer> {
        if self.compare(other)? == Ordering::Greater {
            Some(other)
        } else {
            Some(self)
        }
    }

    /// Returns the larger of two integers of the same kind.
    ///
    /// Returns `None` for mixed kinds.
    pub fn max(self, other: Integer) -> Option<Integer> {
        if self.compare(other)? == Ordering::Less {
            Some(other)
        } else {
            Some(self)
        }
    }

    /// Restricts this integer to the inclusive range `min..=max`.
    ///
    /// Returns `None` when the three operands do not share one kind.
    /// Returns `Some(Err(NumericFailure::InvalidBounds))` when `min` exceeds
    /// `max`.
    pub fn clamp(self, min: Integer, max: Integer) -> Option<Result<Integer, NumericFailure>> {
        if self.kind() != min.kind() || self.kind() != max.kind() {
            return None;
        }
        if min.compare(max) == Some(Ordering::Greater) {
            return Some(Err(NumericFailure::InvalidBounds));
        }
        let values = if self.compare(min) == Some(Ordering::Less) {
            min
        } else if self.compare(max) == Some(Ordering::Greater) {
            max
        } else {
            self
        };
        Some(Ok(values))
    }

    /// Returns the absolute value, wrapping at the signed minimum.
    ///
    /// Unsigned kinds return the value unchanged. For signed kinds,
    /// `abs(min_value)` returns `min_value`.
    pub fn abs(self) -> Integer {
        if self.mathematical_value() >= 0 {
            return self;
        }
        match ArithmeticOp::Neg.eval(OverflowMode::Wrap, self, None) {
            Ok(value) => value,
            Err(_) => unreachable!("a negative signed integer supports wrapped negation"),
        }
    }

    /// Alias for [`Integer::abs`], matching wrapping arithmetic names.
    pub fn wrapping_abs(self) -> Integer {
        self.abs()
    }

    /// Returns the absolute value, or `Overflow` at the signed minimum.
    ///
    /// Unsigned kinds return the value unchanged and never fail.
    pub fn checked_abs(self) -> Result<Integer, NumericFailure> {
        if self.mathematical_value() >= 0 {
            return Ok(self);
        }
        match ArithmeticOp::Neg.eval(OverflowMode::Checked, self, None) {
            Ok(value) => Ok(value),
            Err(ArithmeticError::Overflow) => Err(NumericFailure::Overflow),
            Err(_) => unreachable!("a negative signed integer supports checked negation"),
        }
    }

    /// Counts leading zero bits within this integer's width.
    pub fn leading_zeros(self) -> i32 {
        (self.bits().leading_zeros() - (64 - self.kind().width())) as i32
    }

    /// Counts trailing zero bits within this integer's width.
    pub fn trailing_zeros(self) -> i32 {
        if self.bits() == 0 {
            self.kind().width() as i32
        } else {
            self.bits().trailing_zeros() as i32
        }
    }

    /// Rotates the bits left by `count` positions within the operand width.
    ///
    /// The count is masked modulo the width, including negative counts.
    pub fn rotate_left(self, count: i32) -> Integer {
        self.rotate(count, true)
    }

    /// Rotates the bits right by `count` positions within the operand width.
    ///
    /// The count is masked modulo the width, including negative counts.
    pub fn rotate_right(self, count: i32) -> Integer {
        self.rotate(count, false)
    }

    /// Returns the bitwise complement within this integer's width.
    pub fn bit_not(self) -> Integer {
        let kind = self.kind();
        let mask = u64::MAX >> (64 - kind.width());
        let all_ones =
            Integer::from_bits(kind, mask).expect("the all-ones pattern fits the integer kind");
        BitOp::Xor
            .eval(self, Some(all_ones))
            .expect("a value and its all-ones mask share one kind")
    }

    /// Performs a signedness-sensitive right shift by `count` bits.
    ///
    /// Signed kinds shift arithmetically with sign fill. Unsigned kinds shift
    /// logically with zero fill. The count is masked modulo the width,
    /// including negative counts.
    pub fn shift_right(self, count: i32) -> Integer {
        if self.mathematical_value() < 0 {
            self.bit_not().shift_right_logical(count).bit_not()
        } else {
            self.shift_right_logical(count)
        }
    }

    fn shift_right_logical(self, count: i32) -> Integer {
        logical_shift(BitOp::Shr, count, self)
    }

    fn rotate(self, count: i32, left: bool) -> Integer {
        let width = self.kind().width();
        let shift = (count as u32) % width;
        let (first_op, second_op) = if left {
            (BitOp::Shl, BitOp::Shr)
        } else {
            (BitOp::Shr, BitOp::Shl)
        };
        let first = logical_shift(first_op, shift as i32, self);
        let second = logical_shift(second_op, (width - shift) as i32, self);
        BitOp::Or
            .eval(first, Some(second))
            .expect("rotated parts share the operand kind")
    }
}

fn logical_shift(op: BitOp, count: i32, value: Integer) -> Integer {
    op.eval(Integer::I32(count), Some(value))
        .expect("a logical shift requires an I32 count and one data value")
}

#[cfg(test)]
mod tests {
    use super::{
        Integer::{I32, I64, U32, U64, U8},
        IntegerKind::{I32 as I32K, I64 as I64K, U32 as U32K, U64 as U64K, U8 as U8K},
        NumericFailure,
    };
    use core::cmp::Ordering::{Equal, Greater, Less};

    #[test]
    fn kind_bounds_match_each_width_and_sign() {
        assert_eq!(U8K.min_value(), U8(0));
        assert_eq!(U8K.max_value(), U8(u8::MAX));
        assert_eq!(I32K.min_value(), I32(i32::MIN));
        assert_eq!(I32K.max_value(), I32(i32::MAX));
        assert_eq!(U32K.min_value(), U32(0));
        assert_eq!(U32K.max_value(), U32(u32::MAX));
        assert_eq!(I64K.min_value(), I64(i64::MIN));
        assert_eq!(I64K.max_value(), I64(i64::MAX));
        assert_eq!(U64K.min_value(), U64(0));
        assert_eq!(U64K.max_value(), U64(u64::MAX));
    }

    #[test]
    fn compare_and_selection_require_same_kind() {
        assert_eq!(U8(255).compare(U8(0)), Some(Greater));
        assert_eq!(I32(-1).compare(I32(0)), Some(Less));
        assert_eq!(U32(u32::MAX).compare(U32(0)), Some(Greater));
        assert_eq!(I64(i64::MIN).compare(I64(i64::MIN)), Some(Equal));
        assert_eq!(U64(u64::MAX).compare(U64(1 << 63)), Some(Greater));
        assert_eq!(I32(-1).compare(U32(u32::MAX)), None);

        assert_eq!(U8(2).min(U8(9)), Some(U8(2)));
        assert_eq!(U8(2).max(U8(9)), Some(U8(9)));
        assert_eq!(I32(-2).min(I32(3)), Some(I32(-2)));
        assert_eq!(I32(-2).max(I32(3)), Some(I32(3)));
        assert_eq!(U32(2).min(U32(9)), Some(U32(2)));
        assert_eq!(U64(u64::MAX).max(U64(0)), Some(U64(u64::MAX)));
        assert_eq!(U8(7).min(U32(7)), None);
        assert_eq!(U8(7).max(I32(7)), None);
        assert_eq!(I32(7).min(U32(7)), None);
        assert_eq!(I64(7).max(U64(7)), None);
    }

    #[test]
    fn clamp_reports_inverted_bounds_and_separates_mixed_kinds() {
        assert_eq!(U8(5).clamp(U8(0), U8(10)), Some(Ok(U8(5))));
        assert_eq!(U8(200).clamp(U8(0), U8(100)), Some(Ok(U8(100))));
        assert_eq!(
            U8(5).clamp(U8(10), U8(0)),
            Some(Err(NumericFailure::InvalidBounds))
        );
        assert_eq!(U8(5).clamp(U32(0), U8(10)), None);
        assert_eq!(I32(5).clamp(I32(0), I32(10)), Some(Ok(I32(5))));
        assert_eq!(I32(-5).clamp(I32(0), I32(10)), Some(Ok(I32(0))));
        assert_eq!(I32(15).clamp(I32(0), I32(10)), Some(Ok(I32(10))));
        assert_eq!(U64(9).clamp(U64(9), U64(9)), Some(Ok(U64(9))));
        assert_eq!(
            I32(5).clamp(I32(10), I32(0)),
            Some(Err(NumericFailure::InvalidBounds))
        );
        assert_eq!(I32(5).clamp(U32(0), I32(10)), None);
        assert_eq!(I32(5).clamp(I32(0), U64(10)), None);
        assert_eq!(U32(5).clamp(I32(10), I32(0)), None);
    }

    #[test]
    fn abs_wraps_and_checked_abs_reports_signed_overflow() {
        assert_eq!(U8(200).abs(), U8(200));
        assert_eq!(U8(200).wrapping_abs(), U8(200));
        assert_eq!(U8(200).checked_abs(), Ok(U8(200)));
        assert_eq!(I32(-7).abs(), I32(7));
        assert_eq!(I32(7).abs(), I32(7));
        assert_eq!(I32(i32::MIN).abs(), I32(i32::MIN));
        assert_eq!(I32(i32::MIN).wrapping_abs(), I32(i32::MIN));
        assert_eq!(I64(-7).abs(), I64(7));
        assert_eq!(I64(i64::MIN).abs(), I64(i64::MIN));
        assert_eq!(U32(u32::MAX).abs(), U32(u32::MAX));
        assert_eq!(U64(1 << 63).abs(), U64(1 << 63));

        assert_eq!(I32(-7).checked_abs(), Ok(I32(7)));
        assert_eq!(I32(7).checked_abs(), Ok(I32(7)));
        assert_eq!(I32(0).checked_abs(), Ok(I32(0)));
        assert_eq!(I32(i32::MIN).checked_abs(), Err(NumericFailure::Overflow));
        assert_eq!(I64(i64::MIN).checked_abs(), Err(NumericFailure::Overflow));
        assert_eq!(U32(u32::MAX).checked_abs(), Ok(U32(u32::MAX)));
        assert_eq!(U64(u64::MAX).checked_abs(), Ok(U64(u64::MAX)));
    }

    #[test]
    fn zero_counts_bound_the_operand_width() {
        assert_eq!(U8(0).leading_zeros(), 8);
        assert_eq!(U8(0).trailing_zeros(), 8);
        assert_eq!(U8(1).leading_zeros(), 7);
        assert_eq!(U8(128).trailing_zeros(), 7);
        assert_eq!(U8(u8::MAX).leading_zeros(), 0);
        assert_eq!(U8(u8::MAX).trailing_zeros(), 0);
        assert_eq!(I32(0).leading_zeros(), 32);
        assert_eq!(U32(0).trailing_zeros(), 32);
        assert_eq!(I32(-1).leading_zeros(), 0);
        assert_eq!(I32(-1).trailing_zeros(), 0);
        assert_eq!(I32(1).leading_zeros(), 31);
        assert_eq!(I32(i32::MIN).leading_zeros(), 0);
        assert_eq!(I32(i32::MIN).trailing_zeros(), 31);
        assert_eq!(U32(1 << 31).leading_zeros(), 0);
        assert_eq!(U32(1 << 31).trailing_zeros(), 31);
        assert_eq!(U64(0).leading_zeros(), 64);
        assert_eq!(U64(0).trailing_zeros(), 64);
        assert_eq!(I64(-1).leading_zeros(), 0);
        assert_eq!(I64(i64::MIN).trailing_zeros(), 63);
        assert_eq!(U64(u64::MAX).leading_zeros(), 0);
        assert_eq!(U64(u64::MAX).trailing_zeros(), 0);
    }

    #[test]
    fn rotate_and_bit_not_stay_within_width() {
        assert_eq!(U8(1).rotate_left(1), U8(2));
        assert_eq!(U8(1).rotate_left(7), U8(128));
        assert_eq!(U8(1).rotate_left(8), U8(1));
        assert_eq!(U8(1).rotate_left(9), U8(2));
        assert_eq!(U8(1).rotate_left(-1), U8(128));
        assert_eq!(U8(1).rotate_right(1), U8(128));
        assert_eq!(U8(1).rotate_right(8), U8(1));
        assert_eq!(U8(1).rotate_right(9), U8(128));
        assert_eq!(U8(1).rotate_right(-1), U8(2));
        assert_eq!(U8(0).bit_not(), U8(u8::MAX));
        assert_eq!(U8(u8::MAX).bit_not(), U8(0));
        assert_eq!(U32(1).rotate_left(1), U32(2));
        assert_eq!(U32(1).rotate_left(31), U32(1 << 31));
        assert_eq!(U32(1 << 31).rotate_left(1), U32(1));
        assert_eq!(U32(1).rotate_left(32), U32(1));
        assert_eq!(U32(1).rotate_right(1), U32(1 << 31));
        assert_eq!(U32(1).rotate_right(-1), U32(2));
        assert_eq!(U64(1).rotate_left(64), U64(1));
        assert_eq!(U64(1 << 63).rotate_left(1), U64(1));
        assert_eq!(U64(1).rotate_right(64), U64(1));
        assert_eq!(U64(1).rotate_right(-1), U64(2));
        assert_eq!(I32(i32::MIN).rotate_left(1), I32(1));
        assert_eq!(I64(-1).rotate_right(1), I64(-1));

        assert_eq!(I32(0).bit_not(), I32(-1));
        assert_eq!(I32(-1).bit_not(), I32(0));
        assert_eq!(I32(i32::MIN).bit_not(), I32(i32::MAX));
        assert_eq!(U32(0).bit_not(), U32(u32::MAX));
        assert_eq!(U64(0).bit_not(), U64(u64::MAX));
        assert_eq!(I64(0).bit_not(), I64(-1));
    }

    #[test]
    fn shift_right_sign_fills_signed_and_zero_fills_unsigned() {
        assert_eq!(U8(0b1000_0000).shift_right(1), U8(0b0100_0000));
        assert_eq!(U8(u8::MAX).shift_right(1), U8(0b0111_1111));
        assert_eq!(U8(1).shift_right(7), U8(0));
        assert_eq!(U8(1).shift_right(8), U8(1));
        assert_eq!(U8(1).shift_right(9), U8(0));
        assert_eq!(U8(0b1000_0001).shift_right(1), U8(0b0100_0000));
        assert_eq!(U8(0b1000_0000).shift_right(-1), U8(1));
        assert_eq!(I32(-1).shift_right(1), I32(-1));
        assert_eq!(I32(-8).shift_right(2), I32(-2));
        assert_eq!(I32(-7).shift_right(1), I32(-4));
        assert_eq!(I32(i32::MIN).shift_right(31), I32(-1));
        assert_eq!(I32(i32::MIN).shift_right(32), I32(i32::MIN));
        assert_eq!(I32(-4).shift_right(-1), I32(-1));
        assert_eq!(I32(7).shift_right(1), I32(3));
        assert_eq!(I64(i64::MIN).shift_right(63), I64(-1));
        assert_eq!(I64(-8).shift_right(1), I64(-4));
        assert_eq!(U32(1 << 31).shift_right(1), U32(1 << 30));
        assert_eq!(U64(1 << 63).shift_right(1), U64(1 << 62));
        assert_eq!(U32(1).shift_right(32), U32(1));
        assert_eq!(U32(1).shift_right(-1), U32(0));
    }
}
