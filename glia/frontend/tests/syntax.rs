use glia_frontend::DiagnosticKind;
use glia_frontend::{
    parse_file, parse_phrase, parse_prelude, Expr, Expression::*, Operator::*, Parameter,
    ParsedPhrase, Phrase, ShortCircuitOperator,
};

fn expression(phrase: &ParsedPhrase) -> Expr<'_> {
    let Phrase::Expression(expr) = phrase.root() else {
        panic!("expected expression");
    };
    expr
}

#[test]
fn definitions_preserve_parameters_annotations_and_local_bindings() {
    let src = " let f_2 x _ () !pure = func y z -> (x, y)\nlet main () = let _ = f_2 in () ";
    let file = parse_file(src).unwrap();
    let defs: Vec<_> = file.definitions().collect();
    let [f, main] = defs.as_slice() else { panic!() };
    assert_eq!(
        &src[f.span.clone()],
        "let f_2 x _ () !pure = func y z -> (x, y)"
    );
    assert_eq!(f.binder.value.as_deref(), Some("f_2"));
    let [Parameter::Bind(x), Parameter::Bind(discard), Parameter::Unit(unit)] = f.parameters else {
        panic!()
    };
    assert_eq!(&src[x.span.clone()], "x");
    assert_eq!(discard.value, None);
    assert_eq!(&src[unit.clone()], "()");
    assert_eq!(&src[f.pure.clone().unwrap()], "!pure");
    let Func(params, body) = f.body.kind() else {
        panic!()
    };
    assert_eq!(params.len(), 2);
    let Pair(left, right) = body.kind() else {
        panic!()
    };
    assert_eq!(&src[left.span()], "x");
    assert_eq!(&src[right.span()], "y");
    assert!(matches!(main.parameters, [Parameter::Unit(_)]));
    assert!(main.pure.is_none());
    let Let(local, result) = main.body.kind() else {
        panic!()
    };
    assert_eq!(&src[local.span.clone()], "let _ = f_2");
    assert!(local.parameters.is_empty());
    assert!(matches!(result.kind(), Unit));
}

#[test]
fn phrases_disambiguate_let_and_consume_the_whole_input() {
    assert_eq!(parse_file("").unwrap().definitions().len(), 0);
    assert!(matches!(
        parse_phrase("let x = let y = 1 in y").unwrap().root(),
        Phrase::Definition(_)
    ));
    assert!(matches!(
        expression(&parse_phrase("let x = let y = 1 in y in x").unwrap()).kind(),
        Let(..)
    ));
    assert!(parse_phrase("let x = 1 let y = 2").is_err());
    assert!(parse_phrase("1 )").is_err());
    assert!(parse_file("let x = 1 in x").is_err());
    assert!(parse_file("func x -> x").is_err());
}

#[test]
fn perform_takes_one_atom_then_ordinary_application_resumes() {
    let src = "perform IO :: read_byte () x (f y)";
    let phrase = parse_phrase(src).unwrap();
    let Apply(callee, args) = expression(&phrase).kind() else {
        panic!()
    };
    assert_eq!(&src[callee.span()], "perform IO :: read_byte ()");
    let Perform(name, arg) = callee.kind() else {
        panic!()
    };
    assert!(matches!(arg.kind(), Unit));
    assert_eq!(name.module.as_ref().unwrap().value, "IO");
    assert_eq!(&src[name.member.span.clone()], "read_byte");
    let args: Vec<_> = args.iter().collect();
    assert_eq!(args.len(), 2);
    assert_eq!(&src[args[0].span()], "x");
    assert_eq!(&src[args[1].span()], "(f y)");
    let Group(inner) = args[1].kind() else {
        panic!()
    };
    assert!(matches!(inner.kind(), Apply(..)));
    assert_eq!(&src[inner.span()], "f y");
    let phrase = parse_phrase("IO::read_byte ()").unwrap();
    let Apply(callee, _) = expression(&phrase).kind() else {
        panic!()
    };
    assert!(matches!(callee.kind(), Name(_)));
}

