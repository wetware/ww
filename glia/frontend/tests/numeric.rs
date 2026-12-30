//! Fixed-width integer and bit-operation primitives in `glia_frontend::numeric`.
//! Every case is deterministic and uses exact expected values.

use glia_frontend::numeric::{
    BitOp, Integer,
    Integer::{I32, I64, U32, U64},
    IntegerKind,
};

#[test]
fn kind_reports_each_integer_variant() {
    assert_eq!(I32(-1).kind(), IntegerKind::I32);
    assert_eq!(U32(u32::MAX).kind(), IntegerKind::U32);
    assert_eq!(I64(-1).kind(), IntegerKind::I64);
    assert_eq!(U64(u64::MAX).kind(), IntegerKind::U64);
}

#[test]
fn bits_zero_extend_to_u64() {
    assert_eq!(I32(-1).bits(), u32::MAX as u64);
    assert_eq!(I32(i32::MIN).bits(), 1_u64 << 31);
    assert_eq!(I32(1).bits(), 1);
    assert_eq!(U32(u32::MAX).bits(), u32::MAX as u64);
    assert_eq!(U32(1 << 31).bits(), 1_u64 << 31);
    assert_eq!(I64(-1).bits(), u64::MAX);
    assert_eq!(I64(-2).bits(), u64::MAX - 1);
    assert_eq!(U64(1 << 63).bits(), 1_u64 << 63);
    assert_eq!(U64(u64::MAX).bits(), u64::MAX);
}

#[test]
fn from_bits_round_trips_and_rejects_high_bits_for_32_bit_kinds() {
    assert_eq!(
        Integer::from_bits(IntegerKind::I32, 1_u64 << 31),
        Some(I32(i32::MIN))
    );
    assert_eq!(
        Integer::from_bits(IntegerKind::I32, u32::MAX as u64),
        Some(I32(-1))
    );
    assert_eq!(
        Integer::from_bits(IntegerKind::U32, u32::MAX as u64),
        Some(U32(u32::MAX))
    );
    assert_eq!(Integer::from_bits(IntegerKind::U32, 1_u64 << 32), None);
    assert_eq!(Integer::from_bits(IntegerKind::I32, 1_u64 << 32), None);
    assert_eq!(Integer::from_bits(IntegerKind::U32, u64::MAX), None);
    assert_eq!(
        Integer::from_bits(IntegerKind::I64, u64::MAX),
        Some(I64(-1))
    );
    assert_eq!(
        Integer::from_bits(IntegerKind::I64, 1_u64 << 63),
        Some(I64(i64::MIN))
    );
    assert_eq!(
        Integer::from_bits(IntegerKind::U64, 1_u64 << 63),
        Some(U64(1 << 63))
    );
    for value in [
        I32(-1),
        I32(i32::MIN),
        U32(u32::MAX),
        U32(1 << 31),
        I64(-1),
        I64(i64::MIN),
        U64(u64::MAX),
        U64(1 << 63),
    ] {
        assert_eq!(Integer::from_bits(value.kind(), value.bits()), Some(value));
    }
}

#[test]
fn convert_checks_the_mathematical_range() {
    assert_eq!(I32(7).convert(IntegerKind::I32), Some(I32(7)));
    assert_eq!(U64(u64::MAX).convert(IntegerKind::U64), Some(U64(u64::MAX)));
    assert_eq!(I32(-1).convert(IntegerKind::I64), Some(I64(-1)));
    assert_eq!(
        I32(i32::MIN).convert(IntegerKind::I64),
        Some(I64(i32::MIN as i64))
    );
    assert_eq!(I32(-1).convert(IntegerKind::U32), None);
    assert_eq!(I32(-1).convert(IntegerKind::U64), None);
    assert_eq!(I64(-1).convert(IntegerKind::U64), None);
    assert_eq!(I64(i64::MIN).convert(IntegerKind::U64), None);
    assert_eq!(
        U64(u32::MAX as u64).convert(IntegerKind::U32),
        Some(U32(u32::MAX))
    );
    assert_eq!(U64(u32::MAX as u64 + 1).convert(IntegerKind::U32), None);
    assert_eq!(U64(1_u64 << 32).convert(IntegerKind::I32), None);
    assert_eq!(
        I32(i32::MAX).convert(IntegerKind::U32),
        Some(U32(i32::MAX as u32))
    );
    assert_eq!(U32(u32::MAX).convert(IntegerKind::I32), None);
    assert_eq!(U64(1_u64 << 63).convert(IntegerKind::I64), None);
    assert_eq!(
        U64(i64::MAX as u64).convert(IntegerKind::I64),
        Some(I64(i64::MAX))
    );
    assert_eq!(U64(u64::MAX).convert(IntegerKind::I64), None);
    assert_eq!(I64(i64::MIN).convert(IntegerKind::I32), None);
    assert_eq!(
        I64(i32::MIN as i64).convert(IntegerKind::I32),
        Some(I32(i32::MIN))
    );
    assert_eq!(U32(0).convert(IntegerKind::I32), Some(I32(0)));
    assert_eq!(I64(0).convert(IntegerKind::U64), Some(U64(0)));
}

