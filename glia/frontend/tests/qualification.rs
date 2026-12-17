use glia_frontend::{
    parse_file, parse_phrase, parse_prelude, DiagnosticKind, Expression, Phrase, SOURCE_BYTES,
    TOKEN_BUDGET,
};

#[test]
fn decimal_lookahead_preserves_the_first_error() {
    // The four argument suffixes bind tighter than an initial minus sign.
    for literal in ["2147483648", "2147483649", "-2147483649", "-2147483648"] {
        let prefix = format!("let x = {literal}");
        for suffix in [" (", " 2147483649", " (x,)", " f () @"] {
            let error = parse_file(&format!("{prefix}{suffix}")).unwrap_err();
            assert_eq!(error.kind, DiagnosticKind::LiteralOutOfRange);
            assert_eq!(error.span, prefix.len() - 10..prefix.len());
        }
        for (suffix, location) in [
            (" @", 20..21),
            (" ::", 20..22),
            (" +", 21..21),
            (" + @", 22..23),
        ] {
            let error = parse_file(&format!("{prefix}{suffix}")).unwrap_err();
            if literal == "-2147483648" {
                assert_eq!(error.kind, DiagnosticKind::Syntax);
                assert_eq!(error.span, location);
            } else {
                assert_eq!(error.kind, DiagnosticKind::LiteralOutOfRange);
                assert_eq!(error.span, 8..prefix.len());
            }
        }
    }
}

#[test]
fn option_is_contextual_in_preludes_only() {
    let source = "operation Option::Option : Option Byte -> unit !{Option(Option)}";
    let ops = parse_prelude(source).unwrap();
    let op = &ops[0];
    assert_eq!(op.name.member.value, "Option");
    assert_eq!(op.input.name.value, "Byte");
    assert_eq!(
        op.effects.value[0].argument.as_ref().unwrap().value,
        "Option"
    );
    let err = parse_prelude("operation f : Option Option -> unit !{}").unwrap_err();
    assert_eq!(err.span, 21..27);
    assert!(err.expected.contains("type argument"));
    assert!(parse_phrase("let Option Option = Option").is_ok());
}

#[test]
fn small_stack_handles_deep_syntax_and_late_errors() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let depth = 4096;
            let src = format!("{}1{}", "let x = ".repeat(depth), " in x".repeat(depth));
            let parsed = parse_phrase(&src).unwrap();
            let Phrase::Expression(mut expr) = parsed.root() else {
                panic!()
            };
            for _ in 0..depth {
                let Expression::Let(def, _) = expr.kind() else {
                    panic!()
                };
                expr = def.body;
            }
            assert!(matches!(expr.kind(), Expression::Integer(1)));
            drop(parsed);

            let bad = format!("let f = {src} let g = 1 + )");
            let err = parse_file(&bad).unwrap_err();
            assert_eq!(err.kind, DiagnosticKind::Syntax);
            assert_eq!(err.span, bad.len() - 1..bad.len());
            let unfinished = "let x = ".repeat(depth);
            let err = parse_phrase(&unfinished).unwrap_err();
            assert_eq!(err.span, unfinished.len()..unfinished.len());
            parse_file("let g = 1").unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn budgets_report_whole_scalars_and_bound_the_excerpt() {
    let src = format!("{}\n⚗", " ".repeat(SOURCE_BYTES - 2));
    let err = parse_file(&src).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::SourceLimit);
    assert_eq!(err.span, SOURCE_BYTES - 1..SOURCE_BYTES + 2);
    assert_eq!((err.line, err.column), (2, 1));
    assert_eq!(err.found.as_deref(), Some("⚗"));

    let src = format!("{}{}", "-".repeat(TOKEN_BUDGET), "x".repeat(1000));
    let err = parse_phrase(&src).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::TokenLimit);
    assert_eq!(err.span, TOKEN_BUDGET..src.len());
    assert_eq!(err.found.unwrap().len(), 48);
    // Token limits are lazy. An earlier syntax error still wins.
    let err = parse_phrase(&format!("@{src}")).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::Syntax);
    assert_eq!(err.span, 0..1);
    parse_phrase("()").unwrap();
}

#[test]
#[ignore = "opt-in full budget sweep on a small native stack"]
fn budget_boundaries() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            for bytes in [SOURCE_BYTES - 1, SOURCE_BYTES, SOURCE_BYTES + 1] {
                let padding =
                    |prefix: &str| format!("{prefix}{}", " ".repeat(bytes - prefix.len()));
                for result in [
                    parse_file(&padding("let x = 1")).map(drop),
                    parse_phrase(&padding("1")).map(drop),
                    parse_prelude(&padding("operation f : a -> b !{}")).map(drop),
                ] {
                    if bytes <= SOURCE_BYTES {
                        result.unwrap();
                    } else {
                        let err = result.unwrap_err();
                        assert_eq!(err.kind, DiagnosticKind::SourceLimit);
                        assert_eq!(err.span, SOURCE_BYTES..bytes);
                    }
                }
            }
            for count in [TOKEN_BUDGET - 1, TOKEN_BUDGET, TOKEN_BUDGET + 1] {
                let file = format!("let f{} = 0", " x".repeat(count - 4));
                let phrase = format!("{}1", "-".repeat(count - 1));
                let option = if count % 2 == 1 { "Option " } else { "" };
                let effects = "e,".repeat((count - 8) / 2 - 1);
                let prelude = format!("operation f : {option}a -> b !{{{effects}e}}");
                for (len, result) in [
                    (file.len(), parse_file(&file).map(drop)),
                    (phrase.len(), parse_phrase(&phrase).map(drop)),
                    (prelude.len(), parse_prelude(&prelude).map(drop)),
                ] {
                    if count <= TOKEN_BUDGET {
                        result.unwrap();
                    } else {
                        let err = result.unwrap_err();
                        assert_eq!(err.kind, DiagnosticKind::TokenLimit);
                        assert_eq!(err.span, len - 1..len);
                    }
                }
            }
            parse_file("let f = 1").unwrap();
            parse_phrase("f").unwrap();
            parse_prelude("operation f : a -> b !{}").unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}
