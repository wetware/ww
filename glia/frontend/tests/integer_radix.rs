//! Integer literal bases and digit separators.
//!
//! Decimal, hexadecimal (`0x`), binary (`0b`) and octal (`0o`) literals share
//! underscore placement and range rules. Standalone parsing keeps the signed
//! `i32` boundary; the checker-facing entry point keeps exact magnitudes.

use glia_frontend::{
    lexical_observation, parse_file, parse_phrase, parse_phrase_for_check_with_status,
    parse_phrase_with_status, DiagnosticKind, Expr, Expression, LexicalClass, ParsedPhrase, Phrase,
    Span, TOKEN_BUDGET,
};

fn root_expression(parsed: &ParsedPhrase) -> Expr<'_> {
    match parsed.root() {
        Phrase::Expression(expr) => expr,
        _ => panic!("expected an expression phrase"),
    }
}

fn contextual(source: &str) -> ParsedPhrase {
    parse_phrase_for_check_with_status(source).unwrap()
}

fn assert_standalone_integer(source: &str, value: i32) {
    let parsed = parse_phrase(source).unwrap();
    let expr = root_expression(&parsed);
    assert_eq!(expr.span(), 0..source.len(), "{source}");
    assert!(
        matches!(expr.kind(), Expression::Integer(n) if n == value),
        "{source}"
    );
}

fn assert_integer(source: &str, value: i32) {
    assert_standalone_integer(source, value);
    let parsed = contextual(source);
    let expr = root_expression(&parsed);
    assert_eq!(expr.span(), 0..source.len(), "{source}");
    assert!(
        matches!(expr.kind(), Expression::Integer(n) if n == value),
        "{source}"
    );
}

fn assert_magnitude(source: &str, negative: bool, magnitude: Option<u64>) {
    let parsed = contextual(source);
    let expr = root_expression(&parsed);
    assert_eq!(expr.span(), 0..source.len(), "{source}");
    assert!(
        matches!(
            expr.kind(),
            Expression::Magnitude {
                negative: n,
                magnitude: m,
            } if n == negative && m == magnitude
        ),
        "{source}"
    );
}

fn assert_syntax_error(source: &str, span: Span, expected: &str) {
    let failure = parse_phrase_with_status(source).unwrap_err();
    assert!(!failure.unexpected_eof, "{source}");
    assert_eq!(failure.diagnostic.kind, DiagnosticKind::Syntax, "{source}");
    assert_eq!(failure.diagnostic.span, span, "{source}");
    assert_eq!(failure.diagnostic.expected, expected, "{source}");
    assert_eq!(
        failure.diagnostic.found.as_deref(),
        Some(&source[span.clone()]),
        "{source}"
    );
    let diagnostic = failure.diagnostic;
    assert_eq!(parse_phrase(source).unwrap_err(), diagnostic, "{source}");
    assert_eq!(
        parse_phrase_for_check_with_status(source)
            .unwrap_err()
            .diagnostic,
        diagnostic,
        "{source}"
    );
}

fn assert_literal_out_of_range(source: &str, span: Span) {
    let failure = parse_phrase_with_status(source).unwrap_err();
    assert!(!failure.unexpected_eof, "{source}");
    assert_eq!(
        failure.diagnostic.kind,
        DiagnosticKind::LiteralOutOfRange,
        "{source}"
    );
    assert_eq!(failure.diagnostic.span, span, "{source}");
    assert_eq!(
        failure.diagnostic.expected, "an i32 literal in -2147483648..=2147483647",
        "{source}"
    );
    assert_eq!(
        parse_phrase(source).unwrap_err(),
        failure.diagnostic,
        "{source}"
    );
}

