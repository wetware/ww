use super::*;
use crate::analysis::{analyze_with_ordinary, Analysis, Retention};
use crate::faults::TRIAL;
use crate::types::{Graph, Join, JoinSource, Planning, Row, RowExpr, Shape};
use crate::Expression;
use std::ptr;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const CONSTANT: &str = "let main () = let _ = if true then () else () in ()";
const EFFECTS: &str = r#"let main () =
    let _ = if true then
        let _ = perform IO::write_string "yes" in ()
    else
        let _ = perform IO::read_byte () in ()
    in ()"#;
const OPERATORS: &str = r#"let main () =
    let _ = 1 < 2 in let _ = 1 <= 2 in let _ = 1 > 2 in let _ = 1 >= 2 in
    let _ = 1 == 1 in let _ = "a" != "b" in let _ = true in let _ = false in ()"#;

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

fn inspect(source: &str, planner: Planning, exact_cost: bool) -> (u32, Vec<String>) {
    let mut work = 1 << 20;
    let a = analyze(source, planner, &mut work);
    let before = work;
    let ir = Program::build(&a, &mut work).unwrap();
    let mut compares = 0;
    let mut branches = 0;
    let mut bools = 0;
    let mut observed = Vec::new();
    for expr in a.file().expressions() {
        let fact = a.fact(expr).unwrap();
        let node = ir.node(Id(expr.index()));
        assert_eq!(node.span, expr.span());
        assert_eq!(node.judgment, fact.judgment);
        assert_eq!(node.scope, fact.scope);
        match expr.kind() {
            Expression::Bool(value) => {
                assert!(matches!(node.op, Op::Bool(v) if v == value));
                assert_eq!(
                    a.graph().resolve(fact.judgment.ty, &mut 64).unwrap().1,
                    Shape::Bool
                );
                bools += 1;
                observed.push(format!("bool:{value}:{:?}", node.span));
            }
            Expression::Compare(left, op, right) => {
                let Op::Compare {
                    left: l,
                    right: r,
                    comparison,
                    operator_start,
                    operator_end,
                    join,
                } = node.op
                else {
                    panic!()
                };
                assert_eq!(
                    (l, r, comparison),
                    (Id(left.index()), Id(right.index()), op.value)
                );
                assert_eq!((operator_start, operator_end), (op.span.start, op.span.end));
                assert_eq!(&source[operator_start..operator_end], op.value.spelling());
                let effect = a.effect(expr).unwrap();
                assert!(ptr::eq(join, join_of(a.graph(), effect)));
                assert_eq!(join.origin.source, a.revision());
                assert_eq!(join.origin.span, expr.span());
                assert_eq!(join.result.row(), fact.judgment.evaluation);
                assert_eq!(join.left, a.effect(left).unwrap());
                assert_eq!(join.right, a.effect(right).unwrap());
                assert_eq!(join.left.row(), a.fact(left).unwrap().judgment.evaluation);
                assert_eq!(join.right.row(), a.fact(right).unwrap().judgment.evaluation);
                assert_eq!(
                    a.graph().resolve(fact.judgment.ty, &mut 64).unwrap().1,
                    Shape::Bool
                );
                compares += 1;
                observed.push(format!(
                    "compare:{:?}:{operator_start}:{operator_end}:{}",
                    expr.span(),
                    slot(effect)
                ));
            }
            Expression::If(condition, yes, no) => {
                let Op::If {
                    condition: c,
                    yes: y,
                    no: n,
                    prefix,
                    join,
                } = node.op
                else {
                    panic!()
                };
                assert_eq!(
                    (c, y, n),
                    (Id(condition.index()), Id(yes.index()), Id(no.index()))
                );
                let effect = a.effect(expr).unwrap();
                assert!(ptr::eq(join, join_of(a.graph(), effect)));
                assert_eq!(join.origin.source, a.revision());
                assert_eq!(join.origin.span, expr.span());
                assert_eq!(join.result.row(), fact.judgment.evaluation);
                assert_eq!(join.right, a.effect(no).unwrap());
                let prefix_slot = slot(join.left);
                assert_ne!(prefix_slot, slot(effect));
                assert!(ptr::eq(prefix, &a.graph().joins()[prefix_slot]));
                assert_eq!(prefix.result, join.left);
                assert_eq!(prefix.origin.source, a.revision());
                assert_eq!(prefix.origin.span, expr.span().start..yes.span().end);
                assert_eq!(prefix.left, a.effect(condition).unwrap());
                assert_eq!(prefix.right, a.effect(yes).unwrap());
                assert_eq!(
                    prefix.left.row(),
                    a.fact(condition).unwrap().judgment.evaluation
                );
                assert_eq!(prefix.right.row(), a.fact(yes).unwrap().judgment.evaluation);
                assert_eq!(fact.judgment.ty, a.fact(yes).unwrap().judgment.ty);
                for child in [condition, yes, no] {
                    assert_eq!(a.fact(child).unwrap().scope, fact.scope);
                }
                branches += 1;
                observed.push(format!(
                    "if:{:?}:{}:{prefix_slot}:{}:{}:{}",
                    expr.span(),
                    slot(effect),
                    condition.index(),
                    yes.index(),
                    no.index()
                ));
            }
            _ => {}
        }
    }
    let extra = 2 * compares + 3 * branches;
    if exact_cost {
        assert_eq!(
            before - work,
            (a.bindings().len() + 2 * a.file().expression_count()) as u32 + extra
        );
    }
    observed.push(format!(
        "counts:{compares}:{branches}:{bools}:{}",
        before - work
    ));
    (before - work, observed)
}

