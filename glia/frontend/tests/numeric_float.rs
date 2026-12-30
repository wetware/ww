//! Float values and IEEE arithmetic in `glia_frontend::numeric`.
//!
//! Ratified semantics: [floating-point numbers](doc/glia/language-design.md)
//! and [Fixed-width numbers](doc/glia/decisions.md), December 30, 2026.
//! - `Float::F32` and `Float::F64` carry raw IEEE bits. `Float` derives no
//!   `Eq`, `PartialEq` or `Hash`, so results are asserted as exact bit
//!   patterns through `assert_f32`, `assert_f64` and `assert_none`.
//! - Structural equality groups every NaN of one type and both zeros; IEEE
//!   equality compares every NaN unequal, even to itself.
//! - `normalized_bits` is the structural hash input: f32 bits zero-extend,
//!   every NaN canonicalizes to the positive quiet NaN, both zeros become
//!   +0. Normalization stays local; values keep their supplied bits.
//! - Arithmetic is IEEE at the operand width. It preserves signed zeros and
//!   infinities, canonicalizes every NaN result including negation, and
//!   returns `None` only for an invalid shape. Division has no typed
//!   failure.

use glia_frontend::numeric::{
    Float,
    Float::{F32, F64},
    FloatOp::{Add, Div, Mul, Neg, Sub},
    NumericKind,
};

/// Canonical positive quiet NaN of each width.
const QNAN32: u32 = 0x7fc0_0000;
const QNAN64: u64 = 0x7ff8_0000_0000_0000;

/// NaN inputs covering both signs, quiet and signaling forms, and payloads.
const NAN32: [u32; 6] = [
    0x7fc0_0000, // quiet, positive, no payload
    0x7fc0_0001, // quiet, positive, payload 1
    0xffc0_0000, // quiet, negative, no payload
    0x7f80_0001, // signaling, positive, payload 1
    0xff80_0001, // signaling, negative, payload 1
    0x7fff_ffff, // quiet, positive, largest payload
];
const NAN64: [u64; 6] = [
    0x7ff8_0000_0000_0000, // quiet, positive, no payload
    0x7ff8_0000_0000_0001, // quiet, positive, payload 1
    0xfff8_0000_0000_0000, // quiet, negative, no payload
    0x7ff0_0000_0000_0001, // signaling, positive, payload 1
    0xfff0_0000_0000_0001, // signaling, negative, payload 1
    0x7fff_ffff_ffff_ffff, // quiet, positive, largest payload
];

/// Asserts an `F32` result with the exact expected bits.
#[track_caller]
fn assert_f32(result: Option<Float>, expected: u32) {
    match result {
        Some(F32(bits)) => assert_eq!(bits, expected, "expected F32({expected:#010x})"),
        Some(F64(bits)) => panic!("expected F32({expected:#010x}), got F64({bits:#018x})"),
        None => panic!("expected F32({expected:#010x}), got None"),
    }
}

/// Asserts an `F64` result with the exact expected bits.
#[track_caller]
fn assert_f64(result: Option<Float>, expected: u64) {
    match result {
        Some(F64(bits)) => assert_eq!(bits, expected, "expected F64({expected:#018x})"),
        Some(F32(bits)) => panic!("expected F64({expected:#018x}), got F32({bits:#010x})"),
        None => panic!("expected F64({expected:#018x}), got None"),
    }
}

/// Asserts that an invalid shape produced `None`.
#[track_caller]
fn assert_none(result: Option<Float>) {
    assert!(result.is_none(), "expected None for an invalid shape");
}

#[test]
fn kind_reports_the_width_of_every_value_form() {
    for bits in [
        0x0000_0000_u32,
        0x3f80_0000,
        0x7f80_0000,
        0x7fc0_0000,
        0x0000_0001,
    ] {
        assert_eq!(F32(bits).kind(), NumericKind::F32);
    }
    for bits in [
        0x0000_0000_0000_0000_u64,
        0x3ff0_0000_0000_0000,
        0x7ff0_0000_0000_0000,
        QNAN64,
        0x0000_0000_0000_0001,
    ] {
        assert_eq!(F64(bits).kind(), NumericKind::F64);
    }
}