#[test]
fn bases_and_separators_produce_exact_values() {
    for (source, value) in [
        // Decimal leading zeroes stay decimal, never octal.
        ("0", 0),
        ("00", 0),
        ("000_000", 0),
        ("0_7", 7),
        ("00_12", 12),
        ("0123", 123),
        ("0777", 777),
        ("08", 8),
        ("09", 9),
        ("1_000_000", 1_000_000),
        // Hexadecimal digits accept either case.
        ("0x0", 0),
        ("0x00_ff", 255),
        ("0xff", 255),
        ("0xFF", 255),
        ("0xde_ad", 0xdead),
        ("0x7fff_ffff", i32::MAX),
        ("0x0000_0001", 1),
        // Binary literals allow leading zeroes and separators.
        ("0b0", 0),
        ("0b0_1", 1),
        ("0b0101", 5),
        ("0b1111_0000", 240),
        ("0b0111_1111", 127),
        // Octal literals allow leading zeroes and separators.
        ("0o0", 0),
        ("0o20", 16),
        ("0o1_0", 8),
        ("0o0777", 511),
        ("0o7_7", 63),
        ("0o17777777777", i32::MAX),
    ] {
        assert_integer(source, value);
    }
}

#[test]
fn leading_zeroes_do_not_switch_decimal_to_octal() {
    let parsed = parse_phrase("0777").unwrap();
    let expr = root_expression(&parsed);
    assert!(matches!(expr.kind(), Expression::Integer(777)));
    let parsed = parse_phrase("0o777").unwrap();
    let expr = root_expression(&parsed);
    assert!(matches!(expr.kind(), Expression::Integer(511)));
}

#[test]
fn standalone_bases_enforce_signed_i32_constraints() {
    let binary_max = format!("0b{:031b}", i32::MAX);
    let binary_min = format!("-0b{:032b}", 1u64 << 31);
    assert_integer(&binary_max, i32::MAX);
    assert_integer(&binary_min, i32::MIN);
    assert_integer("-0x8000_0000", i32::MIN);
    assert_integer("-0o20000000000", i32::MIN);
    assert_integer("-0b1000_0000_0000_0000_0000_0000_0000_0000", i32::MIN);
    assert_standalone_integer("-0x0", 0);
    assert_standalone_integer("-0b0000", 0);
    assert_standalone_integer("-0o0", 0);

    for source in [
        "0x8000_0000",
        "-0x8000_0001",
        "0o20000000000",
        "-0o20000000001",
        "0b1000_0000_0000_0000_0000_0000_0000_0000",
        "0xffff_ffff",
    ] {
        assert_literal_out_of_range(source, 0..source.len());
    }

    let source = "let x = 0x8000_0000";
    let error = parse_file(source).unwrap_err();
    assert_eq!(error.kind, DiagnosticKind::LiteralOutOfRange);
    assert_eq!(error.span, 8..source.len());
}

#[test]
fn contextual_radix_literals_retain_exact_magnitude() {
    for (source, negative, magnitude) in [
        ("0x8000_0000", false, Some(2147483648)),
        ("0xffff_ffff", false, Some(0xffff_ffff)),
        ("-0xffff_ffff", true, Some(0xffff_ffff)),
        ("0o20000000000", false, Some(2147483648)),
        (
            "0b1000_0000_0000_0000_0000_0000_0000_0000",
            false,
            Some(2147483648),
        ),
        ("0xffff_ffff_ffff_ffff", false, Some(u64::MAX)),
        ("-0xffff_ffff_ffff_ffff", true, Some(u64::MAX)),
        ("0x1_0000_0000_0000_0000", false, None),
        ("-0x1_0000_0000_0000_0000", true, None),
        ("18_446_744_073_709_551_615", false, Some(u64::MAX)),
        ("18_446_744_073_709_551_616", false, None),
    ] {
        assert_magnitude(source, negative, magnitude);
    }

    let binary_max = format!("0b{}", "1".repeat(64));
    let binary_over = format!("0b{}", "1".repeat(65));
    assert_magnitude(&binary_max, false, Some(u64::MAX));
    assert_magnitude(&binary_over, false, None);
    assert_magnitude(&format!("0o{:o}", u64::MAX), false, Some(u64::MAX));
    assert_magnitude(&format!("0o1{:o}", u64::MAX), false, None);

    for source in ["-0x0", "-0x00", "-0b0", "-0o0", "-0_0"] {
        assert_magnitude(source, true, Some(0));
    }
}

