use super::*;
use crate::{
    faults::TRIAL,
    ir,
    types::{Origin, Planning},
};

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
