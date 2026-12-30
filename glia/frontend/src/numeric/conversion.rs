//! Ratified exact, wrapping, and explicitly lossy numeric conversions.
//!
//! Every integer-to-float path converts from the source width directly.
//! Integer-to-`f32` conversion never passes through `f64`.
//!
//! Conversion APIs with unresolved public contracts remain out of this
//! module pending alignment. These include nonfinite-to-integer conversion,
//! fractional out-of-range error precedence, nonfinite narrowing, and
//! nearest-integer tie handling.

use super::{Float, Integer, IntegerKind, NumericFailure};

/// Closed set of floating-point destination kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatKind {
    /// IEEE 754 binary32.
    F32,
    /// IEEE 754 binary64.
    F64,
}

impl Integer {
    /// Converts `self` to `target` by wrapping the exact value modulo the
    /// target width.
    ///
    /// Widening a signed value sign-extends it; widening an unsigned value
    /// zero-extends it. Narrowing truncates the two's-complement bit pattern.
    /// No conversion saturates.
    pub fn wrapping_convert(self, target: IntegerKind) -> Integer {
        let value = self.mathematical_value();
        match target {
            IntegerKind::U8 => Self::U8(value as u8),
            IntegerKind::I32 => Self::I32(value as i32),
            IntegerKind::U32 => Self::U32(value as u32),
            IntegerKind::I64 => Self::I64(value as i64),
            IntegerKind::U64 => Self::U64(value as u64),
        }
    }

    /// Converts this integer to `target` only when the destination represents
    /// its exact mathematical value.
    ///
    /// Returns [`NumericFailure::PrecisionLoss`] when rounding would change
    /// the value. Every value of every fixed-width integer kind lies in the
    /// finite range of both float kinds.
    pub fn to_float(self, target: FloatKind) -> Result<Float, NumericFailure> {
        let n = self.mathematical_value().unsigned_abs() as u64;
        let precision = match target {
            FloatKind::F32 => f32::MANTISSA_DIGITS,
            FloatKind::F64 => f64::MANTISSA_DIGITS,
        };
        // Trailing zero bits do not consume precision. This also handles zero.
        if u64::BITS - n.leading_zeros() > precision + n.trailing_zeros() {
            return Err(NumericFailure::PrecisionLoss);
        }
        Ok(self.lossy_to_float(target))
    }

    /// Converts this integer to `target` with round-to-nearest, ties-to-even
    /// rounding.
    ///
    /// This is the explicit lossy integer-to-float conversion. It is total for
    /// all fixed-width integers and always produces a finite float.
    pub fn lossy_to_float(self, target: FloatKind) -> Float {
        // Preserve the actual source width. In particular u64 -> f64 -> f32
        // can round twice at the midpoint between adjacent f32 values.
        macro_rules! convert {
            ($value:expr) => {
                match target {
                    FloatKind::F32 => Float::F32(($value as f32).to_bits()),
                    FloatKind::F64 => Float::F64(($value as f64).to_bits()),
                }
            };
        }
        match self {
            Self::U8(v) => convert!(v),
            Self::I32(v) => convert!(v),
            Self::U32(v) => convert!(v),
            Self::I64(v) => convert!(v),
            Self::U64(v) => convert!(v),
        }
    }
}

impl Float {
    /// Widens a float to binary64 without loss.
    ///
    /// An `F64` receiver is returned unchanged. An `F32` receiver keeps signed
    /// zeros, subnormals, and infinities exactly. NaN signs, payloads, and
    /// quiet/signaling status move into the binary64 encoding by shifting the
    /// fraction left by 29 bits.
    pub fn widen_to_f64(self) -> Float {
        match self {
            Self::F32(bits) if self.is_nan() => {
                let sign = u64::from(bits >> 31) << 63;
                let payload = u64::from(bits & 0x007f_ffff) << 29;
                Self::F64(sign | f64::INFINITY.to_bits() | payload)
            }
            Self::F32(bits) => Self::F64(f64::from(f32::from_bits(bits)).to_bits()),
            Self::F64(bits) => Self::F64(bits),
        }
    }