#[test]
fn structural_equality_groups_same_kind_nans_and_both_zeros() {
    for &a in &NAN32 {
        for &b in &NAN32 {
            assert!(
                F32(a).structural_eq(F32(b)),
                "f32 NaN {a:#010x} vs {b:#010x}"
            );
        }
    }
    for &a in &NAN64 {
        for &b in &NAN64 {
            assert!(
                F64(a).structural_eq(F64(b)),
                "f64 NaN {a:#018x} vs {b:#018x}"
            );
        }
    }
    // A NaN is not equal to a finite value.
    assert!(!F32(QNAN32).structural_eq(F32(0x3f80_0000)));
    assert!(!F64(QNAN64).structural_eq(F64(0x3ff0_0000_0000_0000)));
    // Both zeros are structurally equal.
    assert!(F32(0x0000_0000).structural_eq(F32(0x8000_0000)));
    assert!(F64(0x0000_0000_0000_0000).structural_eq(F64(0x8000_0000_0000_0000)));
    // Identical finite values and same-sign infinities are equal;
    // differing values and opposite-sign infinities are not.
    assert!(F32(0x3f80_0000).structural_eq(F32(0x3f80_0000)));
    assert!(!F32(0x3f80_0000).structural_eq(F32(0x4000_0000)));
    assert!(F32(0x7f80_0000).structural_eq(F32(0x7f80_0000)));
    assert!(!F32(0x7f80_0000).structural_eq(F32(0xff80_0000)));
    assert!(F64(0x3ff0_0000_0000_0000).structural_eq(F64(0x3ff0_0000_0000_0000)));
    assert!(!F64(0x3ff0_0000_0000_0000).structural_eq(F64(0x4000_0000_0000_0000)));
    assert!(!F64(0x7ff0_0000_0000_0000).structural_eq(F64(0xfff0_0000_0000_0000)));
}

#[test]
fn ieee_equality_rejects_every_nan_pair_and_matches_both_zeros() {
    for &a in &NAN32 {
        for &b in &NAN32 {
            assert!(
                !F32(a).ieee_eq(F32(b)),
                "f32 NaN {a:#010x} must not ieee_eq {b:#010x}"
            );
        }
    }
    for &a in &NAN64 {
        for &b in &NAN64 {
            assert!(
                !F64(a).ieee_eq(F64(b)),
                "f64 NaN {a:#018x} must not ieee_eq {b:#018x}"
            );
        }
    }
    // A NaN is unequal even to a finite value.
    assert!(!F32(QNAN32).ieee_eq(F32(0x3f80_0000)));
    assert!(!F64(QNAN64).ieee_eq(F64(0x3ff0_0000_0000_0000)));
    // IEEE equality: both zeros equal; infinities equal only to the
    // same sign.
    assert!(F32(0x0000_0000).ieee_eq(F32(0x8000_0000)));
    assert!(F64(0x0000_0000_0000_0000).ieee_eq(F64(0x8000_0000_0000_0000)));
    assert!(F32(0x3f80_0000).ieee_eq(F32(0x3f80_0000)));
    assert!(!F32(0x3f80_0000).ieee_eq(F32(0x4000_0000)));
    assert!(F32(0x7f80_0000).ieee_eq(F32(0x7f80_0000)));
    assert!(!F32(0x7f80_0000).ieee_eq(F32(0xff80_0000)));
    assert!(!F32(0x7f80_0000).ieee_eq(F32(0x3f80_0000)));
}

