#![allow(
    clippy::result_large_err,
    reason = "test helpers return the existing analysis failure directly"
)]

use glia_frontend::{
    analysis::{analyze_with_prelude_and_planning, Analysis, Failure, Prelude},
    parse_phrase, parse_phrase_with_status,
    types::{Constructor, Join, JoinOperand, JoinSource, Planning, RowExpr, Shape},
    Expr, Expression, ParsedPhrase, Phrase, ShortCircuitOperator, Span,
};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const OPS: &str = "operation Test::left : unit -> bool !{input}
operation Test::right : unit -> bool !{suspend}
operation Test::fail : unit -> bool !{fail(WriteError)}";

fn expression(phrase: &ParsedPhrase) -> Expr<'_> {
    let Phrase::Expression(expr) = phrase.root() else {
        panic!("expected expression");
    };
    expr
}

fn run(src: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_prelude_and_planning(
        src,
        17,
        Prelude {
            source: OPS,
            revision: 23,
            contracts: &[],
        },
        &mut (1 << 21),
        planner,
    )
}

fn join<'a>(a: &'a Analysis<'_>, operand: JoinOperand) -> &'a Join {
    let JoinSource::Join { index, .. } = operand.source() else {
        panic!()
    };
    let join = &a.graph().joins()[index as usize];
    assert_eq!(join.result, operand);
    join
}

fn labels(a: &Analysis<'_>, row: glia_frontend::types::Row) -> Vec<(String, Option<String>)> {
    let mut pending = vec![row];
    let mut labels = Vec::new();
    while let Some(row) = pending.pop() {
        match a.graph().inspect(row, &mut 1000).unwrap() {
            RowExpr::Fixed(set, _) => {
                labels.extend(set.map(|l| (l.name().to_string(), l.argument().map(str::to_string))))
            }
            RowExpr::Union(left, right, _) => pending.extend([right, left]),
            RowExpr::Unknown | RowExpr::Difference(..) => panic!("expected a closed row"),
        }
    }
    labels.sort_unstable();
    labels
}

fn short<'a>(expr: Expr<'a>) -> (Expr<'a>, Span, ShortCircuitOperator, Expr<'a>) {
    let Expression::ShortCircuit(left, op, right) = expr.kind() else {
        panic!("expected short-circuit expression")
    };
    (left, op.span, op.value, right)
}

