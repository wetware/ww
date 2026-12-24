use super::*;
use crate::{
    faults::TRIAL,
    ir, parse_phrase,
    types::{JoinSource, Origin, Planning, Shape},
    ShortCircuitOperator,
};

fn short_expr<'a>(a: &'a Analysis<'_>) -> Expr<'a> {
    let main = a.file().definitions().next_back().unwrap().body;
    let Expression::Let(local, _) = main.kind() else {
        panic!()
    };
    local.body
}

#[test]
fn short_circuit_is_allocation_free_and_ir_unsupported_at_expression_span() {
    for planner in [Planning::Full, Planning::Guarded] {
        for op in ["||", "&&"] {
            let source = format!("let f a = a {op} a let main () = ()");
            let a = analyze_with_planning(&source, 1, &mut (1 << 21), planner).unwrap();
            let expr = a
                .file()
                .expressions()
                .find(|expr| matches!(expr.kind(), Expression::ShortCircuit(..)))
                .unwrap();
            let start = source.find(&format!("a {op} a")).unwrap();
            let site = Origin {
                source: 1,
                span: start..start + format!("a {op} a").len(),
            };
            assert_eq!(expr.span(), site.span);
            TRIAL.set(Some((0, 0)));
            for expression in a.file().expressions() {
                if matches!(expression.kind(), Expression::ShortCircuit(..)) {
                    let fact = a.fact(expression).unwrap();
                    assert!(a.effect(expression).is_some());
                    assert_eq!(
                        fact.judgment.evaluation,
                        a.effect(expression).unwrap().row()
                    );
                }
            }
            assert_eq!(TRIAL.take().unwrap().0, 0);
            assert_eq!(
                ir::Program::build(&a, &mut 10000).err(),
                Some(ir::Failure::Unsupported(site))
            );
        }
    }
}

