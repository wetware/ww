use glia_frontend::{
    analysis::{analyze_with_planning, Failure},
    numeric::IntegerKind,
    types::Planning,
};

fn check(body: &str) -> Option<Failure> {
    let source = format!("type word {{ Word u32 }} type wide {{ Wide i64 }} type count {{ Count u64 }} {body} let main () = ()");
    let run = |plan| analyze_with_planning(&source, 42, &mut 4_000_000, plan).err();
    let result = run(Planning::Guarded);
    assert_eq!(result, run(Planning::Full), "{body}");
    result
}

#[test]
fn infer_in_both_directions_before_defaulting() {
    for source in [
        "let x = Wide (-9223372036854775808)",
        "let x = Count 18446744073709551615",
        "let x = Word 4294967295",
        "let id x = x let x = Word (id 4294967295)",
        "let x = let Word a = Word 1 in 4294967295 + a",
        "let x = let Count a = Count 1 in 18446744073709551615 < a",
        "let x = let Count a = Count 1 in [18446744073709551615,a]",
        "let x = let Count a = Count 1 in 18446744073709551615 == a",
        "let x = let Word a = Word 1 in 4294967295 + (let b = 1 in a)",
        "let rec f a = if a then f false else Word (4294967295 + 1)",
        "type chain<'a> { End Next ('a,chain<'a>) } let x = let Word a = Word 1 in Next (4294967295, Next (a,End))",
    ] {
        assert_eq!(check(source), None, "{source}");
    }
}

#[test]
fn binding_boundaries_close_numeric_constraints() {
    for source in [
        "let one = 1 let x = Word one",
        "let x = let (a,b) = (1,2) in Word a",
        "let twice x = x + x let x = let Word a = Word 1 in twice a",
        "let x = let Word a = Word 1 in let Count b = Count 1 in a + b",
    ] {
        assert!(
            matches!(check(source), Some(Failure::Mismatch { .. })),
            "{source}"
        );
    }
}

#[test]
fn check_the_literal_before_folding() {
    use IntegerKind::*;
    for (body, literal, expected) in [
        ("2147483648 - 1", "2147483648", I32),
        ("Wide (-(9223372036854775808))", "9223372036854775808", I64),
        ("Wide (-9223372036854775809)", "-9223372036854775809", I64),
        ("Word 4294967296", "4294967296", U32),
        ("Word (-0)", "-0", U32),
        ("Count (-1)", "-1", U64),
        ("Count 18446744073709551616", "18446744073709551616", U64),
    ] {
        let source = format!("type word {{ Word u32 }} type wide {{ Wide i64 }} type count {{ Count u64 }} let n = {body} let main () = ()");
        for planning in [Planning::Guarded, Planning::Full] {
            let error = analyze_with_planning(&source, 42, &mut 4_000_000, planning)
                .err()
                .unwrap();
            let Failure::IntegerRange { site, kind } = error else {
                panic!("{body}: {error:?}")
            };
            assert_eq!(site.source, 42);
            assert_eq!(&source[site.span], literal);
            assert_eq!(kind, expected);
        }
    }
}

#[test]
fn u8_is_contextual_but_typed_values_never_change_width() {
    for body in [
        "type v { V u8 } let x = V 255",
        "type v { V byte } let x = V (255 + 1)",
        "type v { V (byte,u8) } let x = V (0,255)",
    ] {
        assert_eq!(check(body), None, "{body}");
    }
    assert!(matches!(
        check("type v { V byte } let x = V 256"),
        Some(Failure::IntegerRange {
            kind: IntegerKind::U8,
            ..
        })
    ));
    assert!(matches!(
        check("type v { V u8 } let x = V (-(1))"),
        Some(Failure::UnsignedNegation {
            kind: IntegerKind::U8,
            ..
        })
    ));
    assert!(matches!(
        check("type v { V byte } let x = let V a = V 1 in Word a"),
        Some(Failure::Mismatch { .. })
    ));
}

#[test]
fn u32_bits_require_i32_counts_and_return_i32_population() {
    use glia_frontend::{
        analysis::{analyze_with_ordinary, OrdinaryDeclaration, OrdinaryKind, Retention},
        numeric::BitOp,
        types::Origin,
    };
    let entries = [
        BitOp::And,
        BitOp::Or,
        BitOp::Xor,
        BitOp::Shl,
        BitOp::Shr,
        BitOp::Popcount,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, op)| OrdinaryDeclaration {
        kind: OrdinaryKind::U32Bit(op),
        origin: Origin {
            source: 2,
            span: i..i + 1,
        },
    })
    .collect::<Vec<_>>();
    for planner in [Planning::Full, Planning::Guarded] {
        let run = |expr: &str| {
            let src=format!("type word {{ Word u32 }} let main () !pure = let Word x = Word 4294967295 in let _ = {expr} in ()");
            analyze_with_ordinary(
                &src,
                1,
                None,
                &entries,
                &mut 1_000_000,
                planner,
                Retention::Conservative,
            )
            .err()
        };
        assert_eq!(run("U32::shr (U32::popcount x) (U32::bit_or (U32::bit_and x 1) (U32::bit_xor x (U32::shl 31 1)))"),None);
        for expr in [
            "U32::shl x 1",
            "U32::bit_and (U32::popcount x) x",
            "U32::shr 31 (U32::popcount 0)",
        ] {
            assert!(
                matches!(run(expr), Some(Failure::Mismatch { .. })),
                "{expr}"
            );
        }
    }
}

#[test]
fn byte_conversion_infers_a_literal_but_preserves_the_bootstrap_option() {
    use glia_frontend::analysis::{
        analyze_with_ordinary, OrdinaryDeclaration, OrdinaryKind, Retention,
    };
    use glia_frontend::types::Origin;
    let entries = [OrdinaryKind::ByteToI32, OrdinaryKind::ByteOfI32]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| OrdinaryDeclaration {
            kind,
            origin: Origin {
                source: 2,
                span: i..i + 1,
            },
        })
        .collect::<Vec<_>>();
    for planner in [Planning::Full, Planning::Guarded] {
        let run = |expr: &str| {
            let src = format!("let main () !pure = let _ = {expr} in ()");
            analyze_with_ordinary(
                &src,
                1,
                None,
                &entries,
                &mut 1_000_000,
                planner,
                Retention::Conservative,
            )
            .err()
        };
        assert_eq!(run("Byte::to_i32 255"), None);
        assert_eq!(run("Byte::of_i32 256"), None);
        assert!(matches!(
            run("Byte::to_i32 256"),
            Some(Failure::IntegerRange {
                kind: IntegerKind::U8,
                ..
            })
        ));
        assert!(matches!(
            run("Byte::to_i32 (Byte::of_i32 0)"),
            Some(Failure::Mismatch { .. })
        ));
    }
}