#[test]
fn left_folds_preserve_precedence_and_source_order() {
    let src = "10 - 5 - 2 + -f x * 3 * 4";
    let phrase = parse_phrase(src).unwrap();
    let Infix(first, sums) = expression(&phrase).kind() else {
        panic!()
    };
    assert!(matches!(first.kind(), Integer(10)));
    let sums: Vec<_> = sums.iter().collect();
    assert_eq!(sums.len(), 3);
    assert_eq!(sums[0].0.value, Subtract);
    assert!(matches!(sums[0].1.kind(), Integer(5)));
    assert_eq!(sums[1].0.value, Subtract);
    assert!(matches!(sums[1].1.kind(), Integer(2)));
    assert_eq!(sums[2].0.value, Add);
    let Infix(negated, products) = sums[2].1.kind() else {
        panic!()
    };
    let products: Vec<_> = products.iter().collect();
    assert_eq!(products.len(), 2);
    assert_eq!(products[0].0.value, Multiply);
    assert_eq!(&src[products[0].0.span.clone()], "*");
    assert!(matches!(products[0].1.kind(), Integer(3)));
    assert!(matches!(products[1].1.kind(), Integer(4)));
    let Negate(signs, call) = negated.kind() else {
        panic!()
    };
    assert_eq!(&src[signs[0].clone()], "-");
    assert!(matches!(call.kind(), Apply(..)));
    assert_eq!(&src[call.span()], "f x");
}

#[test]
fn subtraction_and_negative_arguments() {
    for src in ["f - 1", "f-1", "f -1"] {
        let phrase = parse_phrase(src).unwrap();
        let Infix(_, rest) = expression(&phrase).kind() else {
            panic!()
        };
        let rest: Vec<_> = rest.iter().collect();
        assert_eq!(rest[0].0.value, Subtract);
        assert!(matches!(rest[0].1.kind(), Integer(1)));
    }
    let phrase = parse_phrase("f (-1)").unwrap();
    let Apply(_, args) = expression(&phrase).kind() else {
        panic!()
    };
    let Group(arg) = args.iter().next().unwrap().kind() else {
        panic!()
    };
    assert!(matches!(arg.kind(), Integer(-1)));
    assert_eq!(arg.span(), 3..5);
    assert!(matches!(
        expression(&parse_phrase("-1 x").unwrap()).kind(),
        Negate(..)
    ));
}

#[test]
fn signed_literal_range_is_checked_before_arithmetic() {
    assert!(matches!(
        expression(&parse_phrase("2147483647").unwrap()).kind(),
        Integer(i32::MAX)
    ));
    assert!(matches!(
        expression(&parse_phrase("-2147483648").unwrap()).kind(),
        Integer(i32::MIN)
    ));
    assert!(matches!(
        expression(&parse_phrase("- 0002147483648").unwrap()).kind(),
        Integer(i32::MIN)
    ));
    let phrase = parse_phrase("--2147483648").unwrap();
    let Negate(_, inner) = expression(&phrase).kind() else {
        panic!()
    };
    assert!(matches!(inner.kind(), Integer(i32::MIN)));
    for literal in ["2147483648", "-2147483649", "-999999999999999999999999"] {
        let err = parse_phrase(literal).unwrap_err();
        assert_eq!(err.span, 0..literal.len());
        assert_eq!(err.kind, DiagnosticKind::LiteralOutOfRange);
    }
    assert!(parse_phrase("f - 2147483648").is_err());
}