#[test]
fn invalid_digits_report_exact_positions() {
    for (source, span, expected) in [
        ("0b2", 2..3, "a binary digit"),
        ("0b102", 4..5, "a binary digit"),
        ("0b1_2", 4..5, "a binary digit"),
        ("0o8", 2..3, "an octal digit"),
        ("0o78", 3..4, "an octal digit"),
        ("0xG", 2..3, "a hexadecimal digit"),
        ("0x1g", 3..4, "a hexadecimal digit"),
        ("0x1_g", 4..5, "a hexadecimal digit"),
        ("123abc", 3..4, "a decimal digit"),
        ("1u32", 1..2, "a decimal digit"),
        ("0xffu8", 4..5, "a hexadecimal digit"),
        ("1e3", 1..2, "a decimal digit"),
        ("0X10", 1..2, "a decimal digit"),
        ("0B10", 1..2, "a decimal digit"),
        ("0O10", 1..2, "a decimal digit"),
        ("00x10", 2..3, "a decimal digit"),
        ("0_x1", 2..3, "a decimal digit"),
        ("1_u", 2..3, "a decimal digit"),
    ] {
        assert_syntax_error(source, span, expected);
    }
}

#[test]
fn malformed_prefixes_report_exact_positions() {
    for (source, span, expected) in [
        ("0x", 0..2, "a hexadecimal digit after `0x`"),
        ("0b", 0..2, "a binary digit after `0b`"),
        ("0o", 0..2, "an octal digit after `0o`"),
        ("0x 1", 0..2, "a hexadecimal digit after `0x`"),
        ("0x_1", 2..3, "a hexadecimal digit after `0x`"),
        ("0b__1", 2..4, "a binary digit after `0b`"),
        ("0o_", 2..3, "an octal digit after `0o`"),
    ] {
        assert_syntax_error(source, span, expected);
    }
}

#[test]
fn underscores_must_sit_strictly_between_digits() {
    for (source, span, expected) in [
        ("1_", 1..2, "`_` between digits"),
        ("1__2", 1..3, "`_` between digits"),
        ("1_2_", 3..4, "`_` between digits"),
        ("0x1_", 3..4, "`_` between digits"),
        ("0x1__2", 3..5, "`_` between digits"),
        ("0b1_", 3..4, "`_` between digits"),
        ("0o7_", 3..4, "`_` between digits"),
    ] {
        assert_syntax_error(source, span, expected);
    }

    let failure = parse_phrase_with_status("_1").unwrap_err();
    assert_eq!(failure.diagnostic.kind, DiagnosticKind::Syntax);
    assert_eq!(failure.diagnostic.span, 0..1);
    assert_eq!(parse_phrase("_1").unwrap_err(), failure.diagnostic);
    assert_eq!(
        parse_phrase_for_check_with_status("_1")
            .unwrap_err()
            .diagnostic,
        failure.diagnostic
    );
}

