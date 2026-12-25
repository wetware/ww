use super::*;
use crate::analysis::{analyze_with_ordinary, Analysis, Retention};
use crate::faults::TRIAL;
use crate::types::{JoinSource, Planning, RowExpr};
use crate::Expression;
use std::ptr;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const DIRECT: &str = r#"let inc x = x + 1
let main () =
  let _ =
    (let _ = perform IO::write_string "in" in 1)
    | (let _ = perform IO::write_string "s" in inc)
  in ()"#;
const CALLBACK: &str = r#"let main () =
  let _ = 1 | (func x -> let _ = perform IO::write_string "cb" in x + 1) in ()"#;
const PURE: &str = "let id x = x let main () = let _ = 1 | id | id in ()";

fn analyze<'a>(source: &'a str, planner: Planning, work: &mut u32) -> Analysis<'a> {
    analyze_with_ordinary(
        source,
        19,
        Some(sites::OPERATIONS),
        &sites::declarations(),
        work,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn labels(graph: &Graph, row: Row, out: &mut Vec<(String, Option<String>)>) {
    match graph.inspect(row, &mut 1000).unwrap() {
        RowExpr::Fixed(set, _) => {
            for label in set {
                out.push((
                    label.name().to_string(),
                    label.argument().map(str::to_owned),
                ));
            }
        }
        RowExpr::Union(left, right, _) => {
            labels(graph, left, out);
            labels(graph, right, out);
        }
        RowExpr::Unknown => panic!(),
    }
}

fn join_slot(effect: JoinOperand) -> usize {
    let JoinSource::Join { index, .. } = effect.source() else {
        panic!()
    };
    index as usize
}

#[test]
fn pipe_ir_retains_exact_stages_joins_and_callback_effects() {
    for planner in PLANNERS {
        for (source, callbacks) in [(DIRECT, false), (CALLBACK, true), (PURE, false)] {
            let mut work = 1 << 20;
            let a = analyze(source, planner, &mut work);
            let before = work;
            let ir = Program::build(&a, &mut work).unwrap();
            if source == PURE {
                let pipe_count = source.matches('|').count();
                let base = (a.bindings().len() + 2 * a.file().expression_count()) as u32;
                assert_eq!(
                    before - work,
                    base + 3 * pipe_count as u32 + pipe_count as u32
                );
            }
            let mut seen = 0;
            for expr in a.file().expressions() {
                let node = ir.node(Id(expr.index()));
                let Op::Pipe { first, start, end } = node.op else {
                    continue;
                };
                let Expression::Pipe(first_expr, links) = expr.kind() else {
                    panic!()
                };
                assert_eq!(first, Id(first_expr.index()));
                assert_eq!(links.len(), end - start);
                let steps: Vec<_> = a.pipe(expr).unwrap().collect();
                assert_eq!(steps.len(), links.len());
                let first_effect = a.effect(first_expr).unwrap();
                let first_judgment = a.fact(first_expr).unwrap().judgment;
                let mut previous_effect = first_effect;
                let mut previous_judgment = first_judgment;
                for (index, (step, stage)) in steps.iter().zip(&ir.pipes[start..end]).enumerate() {
                    assert_eq!(stage.owner, Id(expr.index()));
                    assert_eq!(stage.pipe, step.pipe);
                    assert_eq!(&source[stage.pipe.clone()], "|");
                    assert_eq!(stage.span, step.span);
                    assert_eq!(stage.span, expr.span().start..step.stage.span().end);
                    assert_eq!(stage.stage, Id(step.stage.index()));
                    let expected_input = if index == 0 {
                        PipeInput::First(Id(first_expr.index()))
                    } else {
                        PipeInput::Previous(index - 1)
                    };
                    assert_eq!(stage.input, expected_input);
                    assert!(ptr::eq(stage.application, step.application));
                    assert_eq!(stage.application.argument, previous_judgment);
                    let stage_node = ir.node(stage.stage);
                    assert_eq!(stage.application.callee, stage_node.judgment);
                    assert_eq!(
                        stage.application.result.evaluation,
                        stage.application.effect.row()
                    );
                    let outer = &a.graph().joins()[join_slot(stage.application.effect)];
                    assert!(ptr::eq(stage.outer, outer));
                    assert_eq!(outer.result, stage.application.effect);
                    assert_eq!(outer.origin.source, a.revision());
                    assert_eq!(outer.origin.span, stage.span);
                    assert_eq!(outer.right.row(), stage.application.latent);
                    let inner = &a.graph().joins()[join_slot(outer.left)];
                    assert!(ptr::eq(stage.inner, inner));
                    assert_eq!(inner.result, outer.left);
                    assert_eq!(inner.origin.source, a.revision());
                    assert_eq!(inner.origin.span, stage.span);
                    assert_eq!(inner.left, previous_effect);
                    assert_eq!(inner.right, a.effect(step.stage).unwrap());
                    assert_eq!(inner.left.row(), stage.application.argument.evaluation);
                    assert_eq!(inner.right.row(), stage_node.judgment.evaluation);
                    previous_effect = stage.application.effect;
                    previous_judgment = stage.application.result;
                }
                assert_eq!(previous_effect, a.effect(expr).unwrap());
                assert_eq!(previous_judgment, node.judgment);
                if source == CALLBACK {
                    let stage = &ir.pipes[start];
                    let mut callable = stage.stage;
                    while let Op::Group(next) | Op::Let(_, next) = ir.node(callable).op {
                        callable = next;
                    }
                    let Op::Callback { body, .. } = ir.node(callable).op else {
                        panic!()
                    };
                    let body_node = ir.node(body);
                    let mut latent = Vec::new();
                    labels(ir.graph, stage.application.latent, &mut latent);
                    assert!(latent.contains(&("output".into(), None)));
                    let mut result = Vec::new();
                    labels(ir.graph, stage.application.result.evaluation, &mut result);
                    assert!(result.contains(&("output".into(), None)));
                    assert_eq!(stage.application.latent, body_node.judgment.evaluation);
                }
                assert_eq!(callbacks, source == CALLBACK);
                seen += 1;
            }
            assert_eq!(seen, 1);
        }
    }
}

#[test]
fn pipe_ir_work_and_allocation_failures_retry_exactly() {
    for planner in PLANNERS {
        for source in [DIRECT, CALLBACK] {
            let mut work = 1 << 20;
            let a = analyze(source, planner, &mut work);
            let mut cost = u32::MAX;
            Program::build(&a, &mut cost).unwrap();
            let cost = u32::MAX - cost;
            for cutoff in 0..cost {
                let mut work = cutoff;
                assert_eq!(
                    Program::build(&a, &mut work).err(),
                    Some(Failure::WorkLimit)
                );
                assert_eq!(work, 0);
            }
            let mut work = cost;
            TRIAL.set(Some((0, 0)));
            assert!(Program::build(&a, &mut work).is_ok());
            let requests = TRIAL.take().unwrap().0;
            assert!(requests > 0);
            for fail in 1..=requests {
                let mut work = cost;
                TRIAL.set(Some((0, fail)));
                let result = Program::build(&a, &mut work);
                let (count, _) = TRIAL.take().unwrap();
                assert_eq!(count, fail);
                assert_eq!(result.err(), Some(Failure::Allocation));
                let mut retry = cost;
                assert!(Program::build(&a, &mut retry).is_ok());
                assert_eq!(retry, 0);
            }
        }
    }
}