#[test]
fn diagnostics_locate_invalid_tokens_and_eof() {
    for (src, found, expected) in [
        ("let func = 1", "func", "identifier"),
        ("let x !pure = 1", "!pure", "parameter"),
        ("let f !pure x = x", "!pure", "parameter"),
        ("let f x !pure y = x", "y", "="),
        ("let f x ! pure = x", "!", "="),
        ("let f x = x !pure", "!pure", "end of phrase"),
        ("func -> ()", "->", "parameter"),
        ("func x !pure -> x", "!pure", "->"),
        ("let f (x) = x", "x", ")"),
        ("let main () = let y = 1", "", "in"),
        ("perform IO::", "", "identifier"),
        ("perform read", "", "operand"),
        ("(1,2,)", ")", "operand"),
        ("(1,", "", "operand"),
        ("1 +\n  ", "", "operand"),
        ("(f x", "", ")"),
        ("_", "_", "operand"),
    ] {
        let err = parse_phrase(src).unwrap_err();
        assert_eq!(&src[err.span.clone()], found, "{src}");
        assert!(err.expected.contains(expected), "{src}: {err}");
        if found.is_empty() {
            assert_eq!(err.span, src.len()..src.len());
            assert_eq!(err.found, None);
            assert!(err.to_string().contains("end of input"));
        }
    }
    let err = parse_file("let x =\n  \u{2003}⚗").unwrap_err();
    assert_eq!((err.line, err.column), (2, 4));
    assert_eq!(err.kind, DiagnosticKind::Syntax);
    assert_eq!(err.found.as_deref(), Some("⚗"));
}

#[test]
fn prelude_preserves_signatures_and_typed_effects() {
    let src = "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}";
    let ops = parse_prelude(src).unwrap();
    let [read, write] = ops.as_slice() else {
        panic!()
    };
    assert_eq!(&src[read.span.clone()], src.lines().next().unwrap());
    assert_eq!(read.input.name.value, "unit");
    assert_eq!(&src[read.output.option.clone().unwrap()], "Option");
    assert_eq!(read.output.name.value, "Byte");
    assert_eq!(
        &src[read.effects.span.clone()],
        "!{input,suspend,fail(ReadError)}"
    );
    let fail = &read.effects.value[2];
    assert_eq!(&src[fail.span.clone()], "fail(ReadError)");
    assert_eq!(fail.argument.as_ref().unwrap().value, "ReadError");
    assert_eq!(write.name.member.value, "write_byte");
    assert_eq!(write.effects.value[0].name.value, "output");
    assert!(parse_prelude("").unwrap().is_empty());
    assert!(
        parse_prelude("operation noop : Option Byte -> unit !{}").unwrap()[0]
            .effects
            .value
            .is_empty()
    );
    let digit = "operation IO::read_digit : unit -> i32 !{input}
operation IO::write_i32 : i32 -> unit !{output}";
    assert_eq!(parse_prelude(digit).unwrap().len(), 2);
}

#[test]
fn prelude_errors_point_to_missing_or_extra_parts() {
    for (src, found, expected) in [
        ("let x = 1", "let", "operation"),
        ("operation IO:: : unit -> Byte !{}", ":", "identifier"),
        ("operation f : Option -> unit !{}", "->", "type argument"),
        ("operation f : unit -> Option !{}", "!", "type argument"),
        ("operation f : unit -> unit !{fail()}", ")", "identifier"),
        ("operation f : unit -> unit !{output,}", "}", "identifier"),
        ("operation f : unit -> unit !{input", "", "}"),
        ("operation f : unit -> unit !{} extra", "extra", "operation"),
    ] {
        let err = parse_prelude(src).unwrap_err();
        assert_eq!(&src[err.span.clone()], found);
        assert!(err.expected.contains(expected), "{src}: {err}");
    }
}

#[test]
fn deep_input_and_flat_chains_stay_iterative() {
    let grouped = |n| format!("{}x{}", "(".repeat(n), ")".repeat(n));
    assert!(parse_phrase(&grouped(63)).is_ok());
    assert!(parse_phrase(&grouped(64)).is_ok());
    assert!(parse_phrase(&grouped(10_000)).is_ok());
    let err = parse_phrase(&"(".repeat(10_000)).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::Syntax);
    assert!(parse_phrase(&format!("{}x", "-".repeat(10_000))).is_ok());
    assert!(parse_phrase(&"x ".repeat(10_000)).is_ok());
    assert!(parse_phrase(&format!("{}1", "1+".repeat(10_000))).is_ok());
}

