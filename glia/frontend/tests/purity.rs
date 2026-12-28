#[path = "fixtures/purity_cases.rs"]
mod cases;
#[path = "fixtures/purity_checks.rs"]
mod checks;

use glia_frontend::{
    analysis::{analyze_with_prelude_and_planning, Prelude},
    types::Planning,
};

#[test]
fn explicit_purity_under_both_planners() {
    for (case, source, expected) in cases::cases() {
        for planner in [Planning::Full, Planning::Guarded] {
            let mut work = 1 << 21;
            let prelude = Prelude {
                source: cases::PRELUDE,
                revision: 9,
                            contracts: &[],
            };
            let verdict =
                match analyze_with_prelude_and_planning(&source, 1, prelude, &mut work, planner) {
                    Ok(a) => {
                        checks::success(case, &a, &mut work);
                        "ok"
                    }
                    Err(failure) => checks::rejection(case, &source, failure),
                };
            assert_eq!(verdict, expected);
        }
    }
}

#[test]
fn pin_and_writer_batches_are_atomic_in_either_order() -> Result<(), glia_frontend::types::Error> {
    use glia_frontend::types::{Error, Graph, Initializer, Judgment, RowExpr, Shape};
    for planner in [Planning::Full, Planning::Guarded] {
        for policy in [
            Graph::reference,
            Graph::factoring,
            Graph::summarizing,
            Graph::covering,
            Graph::endpoints,
        ] {
            for pin_first in [true, false] {
                let mut graph = policy();
                let mut work = 4096;
                let mut tx = graph.begin_with_planning(&mut work, planner)?;
                let row = tx.unknown()?;
                let unit = tx.alloc(Shape::Unit)?;
                let empty = tx.concrete([], 0..1)?;
                let mark = tx.declaration()?;
                let joined = tx.join_constraint(empty, row, 0..1)?;
                let ty = tx.alloc(Shape::Arrow {
                    argument: unit,
                    latent: joined.row(),
                    result: unit,
                })?;
                let init = Judgment {
                    ty,
                    evaluation: empty,
                };
                let binding = tx.freeze(mark, Initializer::Other, init, 0..1)?;
                let live = tx.instantiate(binding, 0..1)?;
                if pin_first {
                    tx.pure(row, 1..2)?;
                }
                tx.commit()?;
                let before = graph.constraints().len();
                let mut stale = None;
                let mut cost = 4096;
                for attempt in 0..2 {
                    let mut budget = cost;
                    let mut tx = graph.begin_with_planning(&mut budget, planner)?;
                    let temporary = tx.instantiate(binding, 0..1)?;
                    let call = tx.call_effect(temporary.id)?;
                    tx.join_constraint(empty, call, 0..1)?;
                    if !pin_first {
                        tx.pure(row, 1..2)?;
                    }
                    let writer = tx.concrete([("fail", Some("Later"))], 3..4)?;
                    tx.equal(row, writer, 5..6)?;
                    let Err(Error::Conflict(c)) = tx.commit() else {
                        panic!()
                    };
                    assert_eq!(c.label.argument(), Some("Later"));
                    assert_eq!(c.pin().unwrap().origin.span, 1..2);
                    assert_eq!(c.required.span, 3..4);
                    assert_eq!(c.primary.span, 5..6);
                    if attempt == 0 {
                        cost -= budget;
                    } else {
                        assert_eq!(budget, 0);
                    }
                    assert_eq!(graph.constraints().len(), before);
                    assert_eq!(graph.initializer(binding)?.0, init);
                    assert_eq!(graph.instance(live.id)?, &live);
                    assert_eq!(graph.joins().len(), 1);
                    assert_eq!(graph.initializer_joins(binding)?[0].result, joined);
                    assert_eq!(graph.instance(temporary.id), Err(Error::InvalidHandle));
                    stale = Some(temporary.id);
                    assert!(matches!(graph.inspect(row, &mut work)?, RowExpr::Unknown));
                    assert!(matches!(
                        graph.inspect(writer, &mut work),
                        Err(Error::InvalidHandle)
                    ));
                }
                let mut tx = graph.begin_with_planning(&mut work, planner)?;
                let replacement = tx.instantiate(binding, 0..1)?;
                tx.commit()?;
                assert_eq!(graph.instance(replacement.id)?, &replacement);
                assert_eq!(graph.instance(stale.unwrap()), Err(Error::InvalidHandle));
                let mut tx = graph.begin_with_planning(&mut work, planner)?;
                let fresh = tx.concrete([("output", None)], 7..8)?;
                tx.equal(row, fresh, 9..10)?;
                let result = tx.commit();
                if pin_first {
                    let Err(Error::Conflict(c)) = result else {
                        panic!()
                    };
                    assert_eq!(c.pin().unwrap().origin.span, 1..2);
                } else {
                    result?;
                    let mut tx = graph.begin_with_planning(&mut work, planner)?;
                    tx.pure(row, 11..12)?;
                    let Err(Error::Conflict(c)) = tx.commit() else {
                        panic!()
                    };
                    assert_eq!(c.pin().unwrap().origin.span, 11..12);
                    assert_eq!(c.required.span, 7..8);
                    assert_eq!(graph.constraints().len(), 1);
                }
            }
        }
    }
    Ok(())
}