#[test]
fn short_circuit_observation_preserves_operands_joins_and_missing_facts() {
    const PRELUDE: &str = "operation Test::right : unit -> bool !{suspend}";
    let source = "let f () = perform Test::right () let main () = let _ = false && f () in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let analyze = |work: &mut u32| {
            analyze_with_prelude_and_planning(
                source,
                17,
                Prelude {
                    source: PRELUDE,
                    revision: 23,
                },
                work,
                planner,
            )
            .unwrap()
        };
        let a = analyze(&mut (1 << 21));
        let expr = short_expr(&a);
        let Expression::ShortCircuit(left, op, right) = expr.kind() else {
            panic!()
        };
        let foreign_phrase = parse_phrase("false || true").unwrap();
        let crate::Phrase::Expression(foreign) = foreign_phrase.root() else {
            panic!()
        };
        TRIAL.set(Some((0, 0)));
        assert!(a.short_circuit(foreign).is_none());
        assert!(a.short_circuit(left).is_none());
        let mut steps = a.short_circuit(expr).unwrap();
        assert_eq!(steps.len(), 1);
        assert!(steps.get(usize::MAX).is_none());
        let step = steps.get(0).unwrap();
        assert_eq!(step.expr.span(), expr.span());
        assert_eq!(step.span, expr.span());
        assert_eq!(&source[step.span.clone()], "false && f ()");
        assert_eq!(step.kind, ShortCircuitOperator::And);
        assert_eq!(step.operator_span, op.span);
        assert_eq!(&source[step.operator_span.clone()], "&&");
        assert_eq!(step.left.span(), left.span());
        assert_eq!(step.right.span(), right.span());
        assert_eq!(step.left_judgment, a.fact(left).unwrap().judgment);
        assert_eq!(step.right_judgment, a.fact(right).unwrap().judgment);
        assert_eq!(step.result, a.fact(expr).unwrap().judgment);
        assert_eq!(
            a.graph().resolve(step.result.ty, &mut 100).unwrap().1,
            Shape::Bool
        );
        assert_eq!(step.left_effect, a.effect(left).unwrap());
        assert_eq!(step.right_effect, a.effect(right).unwrap());
        let JoinSource::Join { index, .. } = a.effect(expr).unwrap().source() else {
            panic!()
        };
        let join = &a.graph().joins()[index as usize];
        assert!(std::ptr::eq(step.join, join));
        assert_eq!(
            (join.left, join.right, join.result),
            (step.left_effect, step.right_effect, a.effect(expr).unwrap())
        );
        assert_eq!(join.origin.span, expr.span());
        assert_eq!(step.prefix, a.effect(expr).unwrap());
        let stage = a.stages(right).unwrap().next().unwrap().1;
        let Expression::Apply(callee, _) = right.kind() else {
            panic!()
        };
        assert_eq!(stage.callee, a.fact(callee).unwrap().judgment);
        assert_eq!(stage.result, step.right_judgment);
        assert_eq!(stage.span, right.span());
        let (_, f_binding) = a.definitions().next().unwrap();
        let reference = a.fact(callee).unwrap().reference.unwrap();
        assert_eq!(a.graph().instance(reference).unwrap().binding, f_binding.id);
        let first = steps.next().unwrap();
        assert_eq!(first.span, step.span);
        assert_eq!(steps.len(), 0);
        assert!(steps.next().is_none());
        assert!(steps.next_back().is_none());
        let mut backwards = a.short_circuit(expr).unwrap();
        assert_eq!(backwards.next_back().unwrap().span, expr.span());
        assert_eq!(backwards.len(), 0);
        assert_eq!(TRIAL.take().unwrap().0, 0);

        let mut missing = analyze(&mut (1 << 21));
        let index = short_expr(&missing).index();
        missing.tables.facts[index].as_mut().unwrap().detail = Detail::Ordinary;
        let expr = short_expr(&missing);
        assert!(missing.short_circuit(expr).is_none());

        let mut missing_child = analyze(&mut (1 << 21));
        let left_index = {
            let expr = short_expr(&missing_child);
            let Expression::ShortCircuit(left, _, _) = expr.kind() else {
                panic!()
            };
            left.index()
        };
        missing_child.tables.facts[left_index] = None;
        let expr = short_expr(&missing_child);
        assert!(missing_child.short_circuit(expr).is_none());
    }
}

#[test]
fn short_circuit_nested_dormant_spans_and_resource_failures() {
    for planner in [Planning::Full, Planning::Guarded] {
        for source in [
            "let f a = a || a || a let main () = ()",
            "let dormant a = a && a let main () = ()",
        ] {
            let a = analyze_with_planning(source, 1, &mut (1 << 21), planner).unwrap();
            let nodes: Vec<_> = a
                .file()
                .expressions()
                .filter(|expr| matches!(expr.kind(), Expression::ShortCircuit(..)))
                .collect();
            assert!(!nodes.is_empty());
            let Err(ir::Failure::Unsupported(origin)) = ir::Program::build(&a, &mut 10000) else {
                panic!("{source}")
            };
            assert_eq!(origin.source, 1);
            assert!(
                nodes.iter().any(|expr| expr.span() == origin.span),
                "{source}"
            );
            assert!(
                source[origin.span.clone()].contains("||")
                    || source[origin.span.clone()].contains("&&"),
                "{source}"
            );
        }
    }
    let source = "let f a = a || a let main () = ()";
    let a = analyze_with_planning(source, 1, &mut (1 << 21), Planning::Guarded).unwrap();
    let cost = (a.bindings().len() + a.file().expression_count()) as u32;
    assert_eq!(
        ir::Program::build(&a, &mut (cost - 1)).err(),
        Some(ir::Failure::WorkLimit)
    );
    let mut work = cost;
    TRIAL.set(Some((0, 1)));
    let result = ir::Program::build(&a, &mut work).err();
    TRIAL.set(None);
    assert_eq!(result, Some(ir::Failure::Allocation));
}