#[test]
fn signs_application_and_first_error_precedence_are_preserved() {
    let source = "-0x10 x";
    let parsed = parse_phrase(source).unwrap();
    let expr = root_expression(&parsed);
    assert_eq!(expr.span(), 0..source.len());
    let Expression::Negate(signs, call) = expr.kind() else {
        panic!("expected negation around application");
    };
    assert_eq!(signs.len(), 1);
    assert_eq!(signs[0], 0..1);
    assert_eq!(call.span(), 1..source.len());
    let Expression::Apply(head, args) = call.kind() else {
        panic!("expected application");
    };
    assert_eq!(head.span(), 1..5);
    assert!(matches!(head.kind(), Expression::Integer(16)));
    assert_eq!(args.iter().len(), 1);
    assert_eq!(args.iter().next().unwrap().span(), 6..7);

    let source = "f - 0x10";
    let parsed = parse_phrase(source).unwrap();
    let expr = root_expression(&parsed);
    let Expression::Infix(first, terms) = expr.kind() else {
        panic!("expected subtraction");
    };
    assert!(matches!(first.kind(), Expression::Name(name) if name.member.value == "f"));
    let mut terms = terms.iter();
    let (operator, right) = terms.next().unwrap();
    assert!(matches!(operator.value, glia_frontend::Operator::Subtract));
    assert!(matches!(right.kind(), Expression::Integer(16)));
    assert!(terms.next().is_none());

    let source = "f (-0x8000_0000)";
    let parsed = parse_phrase(source).unwrap();
    let expr = root_expression(&parsed);
    let Expression::Apply(_, args) = expr.kind() else {
        panic!("expected application");
    };
    let arg = args.iter().next().unwrap();
    let Expression::Group(inner) = arg.kind() else {
        panic!("expected grouped argument");
    };
    assert!(matches!(inner.kind(), Expression::Integer(i32::MIN)));
    assert_eq!(&source[inner.span()], "-0x8000_0000");

    let source = "--0x8000_0000";
    for parsed in [parse_phrase(source).unwrap(), contextual(source)] {
        let expr = root_expression(&parsed);
        assert_eq!(expr.span(), 0..source.len());
        let Expression::Negate(signs, inner) = expr.kind() else {
            panic!("expected outer negation");
        };
        assert_eq!(signs.len(), 1);
        assert_eq!(&source[signs[0].clone()], "-");
        assert!(matches!(inner.kind(), Expression::Integer(i32::MIN)));
    }

    let source = "f 0x10 0b1010 0o20 1_000";
    let parsed = parse_phrase(source).unwrap();
    let expr = root_expression(&parsed);
    let Expression::Apply(head, args) = expr.kind() else {
        panic!("expected application");
    };
    assert!(matches!(head.kind(), Expression::Name(name) if name.member.value == "f"));
    let args: Vec<_> = args.iter().collect();
    assert_eq!(args.len(), 4);
    for (arg, (text, value)) in
        args.iter()
            .zip([("0x10", 16), ("0b1010", 10), ("0o20", 16), ("1_000", 1000)])
    {
        assert_eq!(&source[arg.span()], text);
        assert!(matches!(arg.kind(), Expression::Integer(n) if n == value));
    }
}

#[test]
fn malformed_literals_never_become_applications_and_keep_first_error() {
    let parsed = parse_phrase("0 x").unwrap();
    let expr = root_expression(&parsed);
    let Expression::Apply(head, args) = expr.kind() else {
        panic!("expected application");
    };
    assert!(matches!(head.kind(), Expression::Integer(0)));
    assert_eq!(args.iter().len(), 1);

    for source in [
        "0x", "0xG", "0b102", "0o8", "1abc", "1u32", "0xffu8", "0X10", "0b1_2", "0x1_g",
    ] {
        assert!(parse_phrase(source).is_err(), "{source}");
        assert!(
            parse_phrase_for_check_with_status(source).is_err(),
            "{source}"
        );
    }

    assert_syntax_error("0xG @", 2..3, "a hexadecimal digit");
    assert_literal_out_of_range("2147483648 @", 0..10);
    assert_literal_out_of_range("2147483648 0xG", 0..10);
    assert_literal_out_of_range("-2147483648 x", 1..11);
    let digits_end = 1 + "0x8000_0000".len();
    let source = "-0x8000_0000 x";
    assert_literal_out_of_range(source, 1..digits_end);

    let parsed = contextual(source);
    let expr = root_expression(&parsed);
    let Expression::Negate(signs, call) = expr.kind() else {
        panic!("expected negation around application");
    };
    assert_eq!(signs.len(), 1);
    assert_eq!(signs[0], 0..1);
    assert_eq!(call.span(), 1..source.len());
    let Expression::Apply(head, args) = call.kind() else {
        panic!("expected application");
    };
    assert_eq!(head.span(), 1..digits_end);
    assert!(matches!(
        head.kind(),
        Expression::Magnitude {
            negative: false,
            magnitude: Some(2147483648)
        }
    ));
    assert_eq!(args.iter().len(), 1);
}

#[test]
fn lexical_observation_keeps_numeric_candidates_whole() {
    let source = "0x1_f 0b10_1 0o7_7 12_3 0xG 0b102 1u32";
    let observation = lexical_observation(source, source.len(), 64);
    assert!(!observation.truncated);
    let tokens: Vec<_> = observation
        .tokens
        .iter()
        .map(|token| (token.class, &source[token.span.clone()]))
        .collect();
    assert_eq!(
        tokens,
        vec![
            (LexicalClass::Number, "0x1_f"),
            (LexicalClass::Number, "0b10_1"),
            (LexicalClass::Number, "0o7_7"),
            (LexicalClass::Number, "12_3"),
            (LexicalClass::Number, "0xG"),
            (LexicalClass::Number, "0b102"),
            (LexicalClass::Number, "1u32"),
        ]
    );
}

