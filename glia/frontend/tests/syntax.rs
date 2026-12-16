use glia_frontend::DiagnosticKind;
use glia_frontend::{
    parse_file, parse_phrase, parse_prelude, Expr, Expression::*, Operator::*, Parameter, Phrase,
};

fn expression(source: &str) -> Expr {
    let Phrase::Expression(expr) = parse_phrase(source).unwrap() else {
        panic!("expected expression: {source}");
    };
    expr
}

#[test]
fn definitions_preserve_parameters_annotations_and_local_bindings() {
    let src = " let f_2 x _ () !pure = func y z -> (x, y)\nlet main () = let _ = f_2 in () ";
    let defs = parse_file(src).unwrap();
    let [f, main] = defs.as_slice() else { panic!() };
    assert_eq!(
        &src[f.span.clone()],
        "let f_2 x _ () !pure = func y z -> (x, y)"
    );
    assert_eq!(f.binder.value.as_deref(), Some("f_2"));
    let [Parameter::Bind(x), Parameter::Bind(discard), Parameter::Unit(unit)] =
        f.parameters.as_slice()
    else {
        panic!()
    };
    assert_eq!(&src[x.span.clone()], "x");
    assert_eq!(discard.value, None);
    assert_eq!(&src[unit.clone()], "()");
    assert_eq!(&src[f.pure.clone().unwrap()], "!pure");
    let Func(params, body) = &f.body.value else {
        panic!()
    };
    assert_eq!(params.len(), 2);
    let Pair(left, right) = &body.value else {
        panic!()
    };
    assert_eq!(&src[left.span.clone()], "x");
    assert_eq!(&src[right.span.clone()], "y");
    assert!(matches!(main.parameters.as_slice(), [Parameter::Unit(_)]));
    assert!(main.pure.is_none());
    let Let(local, result) = &main.body.value else {
        panic!()
    };
    assert_eq!(&src[local.span.clone()], "let _ = f_2");
    assert!(local.parameters.is_empty());
    assert_eq!(result.value, Unit);
}

#[test]
fn phrases_disambiguate_let_and_consume_the_whole_input() {
    assert!(parse_file("").unwrap().is_empty());
    assert!(matches!(
        parse_phrase("let x = let y = 1 in y"),
        Ok(Phrase::Definition(_))
    ));
    assert!(matches!(
        expression("let x = let y = 1 in y in x").value,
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
    let Apply(callee, args) = expression(src).value else {
        panic!()
    };
    assert_eq!(&src[callee.span], "perform IO :: read_byte ()");
    let Perform(name, arg) = callee.value else {
        panic!()
    };
    assert_eq!(arg.value, Unit);
    assert_eq!(name.module.unwrap().value, "IO");
    assert_eq!(&src[name.member.span], "read_byte");
    assert_eq!(args.len(), 2);
    assert_eq!(&src[args[0].span.clone()], "x");
    assert_eq!(&src[args[1].span.clone()], "(f y)");
    let Group(inner) = &args[1].value else {
        panic!()
    };
    assert!(matches!(inner.value, Apply(..)));
    assert_eq!(&src[inner.span.clone()], "f y");
    let Apply(callee, _) = expression("IO::read_byte ()").value else {
        panic!()
    };
    assert!(matches!(callee.value, Name(_)));
}

#[test]
fn left_folds_preserve_precedence_and_source_order() {
    let src = "10 - 5 - 2 + -f x * 3 * 4";
    let Infix(first, sums) = expression(src).value else {
        panic!()
    };
    assert_eq!(first.value, Integer(10));
    assert_eq!(sums.len(), 3);
    assert_eq!(sums[0].0.value, Subtract);
    assert_eq!(sums[0].1.value, Integer(5));
    assert_eq!(sums[1].0.value, Subtract);
    assert_eq!(sums[1].1.value, Integer(2));
    assert_eq!(sums[2].0.value, Add);
    let Infix(negated, products) = &sums[2].1.value else {
        panic!()
    };
    assert_eq!(products.len(), 2);
    assert_eq!(products[0].0.value, Multiply);
    assert_eq!(&src[products[0].0.span.clone()], "*");
    assert_eq!(products[0].1.value, Integer(3));
    assert_eq!(products[1].1.value, Integer(4));
    let Negate(signs, call) = &negated.value else {
        panic!()
    };
    assert_eq!(&src[signs[0].clone()], "-");
    assert!(matches!(call.value, Apply(..)));
    assert_eq!(&src[call.span.clone()], "f x");
}

#[test]
fn subtraction_and_negative_arguments() {
    for src in ["f - 1", "f-1", "f -1"] {
        let Infix(_, rest) = expression(src).value else {
            panic!()
        };
        assert_eq!(rest[0].0.value, Subtract);
        assert_eq!(rest[0].1.value, Integer(1));
    }
    let Apply(_, args) = expression("f (-1)").value else {
        panic!()
    };
    let Group(arg) = &args[0].value else { panic!() };
    assert_eq!(arg.value, Integer(-1));
    assert_eq!(arg.span, 3..5);
    assert!(matches!(expression("-1 x").value, Negate(..)));
}

#[test]
fn signed_literal_range_is_checked_before_arithmetic() {
    assert_eq!(expression("2147483647").value, Integer(i32::MAX));
    assert_eq!(expression("-2147483648").value, Integer(i32::MIN));
    assert_eq!(expression("- 0002147483648").value, Integer(i32::MIN));
    let Negate(_, inner) = expression("--2147483648").value else {
        panic!()
    };
    assert_eq!(inner.value, Integer(i32::MIN));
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
        ("(1,2,3)", ",", ")"),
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
fn deep_input_reports_a_parser_limit_and_flat_chains_stay_iterative() {
    let err = parse_phrase(&"(".repeat(10_000)).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::NestingLimit);
    assert!(parse_phrase(&format!("{}x", "-".repeat(10_000))).is_ok());
    assert!(parse_phrase(&"x ".repeat(10_000)).is_ok());
    assert!(parse_phrase(&format!("{}1", "1+".repeat(10_000))).is_ok());
}
