use super::*;
use crate::{
    faults::TRIAL,
    types::{JoinSource, Shape},
};

use crate::arithmetic_cases as cases;

#[test]
fn complete_steps_without_allocation_or_foreign_handles() {
    for (name, src, expected) in cases::cases() {
        if expected != "checked" {
            continue;
        }
        let prelude = Prelude {
            source: cases::PRELUDE,
            revision: 9,
                    contracts: &[],
        };
        let foreign = parse_file(&src).unwrap();
        for planner in [Planning::Full, Planning::Guarded] {
            let a = analyze_with_prelude_and_planning(&src, 1, prelude, &mut (1 << 21), planner)
                .unwrap();
            TRIAL.set(Some((0, 0)));
            for expr in foreign.expressions() {
                assert!(a.arithmetic(expr).is_none());
            }
            for expr in a.file().expressions() {
                let (first, count) = match expr.kind() {
                    Expression::Negate(signs, first) => (first, signs.len()),
                    Expression::Infix(first, terms) => (first, terms.iter().len()),
                    _ => {
                        assert!(a.arithmetic(expr).is_none());
                        continue;
                    }
                };
                let fact = a.fact(expr).unwrap();
                assert!(fact.reference.is_none() && fact.binding.is_none());
                assert_eq!(
                    a.graph().resolve(fact.judgment.ty, &mut 4096).unwrap().1,
                    Shape::I32
                );
                let mut steps = a.arithmetic(expr).unwrap();
                assert_eq!(steps.len(), count);
                assert!(steps.get(usize::MAX).is_none());
                let mut acc = a.fact(first).unwrap().effect;
                for index in 0..count {
                    let step = steps.next().unwrap();
                    assert_eq!(step.effect, steps.get(index).unwrap().effect);
                    assert_eq!(steps.len(), count - index - 1);
                    match step.operand {
                        ArithmeticOperand::Expression(x) => {
                            assert_eq!(index, 0);
                            assert_eq!(x.index(), first.index());
                        }
                        ArithmeticOperand::Previous(i) => assert_eq!(i + 1, index),
                    }
                    match expr.kind() {
                        Expression::Negate(signs, _) => {
                            assert_eq!(step.operator, ArithmeticOperator::Negate);
                            assert_eq!(step.operator_span, signs[count - 1 - index]);
                            assert_eq!(step.span, step.operator_span.start..expr.span().end);
                            assert!(step.right.is_none());
                            assert_eq!(step.effect, acc);
                        }
                        Expression::Infix(_, terms) => {
                            let (op, rhs) = terms.get(index).unwrap();
                            assert_eq!(step.operator, ArithmeticOperator::Infix(op.value));
                            assert_eq!(step.operator_span, op.span);
                            assert_eq!(step.right.unwrap().index(), rhs.index());
                            assert_eq!(step.span, expr.span().start..rhs.span().end);
                            let JoinSource::Join { index: slot, .. } = step.effect.source() else {
                                panic!()
                            };
                            let join = &a.graph().joins()[slot as usize];
                            assert_eq!(join.origin.span, step.span);
                            assert_eq!(join.left, acc);
                            assert_eq!(join.right, a.fact(rhs).unwrap().effect);
                            assert_eq!(join.result, step.effect);
                        }
                        _ => unreachable!(),
                    }
                    assert_eq!(step.result.ty, fact.judgment.ty);
                    assert_eq!(step.result.evaluation, step.effect.row());
                    acc = step.effect;
                }
                assert_eq!(acc, fact.effect, "{name}");
                assert!(steps.next().is_none());
                assert!(steps.get(count).is_none());
                let mut again = a.arithmetic(expr).unwrap();
                assert_eq!(again.next_back().unwrap().result, fact.judgment);
                assert_eq!(again.len(), count - 1);
                assert_eq!(steps.get(count - 1).unwrap().effect, fact.effect);
            }
            assert_eq!(TRIAL.take().unwrap().0, 0, "{name}");
        }
    }
}

#[test]
fn calls_keep_their_own_occurrences_in_evaluation_order() {
    let src = "let mark x = x let main () = let _ = mark 1 - mark 2 * mark 3 - mark 4 in ()";
    let a = analyze(src, 1, &mut 4096).unwrap();
    let calls: Vec<_> = a
        .graph()
        .joins()
        .iter()
        .filter_map(|j| {
            let JoinSource::Call(id) = j.right.source() else {
                return None;
            };
            Some((id, &src[j.origin.span.clone()]))
        })
        .collect();
    assert_eq!(
        calls.iter().map(|c| c.1).collect::<Vec<_>>(),
        ["mark 1", "mark 2", "mark 3", "mark 4"]
    );
    for (i, c) in calls.iter().enumerate() {
        assert!(calls[..i].iter().all(|other| other.0 != c.0));
    }
}

#[test]
fn deep_grouping_and_long_sign_runs_use_bounded_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let n = 2048;
            let src = format!(
                "let f x = {}{}x{} let main () = ()",
                "-".repeat(n),
                "x + (".repeat(n),
                ")".repeat(n)
            );
            let mut work = 1 << 21;
            let a = analyze(&src, 1, &mut work).unwrap();
            assert_eq!(a.tables.join_indices.len(), n);
            let signs = a
                .file()
                .expressions()
                .find_map(|e| match e.kind() {
                    Expression::Negate(_, _) => a.arithmetic(e),
                    _ => None,
                })
                .unwrap();
            assert_eq!(signs.len(), n);
            assert!(signs.get(n - 1).is_some());
            let spent = (1 << 21) - work;
            assert!(matches!(
                analyze(&src, 1, &mut (spent - 1)),
                Err(Failure::Resource(Error::WorkLimit))
            ));
            assert!(analyze(&src, 1, &mut { spent }).is_ok());
        })
        .unwrap()
        .join()
        .unwrap();
}