#[test]
fn equality_is_scoped_to_one_kind() {
    // Mixed kinds never compare equal, even for the same value.
    assert!(!F32(0x3f80_0000).structural_eq(F64(0x3ff0_0000_0000_0000)));
    assert!(!F32(0x3f80_0000).ieee_eq(F64(0x3ff0_0000_0000_0000)));
    assert!(!F32(0x0000_0000).structural_eq(F64(0x0000_0000_0000_0000)));
    assert!(!F32(NAN32[0]).structural_eq(F64(NAN64[0])));
    // normalized_bits zero-extends f32, so it cannot separate kinds by
    // itself: F64(0x3f80_0000) is a tiny f64 subnormal sharing the
    // zero-extended pattern of f32 1.0. Equality must still say false.
    assert_eq!(
        F32(0x3f80_0000).normalized_bits(),
        F64(0x0000_0000_3f80_0000).normalized_bits()
    );
    assert!(!F32(0x3f80_0000).structural_eq(F64(0x0000_0000_3f80_0000)));
    assert!(!F32(0x3f80_0000).ieee_eq(F64(0x0000_0000_3f80_0000)));
}

#[test]
fn normalized_bits_feeds_structural_hashing() {
    // Finite values pass through unchanged; f32 zero-extends to u64.
    assert_eq!(F32(0x3f80_0000).normalized_bits(), 0x3f80_0000);
    assert_eq!(F32(0x8000_0001).normalized_bits(), 0x8000_0001); // negative subnormal
    assert_eq!(F32(0xff80_0000).normalized_bits(), 0xff80_0000); // -inf
    assert_eq!(
        F64(0x3ff0_0000_0000_0000).normalized_bits(),
        0x3ff0_0000_0000_0000
    );
    assert_eq!(F64(0x0000_0000_0000_0001).normalized_bits(), 1); // smallest subnormal
                                                                 // Both zeros normalize to +0, the single hash input for zeros.
    assert_eq!(F32(0x0000_0000).normalized_bits(), 0);
    assert_eq!(F32(0x8000_0000).normalized_bits(), 0);
    assert_eq!(F64(0x0000_0000_0000_0000).normalized_bits(), 0);
    assert_eq!(F64(0x8000_0000_0000_0000).normalized_bits(), 0);
    // Every NaN normalizes to the canonical positive quiet NaN, the
    // single hash input for NaNs of the width.
    for &bits in &NAN32 {
        assert_eq!(F32(bits).normalized_bits(), u64::from(QNAN32));
    }
    for &bits in &NAN64 {
        assert_eq!(F64(bits).normalized_bits(), QNAN64);
    }
}

#[test]
fn classification_separates_nan_infinite_and_finite() {
    for &bits in &NAN32 {
        assert!(F32(bits).is_nan());
        assert!(!F32(bits).is_finite());
        assert!(!F32(bits).is_infinite());
    }
    for &bits in &NAN64 {
        assert!(F64(bits).is_nan());
        assert!(!F64(bits).is_finite());
        assert!(!F64(bits).is_infinite());
    }
    // Infinities.
    for bits in [0x7f80_0000_u32, 0xff80_0000] {
        assert!(F32(bits).is_infinite());
        assert!(!F32(bits).is_nan());
        assert!(!F32(bits).is_finite());
    }
    for bits in [0x7ff0_0000_0000_0000_u64, 0xfff0_0000_0000_0000] {
        assert!(F64(bits).is_infinite());
        assert!(!F64(bits).is_nan());
        assert!(!F64(bits).is_finite());
    }
    // Finite values: zeros, subnormals and ordinary finite numbers.
    for bits in [
        0x0000_0000_u32,
        0x8000_0000,
        0x0000_0001,
        0x007f_ffff,
        0x3f80_0000,
        0x7f7f_ffff,
    ] {
        assert!(F32(bits).is_finite());
        assert!(!F32(bits).is_nan());
        assert!(!F32(bits).is_infinite());
    }
    for bits in [
        0x0000_0000_0000_0000_u64,
        0x8000_0000_0000_0000,
        0x0000_0000_0000_0001,
        0x000f_ffff_ffff_ffff,
        0x3ff0_0000_0000_0000,
        0x7fef_ffff_ffff_ffff,
    ] {
        assert!(F64(bits).is_finite());
        assert!(!F64(bits).is_nan());
        assert!(!F64(bits).is_infinite());
    }
}

