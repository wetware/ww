use super::*;
use crate::{
    faults::TRIAL,
    ir,
    types::{Planning, Shape},
};

#[test]
fn pipe_observation_is_ordered_allocation_free_and_ir_unsupported() {
    let source = "let inc x = x + 1 let run () = 1 | inc | inc let main () = let _ = run () in ()";
    let foreign = parse_file(source).unwrap();
    for planner in [Planning::Full, Planning::Guarded] {
        let a = analyze_with_planning(source, 1, &mut (1 << 21), planner).unwrap();
        TRIAL.set(Some((0, 0)));
        for expr in foreign.expressions() {
            assert!(a.pipe(expr).is_none());
        }
        let mut seen = 0;
        for expr in a.file().expressions() {
            let count = match expr.kind() {
                Expression::Pipe(_, links) => links.len(),
                _ => {
                    assert!(a.pipe(expr).is_none());
                    continue;
                }
            };
            seen += 1;
            let fact = a.fact(expr).unwrap();
            let mut steps = a.pipe(expr).unwrap();
            assert_eq!(steps.len(), count);
            assert!(steps.get(usize::MAX).is_none());
            let mut prior = None;
            for index in 0..count {
                let step = steps.next().unwrap();
                assert_eq!(step.span, step.application.span);
                assert_eq!(
                    step.application.effect.row(),
                    step.application.result.evaluation
                );
                match (index, step.input) {
                    (0, PipeOperand::Expression(_)) => {}
                    (i, PipeOperand::Previous(p)) if i > 0 && p + 1 == i => {}
                    _ => panic!(),
                }
                if let Some(prior) = prior {
                    assert_eq!(step.application.argument, prior);
                }
                prior = Some(step.application.result);
                let again = steps.get(index).unwrap();
                assert_eq!(again.application.result, step.application.result);
                assert_eq!(steps.len(), count - index - 1);
            }
            assert_eq!(prior, Some(fact.judgment));
            assert!(steps.next().is_none());
            assert_eq!(
                steps.get(count - 1).unwrap().application.result,
                fact.judgment
            );
        }
        assert!(seen > 0);
        assert_eq!(TRIAL.take().unwrap().0, 0);
        let pipe = a
            .file()
            .expressions()
            .find(|e| matches!(e.kind(), Expression::Pipe(..)))
            .unwrap();
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(origin)) if origin.span == pipe.span()
        ));
        let shape = a
            .graph()
            .resolve(a.fact(pipe).unwrap().judgment.ty, &mut 100)
            .unwrap()
            .1;
        assert_eq!(shape, Shape::I32);
    }
}