#[test]
fn precedence_associativity_and_pipe_binding_preserve_source_spans() {
    let source = "false && true || true";
    let phrase = parse_phrase(source).unwrap();
    let root = expression(&phrase);
    let (left, or_span, op, right) = short(root);
    assert_eq!(op, ShortCircuitOperator::Or);
    assert_eq!(&source[or_span], "||");
    assert_eq!(&source[root.span()], source);
    assert!(matches!(right.kind(), Expression::Bool(true)));
    let (false_expr, and_span, inner_op, true_expr) = short(left);
    assert_eq!(inner_op, ShortCircuitOperator::And);
    assert_eq!(&source[and_span], "&&");
    assert!(matches!(false_expr.kind(), Expression::Bool(false)));
    assert!(matches!(true_expr.kind(), Expression::Bool(true)));
    assert_eq!(&source[left.span()], "false && true");

    let source = "true || false && true";
    let phrase = parse_phrase(source).unwrap();
    let (left, _, op, right) = short(expression(&phrase));
    assert_eq!(op, ShortCircuitOperator::Or);
    assert!(matches!(left.kind(), Expression::Bool(true)));
    let (false_expr, _, inner_op, true_expr) = short(right);
    assert_eq!(inner_op, ShortCircuitOperator::And);
    assert!(matches!(false_expr.kind(), Expression::Bool(false)));
    assert!(matches!(true_expr.kind(), Expression::Bool(true)));

    let source = "true || false || true";
    let phrase = parse_phrase(source).unwrap();
    let (left, outer_span, op, right) = short(expression(&phrase));
    assert_eq!(op, ShortCircuitOperator::Or);
    assert_eq!(&source[outer_span], "||");
    assert!(matches!(right.kind(), Expression::Bool(true)));
    let (first, inner_span, inner_op, second) = short(left);
    assert_eq!(inner_op, ShortCircuitOperator::Or);
    assert_eq!(&source[inner_span], "||");
    assert!(matches!(first.kind(), Expression::Bool(true)));
    assert!(matches!(second.kind(), Expression::Bool(false)));
    assert_eq!(&source[left.span()], "true || false");

    let source = "false && true && false";
    let phrase = parse_phrase(source).unwrap();
    let (left, _, op, right) = short(expression(&phrase));
    assert_eq!(op, ShortCircuitOperator::And);
    assert!(matches!(right.kind(), Expression::Bool(false)));
    assert_eq!(&source[left.span()], "false && true");

    let source = "1 == 1 || 2 != 3";
    let phrase = parse_phrase(source).unwrap();
    let (left, _, op, right) = short(expression(&phrase));
    assert_eq!(op, ShortCircuitOperator::Or);
    assert!(matches!(left.kind(), Expression::Compare(..)));
    assert!(matches!(right.kind(), Expression::Compare(..)));

    let source = "true || false | choose";
    let phrase = parse_phrase(source).unwrap();
    let root = expression(&phrase);
    let Expression::Pipe(first, stages) = root.kind() else {
        panic!("expected pipeline")
    };
    let (_, _, op, _) = short(first);
    assert_eq!(op, ShortCircuitOperator::Or);
    assert_eq!(stages.len(), 1);
    assert_eq!(&source[stages.iter().next().unwrap().1.span()], "choose");
    assert_eq!(&source[first.span()], "true || false");
    let source = "a | f || g";
    let phrase = parse_phrase(source).unwrap();
    let root = expression(&phrase);
    let Expression::Pipe(first, stages) = root.kind() else {
        panic!()
    };
    assert_eq!(&source[first.span()], "a");
    assert_eq!(stages.len(), 1);
    let (pipe_span, stage) = stages.iter().next().unwrap();
    assert_eq!(&source[pipe_span], "|");
    assert_eq!(&source[stage.span()], "f || g");
    let (_, op_span, op, _) = short(stage);
    assert_eq!(op, ShortCircuitOperator::Or);
    assert_eq!(&source[op_span], "||");

    let source = "a || b | f | g";
    let phrase = parse_phrase(source).unwrap();
    let root = expression(&phrase);
    let Expression::Pipe(first, stages) = root.kind() else {
        panic!()
    };
    let (_, op_span, op, _) = short(first);
    assert_eq!(op, ShortCircuitOperator::Or);
    assert_eq!(&source[op_span], "||");
    assert_eq!(&source[first.span()], "a || b");
    let stages: Vec<_> = stages.iter().collect();
    assert_eq!(stages.len(), 2);
    assert_eq!(&source[stages[0].0.clone()], "|");
    assert_eq!(&source[stages[0].1.span()], "f");
    assert_eq!(&source[stages[1].0.clone()], "|");
    assert_eq!(&source[stages[1].1.span()], "g");

    let source = "a && b || c && d";
    let phrase = parse_phrase(source).unwrap();
    let root = expression(&phrase);
    let (left, or_span, or, right) = short(root);
    assert_eq!(or, ShortCircuitOperator::Or);
    assert_eq!(&source[or_span], "||");
    assert_eq!(&source[left.span()], "a && b");
    assert_eq!(&source[right.span()], "c && d");
    assert_eq!(short(left).2, ShortCircuitOperator::And);
    assert_eq!(short(right).2, ShortCircuitOperator::And);

    let source = "(true || false) == true";
    let phrase = parse_phrase(source).unwrap();
    let Expression::Compare(left, _, _) = expression(&phrase).kind() else {
        panic!()
    };
    let Expression::Group(inner) = left.kind() else {
        panic!()
    };
    assert_eq!(short(inner).2, ShortCircuitOperator::Or);

    for incomplete in ["true ||", "false &&"] {
        assert!(
            parse_phrase_with_status(incomplete)
                .unwrap_err()
                .unexpected_eof,
            "{incomplete}"
        );
    }
    for invalid in [
        "true || || false",
        "false && && true",
        "true & false",
        "|| true",
    ] {
        assert!(parse_phrase_with_status(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn both_operands_contribute_ordered_effects_and_keep_occurrences() {
    for planner in PLANNERS {
        let source = "let main () = let _ = perform Test::left () || perform Test::right () in \
                      let _ = perform Test::left () && perform Test::right () in ()";
        let a = run(source, planner).unwrap();
        let main = a.file().definitions().next_back().unwrap().body;
        let Expression::Let(first_local, tail) = main.kind() else {
            panic!()
        };
        let Expression::Let(second_local, _) = tail.kind() else {
            panic!()
        };
        let mut seen = Vec::new();
        for expr in [first_local.body, second_local.body] {
            let (left, op_span, op, right) = short(expr);
            seen.push(op);
            assert_eq!(&source[op_span.clone()], op.spelling());
            assert_eq!(
                a.graph()
                    .resolve(a.fact(expr).unwrap().judgment.ty, &mut 1000)
                    .unwrap()
                    .1,
                Shape::Bool
            );
            assert_eq!(
                a.fact(expr).unwrap().judgment.evaluation,
                a.effect(expr).unwrap().row()
            );
            let outer = join(&a, a.effect(expr).unwrap());
            assert_eq!(outer.origin.span, expr.span());
            assert_eq!(outer.left, a.effect(left).unwrap());
            assert_eq!(outer.right, a.effect(right).unwrap());
            let left_use = a.performed(left).unwrap();
            let right_use = a.performed(right).unwrap();
            assert_eq!(&source[left_use.span.clone()], "perform Test::left ()");
            assert_eq!(&source[right_use.span.clone()], "perform Test::right ()");
            assert_eq!(left_use.result, a.fact(left).unwrap().judgment);
            assert_eq!(right_use.result, a.fact(right).unwrap().judgment);
            assert_eq!(left_use.effect, a.effect(left).unwrap());
            assert_eq!(right_use.effect, a.effect(right).unwrap());
            assert_ne!(left_use.declaration, right_use.declaration);
            assert_ne!(left_use.effect, right_use.effect);
            let steps = a.short_circuit(expr).unwrap();
            assert_eq!(steps.len(), 1);
            let step = steps.get(0).unwrap();
            assert_eq!(step.kind, op);
            assert_eq!(step.operator_span, op_span);
            assert_eq!(step.span, expr.span());
            assert_eq!(step.left.span(), left.span());
            assert_eq!(step.right.span(), right.span());
            assert_eq!(step.left_judgment, a.fact(left).unwrap().judgment);
            assert_eq!(step.right_judgment, a.fact(right).unwrap().judgment);
            assert_eq!(step.result, a.fact(expr).unwrap().judgment);
            assert_eq!(step.left_effect, a.effect(left).unwrap());
            assert_eq!(step.right_effect, a.effect(right).unwrap());
            assert!(std::ptr::eq(step.join, outer));
            assert_eq!(step.prefix, a.effect(expr).unwrap());
            assert_eq!(labels(&a, outer.left.row()), [("input".to_string(), None)]);
            assert_eq!(
                labels(&a, outer.right.row()),
                [("suspend".to_string(), None)]
            );
        }
        assert_eq!(seen, [ShortCircuitOperator::Or, ShortCircuitOperator::And]);

        let source = "let main () = let _ = perform Test::left () || perform Test::right () || perform Test::fail () in ()";
        let a = run(source, planner).unwrap();
        let main = a.file().definitions().next_back().unwrap().body;
        let Expression::Let(local, _) = main.kind() else {
            panic!()
        };
        let outer_expr = local.body;
        let (left, _, op, right) = short(outer_expr);
        assert_eq!(op, ShortCircuitOperator::Or);
        assert!(matches!(left.kind(), Expression::ShortCircuit(..)));
        assert!(matches!(right.kind(), Expression::Perform(..)));
        let outer = join(&a, a.effect(outer_expr).unwrap());
        assert_eq!(outer.left, a.effect(left).unwrap());
        assert_eq!(outer.right, a.effect(right).unwrap());
        assert_eq!(outer.origin.span, outer_expr.span());
        let inner = join(&a, a.effect(left).unwrap());
        let (inner_left, _, _, inner_right) = short(left);
        assert_eq!(inner.left, a.effect(inner_left).unwrap());
        assert_eq!(inner.right, a.effect(inner_right).unwrap());
        assert_eq!(
            labels(&a, outer.result.row()),
            [
                ("fail".to_string(), Some("WriteError".to_string())),
                ("input".to_string(), None),
                ("suspend".to_string(), None),
            ]
        );
    }
}

#[test]
fn short_circuit_pipe_precedence_preserves_input_and_stage_effects() {
    let source = "let choose b = if b then 1 else 0 let main () = \
                  let _ = perform Test::left () || perform Test::right () | choose in ()";
    for planner in PLANNERS {
        let a = run(source, planner).unwrap();
        let main = a.file().definitions().next_back().unwrap().body;
        let Expression::Let(local, _) = main.kind() else {
            panic!()
        };
        let pipe = local.body;
        let mut steps = a.pipe(pipe).unwrap();
        assert_eq!(steps.len(), 1);
        let step = steps.next().unwrap();
        let glia_frontend::analysis::PipeOperand::Expression(input) = step.input else {
            panic!()
        };
        let (_, _, op, _) = short(input);
        assert_eq!(op, ShortCircuitOperator::Or);
        assert_eq!(
            &source[input.span()],
            "perform Test::left () || perform Test::right ()"
        );
        assert_eq!(&source[step.stage.span()], "choose");
        assert_eq!(step.span, input.span().start..step.stage.span().end);
        assert_eq!(step.application.argument, a.fact(input).unwrap().judgment);
        assert_eq!(
            a.graph()
                .resolve(step.application.result.ty, &mut 1000)
                .unwrap()
                .1,
            Shape::I32
        );
        let outer = join(&a, step.application.effect);
        let inner = join(&a, outer.left);
        assert_eq!(inner.left, a.effect(input).unwrap());
        assert_eq!(inner.right, a.effect(step.stage).unwrap());
        assert_eq!(inner.origin.span, step.span);
        assert_eq!(outer.origin.span, step.span);
        assert_eq!(step.application.result, a.fact(pipe).unwrap().judgment);
        assert_eq!(
            labels(&a, outer.result.row()),
            [("input".to_string(), None), ("suspend".to_string(), None)]
        );
    }
    let bandung =
        "let choose b = if b then 1 else 0 let main () = let _ = true || false | choose in ()";
    for planner in PLANNERS {
        run(bandung, planner).unwrap();
    }
}

#[test]
fn checking_keeps_both_operands_and_pure_constraints() {
    for planner in PLANNERS {
        for (src, required) in [
            (
                "let main () !pure = let _ = true || perform Test::left () in ()",
                "perform Test::left ()",
            ),
            (
                "let main () !pure = let _ = false && perform Test::left () in ()",
                "perform Test::left ()",
            ),
            (
                "let main () !pure = let _ = perform Test::left () && false in ()",
                "perform Test::left ()",
            ),
        ] {
            let Err(Failure::Conflict(c)) = run(src, planner) else {
                panic!("{src}")
            };
            assert_eq!(c.label.name(), "input");
            assert_eq!(&src[c.required.span.clone()], required);
            assert_eq!(&src[c.pin().unwrap().origin.span.clone()], "!pure");
        }
        for (src, bad, expected, actual) in [
            (
                "let main () = true || 1",
                "1",
                Constructor::Bool,
                Constructor::I32,
            ),
            (
                "let main () = 1 && false",
                "1",
                Constructor::Bool,
                Constructor::I32,
            ),
            (
                "let main () = perform Test::left () || \"x\"",
                "\"x\"",
                Constructor::Bool,
                Constructor::String,
            ),
        ] {
            let Err(Failure::Mismatch {
                site,
                expected: e,
                actual: a,
            }) = run(src, planner)
            else {
                panic!("{src}")
            };
            assert_eq!(&src[site.span], bad);
            assert_eq!((e, a), (expected, actual));
        }
        assert!(matches!(
            run("let main () = let _ = true || missing in ()", planner),
            Err(Failure::Unresolved(_))
        ));
        for src in [
            "let choose b = b || false let main () = let _ = choose true in let _ = choose false in ()",
            "let make b = func x -> b && false let main () = let _ = make true in ()",
            "let main () = let _ = if true || false then true && false else false in ()",
        ] {
            run(src, planner).unwrap();
        }
    }
}
