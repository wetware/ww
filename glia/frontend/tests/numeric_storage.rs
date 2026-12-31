//! Numeric storage contract boundaries and raw-bit preservation.

use core::fmt::Debug;
use glia_frontend::numeric::{
    Float::{self, F32, F64},
    Integer::{self, I32, U32, U8},
    IntegerKind, NumericKind, NumericValue,
};

const ALL_KINDS: [NumericKind; 7] = [
    NumericKind::Integer(IntegerKind::U8),
    NumericKind::Integer(IntegerKind::I32),
    NumericKind::Integer(IntegerKind::U32),
    NumericKind::Integer(IntegerKind::I64),
    NumericKind::Integer(IntegerKind::U64),
    NumericKind::F32,
    NumericKind::F64,
];

const PAYLOADS: [u64; 15] = [
    0,
    1,
    0x7f,
    0x80,
    0xff,
    0x100,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    1_u64 << 32,
    0x1_0000_0001,
    1_u64 << 63,
    (1_u64 << 63) | 1,
    0x7ff8_0000_0000_0000,
    u64::MAX,
];

fn logical_width(kind: NumericKind) -> u32 {
    match kind {
        NumericKind::Integer(kind) => kind.width(),
        NumericKind::F32 => 32,
        NumericKind::F64 => 64,
    }
}

fn valid_bits(kind: NumericKind, bits: u64) -> bool {
    match logical_width(kind) {
        64 => true,
        width => bits < (1_u64 << width),
    }
}

#[track_caller]
fn stored(expected: NumericKind, bits: u64) -> NumericValue {
    let value = NumericValue::from_storage(expected, Some(expected), bits)
        .unwrap_or_else(|| panic!("{expected:?} must accept {bits:#x}"));
    assert_eq!(value.kind(), expected);
    assert_eq!(value.bits(), bits);
    value
}

#[track_caller]
fn rejected(expected: NumericKind, stored_kind: Option<NumericKind>, bits: u64) {
    assert!(
        NumericValue::from_storage(expected, stored_kind, bits).is_none(),
        "{expected:?} with stored {stored_kind:?} must reject {bits:#x}"
    );
}

#[track_caller]
fn assert_integer(value: NumericValue, kind: IntegerKind, bits: u64) {
    assert_eq!(value.structural_key(), (NumericKind::Integer(kind), bits));
    assert_eq!(value.kind(), NumericKind::Integer(kind));
    assert_eq!(value.bits(), bits);
    match value {
        NumericValue::Integer(integer) => {
            assert_eq!(integer, Integer::from_bits(kind, bits).unwrap());
            assert_eq!(integer.bits(), bits);
        }
        other => panic!("expected integer {kind:?}, got {other:?}"),
    }
}

#[track_caller]
fn assert_float(value: NumericValue, kind: NumericKind, bits: u64) -> Float {
    assert_eq!(value.kind(), kind);
    assert_eq!(value.bits(), bits);
    match value {
        NumericValue::Float(float) => {
            assert_eq!(float.kind(), kind);
            match (kind, float) {
                (NumericKind::F32, F32(raw)) => assert_eq!(u64::from(raw), bits),
                (NumericKind::F64, F64(raw)) => assert_eq!(raw, bits),
                _ => panic!("float kind and variant disagree"),
            }
            float
        }
        other => panic!("expected float {kind:?}, got {other:?}"),
    }
}

#[test]
fn storage_value_derives_required_traits() {
    fn traits<T: Clone + Copy + Debug>() {}
    traits::<NumericValue>();
}

#[test]
fn all_kinds_round_trip_logical_boundaries_and_zero_extend() {
    for bits in [0x00, 0x01, 0x7f, 0x80, 0xff] {
        assert_integer(
            stored(NumericKind::Integer(IntegerKind::U8), bits),
            IntegerKind::U8,
            bits,
        );
    }
    for bits in [0, 1, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff] {
        for kind in [IntegerKind::I32, IntegerKind::U32] {
            assert_integer(stored(NumericKind::Integer(kind), bits), kind, bits);
        }
        assert_float(stored(NumericKind::F32, bits), NumericKind::F32, bits);
    }
    for bits in [
        0,
        1,
        0x7fff_ffff_ffff_ffff,
        0x8000_0000_0000_0000,
        0xffff_ffff_ffff_ffff,
    ] {
        for kind in [IntegerKind::I64, IntegerKind::U64] {
            assert_integer(stored(NumericKind::Integer(kind), bits), kind, bits);
        }
        assert_float(stored(NumericKind::F64, bits), NumericKind::F64, bits);
    }
}