#[test]
fn arithmetic_canonicalizes_every_nan_result() {
    for &pattern in &NAN32 {
        // A NaN in either operand position of every binary op canonicalizes.
        for op in [Add, Sub, Mul, Div] {
            assert_f32(op.eval(F32(pattern), Some(F32(0x3f80_0000))), QNAN32);
            assert_f32(op.eval(F32(0x3f80_0000), Some(F32(pattern))), QNAN32);
        }
        // Negation canonicalizes too; signaling inputs never escape as
        // signaling NaNs.
        assert_f32(Neg.eval(F32(pattern), None), QNAN32);
        // NaN paired with NaN, an infinity or a zero stays canonical.
        assert_f32(Add.eval(F32(NAN32[3]), Some(F32(0x7f80_0000))), QNAN32); // sNaN + inf
        assert_f32(Mul.eval(F32(NAN32[4]), Some(F32(0x0000_0000))), QNAN32); // -sNaN × +0
        assert_f32(Div.eval(F32(NAN32[0]), Some(F32(NAN32[2]))), QNAN32); // qNaN / -qNaN
    }
    for &pattern in &NAN64 {
        for op in [Add, Sub, Mul, Div] {
            assert_f64(
                op.eval(F64(pattern), Some(F64(0x3ff0_0000_0000_0000))),
                QNAN64,
            );
            assert_f64(
                op.eval(F64(0x3ff0_0000_0000_0000), Some(F64(pattern))),
                QNAN64,
            );
        }
        assert_f64(Neg.eval(F64(pattern), None), QNAN64);
        assert_f64(
            Add.eval(F64(NAN64[3]), Some(F64(0x7ff0_0000_0000_0000))),
            QNAN64,
        );
        assert_f64(
            Mul.eval(F64(NAN64[4]), Some(F64(0x0000_0000_0000_0000))),
            QNAN64,
        );
        assert_f64(Div.eval(F64(NAN64[0]), Some(F64(NAN64[2]))), QNAN64);
    }
}

