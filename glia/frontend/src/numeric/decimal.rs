//! Strict decimal input and canonical decimal output for integer modules.
use super::{Integer, IntegerKind, NumericFailure};
use core::fmt;

impl IntegerKind {
    /// Parse a complete ASCII decimal string. Check syntax before magnitude so
    /// that an overflowing prefix cannot hide a malformed trailing character.
    pub fn parse(self, input: &str) -> Result<Integer, NumericFailure> {
        use NumericFailure::{InvalidInteger, Overflow};
        let (negative, digits) = match input.as_bytes() {
            [b'+', rest @ ..] => (false, rest),
            [b'-', rest @ ..] if self.is_signed() => (true, rest),
            rest => (false, rest),
        };
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return Err(InvalidInteger);
        }
        let magnitude = digits
            .iter()
            .try_fold(0u64, |n, &d| {
                n.checked_mul(10)?.checked_add(u64::from(d - b'0'))
            })
            .ok_or(Overflow)?;
        Integer::from_magnitude(self, negative, magnitude).ok_or(Overflow)
    }
}

// Callers can write to bounded sinks without building a temporary String.
impl fmt::Display for Integer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::U8(x) => x.fmt(out),
            Self::I32(x) => x.fmt(out),
            Self::U32(x) => x.fmt(out),
            Self::I64(x) => x.fmt(out),
            Self::U64(x) => x.fmt(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Integer, IntegerKind::*, NumericFailure::*};

    #[test]
    fn decimal_round_trips_at_the_boundaries() {
        for value in [
            Integer::U8(255),
            Integer::I32(i32::MIN),
            Integer::I32(i32::MAX),
            Integer::U32(u32::MAX),
            Integer::I64(i64::MIN),
            Integer::I64(i64::MAX),
            Integer::U64(u64::MAX),
        ] {
            let text = value.to_string();
            assert_eq!(value.kind().parse(&text), Ok(value));
        }
        assert_eq!(I32.parse("-000"), Ok(Integer::I32(0)));
        assert_eq!(
            U64.parse("+00018446744073709551615"),
            Ok(Integer::U64(u64::MAX))
        );
        assert_eq!(
            I64.parse("-0009223372036854775808"),
            Ok(Integer::I64(i64::MIN))
        );
        for (kind, text) in [
            (U8, "256"),
            (I32, "2147483648"),
            (I32, "-2147483649"),
            (U32, "4294967296"),
            (I64, "-9223372036854775809"),
            (I64, "9223372036854775808"),
            (U64, "18446744073709551616"),
        ] {
            assert_eq!(kind.parse(text), Err(Overflow));
        }
    }

    #[test]
    fn strict_input_rejects_non_decimal_syntax() {
        for kind in [U8, I32, U32, I64, U64] {
            for text in [
                "",
                "+",
                "-",
                "++1",
                "+-1",
                " 1",
                "1\n",
                "0x1",
                "0b1",
                "0o1",
                "1_2",
                "９",
                "٢",
                "1e2",
                "1.0",
                "999999999999999999999x",
                "1\0",
            ] {
                assert_eq!(kind.parse(text), Err(InvalidInteger), "{kind:?} {text:?}");
            }
            assert_eq!(kind.parse("+00012").unwrap().to_string(), "12");
        }
        for kind in [U8, U32, U64] {
            assert_eq!(kind.parse("-0"), Err(InvalidInteger));
            assert_eq!(kind.parse("-1"), Err(InvalidInteger));
        }
    }
}