    /// Rounds toward negative infinity in the receiver width.
    ///
    /// Preserves signed zeros and infinities. Any NaN result is the canonical
    /// positive quiet NaN.
    pub fn floor(self) -> Float {
        match self {
            Self::F32(bits) => Self::F32(f32::from_bits(bits).floor().to_bits()),
            Self::F64(bits) => Self::F64(f64::from_bits(bits).floor().to_bits()),
        }
        .canonical_result()
    }

    /// Rounds toward positive infinity in the receiver width.
    ///
    /// Preserves signed zeros and infinities. Any NaN result is the canonical
    /// positive quiet NaN.
    pub fn ceil(self) -> Float {
        match self {
            Self::F32(bits) => Self::F32(f32::from_bits(bits).ceil().to_bits()),
            Self::F64(bits) => Self::F64(f64::from_bits(bits).ceil().to_bits()),
        }
        .canonical_result()
    }

    /// Rounds toward zero in the receiver width.
    ///
    /// Preserves signed zeros and infinities. Any NaN result is the canonical
    /// positive quiet NaN.
    pub fn trunc(self) -> Float {
        match self {
            Self::F32(bits) => Self::F32(f32::from_bits(bits).trunc().to_bits()),
            Self::F64(bits) => Self::F64(f64::from_bits(bits).trunc().to_bits()),
        }
        .canonical_result()
    }
}

#[cfg(test)]
mod tests {
    use super::{Float, FloatKind, Integer, IntegerKind, NumericFailure};

    #[track_caller]
    fn float_bits(value: Float) -> (u32, u64) {
        match value {
            Float::F32(bits) => (32, u64::from(bits)),
            Float::F64(bits) => (64, bits),
        }
    }

    #[track_caller]
    fn assert_float(actual: Float, expected: Float) {
        assert_eq!(float_bits(actual), float_bits(expected));
    }

    #[track_caller]
    fn ok_float(result: Result<Float, NumericFailure>, expected: Float) {
        match result {
            Ok(actual) => assert_float(actual, expected),
            Err(error) => panic!("expected {expected:?}, got Err({error:?})"),
        }
    }

    #[track_caller]
    fn err_float(result: Result<Float, NumericFailure>, expected: NumericFailure) {
        match result {
            Ok(value) => panic!("expected Err({expected:?}), got {value:?}"),
            Err(actual) => assert_eq!(actual, expected),
        }
    }

    #[test]
    fn wrapping_convert_reduces_modulo_the_target_width() {
        let cases = [
            (Integer::U8(255), IntegerKind::U8, Integer::U8(255)),
            (Integer::U8(255), IntegerKind::I32, Integer::I32(255)),
            (Integer::U8(255), IntegerKind::U32, Integer::U32(255)),
            (Integer::U8(255), IntegerKind::I64, Integer::I64(255)),
            (Integer::U8(255), IntegerKind::U64, Integer::U64(255)),
            (Integer::I32(-1), IntegerKind::U8, Integer::U8(255)),
            (Integer::I32(256), IntegerKind::U8, Integer::U8(0)),
            (Integer::U32(u32::MAX), IntegerKind::U8, Integer::U8(255)),
            (Integer::I64(-1), IntegerKind::U8, Integer::U8(255)),
            (Integer::U64(u64::MAX), IntegerKind::U8, Integer::U8(255)),
            (Integer::I32(-1), IntegerKind::I32, Integer::I32(-1)),
            (Integer::I32(-1), IntegerKind::U32, Integer::U32(u32::MAX)),
            (Integer::I32(-1), IntegerKind::I64, Integer::I64(-1)),
            (Integer::I32(-1), IntegerKind::U64, Integer::U64(u64::MAX)),
            (
                Integer::I32(i32::MIN),
                IntegerKind::U32,
                Integer::U32(1 << 31),
            ),
            (
                Integer::I32(i32::MIN),
                IntegerKind::U64,
                Integer::U64(18_446_744_071_562_067_968),
            ),
            (Integer::U32(u32::MAX), IntegerKind::I32, Integer::I32(-1)),
            (
                Integer::U32(u32::MAX),
                IntegerKind::I64,
                Integer::I64(4_294_967_295),
            ),
            (Integer::I64(i64::MIN), IntegerKind::I32, Integer::I32(0)),
            (Integer::I64(i64::MIN), IntegerKind::U32, Integer::U32(0)),
            (
                Integer::I64(i64::MIN),
                IntegerKind::U64,
                Integer::U64(1 << 63),
            ),
            (Integer::I64(-1), IntegerKind::I32, Integer::I32(-1)),
            (Integer::I64(-1), IntegerKind::U32, Integer::U32(u32::MAX)),
            (Integer::I64(-1), IntegerKind::U64, Integer::U64(u64::MAX)),
            (Integer::U64(u64::MAX), IntegerKind::I32, Integer::I32(-1)),
            (
                Integer::U64(u64::MAX),
                IntegerKind::U32,
                Integer::U32(u32::MAX),
            ),
            (Integer::U64(u64::MAX), IntegerKind::I64, Integer::I64(-1)),
            (
                Integer::U64(1 << 63),
                IntegerKind::I64,
                Integer::I64(i64::MIN),
            ),
            (Integer::U32(7), IntegerKind::I64, Integer::I64(7)),
            (Integer::I64(7), IntegerKind::U32, Integer::U32(7)),
        ];
        for (source, target, expected) in cases {
            let converted = source.wrapping_convert(target);
            assert_eq!(converted, expected, "{source:?} -> {target:?}");
            assert_eq!(converted.kind(), target);
        }
    }

