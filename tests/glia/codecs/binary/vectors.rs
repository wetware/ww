//! Emit reproducible strict codec vectors for independent replay.
//!
//! Values use their unsigned bit patterns, including signed integers and IEEE
//! floats. Boundaries are explicit and randomized values use a fixed
//! SplitMix64 seed, so regeneration is deterministic.
use std::collections::BTreeSet;
use unsigned_varint::{decode, encode};

#[derive(Debug, PartialEq, Clone, Copy)]
enum Failure {
    UnexpectedEnd,
    Overflow,
    NonCanonical,
}

fn strict(input: &[u8], width: u32) -> Result<(u64, &[u8]), Failure> {
    let (n, rest) = match width {
        32 => decode::u32(input).map(|(n, rest)| (u64::from(n), rest)),
        64 => decode::u64(input),
        _ => unreachable!(),
    }
    .map_err(|error| match error {
        decode::Error::Insufficient => Failure::UnexpectedEnd,
        decode::Error::Overflow => Failure::Overflow,
        decode::Error::NotMinimal => Failure::NonCanonical,
        _ => panic!("unexpected decoder error: {error}"),
    })?;
    // unsigned-varint 0.8.0 discards excess bits in the last payload.
    // Check the consumed group, never the first byte of the remainder.
    let used = input.len() - rest.len();
    if used == width.div_ceil(7) as usize && input[used - 1] >= 1 << (width % 7) {
        return Err(Failure::Overflow);
    }
    Ok((n, rest))
}

fn emit(codec: &str, ty: &str, result: &str, wire: &[u8]) {
    let hex = if wire.is_empty() {
        "-".to_owned()
    } else {
        wire.iter().map(|b| format!("{b:02x}")).collect()
    };
    println!("{codec}\t{ty}\t{result}\t{hex}");
}

fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn varint(width: u32, n: u64) {
    let mut buffer = encode::u64_buffer();
    let wire = encode::u64(n, &mut buffer);
    if width == 32 {
        assert_eq!(wire, encode::u32(n as u32, &mut encode::u32_buffer()));
    }
    let input = [wire, &[0xff, 0x00]].concat();
    let (unsigned, rest) = strict(&input, width).unwrap();
    assert_eq!((unsigned, rest), (n, &[0xff, 0x00][..]));
    for len in 0..wire.len() {
        assert_eq!(strict(&wire[..len], width), Err(Failure::UnexpectedEnd));
    }
    let signed = (unsigned >> 1) as i64 ^ -((unsigned & 1) as i64);
    assert_eq!(((signed << 1) ^ (signed >> 63)) as u64, n);
    let bits = signed as u64 & (u64::MAX >> (64 - width));
    emit("Varint", &format!("u{width}"), &format!("{n:x}"), wire);
    emit("Varint", &format!("i{width}"), &format!("{bits:x}"), wire);
}

fn malformed(width: u32, wire: &[u8], failure: Failure) {
    assert_eq!(strict(wire, width), Err(failure), "{wire:x?}");
    for ty in ["u", "i"] {
        emit(
            "Varint",
            &format!("{ty}{width}"),
            &format!("{failure:?}"),
            wire,
        );
    }
}

fn varints(state: &mut u64) {
    for width in [32_u32, 64] {
        let groups = width.div_ceil(7) as usize;
        let max = u64::MAX >> (64 - width);
        let mut values = BTreeSet::new();
        for n in [0, 1, 2, 3, 127, 128, 300, max - 1, max] {
            values.insert(n);
        }
        for len in 0..groups {
            if len > 0 {
                let boundary = 1 << (7 * len);
                for n in boundary - 2..=boundary + 2 {
                    values.insert(n & max);
                }
                let mut padded = vec![0xff; len];
                padded.push(0);
                malformed(width, &padded, Failure::NonCanonical);
            }
        }
        while values.len() < 80 {
            values.insert(next(state) & max);
        }
        for n in values {
            varint(width, n);
        }
        for len in 0..groups {
            malformed(width, &vec![0x80; len], Failure::UnexpectedEnd);
        }
        // Exercise every possible last byte, including terminal overflow
        // and a continuation that cannot fit even if another byte follows.
        for last in 0..=255 {
            let mut wire = vec![0x80; groups - 1];
            wire.push(last);
            match last {
                0 => malformed(width, &wire, Failure::NonCanonical),
                b if b < 1 << (width % 7) => {
                    varint(width, u64::from(b) << (7 * (groups - 1)))
                }
                _ => malformed(width, &wire, Failure::Overflow),
            }
        }
        let mut too_long = vec![0x80; groups];
        too_long.push(0);
        malformed(width, &too_long, Failure::Overflow);
    }
}

fn fixed(label: &str, bytes: usize, bits: u64) {
    let be = bits.to_be_bytes();
    let le = bits.to_le_bytes();
    let result = format!("{bits:x}");
    emit("BigEndian", label, &result, &be[8 - bytes..]);
    emit("LittleEndian", label, &result, &le[..bytes]);
}

fn fixed_family(
    label: &str,
    bytes: usize,
    mask: u64,
    boundaries: &[u64],
    random: usize,
    state: &mut u64,
) {
    let mut values: BTreeSet<u64> = boundaries.iter().map(|bits| bits & mask).collect();
    while values.len() < boundaries.len() + random {
        values.insert(next(state) & mask);
    }
    for bits in values {
        fixed(label, bytes, bits);
    }
}

fn fixed_values(state: &mut u64) {
    fixed_family(
        "u8",
        1,
        0xff,
        &[0, 1, 0x7f, 0x80, 0xfe, 0xff],
        16,
        state,
    );
    let words32 = [
        0,
        1,
        0x7f,
        0x80,
        0x7fff,
        0x8000,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_fffe,
        0xffff_ffff,
    ];
    for label in ["u32", "i32"] {
        fixed_family(label, 4, 0xffff_ffff, &words32, 32, state);
    }
    let words64 = [
        0,
        1,
        0x7f,
        0x80,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_ffff,
        0x1_0000_0000,
        0x7fff_ffff_ffff_ffff,
        0x8000_0000_0000_0000,
        0xffff_ffff_ffff_fffe,
        0xffff_ffff_ffff_ffff,
    ];
    for label in ["u64", "i64"] {
        fixed_family(label, 8, u64::MAX, &words64, 32, state);
    }
    let floats32 = [
        0x0000_0000,
        0x8000_0000,
        0x0000_0001,
        0x007f_ffff,
        0x0080_0000,
        0x3f80_0000,
        0x7f7f_ffff,
        0x7f80_0000,
        0xff80_0000,
        0x7fc0_0000,
        0x7fc0_1234,
        0xffc0_1234,
        0x7f80_0001,
    ];
    fixed_family("f32", 4, 0xffff_ffff, &floats32, 32, state);
    let floats64 = [
        0,
        0x8000_0000_0000_0000,
        0x0000_0000_0000_0001,
        0x000f_ffff_ffff_ffff,
        0x0010_0000_0000_0000,
        0x3ff0_0000_0000_0000,
        0x7fef_ffff_ffff_ffff,
        0x7ff0_0000_0000_0000,
        0xfff0_0000_0000_0000,
        0x7ff8_0000_0000_0000,
        0x7ff8_0000_0000_1234,
        0xfff8_0000_0000_1234,
        0x7ff0_0000_0000_0001,
    ];
    fixed_family("f64", 8, u64::MAX, &floats64, 32, state);
}

fn main() {
    let mut state = 0x0123_4567_89ab_cdef;
    varints(&mut state);
    fixed_values(&mut state);
}
