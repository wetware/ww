use super::*;
use crate::analysis::{analyze_with_ordinary, Analysis, Retention};
use crate::faults::TRIAL;
use crate::types::{Graph, Join, JoinSource, Planning, Row, RowExpr, Shape};
use crate::Expression;
use std::ptr;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const PURE: &str = "let main () = let _ = true && false || true in ()";
const EFFECTS: &str = r#"let main () =
    let _ = (let _ = perform IO::write_string "L" in true)
      || (let _ = perform IO::write_string "R" in false) in
    let _ = (let _ = perform IO::write_string "A" in false)
      && (let _ = perform IO::write_string "B" in true)
      || (let _ = perform IO::write_string "C" in true) in
    ()"#;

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

fn slot(effect: JoinOperand) -> usize {
    let JoinSource::Join { index, .. } = effect.source() else {
        panic!()
    };
    index as usize
}

fn join_of(graph: &Graph, effect: JoinOperand) -> &Join {
    let join = &graph.joins()[slot(effect)];
    assert_eq!(join.result, effect);
    join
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

#[test]
fn short_circuit_ir_retains_operator_spans_joins_and_static_effects() {
    for planner in PLANNERS {
        let mut work = 1 << 20;
        let a = analyze(EFFECTS, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let mut count = 0;
        let mut nested_left = 0;
        for expr in a.file().expressions() {
            let Expression::ShortCircuit(left, op, right) = expr.kind() else {
                continue;
            };
            let node = ir.node(Id(expr.index()));
            let Op::ShortCircuit {
                left: left_id,
                right: right_id,
                operator,
                operator_start,
                operator_end,
                join,
            } = node.op
            else {
                panic!("short-circuit identity was not retained")
            };
            assert_eq!(left_id, Id(left.index()));
            assert_eq!(right_id, Id(right.index()));
            assert_eq!(operator, op.value);
            assert_eq!((operator_start, operator_end), (op.span.start, op.span.end));
            assert_eq!(
                &a.source()[operator_start..operator_end],
                op.value.spelling()
            );
            assert_eq!(node.span, expr.span());
            let fact = a.fact(expr).unwrap();
            assert_eq!(node.judgment, fact.judgment);
            assert_eq!(node.scope, fact.scope);
            assert_eq!(
                a.graph().resolve(fact.judgment.ty, &mut 64).unwrap().1,
                Shape::Bool
            );
            let effect = a.effect(expr).unwrap();
            assert!(ptr::eq(join, join_of(a.graph(), effect)));
            assert_eq!(join.origin.source, a.revision());
            assert_eq!(join.origin.span, expr.span());
            assert_eq!(join.result.row(), fact.judgment.evaluation);
            assert_eq!(join.left, a.effect(left).unwrap());
            assert_eq!(join.right, a.effect(right).unwrap());
            assert_eq!(join.left.row(), a.fact(left).unwrap().judgment.evaluation);
            assert_eq!(join.right.row(), a.fact(right).unwrap().judgment.evaluation);
            assert_eq!(a.fact(left).unwrap().scope, fact.scope);
            assert_eq!(a.fact(right).unwrap().scope, fact.scope);
            let observed = a.short_circuit(expr).unwrap();
            assert_eq!(observed.len(), 1);
            let step = observed.get(0).unwrap();
            assert!(ptr::eq(join, step.join));
            assert_eq!(step.prefix, effect);
            assert_eq!(step.kind, operator);
            assert_eq!(step.operator_span, op.span);
            assert_eq!(step.left_effect, join.left);
            assert_eq!(step.right_effect, join.right);
            assert_eq!(step.result, node.judgment);
            let mut found = Vec::new();
            labels(a.graph(), join.left.row(), &mut found);
            assert!(!found.is_empty());
            let mut right_labels = Vec::new();
            labels(a.graph(), join.right.row(), &mut right_labels);
            assert!(!right_labels.is_empty());
            if matches!(left.kind(), Expression::ShortCircuit(..)) {
                nested_left += 1;
            }
            count += 1;
        }
        assert_eq!(count, 3);
        assert!(nested_left >= 1);
    }
}

#[test]
fn short_circuit_ir_work_and_allocation_failures_retry_exactly() {
    for planner in PLANNERS {
        let mut work = 1 << 20;
        let a = analyze(PURE, planner, &mut work);
        let before = work;
        let ir = Program::build(&a, &mut work).unwrap();
        let short_count = a
            .file()
            .expressions()
            .filter(|e| matches!(e.kind(), Expression::ShortCircuit(..)))
            .count() as u32;
        assert_eq!(
            before - work,
            (a.bindings().len() + 2 * a.file().expression_count()) as u32 + 2 * short_count
        );
        assert!(!ir.roots().is_empty());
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