    #[test]
    fn exact_integer_to_float_boundaries() {
        for value in [
            Integer::U8(0),
            Integer::U8(1),
            Integer::U8(127),
            Integer::U8(128),
            Integer::U8(254),
            Integer::U8(255),
            Integer::I32(i32::MIN),
            Integer::I32(-16_777_217),
            Integer::I32(-16_777_216),
            Integer::I32(0),
            Integer::I32(1),
            Integer::I32(16_777_216),
            Integer::I32(16_777_217),
            Integer::I32(16_777_218),
            Integer::I32(i32::MAX),
            Integer::U32(0),
            Integer::U32(16_777_216),
            Integer::U32(16_777_217),
            Integer::U32(16_777_218),
            Integer::U32(u32::MAX),
            Integer::I64(i64::MIN),
            Integer::I64(-(1i64 << 53)),
            Integer::I64(-(1i64 << 53) - 1),
            Integer::I64(0),
            Integer::I64(1),
            Integer::I64(9_007_199_254_740_992),
            Integer::I64(9_007_199_254_740_993),
            Integer::I64(9_007_199_254_740_994),
            Integer::I64(9_223_372_036_854_774_784),
            Integer::I64(9_223_372_036_854_774_785),
            Integer::I64(i64::MAX),
            Integer::U64(0),
            Integer::U64(9_007_199_254_740_992),
            Integer::U64(9_007_199_254_740_993),
            Integer::U64(1 << 63),
            Integer::U64(18_446_744_073_709_549_568),
            Integer::U64(18_446_744_073_709_549_569),
            Integer::U64(u64::MAX),
        ] {
            for float_kind in [FloatKind::F32, FloatKind::F64] {
                match value.to_float(float_kind) {
                    Ok(float) => assert_float(float, value.lossy_to_float(float_kind)),
                    Err(error) => assert_eq!(error, NumericFailure::PrecisionLoss),
                }
            }
            if let Ok(float) = value.to_float(FloatKind::F32) {
                ok_float(value.to_float(FloatKind::F64), float.widen_to_f64());
            }
        }

        ok_float(Integer::U8(0).to_float(FloatKind::F32), Float::F32(0));
        ok_float(
            Integer::U8(255).to_float(FloatKind::F32),
            Float::F32(0x437f_0000),
        );
        ok_float(
            Integer::U8(255).to_float(FloatKind::F64),
            Float::F64(0x406f_e000_0000_0000),
        );
        ok_float(Integer::I32(0).to_float(FloatKind::F32), Float::F32(0));
        ok_float(Integer::I32(0).to_float(FloatKind::F64), Float::F64(0));
        ok_float(
            Integer::I32(i32::MIN).to_float(FloatKind::F32),
            Float::F32(0xcf00_0000),
        );
        ok_float(
            Integer::I32(i32::MIN).to_float(FloatKind::F64),
            Float::F64(0xc1e0_0000_0000_0000),
        );
        err_float(
            Integer::I32(i32::MAX).to_float(FloatKind::F32),
            NumericFailure::PrecisionLoss,
        );
        assert!(Integer::I32(i32::MAX).to_float(FloatKind::F64).is_ok());
        err_float(
            Integer::U32(u32::MAX).to_float(FloatKind::F32),
            NumericFailure::PrecisionLoss,
        );
        assert!(Integer::U32(u32::MAX).to_float(FloatKind::F64).is_ok());

        ok_float(
            Integer::I64(i64::MIN).to_float(FloatKind::F32),
            Float::F32(0xdf00_0000),
        );
        ok_float(
            Integer::I64(i64::MIN).to_float(FloatKind::F64),
            Float::F64(0xc3e0_0000_0000_0000),
        );
        err_float(
            Integer::I64(i64::MAX).to_float(FloatKind::F32),
            NumericFailure::PrecisionLoss,
        );
        err_float(
            Integer::I64(i64::MAX).to_float(FloatKind::F64),
            NumericFailure::PrecisionLoss,
        );
        ok_float(
            Integer::I64(9_007_199_254_740_992).to_float(FloatKind::F64),
            Float::F64(0x4340_0000_0000_0000),
        );
        err_float(
            Integer::I64(9_007_199_254_740_993).to_float(FloatKind::F64),
            NumericFailure::PrecisionLoss,
        );
        ok_float(
            Integer::I64(9_007_199_254_740_994).to_float(FloatKind::F64),
            Float::F64(0x4340_0000_0000_0001),
        );
        ok_float(
            Integer::I64(9_223_372_036_854_774_784).to_float(FloatKind::F64),
            Float::F64(0x43df_ffff_ffff_ffff),
        );
        err_float(
            Integer::I64(9_223_372_036_854_774_785).to_float(FloatKind::F64),
            NumericFailure::PrecisionLoss,
        );

        ok_float(
            Integer::U64(1 << 63).to_float(FloatKind::F64),
            Float::F64(0x43e0_0000_0000_0000),
        );
        ok_float(
            Integer::U64(18_446_744_073_709_549_568).to_float(FloatKind::F64),
            Float::F64(0x43ef_ffff_ffff_ffff),
        );
        err_float(
            Integer::U64(18_446_744_073_709_549_569).to_float(FloatKind::F64),
            NumericFailure::PrecisionLoss,
        );
        err_float(
            Integer::U64(u64::MAX).to_float(FloatKind::F32),
            NumericFailure::PrecisionLoss,
        );
        err_float(
            Integer::U64(u64::MAX).to_float(FloatKind::F64),
            NumericFailure::PrecisionLoss,
        );
    }