#[test]
fn arithmetic_distinguishes_signed_zeros() {
    // Negation flips the zero's sign bit.
    assert_f32(Neg.eval(F32(0x0000_0000), None), 0x8000_0000);
    assert_f32(Neg.eval(F32(0x8000_0000), None), 0x0000_0000);
    assert_f64(
        Neg.eval(F64(0x0000_0000_0000_0000), None),
        0x8000_0000_0000_0000,
    );
    assert_f64(
        Neg.eval(F64(0x8000_0000_0000_0000), None),
        0x0000_0000_0000_0000,
    );
    // Reciprocals: 1/±0 yields ±inf with the divisor's sign, and -1/±0
    // flips it. Structural equality cannot see this difference.
    assert_f32(
        Div.eval(F32(0x3f80_0000), Some(F32(0x0000_0000))),
        0x7f80_0000,
    );
    assert_f32(
        Div.eval(F32(0x3f80_0000), Some(F32(0x8000_0000))),
        0xff80_0000,
    );
    assert_f32(
        Div.eval(F32(0xbf80_0000), Some(F32(0x0000_0000))),
        0xff80_0000,
    );
    assert_f32(
        Div.eval(F32(0xbf80_0000), Some(F32(0x8000_0000))),
        0x7f80_0000,
    );
    assert_f64(
        Div.eval(F64(0x3ff0_0000_0000_0000), Some(F64(0x0000_0000_0000_0000))),
        0x7ff0_0000_0000_0000,
    );
    assert_f64(
        Div.eval(F64(0x3ff0_0000_0000_0000), Some(F64(0x8000_0000_0000_0000))),
        0xfff0_0000_0000_0000,
    );
    assert_f64(
        Div.eval(F64(0xbff0_0000_0000_0000), Some(F64(0x0000_0000_0000_0000))),
        0xfff0_0000_0000_0000,
    );
    assert_f64(
        Div.eval(F64(0xbff0_0000_0000_0000), Some(F64(0x8000_0000_0000_0000))),
        0x7ff0_0000_0000_0000,
    );
    // Multiplication carries the XOR of the operand signs into zero.
    assert_f32(
        Mul.eval(F32(0x3f80_0000), Some(F32(0x8000_0000))),
        0x8000_0000,
    ); // 1 × -0
    assert_f32(
        Mul.eval(F32(0xbf80_0000), Some(F32(0x0000_0000))),
        0x8000_0000,
    ); // -1 × +0
    assert_f32(
        Mul.eval(F32(0x3f80_0000), Some(F32(0x0000_0000))),
        0x0000_0000,
    ); // 1 × +0
    assert_f64(
        Mul.eval(F64(0x3ff0_0000_0000_0000), Some(F64(0x8000_0000_0000_0000))),
        0x8000_0000_0000_0000,
    );
    // Addition of opposite-signed zeros yields +0 under round-nearest;
    // same-signed zeros keep their sign. x - x and x + (-x) yield +0.
    assert_f32(
        Add.eval(F32(0x0000_0000), Some(F32(0x8000_0000))),
        0x0000_0000,
    );
    assert_f32(
        Add.eval(F32(0x8000_0000), Some(F32(0x8000_0000))),
        0x8000_0000,
    );
    assert_f32(
        Sub.eval(F32(0x3f80_0000), Some(F32(0x3f80_0000))),
        0x0000_0000,
    );
    assert_f32(
        Add.eval(F32(0x3f80_0000), Some(F32(0xbf80_0000))),
        0x0000_0000,
    );
    assert_f64(
        Add.eval(F64(0x0000_0000_0000_0000), Some(F64(0x8000_0000_0000_0000))),
        0x0000_0000_0000_0000,
    );
    assert_f64(
        Add.eval(F64(0x8000_0000_0000_0000), Some(F64(0x8000_0000_0000_0000))),
        0x8000_0000_0000_0000,
    );
    assert_f64(
        Sub.eval(F64(0x3ff0_0000_0000_0000), Some(F64(0x3ff0_0000_0000_0000))),
        0x0000_0000_0000_0000,
    );
    // Underflow to zero preserves the negative sign.
    assert_f32(
        Mul.eval(F32(0x8000_0001), Some(F32(0x0000_0001))),
        0x8000_0000,
    );
    assert_f64(
        Mul.eval(F64(0x8000_0000_0000_0001), Some(F64(0x0000_0000_0000_0001))),
        0x8000_0000_0000_0000,
    );
}

