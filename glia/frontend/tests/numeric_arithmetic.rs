//! Arithmetic over closed fixed-width integers in `glia_frontend::numeric`.
//! Every case is deterministic and states the exact expected result under
//! `OverflowMode::Wrap` and `OverflowMode::Checked`.

use glia_frontend::numeric::{
    ArithmeticError, ArithmeticOp, Integer,
    Integer::{I32, I64, U32, U64},
    IntegerKind, OverflowMode,
};
use ArithmeticError::{InvalidOperands, Overflow, ZeroDivisor};
use ArithmeticOp::{Add, Div, Mul, Neg, Rem, Sub};
use IntegerKind::{I32 as I32K, I64 as I64K, U32 as U32K, U64 as U64K};
use OverflowMode::{Checked, Wrap};

const MODES: [OverflowMode; 2] = [Wrap, Checked];
type R = Result<Integer, ArithmeticError>;
type Case = (ArithmeticOp, Integer, Integer, R, R);
const OVF: R = Err(Overflow);
const ZERO: R = Err(ZeroDivisor);
const INV: R = Err(InvalidOperands);

fn run(cases: &[Case]) {
    for (i, (op, first, second, wrap, checked)) in cases.iter().enumerate() {
        assert_eq!(op.eval(Wrap, *first, Some(*second)), *wrap, "{i}");
        assert_eq!(op.eval(Checked, *first, Some(*second)), *checked, "{i}");
    }
}

#[test]
fn from_magnitude_builds_exact_values_and_rejects_out_of_range() {
    // Signed minima are exact: magnitude 2^(w-1) with negative=true is MIN.
    // Magnitudes past the range fail, and unsigned kinds reject every
    // negative, including -0.
    let cases: &[(IntegerKind, bool, u64, Option<Integer>)] = &[
        (I32K, true, 1 << 31, Some(I32(i32::MIN))),
        (I32K, true, (1 << 31) - 1, Some(I32(i32::MIN + 1))),
        (I32K, false, (1 << 31) - 1, Some(I32(i32::MAX))),
        (I32K, false, 1 << 31, None),
        (I32K, true, (1 << 31) + 1, None),
        (U32K, false, u32::MAX as u64, Some(U32(u32::MAX))),
        (U32K, false, 1 << 32, None),
        (U32K, true, 0, None),
        (U32K, true, 7, None),
        (I64K, true, 1 << 63, Some(I64(i64::MIN))),
        (I64K, true, (1 << 63) + 1, None),
        (I64K, false, (1 << 63) - 1, Some(I64(i64::MAX))),
        (I64K, false, 1 << 63, None),
        (U64K, false, u64::MAX, Some(U64(u64::MAX))),
        (U64K, true, 0, None),
        (U64K, true, 1, None),
    ];
    for &(kind, negative, magnitude, expected) in cases {
        let got = Integer::from_magnitude(kind, negative, magnitude);
        assert_eq!(got, expected, "{kind:?} {negative} {magnitude}");
    }
}

#[test]
fn binary_ops_wrap_and_check_at_width_boundaries() {
    run(&[
        // I32 overflow and underflow.
        (Add, I32(i32::MAX), I32(1), Ok(I32(i32::MIN)), OVF),
        (Sub, I32(i32::MIN), I32(1), Ok(I32(i32::MAX)), OVF),
        (Mul, I32(i32::MAX), I32(2), Ok(I32(-2)), OVF),
        (Add, I32(2), I32(3), Ok(I32(5)), Ok(I32(5))),
        // U32 overflow and underflow.
        (Add, U32(u32::MAX), U32(1), Ok(U32(0)), OVF),
        (Sub, U32(0), U32(1), Ok(U32(u32::MAX)), OVF),
        // I64 overflow and underflow, and I64 multiplication overflow.
        (Add, I64(i64::MAX), I64(1), Ok(I64(i64::MIN)), OVF),
        (Sub, I64(i64::MIN), I64(1), Ok(I64(i64::MAX)), OVF),
        (Mul, I64(i64::MAX), I64(2), Ok(I64(-2)), OVF),
        // U64 overflow, underflow, and multiplication overflow.
        (Add, U64(u64::MAX), U64(1), Ok(U64(0)), OVF),
        (Sub, U64(0), U64(1), Ok(U64(u64::MAX)), OVF),
        (Mul, U64(u64::MAX), U64(3), Ok(U64(u64::MAX - 2)), OVF),
    ]);
}