    #[test]
    fn direct_integer_conversion_avoids_rounding_twice_at_f32_midpoints() {
        let u = (1_u64 << 63) + (1 << 39) + 1;
        let i = -((1_i64 << 62) + (1 << 38) + 1);
        assert_float(
            Integer::U64(u).lossy_to_float(FloatKind::F32),
            Float::F32(0x5f00_0001),
        );
        assert_float(
            Integer::I64(i).lossy_to_float(FloatKind::F32),
            Float::F32(0xde80_0001),
        );
        assert_eq!((u as f64 as f32).to_bits(), 0x5f00_0000);
        assert_eq!((i as f64 as f32).to_bits(), 0xde80_0000);
    }

    #[test]
    fn lossy_integer_to_float_rounds_to_nearest_even() {
        assert_float(
            Integer::U8(255).lossy_to_float(FloatKind::F32),
            Float::F32(0x437f_0000),
        );
        assert_float(
            Integer::I32(0).lossy_to_float(FloatKind::F32),
            Float::F32(0),
        );
        assert_float(
            Integer::I32(0).lossy_to_float(FloatKind::F64),
            Float::F64(0),
        );
        assert_float(
            Integer::I32(i32::MAX).lossy_to_float(FloatKind::F32),
            Float::F32(0x4f00_0000),
        );
        assert_float(
            Integer::U32(u32::MAX).lossy_to_float(FloatKind::F32),
            Float::F32(0x4f80_0000),
        );
        assert_float(
            Integer::I32(16_777_217).lossy_to_float(FloatKind::F32),
            Float::F32(0x4b80_0000),
        );
        assert_float(
            Integer::I32(16_777_219).lossy_to_float(FloatKind::F32),
            Float::F32(0x4b80_0002),
        );
        assert_float(
            Integer::I32(-16_777_219).lossy_to_float(FloatKind::F32),
            Float::F32(0xcb80_0002),
        );
        assert_float(
            Integer::I64(9_007_199_254_740_993).lossy_to_float(FloatKind::F64),
            Float::F64(0x4340_0000_0000_0000),
        );
        assert_float(
            Integer::I64(9_007_199_254_740_995).lossy_to_float(FloatKind::F64),
            Float::F64(0x4340_0000_0000_0002),
        );
        assert_float(
            Integer::I64(i64::MAX).lossy_to_float(FloatKind::F64),
            Float::F64(0x43e0_0000_0000_0000),
        );
        assert_float(
            Integer::U64(u64::MAX).lossy_to_float(FloatKind::F32),
            Float::F32(0x5f80_0000),
        );
        assert_float(
            Integer::U64(u64::MAX).lossy_to_float(FloatKind::F64),
            Float::F64(0x43f0_0000_0000_0000),
        );
    }