#[test]
fn separate_owners_preserve_shadowing_and_qualified_names_after_source_drop() {
    let source = |member: &str| format!("let x = let x = IO::{member} in x");
    let file = parse_file(&source("first")).unwrap();
    let phrase = parse_phrase(&source("second")).unwrap();
    let check = |outer: glia_frontend::Definition<'_>, member: &str| {
        assert_eq!(outer.binder.span, 4..5);
        let Let(local, result) = outer.body.kind() else {
            panic!()
        };
        assert_eq!(local.binder.span, 12..13);
        assert_eq!(local.binder.value, outer.binder.value);
        let Name(rhs) = local.body.kind() else {
            panic!()
        };
        assert_eq!(rhs.module.as_ref().unwrap().value, "IO");
        assert_eq!(rhs.member.value, member);
        let Name(reference) = result.kind() else {
            panic!()
        };
        assert!(reference.module.is_none());
        assert_eq!(reference.member.value, "x");
        assert_eq!(reference.member.span, result.span());
    };
    let Phrase::Definition(def) = phrase.root() else {
        panic!()
    };
    check(file.definitions().next().unwrap(), "first");
    drop(file);
    check(def, "second");
}

#[test]
fn late_error_after_a_complete_definition_keeps_the_first_diagnostic() {
    let src = format!("let f = f{}\nlet g = (1 + ⚗)", " x".repeat(10_000));
    let err = parse_file(&src).unwrap_err();
    let start = src.find('⚗').unwrap();
    assert_eq!(err.kind, DiagnosticKind::Syntax);
    assert_eq!(err.span, start..start + '⚗'.len_utf8());
    assert_eq!((err.line, err.column), (2, 14));
    assert_eq!(err.found.as_deref(), Some("⚗"));
    assert!(err.expected.contains("operand"));
    let file = parse_file("let g = 7").unwrap();
    assert!(matches!(
        file.definitions().next().unwrap().body.kind(),
        Integer(7)
    ));
}

#[test]
fn nested_definitions_require_in_before_a_phrase_can_end() {
    for source in [
        "let x = let y = 1 @",
        "let x = func z -> let y = z @",
        "let x = let y = let z = 1 in z @",
    ] {
        for error in [
            parse_file(source).unwrap_err(),
            parse_phrase(source).unwrap_err(),
        ] {
            assert_eq!(error.kind, DiagnosticKind::Syntax);
            assert_eq!(error.span, source.len() - 1..source.len());
            assert!(error.expected.contains("`in`"), "{source}: {error}");
            assert!(
                !error.expected.contains("end of phrase"),
                "{source}: {error}"
            );
        }
    }

    let error = parse_phrase("let x = 1 in let y = x @").unwrap_err();
    assert!(error.expected.contains("`in`"));
    assert!(!error.expected.contains("end of phrase"));

    for source in ["let x = 1", "let x = let y = 1 in y"] {
        assert!(matches!(
            parse_phrase(source).unwrap().root(),
            Phrase::Definition(_)
        ));
        let error = parse_phrase(&format!("{source} @")).unwrap_err();
        assert!(
            error.expected.contains("end of phrase"),
            "{source}: {error}"
        );
    }
}