#[test]
fn bit_op_names_are_the_selected_library_names() {
    assert_eq!(BitOp::And.name(), "bit_and");
    assert_eq!(BitOp::Or.name(), "bit_or");
    assert_eq!(BitOp::Xor.name(), "bit_xor");
    assert_eq!(BitOp::Shl.name(), "shl");
    assert_eq!(BitOp::Shr.name(), "shr");
    assert_eq!(BitOp::Popcount.name(), "popcount");
}

#[test]
fn logical_ops_reject_wrong_arity_and_mixed_kinds() {
    assert_eq!(BitOp::And.eval(I32(1), None), None);
    assert_eq!(BitOp::Or.eval(U32(1), None), None);
    assert_eq!(BitOp::Xor.eval(I64(1), None), None);
    // Mixed kinds fail even when the bit patterns match.
    assert_eq!(BitOp::And.eval(I32(1), Some(U32(1))), None);
    assert_eq!(BitOp::And.eval(I64(-1), Some(U64(u64::MAX))), None);
    assert_eq!(BitOp::Or.eval(U32(1), Some(I64(1))), None);
    assert_eq!(BitOp::Xor.eval(I32(1), Some(I64(1))), None);
}

#[test]
fn logical_ops_cover_all_ones_bit_31_and_the_64_bit_high_bit() {
    assert_eq!(BitOp::And.eval(I32(-1), Some(I32(-1))), Some(I32(-1)));
    assert_eq!(BitOp::Or.eval(I32(-1), Some(I32(0))), Some(I32(-1)));
    assert_eq!(BitOp::Xor.eval(I32(-1), Some(I32(-1))), Some(I32(0)));
    assert_eq!(
        BitOp::And.eval(I32(i32::MIN), Some(I32(-1))),
        Some(I32(i32::MIN))
    );
    assert_eq!(
        BitOp::Xor.eval(I32(i32::MIN), Some(I32(i32::MIN))),
        Some(I32(0))
    );
    assert_eq!(
        BitOp::And.eval(U64(u64::MAX), Some(U64(1 << 63))),
        Some(U64(1 << 63))
    );
    assert_eq!(
        BitOp::Or.eval(U64(1 << 63), Some(U64(1 << 62))),
        Some(U64((1 << 63) | (1 << 62)))
    );
    assert_eq!(
        BitOp::Xor.eval(U64(u64::MAX), Some(U64(1 << 63))),
        Some(U64((1 << 63) - 1))
    );
    assert_eq!(
        BitOp::And.eval(I32(0b1100), Some(I32(0b1010))),
        Some(I32(0b1000))
    );
    assert_eq!(
        BitOp::Or.eval(U32(0b1100), Some(U32(0b1010))),
        Some(U32(0b1110))
    );
    assert_eq!(
        BitOp::Xor.eval(I64(0b1100), Some(I64(0b1010))),
        Some(I64(0b0110))
    );
}

#[test]
fn shifts_take_the_i32_count_first_and_mask_by_width() {
    // The count comes first and the data last. Counts 0, 1 and 30 pass through.
    assert_eq!(BitOp::Shl.eval(I32(0), Some(I32(1))), Some(I32(1)));
    assert_eq!(BitOp::Shl.eval(I32(1), Some(I32(1))), Some(I32(2)));
    assert_eq!(BitOp::Shl.eval(I32(30), Some(I32(1))), Some(I32(1 << 30)));
    assert_eq!(BitOp::Shl.eval(I32(31), Some(I32(1))), Some(I32(i32::MIN)));
    assert_eq!(BitOp::Shl.eval(I32(32), Some(I32(1))), Some(I32(1)));
    assert_eq!(BitOp::Shl.eval(I32(-1), Some(I32(1))), Some(I32(i32::MIN)));
    assert_eq!(BitOp::Shl.eval(I32(31), Some(U64(1))), Some(U64(1 << 31)));
    assert_eq!(BitOp::Shl.eval(I32(63), Some(U64(1))), Some(U64(1 << 63)));
    assert_eq!(BitOp::Shl.eval(I32(64), Some(U64(1))), Some(U64(1)));
    assert_eq!(BitOp::Shl.eval(I32(-1), Some(U64(1))), Some(U64(1 << 63)));
    assert_eq!(BitOp::Shr.eval(I32(32), Some(U32(1))), Some(U32(1)));
    assert_eq!(BitOp::Shr.eval(I32(-1), Some(U64(1 << 63))), Some(U64(1)));
}