    #[test]
    fn widening_preserves_exact_values_and_nan_encoding() {
        assert_float(Float::F32(0).widen_to_f64(), Float::F64(0));
        assert_float(
            Float::F32(0x8000_0000).widen_to_f64(),
            Float::F64(1u64 << 63),
        );
        assert_float(
            Float::F32(1).widen_to_f64(),
            Float::F64(0x36a0_0000_0000_0000),
        );
        assert_float(
            Float::F32(0x007f_ffff).widen_to_f64(),
            Float::F64(0x380f_ffff_c000_0000),
        );
        assert_float(
            Float::F32(0x0080_0000).widen_to_f64(),
            Float::F64(0x3810_0000_0000_0000),
        );
        assert_float(
            Float::F32(0x3f80_0000).widen_to_f64(),
            Float::F64(0x3ff0_0000_0000_0000),
        );
        assert_float(
            Float::F32(0xbf80_0000).widen_to_f64(),
            Float::F64(0xbff0_0000_0000_0000),
        );
        assert_float(
            Float::F32(0x7f7f_ffff).widen_to_f64(),
            Float::F64(0x47ef_ffff_e000_0000),
        );
        assert_float(
            Float::F32(0x7f80_0000).widen_to_f64(),
            Float::F64(0x7ff0_0000_0000_0000),
        );
        assert_float(
            Float::F32(0xff80_0000).widen_to_f64(),
            Float::F64(0xfff0_0000_0000_0000),
        );
        assert_float(
            Float::F32(0x7fc0_0001).widen_to_f64(),
            Float::F64(0x7ff8_0000_2000_0000),
        );
        assert_float(
            Float::F32(0xffc0_0001).widen_to_f64(),
            Float::F64(0xfff8_0000_2000_0000),
        );
        assert_float(
            Float::F32(0x7f80_0001).widen_to_f64(),
            Float::F64(0x7ff0_0000_2000_0000),
        );
        assert_float(
            Float::F64(0x7ff8_0000_0000_0002).widen_to_f64(),
            Float::F64(0x7ff8_0000_0000_0002),
        );
    }