#[test]
fn forward_pipes_preserve_precedence_association_and_multiline() {
    use glia_frontend::parse_phrase_with_status;
    let src = "a + b | f x | g == c";
    let phrase = parse_phrase(src).unwrap();
    let expr = expression(&phrase);
    let Pipe(first, stages) = expr.kind() else {
        panic!()
    };
    assert_eq!(&src[first.span()], "a + b");
    assert!(matches!(first.kind(), Infix(..)));
    let stages: Vec<_> = stages.iter().collect();
    assert_eq!(stages.len(), 2);
    assert_eq!(&src[stages[0].0.clone()], "|");
    assert_eq!(&src[stages[0].1.span()], "f x");
    assert_eq!(&src[stages[1].0.clone()], "|");
    assert_eq!(&src[stages[1].1.span()], "g == c");
    assert!(matches!(stages[1].1.kind(), Compare(..)));

    for (inline, multiline) in [
        ("x | f | g", "x\n | f\n | g"),
        ("x | f a | g", "x\r\n  | f a\n  | g"),
    ] {
        let a = parse_phrase(inline).unwrap();
        let b = parse_phrase(multiline).unwrap();
        let Pipe(_, one) = expression(&a).kind() else {
            panic!()
        };
        let Pipe(_, two) = expression(&b).kind() else {
            panic!()
        };
        assert_eq!(one.len(), two.len());
        assert_eq!(
            one.iter()
                .map(|(_, e)| &inline[e.span()])
                .collect::<Vec<_>>(),
            two.iter()
                .map(|(_, e)| &multiline[e.span()])
                .collect::<Vec<_>>()
        );
    }

    let phrase = parse_phrase("let y = 1 | f").unwrap();
    let Phrase::Definition(def) = phrase.root() else {
        panic!()
    };
    assert!(matches!(def.body.kind(), Pipe(..)));
    let phrase = parse_phrase("let y = 1 in y | f").unwrap();
    let Let(def, body) = expression(&phrase).kind() else {
        panic!()
    };
    assert_eq!(def.binder.value.as_deref(), Some("y"));
    let Pipe(first, _) = body.kind() else {
        panic!()
    };
    assert!(matches!(first.kind(), Name(_)));

    for (bad, span, eof) in [
        ("| f", 0..1, false),
        ("1 |", 3..3, true),
        ("1 | | 2", 4..5, false),
        ("1 | + 2", 4..5, false),
    ] {
        let error = parse_phrase_with_status(bad).unwrap_err();
        assert_eq!(error.diagnostic.kind, DiagnosticKind::Syntax, "{bad}");
        assert_eq!(error.diagnostic.span, span, "{bad}");
        assert_eq!(error.unexpected_eof, eof, "{bad}");
    }
    let phrase = parse_phrase("a || b").unwrap();
    let ShortCircuit(_, op, _) = expression(&phrase).kind() else {
        panic!()
    };
    assert_eq!(op.span, 2..4);
    assert_eq!(op.value, ShortCircuitOperator::Or);
}