#[test]
fn structural_keys_retain_kind_even_for_identical_payloads() {
    for left in ALL_KINDS {
        for right in ALL_KINDS {
            assert_eq!(
                stored(left, 0).structural_key() == stored(right, 0).structural_key(),
                left == right
            );
        }
    }
    assert_eq!(
        stored(NumericKind::Byte, 255).structural_key(),
        stored(NumericKind::Integer(IntegerKind::U8), 255).structural_key()
    );
}

#[test]
fn high_bits_outside_logical_width_are_rejected() {
    let u8_kind = NumericKind::Integer(IntegerKind::U8);
    for bits in [
        0x100,
        0x101,
        0x1ff,
        0x1_0000_0001,
        1_u64 << 32,
        1_u64 << 63,
        u64::MAX,
    ] {
        rejected(u8_kind, Some(u8_kind), bits);
    }
    for kind in [
        NumericKind::Integer(IntegerKind::I32),
        NumericKind::Integer(IntegerKind::U32),
        NumericKind::F32,
    ] {
        for bits in [
            1_u64 << 32,
            (1_u64 << 32) | 1,
            0xffff_ffff_0000_0000,
            1_u64 << 63,
            u64::MAX,
        ] {
            rejected(kind, Some(kind), bits);
        }
    }
    for kind in [
        NumericKind::Integer(IntegerKind::I64),
        NumericKind::Integer(IntegerKind::U64),
        NumericKind::F64,
    ] {
        for bits in [0, 1, 0x7fff_ffff_ffff_ffff, 0x8000_0000_0000_0000, u64::MAX] {
            stored(kind, bits);
        }
    }
}

#[test]
fn identical_payloads_validate_independently_per_kind() {
    for expected in ALL_KINDS {
        for bits in PAYLOADS {
            let result = NumericValue::from_storage(expected, Some(expected), bits);
            if valid_bits(expected, bits) {
                let value = result.unwrap_or_else(|| panic!("{expected:?} must accept {bits:#x}"));
                assert_eq!(value.kind(), expected);
                assert_eq!(value.bits(), bits);
            } else {
                assert!(
                    result.is_none(),
                    "{expected:?} must reject high bits in {bits:#x}"
                );
            }
        }
    }

    let shared = 0x8000_0000_u64;
    let i32_value = stored(NumericKind::Integer(IntegerKind::I32), shared);
    let u32_value = stored(NumericKind::Integer(IntegerKind::U32), shared);
    let f32_value = stored(NumericKind::F32, shared);
    assert_eq!(
        (i32_value.bits(), u32_value.bits(), f32_value.bits()),
        (shared, shared, shared)
    );
    match (i32_value, u32_value, f32_value) {
        (
            NumericValue::Integer(I32(i32_value)),
            NumericValue::Integer(U32(u32_value)),
            NumericValue::Float(F32(f32_value)),
        ) => {
            assert_eq!(i32_value, i32::MIN);
            assert_eq!(u32_value, 1 << 31);
            assert_eq!(f32_value, 0x8000_0000);
        }
        other => panic!("unexpected shared-payload values: {other:?}"),
    }
    rejected(
        NumericKind::Integer(IntegerKind::U8),
        Some(NumericKind::Integer(IntegerKind::U8)),
        shared,
    );

    let small = 0xff_u64;
    assert_integer(
        stored(NumericKind::Integer(IntegerKind::U8), small),
        IntegerKind::U8,
        small,
    );
    assert_integer(
        stored(NumericKind::Integer(IntegerKind::I32), small),
        IntegerKind::I32,
        small,
    );
    assert_float(stored(NumericKind::F32, small), NumericKind::F32, small);
}

#[test]
fn missing_or_mismatched_stored_kind_is_rejected() {
    for expected in ALL_KINDS {
        for bits in [0, 0xff] {
            rejected(expected, None, bits);
            for stored_kind in ALL_KINDS {
                if stored_kind == expected {
                    stored(expected, bits);
                } else {
                    rejected(expected, Some(stored_kind), bits);
                }
            }
        }
    }
    rejected(NumericKind::F32, Some(NumericKind::F64), 0xffff_ffff);
    rejected(NumericKind::F64, Some(NumericKind::F32), 0);
}

#[test]
fn byte_and_u8_share_storage_kind() {
    assert_eq!(NumericKind::Byte, NumericKind::Integer(IntegerKind::U8));
    let value = stored(NumericKind::Byte, 0x80);
    assert_eq!(value.kind(), NumericKind::Byte);
    match value {
        NumericValue::Integer(U8(raw)) => assert_eq!(raw, 0x80),
        other => panic!("expected U8, got {other:?}"),
    }
    let via_u8 = NumericValue::from_storage(
        NumericKind::Integer(IntegerKind::U8),
        Some(NumericKind::Byte),
        0xff,
    )
    .expect("Byte alias reports the u8 kind");
    assert_eq!(via_u8.kind(), NumericKind::Byte);
    assert_eq!(via_u8.bits(), 0xff);
    rejected(
        NumericKind::Byte,
        Some(NumericKind::Integer(IntegerKind::I32)),
        0,
    );
    rejected(NumericKind::Byte, Some(NumericKind::Byte), 0x100);
}