    #[test]
    fn floor_ceil_trunc_at_both_widths() {
        let f32_cases = [
            (0x0000_0000, 0x0000_0000, 0x0000_0000, 0x0000_0000),
            (0x8000_0000, 0x8000_0000, 0x8000_0000, 0x8000_0000),
            (0x0000_0001, 0x0000_0000, 0x3f80_0000, 0x0000_0000),
            (0x8000_0001, 0xbf80_0000, 0x8000_0000, 0x8000_0000),
            (0x3f00_0000, 0x0000_0000, 0x3f80_0000, 0x0000_0000),
            (0xbf00_0000, 0xbf80_0000, 0x8000_0000, 0x8000_0000),
            (0x3fc0_0000, 0x3f80_0000, 0x4000_0000, 0x3f80_0000),
            (0xbfc0_0000, 0xc000_0000, 0xbf80_0000, 0xbf80_0000),
            (0x4000_0000, 0x4000_0000, 0x4000_0000, 0x4000_0000),
            (0xc000_0000, 0xc000_0000, 0xc000_0000, 0xc000_0000),
            (0x7f80_0000, 0x7f80_0000, 0x7f80_0000, 0x7f80_0000),
            (0xff80_0000, 0xff80_0000, 0xff80_0000, 0xff80_0000),
            (0x7fc0_0001, 0x7fc0_0000, 0x7fc0_0000, 0x7fc0_0000),
            (0xffc0_0002, 0x7fc0_0000, 0x7fc0_0000, 0x7fc0_0000),
            (0x7f80_0001, 0x7fc0_0000, 0x7fc0_0000, 0x7fc0_0000),
        ];
        for (input, floor, ceil, trunc) in f32_cases {
            let value = Float::F32(input);
            assert_float(value.floor(), Float::F32(floor));
            assert_float(value.ceil(), Float::F32(ceil));
            assert_float(value.trunc(), Float::F32(trunc));
        }
        let sign = 1u64 << 63;
        let f64_cases = [
            (0, 0, 0, 0),
            (sign, sign, sign, sign),
            (1, 0, 0x3ff0_0000_0000_0000, 0),
            (sign | 1, 0xbff0_0000_0000_0000, sign, sign),
            (0x3fe0_0000_0000_0000, 0, 0x3ff0_0000_0000_0000, 0),
            (0xbfe0_0000_0000_0000, 0xbff0_0000_0000_0000, sign, sign),
            (
                0x3ff8_0000_0000_0000,
                0x3ff0_0000_0000_0000,
                0x4000_0000_0000_0000,
                0x3ff0_0000_0000_0000,
            ),
            (
                0xbff8_0000_0000_0000,
                0xc000_0000_0000_0000,
                0xbff0_0000_0000_0000,
                0xbff0_0000_0000_0000,
            ),
            (
                0x4000_0000_0000_0000,
                0x4000_0000_0000_0000,
                0x4000_0000_0000_0000,
                0x4000_0000_0000_0000,
            ),
            (
                0xc000_0000_0000_0000,
                0xc000_0000_0000_0000,
                0xc000_0000_0000_0000,
                0xc000_0000_0000_0000,
            ),
            (
                0x7ff0_0000_0000_0000,
                0x7ff0_0000_0000_0000,
                0x7ff0_0000_0000_0000,
                0x7ff0_0000_0000_0000,
            ),
            (
                0xfff0_0000_0000_0000,
                0xfff0_0000_0000_0000,
                0xfff0_0000_0000_0000,
                0xfff0_0000_0000_0000,
            ),
            (
                0x7ff8_0000_0000_0001,
                0x7ff8_0000_0000_0000,
                0x7ff8_0000_0000_0000,
                0x7ff8_0000_0000_0000,
            ),
            (
                0xfff8_0000_0000_0002,
                0x7ff8_0000_0000_0000,
                0x7ff8_0000_0000_0000,
                0x7ff8_0000_0000_0000,
            ),
            (
                0x7ff0_0000_0000_0001,
                0x7ff8_0000_0000_0000,
                0x7ff8_0000_0000_0000,
                0x7ff8_0000_0000_0000,
            ),
        ];
        for (input, floor, ceil, trunc) in f64_cases {
            let value = Float::F64(input);
            assert_float(value.floor(), Float::F64(floor));
            assert_float(value.ceil(), Float::F64(ceil));
            assert_float(value.trunc(), Float::F64(trunc));
        }
    }
}
