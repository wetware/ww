//! Conformance vectors shared by both arithmetic widths.
use glia_frontend::numeric::{
    Float::{self, F32, F64},
    FloatOp::{self, Add, Div, Mul, Neg, Sub},
    NumericKind,
};

#[track_caller]
fn exact(result: Option<Float>, expected: Float) {
    match (result, expected) {
        (Some(F32(x)), F32(y)) => assert_eq!(x, y),
        (Some(F64(x)), F64(y)) => assert_eq!(x, y),
        _ => panic!("expected {expected:?}, got {result:?}"),
    }
}

struct Format {
    kind: NumericKind,
    sign: u64,
    one: u64,
    inf: u64,
    quiet: u64,
}

const FORMATS: [Format; 2] = [
    Format {
        kind: NumericKind::F32,
        sign: 1 << 31,
        one: 0x3f80_0000,
        inf: 0x7f80_0000,
        quiet: 0x7fc0_0000,
    },
    Format {
        kind: NumericKind::F64,
        sign: 1 << 63,
        one: 0x3ff0_0000_0000_0000,
        inf: 0x7ff0_0000_0000_0000,
        quiet: 0x7ff8_0000_0000_0000,
    },
];

impl Format {
    fn value(&self, bits: u64) -> Float {
        match self.kind {
            NumericKind::F32 => F32(bits.try_into().unwrap()),
            NumericKind::F64 => F64(bits),
            _ => unreachable!(),
        }
    }
}

#[test]
fn nan_signs_payloads_and_signaling_bits() {
    for f in FORMATS {
        let nan = [
            f.quiet,
            f.quiet + 1,
            f.sign | f.quiet,
            f.inf + 1,
            f.sign | (f.inf + 1),
            f.sign - 1,
        ]
        .map(|b| f.value(b));
        let one = f.value(f.one);
        for x in nan {
            assert_eq!(x.kind(), f.kind);
            assert!(x.is_nan() && !x.is_finite() && !x.is_infinite());
            assert_eq!(x.normalized_bits(), f.quiet);
            assert!(!x.structural_eq(one));
            for y in nan {
                assert!(x.structural_eq(y));
                assert!(!x.ieee_eq(y));
            }
            for op in [Add, Sub, Mul, Div] {
                exact(op.eval(x, Some(one)), f.value(f.quiet));
                exact(op.eval(one, Some(x)), f.value(f.quiet));
            }
            exact(Neg.eval(x, None), f.value(f.quiet));
        }
    }
}

#[test]
fn structural_keys_retain_the_supplied_zero_sign() {
    for f in FORMATS {
        let zero = f.value(0);
        let neg_zero = f.value(f.sign);
        assert!(zero.ieee_eq(neg_zero) && zero.structural_eq(neg_zero));
        for (x, sign) in [(zero, 0), (neg_zero, f.sign)] {
            assert_eq!(x.normalized_bits(), 0);
            assert!(x.is_finite() && !x.is_nan() && !x.is_infinite());
            exact(Neg.eval(x, None), f.value(sign ^ f.sign));
            for numerator in [0, f.sign] {
                let one = f.value(numerator | f.one);
                exact(Div.eval(one, Some(x)), f.value(f.inf | (sign ^ numerator)));
                exact(Mul.eval(one, Some(x)), f.value(sign ^ numerator));
            }
            exact(Add.eval(x, Some(x)), x);
            exact(Sub.eval(x, Some(x)), zero);
        }
    }
}

#[test]
fn ordinary_division_and_invalid_operations_produce_values() {
    for f in FORMATS {
        let pos = f.value(f.inf);
        let neg = f.value(f.sign | f.inf);
        let zero = f.value(0);
        for x in [pos, neg] {
            assert!(x.is_infinite() && !x.is_finite() && !x.is_nan());
            assert!(x.ieee_eq(x) && x.structural_eq(x));
            exact(Add.eval(x, Some(f.value(f.one))), x);
        }
        assert!(!pos.structural_eq(neg));
        exact(Neg.eval(pos, None), neg);
        exact(Div.eval(f.value(f.one), Some(neg)), f.value(f.sign));
        for (op, a, b) in [
            (Div, zero, zero),
            (Div, pos, pos),
            (Mul, zero, neg),
            (Add, pos, neg),
            (Sub, neg, neg),
        ] {
            exact(op.eval(a, Some(b)), f.value(f.quiet));
        }
    }
}

#[test]
fn subnormals_and_rounding_use_the_operand_width() {
    for f in FORMATS {
        for b in [1, f.sign | 1, f.one, f.inf - 1] {
            let x = f.value(b);
            assert!(x.is_finite() && !x.is_nan() && !x.is_infinite());
            assert_eq!(x.normalized_bits(), b);
            assert!(x.ieee_eq(x) && x.structural_eq(x));
        }
        exact(Add.eval(f.value(1), Some(f.value(1))), f.value(2));
        exact(Div.eval(f.value(2), Some(f.value(1))), f.value(f.sign >> 1));
        exact(
            Add.eval(f.value(f.inf - 1), Some(f.value(f.inf - 1))),
            f.value(f.inf),
        );
    }
    let a = F32(16_777_216f32.to_bits());
    let b = F64(16_777_216f64.to_bits());
    exact(Add.eval(a, Some(F32(1f32.to_bits()))), a);
    exact(
        Add.eval(b, Some(F64(1f64.to_bits()))),
        F64(16_777_217f64.to_bits()),
    );
    let c = F64(9_007_199_254_740_992f64.to_bits());
    exact(Add.eval(c, Some(F64(1f64.to_bits()))), c);
}

#[test]
fn invalid_operands_never_convert_implicitly() {
    for (x, y) in [
        (F32(0), F64(0)),
        (F32(0x7fc0_0000), F64(0x7ff8_0000_0000_0000)),
    ] {
        assert!(!x.structural_eq(y) && !x.ieee_eq(y));
        for op in [Add, Sub, Mul, Div, Neg] {
            assert!(op.eval(x, Some(y)).is_none());
            assert!(op.eval(y, Some(x)).is_none());
            for z in [x, y] {
                if op == FloatOp::Neg {
                    assert!(op.eval(z, Some(z)).is_none());
                } else {
                    assert!(op.eval(z, None).is_none());
                }
            }
        }
    }
}