#[test]
fn float_exceptional_bits_are_preserved_distinct_from_normalization() {
    let f32_cases: [(u64, u64); 13] = [
        (0x0000_0000, 0),
        (0x8000_0000, 0),
        (0x0000_0001, 0x0000_0001),
        (0x007f_ffff, 0x007f_ffff),
        (0x0080_0000, 0x0080_0000),
        (0x7f7f_ffff, 0x7f7f_ffff),
        (0x7f80_0000, 0x7f80_0000),
        (0xff80_0000, 0xff80_0000),
        (0x7fc0_0000, 0x7fc0_0000),
        (0x7fc0_0001, 0x7fc0_0000),
        (0xffc0_0001, 0x7fc0_0000),
        (0x7f80_0001, 0x7fc0_0000),
        (0xff80_0001, 0x7fc0_0000),
    ];
    for (bits, normalized) in f32_cases {
        let value = stored(NumericKind::F32, bits);
        let float = assert_float(value, NumericKind::F32, bits);
        assert_eq!(value.structural_key(), (NumericKind::F32, normalized));
        assert_eq!(float.normalized_bits(), normalized);
        assert_eq!(value.bits(), bits);
        let round_trip =
            NumericValue::from_storage(NumericKind::F32, Some(NumericKind::F32), value.bits())
                .expect("stored bits remain valid");
        assert_eq!(round_trip.bits(), bits);
    }
    assert!(Float::F32(0).structural_eq(Float::F32(0x8000_0000)));
    assert_eq!(stored(NumericKind::F32, 0x8000_0000).bits(), 0x8000_0000);
    assert!(Float::F32(0x7fc0_0001).structural_eq(Float::F32(0xffc0_0001)));
    assert_eq!(
        Float::F32(0x7fc0_0001).normalized_bits(),
        Float::F32(0xffc0_0001).normalized_bits()
    );
    assert_ne!(
        stored(NumericKind::F32, 0x7fc0_0001).bits(),
        stored(NumericKind::F32, 0xffc0_0001).bits()
    );

    let f64_cases: [(u64, u64); 14] = [
        (0, 0),
        (1_u64 << 63, 0),
        (1, 1),
        (0x000f_ffff_ffff_ffff, 0x000f_ffff_ffff_ffff),
        (0x0010_0000_0000_0000, 0x0010_0000_0000_0000),
        (0x7fef_ffff_ffff_ffff, 0x7fef_ffff_ffff_ffff),
        (0x7ff0_0000_0000_0000, 0x7ff0_0000_0000_0000),
        (0xfff0_0000_0000_0000, 0xfff0_0000_0000_0000),
        (0x7ff8_0000_0000_0000, 0x7ff8_0000_0000_0000),
        (0x7ff8_0000_0000_0001, 0x7ff8_0000_0000_0000),
        (0xfff8_0000_0000_0001, 0x7ff8_0000_0000_0000),
        (0x7ff0_0000_0000_0001, 0x7ff8_0000_0000_0000),
        (0xfff0_0000_0000_0001, 0x7ff8_0000_0000_0000),
        (u64::MAX, 0x7ff8_0000_0000_0000),
    ];
    for (bits, normalized) in f64_cases {
        let value = stored(NumericKind::F64, bits);
        let float = assert_float(value, NumericKind::F64, bits);
        assert_eq!(value.structural_key(), (NumericKind::F64, normalized));
        assert_eq!(float.normalized_bits(), normalized);
        assert_eq!(value.bits(), bits);
        let round_trip =
            NumericValue::from_storage(NumericKind::F64, Some(NumericKind::F64), value.bits())
                .expect("stored bits remain valid");
        assert_eq!(round_trip.bits(), bits);
    }
    assert!(Float::F64(0).structural_eq(Float::F64(1_u64 << 63)));
    assert_eq!(stored(NumericKind::F64, 1_u64 << 63).bits(), 1_u64 << 63);
    assert!(Float::F64(0x7ff8_0000_0000_0001).structural_eq(Float::F64(0xfff8_0000_0000_0001)));
    assert_eq!(
        Float::F64(0x7ff8_0000_0000_0001).normalized_bits(),
        Float::F64(0xfff8_0000_0000_0001).normalized_bits()
    );
    assert_ne!(
        stored(NumericKind::F64, 0x7ff8_0000_0000_0001).bits(),
        stored(NumericKind::F64, 0xfff8_0000_0000_0001).bits()
    );
    assert_eq!(stored(NumericKind::F64, 1_u64 << 32).bits(), 1_u64 << 32);
}