#[test]
fn token_budget_still_counts_each_literal_once() {
    for tail in ["0x10", "0x"] {
        let source = format!("{}{tail}", "-".repeat(TOKEN_BUDGET));
        let failure = parse_phrase_with_status(&source).unwrap_err();
        assert!(!failure.unexpected_eof);
        assert_eq!(failure.diagnostic.kind, DiagnosticKind::TokenLimit);
        assert_eq!(failure.diagnostic.span, TOKEN_BUDGET..source.len());
    }
}

#[test]
fn file_entry_point_reports_radix_literals_and_syntax_spans() {
    let source = "let x = 0x7fff_ffff let y = -0o20000000000";
    let parsed = parse_file(source).unwrap();
    let bodies: Vec<_> = parsed
        .definitions()
        .map(|definition| definition.body)
        .collect();
    assert_eq!(bodies.len(), 2);
    assert!(matches!(bodies[0].kind(), Expression::Integer(i32::MAX)));
    assert!(matches!(bodies[1].kind(), Expression::Integer(i32::MIN)));

    let source = "let x = 0xG";
    let error = parse_file(source).unwrap_err();
    assert_eq!(error.kind, DiagnosticKind::Syntax);
    assert_eq!(error.span, 10..11);
    assert_eq!(error.expected, "a hexadecimal digit");
}

#[test]
fn floats_and_other_literal_forms_remain_rejected() {
    for source in ["1.0", "0x1.0", "0b1.0", "0o1.0", "1e3", "0x1p2"] {
        assert!(parse_phrase(source).is_err(), "{source}");
        assert!(
            parse_phrase_for_check_with_status(source).is_err(),
            "{source}"
        );
    }
    assert_syntax_error("1e3", 1..2, "a decimal digit");
    assert_syntax_error("0x1p2", 3..4, "a hexadecimal digit");
}

#[test]
fn contextual_checker_uses_the_declared_width_before_defaulting() {
    use glia_frontend::{
        analysis::{analyze_with_planning, Failure},
        numeric::IntegerKind,
        types::Planning,
    };
    for planning in [Planning::Full, Planning::Guarded] {
        let source = "type t { X (Byte,u32,i64,u64) } let x = X (0b1111_1111,0xffff_ffff,-0x8000_0000_0000_0000,0xffff_ffff_ffff_ffff) let main () = ()";
        analyze_with_planning(source, 1, &mut 1_000_000, planning).unwrap();
        for (expr, literal, expected) in [
            ("0xffff_ffff", "0xffff_ffff", IntegerKind::I32),
            ("B 0o400", "0o400", IntegerKind::U8),
            ("B (-0b0)", "-0b0", IntegerKind::U8),
        ] {
            let src = format!("type t {{ B u8 }} let x = {expr} let main () = ()");
            let err = analyze_with_planning(&src, 1, &mut 1_000_000, planning)
                .err()
                .unwrap();
            let Failure::IntegerRange { site, kind } = err else {
                panic!("{expr}: {err:?}")
            };
            assert_eq!(kind, expected);
            assert_eq!(&src[site.span], literal);
        }
    }
}

#[test]
fn source_bases_and_text_parsing_have_distinct_grammars() {
    use glia_frontend::numeric::{Integer, IntegerKind, NumericFailure};
    for literal in ["0xff", "0b1111_1111", "0o377", "25_5", "0255"] {
        assert_standalone_integer(literal, 255);
        let value = IntegerKind::U8.parse(literal);
        if literal == "0255" {
            assert_eq!(value, Ok(Integer::U8(255)));
        } else {
            assert_eq!(value, Err(NumericFailure::InvalidInteger));
        }
    }
    assert_eq!(IntegerKind::U8.parse("+0255").unwrap().to_string(), "255");
    assert_eq!(IntegerKind::U8.parse("256"), Err(NumericFailure::Overflow));
}