#[test]
fn branch_ir_preserves_operator_spans_ordered_joins_and_static_effects() {
    for planner in PLANNERS {
        let (_, operators) = inspect(OPERATORS, planner, true);
        assert_eq!(
            operators
                .iter()
                .filter(|s| s.starts_with("compare:"))
                .count(),
            6
        );
        assert_eq!(
            operators.iter().filter(|s| s.starts_with("bool:")).count(),
            2
        );
        assert!(operators.iter().any(|s| s.starts_with("compare:")));
        assert_eq!(inspect(OPERATORS, planner, true).1, operators);

        let (_, constant) = inspect(CONSTANT, planner, true);
        assert!(constant.iter().any(|s| s.starts_with("if:")));
        assert_eq!(inspect(CONSTANT, planner, true).1, constant);

        let (_, effects) = inspect(EFFECTS, planner, false);
        let mut work = 1 << 20;
        let a = analyze(EFFECTS, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let body = ir.roots()[0].body;
        let inner = match ir.node(body).op {
            Op::Let(local, _) => ir.local(local).body,
            _ => body,
        };
        let Op::If { join, .. } = ir.node(inner).op else {
            panic!()
        };
        let mut found = Vec::new();
        labels(ir.graph, join.result.row(), &mut found);
        assert!(found.contains(&("output".into(), None)));
        assert!(found.contains(&("input".into(), None)));
        assert!(found.contains(&("suspend".into(), None)));
        assert!(found.contains(&("fail".into(), Some("ReadError".into()))));
        assert!(found.contains(&("fail".into(), Some("WriteError".into()))));
        assert_eq!(inspect(EFFECTS, planner, false).1, effects);
    }
    assert_eq!(
        inspect(OPERATORS, PLANNERS[0], true).1,
        inspect(OPERATORS, PLANNERS[1], true).1
    );
    assert_eq!(
        inspect(CONSTANT, PLANNERS[0], true).1,
        inspect(CONSTANT, PLANNERS[1], true).1
    );
    assert_eq!(
        inspect(EFFECTS, PLANNERS[0], false).1,
        inspect(EFFECTS, PLANNERS[1], false).1
    );
}

#[test]
fn branch_ir_work_and_allocation_failures_retry_exactly() {
    for planner in PLANNERS {
        let mut work = 1 << 20;
        let a = analyze(EFFECTS, planner, &mut work);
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
        for fail in [1, 2] {
            let mut work = cost;
            TRIAL.set(Some((0, fail)));
            let result = Program::build(&a, &mut work);
            let (requests, _) = TRIAL.take().unwrap();
            assert_eq!(requests, fail);
            assert_eq!(result.err(), Some(Failure::Allocation));
            let mut retry = cost;
            assert!(Program::build(&a, &mut retry).is_ok());
            assert_eq!(retry, 0);
        }
    }
}