#[test]
fn division_and_remainder_truncate_and_guard_zero_and_min() {
    run(&[
        // Signed division and remainder truncate toward zero.
        (Div, I32(-7), I32(2), Ok(I32(-3)), Ok(I32(-3))),
        (Div, I32(7), I32(-2), Ok(I32(-3)), Ok(I32(-3))),
        (Rem, I32(-7), I32(2), Ok(I32(-1)), Ok(I32(-1))),
        (Rem, I32(7), I32(-2), Ok(I32(1)), Ok(I32(1))),
        (Div, I32(-7), I32(-2), Ok(I32(3)), Ok(I32(3))),
        (Rem, I32(-7), I32(-2), Ok(I32(-1)), Ok(I32(-1))),
        (Div, I64(-7), I64(2), Ok(I64(-3)), Ok(I64(-3))),
        // MIN / -1 wraps to MIN under Wrap and overflows under Checked.
        (Div, I32(i32::MIN), I32(-1), Ok(I32(i32::MIN)), OVF),
        (Div, I64(i64::MIN), I64(-1), Ok(I64(i64::MIN)), OVF),
        // MIN % -1 is zero under both modes.
        (Rem, I32(i32::MIN), I32(-1), Ok(I32(0)), Ok(I32(0))),
        (Rem, I64(i64::MIN), I64(-1), Ok(I64(0)), Ok(I64(0))),
        // Zero divisors fail under both modes.
        (Div, I32(1), I32(0), ZERO, ZERO),
        (Rem, I32(1), I32(0), ZERO, ZERO),
        (Div, U32(5), U32(0), ZERO, ZERO),
        (Rem, U32(5), U32(0), ZERO, ZERO),
        (Div, I64(1), I64(0), ZERO, ZERO),
        (Rem, I64(1), I64(0), ZERO, ZERO),
        (Div, U64(1), U64(0), ZERO, ZERO),
        (Rem, U64(1), U64(0), ZERO, ZERO),
        // Unsigned division truncates.
        (Div, U32(7), U32(2), Ok(U32(3)), Ok(U32(3))),
        (Div, U32(u32::MAX), U32(1 << 31), Ok(U32(1)), Ok(U32(1))),
        (Div, U64(u64::MAX), U64(1 << 63), Ok(U64(1)), Ok(U64(1))),
        (Rem, U64(7), U64(2), Ok(U64(1)), Ok(U64(1))),
    ]);
}

#[test]
fn neg_is_unary_and_signed_only() {
    // Negation flips sign; signed minima wrap to MIN or overflow.
    assert_eq!(Neg.eval(Wrap, I32(7), None), Ok(I32(-7)));
    assert_eq!(Neg.eval(Checked, I64(7), None), Ok(I64(-7)));
    assert_eq!(Neg.eval(Wrap, I32(0), None), Ok(I32(0)));
    assert_eq!(Neg.eval(Wrap, I32(i32::MIN), None), Ok(I32(i32::MIN)));
    assert_eq!(Neg.eval(Checked, I32(i32::MIN), None), OVF);
    assert_eq!(Neg.eval(Wrap, I64(i64::MIN), None), Ok(I64(i64::MIN)));
    assert_eq!(Neg.eval(Checked, I64(i64::MIN), None), OVF);
    // Unsigned kinds have no negation; a second operand is invalid arity.
    assert_eq!(Neg.eval(Wrap, U32(1), None), INV);
    assert_eq!(Neg.eval(Checked, U64(1), None), INV);
    assert_eq!(Neg.eval(Wrap, I32(1), Some(I32(1))), INV);
}

#[test]
fn invalid_arity_and_mixed_kinds_report_invalid_operands() {
    // Binary operators require a second operand; missing it is invalid arity.
    for op in [Add, Sub, Mul, Div, Rem] {
        for mode in MODES {
            assert_eq!(op.eval(mode, I32(1), None), INV);
            assert_eq!(op.eval(mode, U64(1), None), INV);
        }
    }
    // Mixed kinds fail even when the bit patterns match.
    for (first, second) in [(I32(1), U32(1)), (I64(-1), U64(u64::MAX)), (U32(1), I64(1))] {
        for op in [Add, Sub, Mul, Div, Rem] {
            for mode in MODES {
                assert_eq!(op.eval(mode, first, Some(second)), INV);
            }
        }
    }
}