#[test]
fn arithmetic_preserves_signed_infinities() {
    // Infinities absorb finite operands with their own sign.
    assert_f32(
        Add.eval(F32(0x7f80_0000), Some(F32(0x3f80_0000))),
        0x7f80_0000,
    );
    assert_f32(
        Add.eval(F32(0xff80_0000), Some(F32(0x3f80_0000))),
        0xff80_0000,
    );
    assert_f32(
        Sub.eval(F32(0x3f80_0000), Some(F32(0x7f80_0000))),
        0xff80_0000,
    );
    assert_f32(
        Sub.eval(F32(0x3f80_0000), Some(F32(0xff80_0000))),
        0x7f80_0000,
    );
    assert_f32(
        Mul.eval(F32(0x7f80_0000), Some(F32(0xbf80_0000))),
        0xff80_0000,
    );
    assert_f32(
        Div.eval(F32(0x7f80_0000), Some(F32(0x4000_0000))),
        0x7f80_0000,
    );
    // Same-sign infinities add.
    assert_f32(
        Add.eval(F32(0x7f80_0000), Some(F32(0x7f80_0000))),
        0x7f80_0000,
    );
    assert_f32(
        Add.eval(F32(0xff80_0000), Some(F32(0xff80_0000))),
        0xff80_0000,
    );
    // Mixed infinities, inf × 0 and inf / inf are canonical NaN, never
    // typed failures.
    assert_f32(Add.eval(F32(0x7f80_0000), Some(F32(0xff80_0000))), QNAN32);
    assert_f32(Sub.eval(F32(0x7f80_0000), Some(F32(0x7f80_0000))), QNAN32);
    assert_f32(Mul.eval(F32(0x7f80_0000), Some(F32(0x0000_0000))), QNAN32);
    assert_f32(Mul.eval(F32(0xff80_0000), Some(F32(0x8000_0000))), QNAN32);
    assert_f32(Div.eval(F32(0x7f80_0000), Some(F32(0x7f80_0000))), QNAN32);
    // Reciprocals of infinities yield signed zeros.
    assert_f32(
        Div.eval(F32(0x3f80_0000), Some(F32(0x7f80_0000))),
        0x0000_0000,
    );
    assert_f32(
        Div.eval(F32(0x3f80_0000), Some(F32(0xff80_0000))),
        0x8000_0000,
    );
    assert_f32(
        Div.eval(F32(0xbf80_0000), Some(F32(0x7f80_0000))),
        0x8000_0000,
    );
    // Negation flips infinity signs.
    assert_f32(Neg.eval(F32(0x7f80_0000), None), 0xff80_0000);
    assert_f32(Neg.eval(F32(0xff80_0000), None), 0x7f80_0000);
    // f64 mirror of the defining cases.
    assert_f64(
        Add.eval(F64(0x7ff0_0000_0000_0000), Some(F64(0x3ff0_0000_0000_0000))),
        0x7ff0_0000_0000_0000,
    );
    assert_f64(
        Sub.eval(F64(0x3ff0_0000_0000_0000), Some(F64(0x7ff0_0000_0000_0000))),
        0xfff0_0000_0000_0000,
    );
    assert_f64(
        Add.eval(F64(0x7ff0_0000_0000_0000), Some(F64(0xfff0_0000_0000_0000))),
        QNAN64,
    );
    assert_f64(
        Mul.eval(F64(0x7ff0_0000_0000_0000), Some(F64(0x0000_0000_0000_0000))),
        QNAN64,
    );
    assert_f64(
        Div.eval(F64(0x7ff0_0000_0000_0000), Some(F64(0x7ff0_0000_0000_0000))),
        QNAN64,
    );
    assert_f64(
        Div.eval(F64(0x3ff0_0000_0000_0000), Some(F64(0xfff0_0000_0000_0000))),
        0x8000_0000_0000_0000,
    );
    assert_f64(
        Neg.eval(F64(0x7ff0_0000_0000_0000), None),
        0xfff0_0000_0000_0000,
    );
}