#[test]
fn shifts_are_logical_and_zero_fill_in_both_directions() {
    assert_eq!(BitOp::Shr.eval(I32(1), Some(I32(-1))), Some(I32(i32::MAX)));
    assert_eq!(BitOp::Shr.eval(I32(1), Some(I64(-1))), Some(I64(i64::MAX)));
    assert_eq!(BitOp::Shr.eval(I32(31), Some(I32(i32::MIN))), Some(I32(1)));
    assert_eq!(BitOp::Shl.eval(I32(31), Some(I32(-1))), Some(I32(i32::MIN)));
    assert_eq!(BitOp::Shl.eval(I32(63), Some(I64(-1))), Some(I64(i64::MIN)));
}

#[test]
fn shifts_reject_missing_data_and_non_i32_counts() {
    assert_eq!(BitOp::Shl.eval(I32(1), None), None);
    assert_eq!(BitOp::Shr.eval(I32(1), None), None);
    assert_eq!(BitOp::Shl.eval(U32(1), Some(I32(1))), None);
    assert_eq!(BitOp::Shr.eval(U32(31), Some(I32(1))), None);
    assert_eq!(BitOp::Shl.eval(I64(1), Some(U64(1))), None);
    assert_eq!(BitOp::Shl.eval(I32(1), Some(I32(3))), Some(I32(6)));
    assert_eq!(BitOp::Shl.eval(I32(1), Some(U32(3))), Some(U32(6)));
    assert_eq!(BitOp::Shl.eval(I32(1), Some(I64(3))), Some(I64(6)));
    assert_eq!(BitOp::Shl.eval(I32(1), Some(U64(3))), Some(U64(6)));
}

#[test]
fn popcount_returns_i32_for_every_width() {
    assert_eq!(BitOp::Popcount.eval(I32(0b1011), None), Some(I32(3)));
    assert_eq!(BitOp::Popcount.eval(I32(-1), None), Some(I32(32)));
    assert_eq!(BitOp::Popcount.eval(I32(i32::MIN), None), Some(I32(1)));
    assert_eq!(BitOp::Popcount.eval(U32(1 << 31), None), Some(I32(1)));
    assert_eq!(BitOp::Popcount.eval(U32(u32::MAX), None), Some(I32(32)));
    assert_eq!(BitOp::Popcount.eval(I64(-1), None), Some(I32(64)));
    assert_eq!(BitOp::Popcount.eval(U64(1 << 63), None), Some(I32(1)));
    assert_eq!(BitOp::Popcount.eval(U64(u64::MAX), None), Some(I32(64)));
    assert_eq!(BitOp::Popcount.eval(I32(1), Some(I32(1))), None);
}

#[test]
fn rank_below_bit_31_excludes_the_sign_bit() {
    let high = BitOp::Shl.eval(I32(31), Some(I32(1))).unwrap();
    assert_eq!(high, I32(i32::MIN));
    let bitmap = I32(i32::MIN | 0x4001_0003);
    let below = BitOp::And.eval(bitmap, Some(I32(i32::MAX))).unwrap();
    assert_eq!(BitOp::Popcount.eval(below, None), Some(I32(4)));
    assert_eq!(BitOp::Popcount.eval(I32(0), None), Some(I32(0)));
}

#[test]
fn byte_is_u8_and_shifts_use_eight_count_residues() {
    use glia_frontend::numeric::{ArithmeticError, ArithmeticOp, NumericKind, OverflowMode};
    use Integer::U8;
    let kind = IntegerKind::U8;
    assert_eq!(NumericKind::Byte, NumericKind::Integer(kind));
    assert_eq!(Integer::from_bits(kind, 256), None);
    assert_eq!(Integer::from_magnitude(kind, true, 0), None);
    assert_eq!(I32(-1).convert(kind), None);
    assert_eq!(I32(256).convert(kind), None);
    for b in 0..=u8::MAX {
        let v = U8(b);
        assert_eq!(v.kind(), kind);
        assert_eq!(v.bits(), u64::from(b));
        assert_eq!(Integer::from_bits(kind, v.bits()), Some(v));
        assert_eq!(v.convert(IntegerKind::I32), Some(I32(i32::from(b))));
        assert_eq!(I32(i32::from(b)).convert(kind), Some(v));
        assert_eq!(
            BitOp::Popcount.eval(v, None),
            Some(I32(b.count_ones() as i32))
        );
        for n in [-1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 31, 32] {
            assert_eq!(
                BitOp::Shl.eval(I32(n), Some(v)),
                Some(U8(b.wrapping_shl(n as u32)))
            );
            assert_eq!(
                BitOp::Shr.eval(I32(n), Some(v)),
                Some(U8(b.wrapping_shr(n as u32)))
            );
        }
    }
    for (op, a, b, wrap) in [
        (ArithmeticOp::Add, 255, 1, 0),
        (ArithmeticOp::Sub, 0, 1, 255),
        (ArithmeticOp::Mul, 128, 2, 0),
    ] {
        assert_eq!(
            op.eval(OverflowMode::Wrap, U8(a), Some(U8(b))),
            Ok(U8(wrap))
        );
        assert_eq!(
            op.eval(OverflowMode::Checked, U8(a), Some(U8(b))),
            Err(ArithmeticError::Overflow)
        );
    }
}
