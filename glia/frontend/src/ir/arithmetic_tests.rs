use super::*;
use crate::analysis::{
    analyze_with_planning, analyze_with_prelude_and_planning, Analysis, ArithmeticOperand, Prelude,
};
use crate::types::{JoinSource, Planning};
use specialize::{Limits, Plan};

use crate::arithmetic_cases as cases;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

fn compare(a: &Analysis<'_>, ir: &Program<'_>) {
    let mut next = 0;
    for expr in a.file().expressions() {
        let id = Id(expr.index());
        let Some(observed) = a.arithmetic(expr) else {
            assert!(!matches!(ir.node(id).op, Op::Arithmetic { .. }));
            continue;
        };
        let Op::Arithmetic { first, start, end } = ir.node(id).op else {
            panic!()
        };
        assert_eq!(start, next);
        assert_eq!(end - start, observed.len());
        next = end;
        for (i, value) in observed.enumerate() {
            let step = &ir.steps[start + i];
            assert_eq!(step.owner, id);
            match value.operand {
                ArithmeticOperand::Expression(x) => assert_eq!((i, first), (0, Id(x.index()))),
                ArithmeticOperand::Previous(j) => assert_eq!(i, j + 1),
            }
            assert_eq!(step.right, value.right.map(|x| Id(x.index())));
            assert_eq!(step.operator, value.operator);
            assert_eq!(step.operator_span, value.operator_span);
            assert_eq!(step.span, value.span);
            assert_eq!(step.result, value.result);
            assert_eq!(step.effect, value.effect);
            if step.right.is_some() {
                let JoinSource::Join { index, .. } = step.effect.source() else {
                    panic!()
                };
                let join = &ir.graph.joins()[index as usize];
                assert_eq!(join.result, step.effect);
                assert_eq!(join.origin.span, step.span);
                if i > 0 {
                    assert_eq!(join.left, ir.steps[start + i - 1].effect);
                }
            }
        }
        assert_eq!(ir.steps[end - 1].result, a.fact(expr).unwrap().judgment);
    }
    assert_eq!(next, ir.steps.len());
}

#[test]
fn arithmetic_retains_checked_observations_and_rejects_other_features() {
    let cases = cases::cases();
    assert_eq!(cases.len(), 41);
    for planner in PLANNERS {
        for (name, src, expected) in &cases {
            let prelude = Prelude {
                source: cases::PRELUDE,
                revision: 9,
            };
            let mut work = 1 << 23;
            let checked = analyze_with_prelude_and_planning(src, 1, prelude, &mut work, planner);
            if *expected != "checked" {
                assert!(checked.is_err(), "{name}");
                continue;
            }
            let a = checked.unwrap();
            let ir = Program::build(&a, &mut work);
            if matches!(
                *name,
                "closed-pin"
                    | "ordered"
                    | "repeated"
                    | "operands"
                    | "callback"
                    | "returned"
                    | "caller"
                    | "partial"
                    | "wrap"
            ) {
                assert!(matches!(ir, Err(Failure::Unsupported(_))), "{name}");
                continue;
            }
            let ir = ir.unwrap();
            compare(&a, &ir);
            let plan = Plan::build(&ir, &mut work, Limits::default());
            if *name == "subtraction" {
                // A reference to the top-level value f would require a capture.
                let Err(specialize::Failure::Unsupported(site)) = plan else {
                    panic!()
                };
                assert_eq!(&src[site.span], "f");
            } else {
                plan.unwrap_or_else(|e| panic!("{name} {e:?}"));
            }
        }
    }
}

#[test]
fn arithmetic_occurrences_survive_equal_rows_and_nested_calls() {
    let source = "let mark x = x let main () = let _ = 1 + 2 + 3 in
        let _ = - -mark 7 in let _ = mark 1 - mark 2 * mark 3 - mark 4 in ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(source, 1, &mut 16384, planner).unwrap();
        let ir = Program::build(&a, &mut 4096).unwrap();
        compare(&a, &ir);
        let [one, two, inner, outer, product, sub, last] = ir.steps.as_slice() else {
            panic!()
        };
        assert_eq!(one.effect.row(), two.effect.row());
        assert_ne!(one.effect, two.effect);
        assert!(outer.operator_span.start < inner.operator_span.start);
        assert_eq!(outer.effect, inner.effect);
        let Op::Arithmetic { first, .. } = ir.node(inner.owner).op else {
            panic!()
        };
        let Op::Apply { effect, .. } = ir.node(first).op else {
            panic!()
        };
        assert_eq!(inner.effect, *effect);
        assert_eq!(sub.right, Some(product.owner));
        assert_eq!(last.owner, sub.owner);
        let plan = Plan::build(&ir, &mut 4096, Limits::default()).unwrap();
        let mut uses = Vec::new();
        let mut steps = Vec::new();
        for action in plan.ops {
            match action {
                specialize::Action::Call { instance, .. } => {
                    assert!(!uses.contains(&instance.id));
                    uses.push(instance.id);
                }
                specialize::Action::Arithmetic(s) => steps.push(s),
                _ => {}
            }
        }
        assert_eq!(uses.len(), 5);
        assert_eq!(steps.len(), ir.steps.len());
        for (action, original) in steps.into_iter().zip(&ir.steps) {
            assert!(std::ptr::eq(action, original));
        }
    }
}

#[test]
fn arithmetic_table_growth_and_work_fail_atomically() {
    let source = "let main () = let _ = (1 + 2) * (3 - 4) + (5 + 6) - - - - -7 in ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(source, 1, &mut 4096, planner).unwrap();
        let mut work = 4096;
        let expected = Program::build(&a, &mut work).unwrap();
        let cost = 4096 - work;
        let attempt = |mut work: u32, fail| {
            faults::DELTA.set(0);
            faults::TRIAL.set(Some((0, fail)));
            let result = Program::build(&a, &mut work).map(|p| {
                assert_eq!(p.steps, expected.steps);
                assert!(std::ptr::eq(p.graph, a.graph()));
            });
            let requests = faults::TRIAL.take().unwrap().0;
            assert_eq!(faults::DELTA.get(), 0);
            (result, work, requests)
        };
        let exact = attempt(cost, 0);
        assert_eq!(exact.0, Ok(()));
        assert_eq!(exact.1, 0);
        assert!(exact.2 >= 4); // definitions, nodes, initial steps and growth
        for fail in 1..=exact.2 {
            let (result, _, count) = attempt(cost, fail);
            assert_eq!((result, count), (Err(Failure::Allocation), fail));
            assert_eq!(attempt(cost, 0), exact);
        }
        for cutoff in 0..cost {
            let (result, remaining, _) = attempt(cutoff, 0);
            assert_eq!((result, remaining), (Err(Failure::WorkLimit), 0));
            assert_eq!(attempt(cost, 0), exact);
        }
    }
}