#[test]
fn subnormals_are_finite_and_exact() {
    // Negation flips the subnormal sign bit exactly.
    assert_f32(Neg.eval(F32(0x0000_0001), None), 0x8000_0001);
    assert_f64(
        Neg.eval(F64(0x0000_0000_0000_0001), None),
        0x8000_0000_0000_0001,
    );
    // Largest subnormal plus smallest subnormal reaches the smallest
    // normal exactly.
    assert_f32(
        Add.eval(F32(0x007f_ffff), Some(F32(0x0000_0001))),
        0x0080_0000,
    );
    assert_f64(
        Add.eval(F64(0x000f_ffff_ffff_ffff), Some(F64(0x0000_0000_0000_0001))),
        0x0010_0000_0000_0000,
    );
    // A subnormal plus -0 keeps its bits.
    assert_f32(
        Add.eval(F32(0x0000_0001), Some(F32(0x8000_0000))),
        0x0000_0001,
    );
    assert_f64(
        Add.eval(F64(0x0000_0000_0000_0001), Some(F64(0x8000_0000_0000_0000))),
        0x0000_0000_0000_0001,
    );
    // Division inside the subnormal range is exact.
    assert_f32(
        Div.eval(F32(0x0000_0002), Some(F32(0x0000_0001))),
        0x4000_0000,
    );
    assert_f64(
        Div.eval(F64(0x0000_0000_0000_0002), Some(F64(0x0000_0000_0000_0001))),
        0x4000_0000_0000_0000,
    );
    // Positive and negative subnormals are unequal under both equalities.
    assert!(!F32(0x0000_0001).structural_eq(F32(0x8000_0001)));
    assert!(!F32(0x0000_0001).ieee_eq(F32(0x8000_0001)));
    assert!(!F64(0x0000_0000_0000_0001).structural_eq(F64(0x8000_0000_0000_0001)));
    assert!(!F64(0x0000_0000_0000_0001).ieee_eq(F64(0x8000_0000_0000_0001)));
}

#[test]
fn precision_rounds_at_2_pow_24() {
    // Below 2^24 the f32 ulp is 1, so 2^23 + 1 is exact.
    assert_f32(
        Add.eval(F32(0x4b00_0000), Some(F32(0x3f80_0000))),
        0x4b00_0001,
    );
    // At 2^24 the ulp is 2: +1 lands exactly halfway between 2^24 and
    // 2^24 + 2 and rounds to the even mantissa, 2^24.
    assert_f32(
        Add.eval(F32(0x4b80_0000), Some(F32(0x3f80_0000))),
        0x4b80_0000,
    );
    // +2 is one ulp and stays exact.
    assert_f32(
        Add.eval(F32(0x4b80_0000), Some(F32(0x4000_0000))),
        0x4b80_0001,
    );
    // f64 keeps 2^24 + 1 exact; its ulp only reaches 2 at 2^53.
    assert_f64(
        Add.eval(F64(0x4170_0000_0000_0000), Some(F64(0x3ff0_0000_0000_0000))),
        0x4170_0000_1000_0000,
    );
    // At 2^53 the f64 ulp is 2: +1 is absorbed, +2 is exact.
    assert_f64(
        Add.eval(F64(0x4340_0000_0000_0000), Some(F64(0x3ff0_0000_0000_0000))),
        0x4340_0000_0000_0000,
    );
    assert_f64(
        Add.eval(F64(0x4340_0000_0000_0000), Some(F64(0x4000_0000_0000_0000))),
        0x4340_0000_0000_0001,
    );
}

#[test]
fn invalid_shapes_return_none() {
    // Binary ops require a second operand.
    for op in [Add, Sub, Mul, Div] {
        assert_none(op.eval(F32(0x3f80_0000), None));
        assert_none(op.eval(F64(0x3ff0_0000_0000_0000), None));
        // Mixed kinds fail even when the values match.
        assert_none(op.eval(F32(0x3f80_0000), Some(F64(0x3ff0_0000_0000_0000))));
        assert_none(op.eval(F64(0x3ff0_0000_0000_0000), Some(F32(0x3f80_0000))));
    }
    // Neg takes no second operand.
    assert_none(Neg.eval(F32(0x3f80_0000), Some(F32(0x3f80_0000))));
    assert_none(Neg.eval(F64(0x3ff0_0000_0000_0000), Some(F64(0x3ff0_0000_0000_0000))));
    // Division has no typed failure: 0/0 is a canonical NaN value, not a
    // shape error.
    assert_f32(Div.eval(F32(0x0000_0000), Some(F32(0x0000_0000))), QNAN32);
    assert_f64(
        Div.eval(F64(0x0000_0000_0000_0000), Some(F64(0x0000_0000_0000_0000))),
        QNAN64,
    );
}