#[test]
fn string_literals_preserve_bytes_and_token_boundaries() {
    use glia_frontend::parse_phrase_with_status;
    for (src, decoded) in [
        (r#""""#, ""),
        (r#""a\"b\\c\n\r\t""#, "a\"b\\c\n\r\t"),
        (r#""⚗️ λ let in () !pure""#, "⚗️ λ let in () !pure"),
        ("\"e\u{301}\0\"", "e\u{301}\0"),
    ] {
        let phrase = parse_phrase(src).unwrap();
        let expr = expression(&phrase);
        assert_eq!(expr.span(), 0..src.len());
        assert!(matches!(expr.kind(), String(value) if value == decoded));
    }
    for (src, bad) in [(r#""a\z""#, r"\z"), (r#""\λ""#, r"\λ"), ("\"a\nb\"", "\n")] {
        let e = parse_phrase_with_status(src).unwrap_err();
        assert!(!e.unexpected_eof);
        assert_eq!(&src[e.diagnostic.span], bad);
    }
    for src in ["\"", "\"λ", "\"a\\", "\"\\\""] {
        let e = parse_phrase_with_status(src).unwrap_err();
        assert!(e.unexpected_eof);
        assert_eq!(e.diagnostic.span, src.len()..src.len());
    }
    assert!(parse_phrase(r#"f "x""#).is_ok());
    assert!(parse_phrase(r#"f"x""#).is_err());
    assert!(parse_phrase(r#"let x = "let in" in "#).is_err());
    assert_eq!(
        parse_phrase(r#"-2147483648 "x""#).unwrap_err().kind,
        DiagnosticKind::LiteralOutOfRange
    );
}

#[test]
fn variant_families_preserve_order_qualification_and_arity() {
    use glia_frontend::{types::TypeVisibility, TypeExprKind};
    let src = "pub let f = A type t<'a, 'b> { A B Net::item<'b, 'a> C ('a, t<'a, 'b>, i32) } pub type opaque port { Port i32 } let g = f";
    let file = parse_file(src).unwrap();
    let [t, port] = file.types() else { panic!() };
    assert_eq!(t.visibility, TypeVisibility::Private);
    assert_eq!(port.visibility, TypeVisibility::Opaque);
    assert_eq!(t.parameters.len(), 2);
    assert_eq!(t.parameters[0].value, "'a");
    assert_eq!(&src[port.span.clone()], "pub type opaque port { Port i32 }");
    let [a, b, c] = t.constructors.as_slice() else {
        panic!()
    };
    assert!(a.payload.is_none());
    let payload = b.payload.as_ref().unwrap();
    assert_eq!(&src[payload.span.clone()], "Net::item<'b, 'a>");
    let TypeExprKind::Named(name, 2) = &payload.nodes.last().unwrap().value else {
        panic!()
    };
    assert_eq!(name.module.as_ref().unwrap().value, "Net");
    assert_eq!(name.member.value, "item");
    let payload = c.payload.as_ref().unwrap();
    assert!(matches!(
        payload.nodes.last().unwrap().value,
        TypeExprKind::Tuple(3)
    ));
    assert!(file.definitions().next().unwrap().public);
    assert!(!file.definitions().last().unwrap().public);
    let parsed = parse_phrase("type x { X y } type y { Y x }").unwrap();
    assert!(matches!(parsed.root(), Phrase::Types([_, _])));
    for invalid in [
        "type bad<> { Bad }",
        "type bad<'a,> { Bad }",
        "type bad { Bad i32 i32 }",
        "type bad { Bad (i32,) }",
        "type bad { lowercase }",
        "type bad {}",
        "let y = pub let x = 1 in x",
    ] {
        assert!(parse_file(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn destructuring_and_qualified_constructor_patterns() {
    use glia_frontend::PatternKind as P;
    for src in [
        "let Box x = box in x",
        "let (Box x) = box in x",
        "let Net::Box x = box in x",
        "let Box (x, y, z) = box in x",
    ] {
        let phrase = parse_phrase(src).unwrap();
        let expr = expression(&phrase);
        let p = match expr.kind() {
            Destructure(p, _, _) => p,
            Let(..) => expr.let_pattern().unwrap(),
            _ => panic!("{src}"),
        };
        let P::Constructor(n, Some(child)) = p.kind() else {
            panic!("{src}")
        };
        assert_eq!(n.member.value, "Box");
        assert_eq!(n.module.is_some(), src.contains("::"));
        if src.contains(',') {
            let P::Tuple(fields) = child.kind() else {
                panic!("{src}")
            };
            assert_eq!(fields.iter().len(), 3);
        } else {
            assert!(matches!(child.kind(), P::Bind(_)));
        }
    }
    let phrase = parse_phrase("match (a,b,c,d) { case (F::Some (Wrap x),_,_,_) -> x }").unwrap();
    let Match(subject, arms) = expression(&phrase).kind() else {
        panic!()
    };
    let Tuple(fields) = subject.kind() else {
        panic!()
    };
    assert_eq!(fields.iter().len(), 4);
    let P::Tuple(patterns) = arms.iter().next().unwrap().0.kind() else {
        panic!()
    };
    assert_eq!(patterns.iter().len(), 4);
    let P::Constructor(n, Some(child)) = patterns.get(0).unwrap().kind() else {
        panic!()
    };
    assert_eq!(n.module.as_ref().unwrap().value, "F");
    assert_eq!(n.member.value, "Some");
    assert!(matches!(child.kind(), P::Constructor(_, Some(_))));
}

#[test]
fn nested_payloads_parse_and_drop_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let depth = 4096;
            let src = format!(
                "type t {{ T {}t{} }}",
                "list<".repeat(depth),
                ">".repeat(depth)
            );
            let parsed = parse_file(&src).unwrap();
            let payload = parsed.types()[0].constructors[0].payload.as_ref().unwrap();
            assert_eq!(payload.nodes.len(), depth + 1);
            assert!(parse_file(&src[..src.len() - 3]).is_err());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn option_spellings_keep_application_and_match_boundaries() {
    for src in [
        "match None {case None -> () case Some n -> perform emit 7}",
        "match Some { case Some -> () }",
    ] {
        let phrase = parse_phrase(src).unwrap();
        let Match(subject, _) = expression(&phrase).kind() else {
            panic!("{src}")
        };
        if src.contains("match None") {
            assert!(matches!(subject.kind(), OptionNone));
        } else {
            assert!(matches!(subject.kind(), Name(n) if n.member.value == "Some"));
        }
    }
    let file = parse_file("let x = None let y = let a = None in a").unwrap();
    let mut defs = file.definitions();
    assert!(matches!(defs.next().unwrap().body.kind(), OptionNone));
    let Let(local, _) = defs.next().unwrap().body.kind() else {
        panic!()
    };
    assert!(matches!(local.body.kind(), OptionNone));
    let phrase = parse_phrase("f None Some 1").unwrap();
    let Apply(_, args) = expression(&phrase).kind() else {
        panic!()
    };
    let mut args = args.iter();
    assert!(matches!(args.next().unwrap().kind(), OptionNone));
    assert!(matches!(args.next().unwrap().kind(), OptionSome(_)));
    assert!(args.next().is_none());
    let phrase = parse_phrase("None 2").unwrap();
    let Apply(callee, _) = expression(&phrase).kind() else {
        panic!()
    };
    assert!(matches!(callee.kind(), OptionNone));
    for src in ["M::Some", "M::None"] {
        let phrase = parse_phrase(src).unwrap();
        assert!(matches!(expression(&phrase).kind(), Name(n) if n.module.is_some()));
    }
}

#[test]
fn byte_literals_are_ascii_with_exact_octet_escapes() {
    use glia_frontend::parse_phrase_with_status;
    for (source, expected) in [
        (r#"b"""#, &b""[..]),
        (r#"b"\x00\x7f\x80\xFf""#, b"\x00\x7f\x80\xff"),
        (r#"b"let \"\\\n\r\t""#, b"let \"\\\n\r\t"),
    ] {
        let phrase = parse_phrase(source).unwrap();
        let expr = expression(&phrase);
        assert_eq!(expr.span(), 0..source.len());
        assert!(matches!(expr.kind(), Bytes(bytes) if bytes == expected));
    }
    for (src, bad) in [
        (r#"b"λ""#, "λ"),
        (r#"b"\x1g""#, r"\x1g"),
        (r#"b"\z""#, r"\z"),
        ("b\"x\ny\"", "\n"),
    ] {
        let err = parse_phrase_with_status(src).unwrap_err();
        assert!(!err.unexpected_eof);
        assert_eq!(&src[err.diagnostic.span], bad);
    }
    for src in [r#"b"\x""#, r#"b"\xf""#, r#""\xFF""#] {
        assert!(parse_phrase(src).is_err());
    }
    for src in ["b\"", "b\"\\", "b\"\\xF"] {
        assert!(parse_phrase_with_status(src).unwrap_err().unexpected_eof);
    }
    assert!(matches!(
        expression(&parse_phrase(r#"b "λ""#).unwrap()).kind(),
        Apply(..)
    ));
}

#[test]
fn byte_literal_cannot_form_a_type_variable() {
    assert!(parse_phrase(r#"type bad<'b"λ"> { Bad }"#).is_err());
    assert!(parse_phrase("type good<'b> { Good 'b }").is_ok());
}
