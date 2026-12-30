#![allow(
    clippy::result_large_err,
    reason = "test helpers return the existing analysis failure directly"
)]

//! Forward application checks input-first evaluation, ordered effect joins,
//! stage judgments and source error spans under both capture planners.
use glia_frontend::{
    analysis::{
        analyze_with_planning, analyze_with_prelude_and_planning, Analysis, Failure, PipeOperand,
        Prelude,
    },
    parse_file,
    types::{Constructor, Join, JoinOperand, JoinSource, Planning, RowExpr, Shape},
    DiagnosticKind, Expression,
};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const OPS: &str = "operation Test::alpha : unit -> i32 !{input}
operation Test::beta : unit -> i32 !{suspend}
operation Test::gamma : unit -> i32 !{output}
operation Test::delta : unit -> unit !{fail(WriteError)}
operation Test::left_fail : unit -> i32 !{fail(Left)}
operation Test::stage_fail : unit -> i32 !{fail(Stage)}
operation emit : i32 -> i32 !{output}";

fn check(src: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_planning(src, 17, &mut (1 << 21), planner)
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

fn definition_body<'a>(a: &'a Analysis<'_>, name: &str) -> glia_frontend::Expr<'a> {
    a.definitions()
        .find(|(d, _)| d.binder.value.as_deref() == Some(name))
        .unwrap()
        .0
        .body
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

#[test]
fn input_stage_invocation_and_following_stage_keep_ordered_joins() {
    let source = concat!(
        "let apply_to x y = let _ = perform Test::gamma () in y ",
        "let finish x = let _ = perform Test::delta () in () ",
        "let main () = perform Test::alpha () | apply_to (perform Test::beta ()) | finish"
    );
    for planner in PLANNERS {
        let a = run(source, planner).unwrap();
        let body = a.file().definitions().next_back().unwrap().body;
        assert_eq!(labels(&a, a.fact(body).unwrap().judgment.evaluation), {
            let mut expected = vec![
                ("fail".to_string(), Some("WriteError".to_string())),
                ("input".to_string(), None),
                ("output".to_string(), None),
                ("suspend".to_string(), None),
            ];
            expected.sort_unstable();
            expected
        });
        let steps: Vec<_> = a.pipe(body).unwrap().collect();
        assert_eq!(steps.len(), 2);
        assert_eq!(a.stage_count(), 3);
        let first_input = match steps[0].input {
            PipeOperand::Expression(expr) => expr,
            _ => panic!(),
        };
        assert_eq!(&source[first_input.span()], "perform Test::alpha ()");
        assert_eq!(&source[steps[0].pipe.clone()], "|");
        assert_eq!(
            &source[steps[0].stage.span()],
            "apply_to (perform Test::beta ())"
        );
        assert_eq!(
            steps[0].span,
            first_input.span().start..steps[0].stage.span().end
        );
        assert_eq!(steps[0].application.span, steps[0].span);
        assert_eq!(
            steps[0].application.argument,
            a.fact(first_input).unwrap().judgment
        );
        assert_eq!(
            steps[0].application.callee,
            a.fact(steps[0].stage).unwrap().judgment
        );
        assert_eq!(steps[1].application.argument, steps[0].application.result);
        assert_eq!(steps[1].application.result, a.fact(body).unwrap().judgment);
        match steps[1].input {
            PipeOperand::Previous(0) => {}
            _ => panic!(),
        }
        assert_eq!(&source[steps[1].stage.span()], "finish");

        for (index, step) in steps.iter().enumerate() {
            let outer = join(&a, step.application.effect);
            let inner = join(&a, outer.left);
            assert_eq!(inner.origin.span, step.span);
            assert_eq!(outer.origin.span, step.span);
            assert!(outer.origin.span.start < outer.origin.span.end);
            assert!(inner.origin.span.start < inner.origin.span.end);
            let input_effect = match step.input {
                PipeOperand::Expression(expr) => a.effect(expr).unwrap(),
                PipeOperand::Previous(previous) => steps[previous].application.effect,
            };
            assert_eq!(inner.left, input_effect);
            assert_eq!(inner.right, a.effect(step.stage).unwrap());
            assert_eq!(outer.right.row(), step.application.latent);
            assert_eq!(outer.result, step.application.effect);
            if index == 0 {
                assert!(labels(&a, inner.left.row()).contains(&("input".to_string(), None)));
                assert!(labels(&a, inner.right.row()).contains(&("suspend".to_string(), None)));
                assert!(labels(&a, outer.right.row()).contains(&("output".to_string(), None)));
            } else {
                assert_eq!(inner.left, steps[0].application.effect);
                assert!(labels(&a, outer.right.row())
                    .contains(&("fail".to_string(), Some("WriteError".to_string()))));
                let reference = a.fact(steps[1].stage).unwrap().reference.unwrap();
                let instance = a.graph().instance(reference).unwrap();
                assert_eq!(outer.right.source(), JoinSource::Call(instance.id));
            }
        }
    }
}

#[test]
fn inferred_failures_on_input_stage_and_callback_stay_distinct() {
    let source = concat!(
        "let keep x y = y ",
        "let main () = perform Test::left_fail () ",
        "| keep (perform Test::stage_fail ()) ",
        "| (func x -> let _ = perform emit x in ())"
    );
    for planner in PLANNERS {
        let a = run(source, planner).unwrap();
        let body = a.file().definitions().next_back().unwrap().body;
        let steps: Vec<_> = a.pipe(body).unwrap().collect();
        assert_eq!(steps.len(), 2);
        let outer = join(&a, steps[0].application.effect);
        let inner = join(&a, outer.left);
        assert!(
            labels(&a, inner.left.row()).contains(&("fail".to_string(), Some("Left".to_string())))
        );
        assert!(labels(&a, inner.right.row())
            .contains(&("fail".to_string(), Some("Stage".to_string()))));
        assert_eq!(outer.right.row(), steps[0].application.latent);
        let second = join(&a, steps[1].application.effect);
        let second_inner = join(&a, second.left);
        assert_eq!(second_inner.left, steps[0].application.effect);
        assert!(labels(&a, second.right.row()).contains(&("output".to_string(), None)));
        assert_eq!(steps[1].application.result, a.fact(body).unwrap().judgment);
    }
}

#[test]
fn function_literal_callbacks_contribute_latent_effects_only_when_invoked() {
    let source = "let main () = 1 | (func x -> let _ = perform emit x in ())";
    for planner in PLANNERS {
        let a = run(source, planner).unwrap();
        let body = a.file().definitions().next_back().unwrap().body;
        assert_eq!(
            labels(&a, a.fact(body).unwrap().judgment.evaluation),
            [("output".to_string(), None)]
        );
        let step = a.pipe(body).unwrap().next().unwrap();
        assert_eq!(
            labels(&a, step.application.latent),
            [("output".to_string(), None)]
        );
        let pin = "let main () !pure = 1 | (func x -> let _ = perform emit x in ())";
        let Err(Failure::Conflict(c)) = run(pin, planner) else {
            panic!()
        };
        assert_eq!(c.label.name(), "output");
        assert_eq!(&pin[c.required.span.clone()], "perform emit x");
        assert_eq!(&pin[c.pin().unwrap().origin.span.clone()], "!pure");
    }
}

#[test]
fn grouping_partial_application_and_conservative_generalization() {
    for planner in PLANNERS {
        for src in [
            "let inc x = x + 1 let main () = let _ = (1 | inc) + 2 in ()",
            "let inc x = x + 1 let main () = let _ = (1 | inc) == 2 in ()",
            "let add x y = x + y let main () = let _ = 10 | add 5 in ()",
            "let add x y = x + y let main () = let _ = 10 | (add 5) | (func x -> x + 1) in ()",
            "let double x = x * 2 let main () = let _ = 21 | double | double in ()",
            "let make x = func y -> x let wrap z = z | make let main () = let _ = (wrap ()) 1 in let _ = (wrap ()) true in ()",
            "let inc x = x + 1 let main () = let _ = if true then (1 | inc) else 2 in ()",
            "let inc x = x + 1 let main () = let y = func x -> x + 1 in let _ = 1 | y in ()",
        ] {
            check(src, planner).unwrap();
        }
        let weak =
            "let make x = func y -> x let main () = let f = 1 | make in let _ = f true in f ()";
        let Err(Failure::Mismatch { site, .. }) = check(weak, planner) else {
            panic!()
        };
        assert_eq!(&weak[site.span], "()");
        assert!(check("let main () = let _ = 1 | (func x -> x) in ()", planner).is_ok());
    }
}

#[test]
fn malformed_and_failing_stages_report_source_spans() {
    for planner in PLANNERS {
        for (src, site, expected, actual) in [
            (
                "let main () = 1 + true | missing",
                "true",
                Constructor::I32,
                Constructor::Bool,
            ),
            (
                "let same x = x == \"a\" let main () = 1 | same",
                "same",
                Constructor::String,
                Constructor::I32,
            ),
            (
                "let inc x = x + 1 let same x = x == \"a\" let main () = 1 | inc | same",
                "same",
                Constructor::String,
                Constructor::I32,
            ),
        ] {
            let start = src.rfind(site).unwrap();
            assert_eq!(
                check(src, planner).err(),
                Some(Failure::Mismatch {
                    site: glia_frontend::types::Origin {
                        source: 17,
                        span: start..start + site.len()
                    },
                    expected,
                    actual
                }),
                "{src}"
            );
        }
        for (src, site, actual) in [
            ("let main () = 1 | 2", "2", Constructor::I32),
            (
                "let k () = 1 let main () = 1 | k ()",
                "k ()",
                Constructor::I32,
            ),
        ] {
            let start = src.rfind(site).unwrap();
            assert_eq!(
                check(src, planner).err(),
                Some(Failure::NotCallable {
                    site: glia_frontend::types::Origin {
                        source: 17,
                        span: start..start + site.len()
                    },
                    actual
                }),
                "{src}"
            );
        }
        for (src, site) in [
            ("let main () = missing | 1", "missing"),
            ("let main () = 1 | missing", "missing"),
        ] {
            let start = src.rfind(site).unwrap();
            assert_eq!(
                check(src, planner).err(),
                Some(Failure::Unresolved(glia_frontend::types::Origin {
                    source: 17,
                    span: start..start + site.len()
                })),
                "{src}"
            );
        }
        for bad in [
            "let main () = | 1",
            "let main () = 1 |",
            "let main () = 1 | | 2",
        ] {
            let err = glia_frontend::parse_phrase(bad.strip_prefix("let main () = ").unwrap())
                .unwrap_err();
            assert_eq!(err.kind, DiagnosticKind::Syntax, "{bad}");
        }
        // `||` is a short-circuit operator now, not a malformed pipe.
        assert!(glia_frontend::parse_phrase("1 || 2").is_ok());
        assert!(matches!(
            check("let main () = let _ = 1 || 2 in ()", planner),
            Err(Failure::Mismatch { .. })
        ));
    }
}

#[test]
fn inline_and_leading_bar_multiline_have_same_judgment() {
    let inline = "let inc x = x + 1 let run () = 1 | inc | inc let main () = let _ = run () in ()";
    let multiline = "let inc x = x + 1\nlet run () =\n  1\n  | inc\n  | inc\nlet main () = let _ = run () in ()";
    for planner in PLANNERS {
        let a = check(inline, planner).unwrap();
        let b = check(multiline, planner).unwrap();
        let inline_body = definition_body(&a, "run");
        let multiline_body = definition_body(&b, "run");
        let inline_shape = a
            .graph()
            .resolve(a.fact(inline_body).unwrap().judgment.ty, &mut 100)
            .unwrap()
            .1;
        let multiline_shape = b
            .graph()
            .resolve(b.fact(multiline_body).unwrap().judgment.ty, &mut 100)
            .unwrap()
            .1;
        assert_eq!(inline_shape, multiline_shape);
        assert_eq!(inline_shape, Shape::I32);
        assert_eq!(a.pipe(inline_body).unwrap().len(), 2);
        assert_eq!(b.pipe(multiline_body).unwrap().len(), 2);
        assert!(a.pipe(inline_body).is_some());
        assert!(a.pipe(inline_body).unwrap().next().is_some());
        assert!(a.pipe(inline_body).unwrap().get(usize::MAX).is_none());
    }
}

#[test]
fn pipe_observation_rejects_foreign_expressions() {
    let source = "let inc x = x + 1 let run () = 1 | inc let main () = let _ = run () in ()";
    let other = parse_file(source).unwrap();
    let a = check(source, Planning::Guarded).unwrap();
    let foreign = other.definitions().nth(1).unwrap().body;
    assert!(a.pipe(foreign).is_none());
    let body = definition_body(&a, "run");
    let Expression::Pipe(_, _) = body.kind() else {
        panic!()
    };
    assert_eq!(a.pipe(body).unwrap().len(), 1);
}

#[test]
fn deep_pipeline_chains_stay_bounded() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let n = 2048;
            let stages = " | inc".repeat(n);
            let src = format!("let inc x = x + 1 let main () = let _ = 1{stages} in ()");
            for planner in PLANNERS {
                let a = check(&src, planner).unwrap();
                let Expression::Let(local, _) =
                    a.file().definitions().next_back().unwrap().body.kind()
                else {
                    panic!()
                };
                let body = local.body;
                assert_eq!(a.pipe(body).unwrap().len(), n);
                assert_eq!(a.stage_count(), n);
                assert_eq!(
                    a.graph()
                        .resolve(a.fact(body).unwrap().judgment.ty, &mut 100)
                        .unwrap()
                        .1,
                    Shape::I32
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
