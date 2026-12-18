//! Exercise the same public observations under both planners and every replay policy.
use glia_frontend::types::{Initializer::*, *};

const POLICIES: [fn() -> Graph; 5] = [
    Graph::reference,
    Graph::factoring,
    Graph::summarizing,
    Graph::covering,
    Graph::endpoints,
];

fn arrow(tx: &mut Transaction<'_>, argument: Ty, latent: Row, result: Ty) -> Result<Ty, Error> {
    tx.alloc(Shape::Arrow {
        argument,
        latent,
        result,
    })
}

fn parts(tx: &mut Transaction<'_>, ty: Ty) -> Result<(Ty, Row, Ty), Error> {
    let Shape::Arrow {
        argument,
        latent,
        result,
    } = tx.resolve(ty)?.1
    else {
        panic!("expected arrow")
    };
    Ok((argument, latent, result))
}

#[test]
fn late_refinement_captures_both_operands_relative_to_each_mark() -> Result<(), Error> {
    for make in POLICIES {
        for external in [false, true] {
            for old_wins in [false, true] {
                for planner in [Planning::Full, Planning::Guarded] {
                    nested(make(), planner, external, old_wins)?;
                }
            }
        }
    }
    Ok(())
}

fn nested(
    mut graph: Graph,
    planner: Planning,
    external: bool,
    old_wins: bool,
) -> Result<(), Error> {
    let mut work = 4096;
    let mut tx = graph.begin_with_planning(&mut work, planner)?;
    let evaluation = tx.concrete([], 0..1)?;
    // The weak root predates the inner mark, but may be local to the outer mark.
    let outer = (!external).then(|| tx.declaration()).transpose()?;
    let weak = tx.declaration()?;
    let ty = tx.alloc(Shape::Variable)?;
    let shared = tx.freeze(weak, Other, Judgment { ty, evaluation }, 1..2)?;
    let old = ty;
    let alias = tx.alias(shared, 1..2)?;
    let outer = match outer {
        Some(mark) => mark,
        None => tx.declaration()?,
    };
    let inner = tx.declaration()?;
    let leaf = tx.alloc(Shape::Variable)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let union = tx.union(a, b, 2..3)?;
    let local = arrow(&mut tx, leaf, union, leaf)?;
    let tail = arrow(&mut tx, leaf, b, local)?;
    let ty = arrow(&mut tx, leaf, a, tail)?;
    // Refine after both operands have been exposed. On a tie the first root wins.
    let weak_use = tx.instantiate(alias, 1..2)?;
    assert_eq!(weak_use.ty, old);
    let (winner, loser) = if old_wins { (old, local) } else { (local, old) };
    tx.unify(winner, loser, 3..4)?;
    assert_eq!(tx.resolve(old)?.0, winner);
    let id = tx.freeze(inner, Function, Judgment { ty, evaluation }, 1..2)?;
    // A shadowing binding at the same site must retain its own identity.
    let shadow = tx.alias(id, 1..2)?;
    let first = tx.instantiate(shadow, 1..2)?;
    let second = tx.instantiate(id, 1..2)?;
    let ty = first.ty;
    let wrapper = tx.freeze(outer, Function, Judgment { ty, evaluation }, 1..2)?;
    let call = tx.instantiate(wrapper, 1..2)?;
    let stats = tx.scheme_stats();
    if planner == Planning::Guarded {
        let declines = 1 + u32::from(external);
        assert_eq!((stats.guard_attempts, stats.guard_fallbacks), (2, declines));
        assert_eq!(
            (stats.guard_work, stats.guard_declined_work),
            (4, 2 * declines)
        );
    } else {
        assert_eq!(stats.guard_attempts, 0);
    }
    let (x, left, rest) = parts(&mut tx, call.ty)?;
    let (y, right, boundary) = parts(&mut tx, rest)?;
    assert_eq!(x, y);
    let (arg, latent, result) = parts(&mut tx, boundary)?;
    assert_eq!((arg, result), (x, x));
    assert_eq!(x == leaf, external);
    assert_eq!(left == a, external);
    assert_eq!(right == b, external);
    assert_eq!(latent == union, external);
    tx.commit()?;

    for child in [&first, &second] {
        let mut view = graph.correspondence(child.id, &mut work)?;
        assert_eq!(view.declaration(), id);
        assert_eq!(view.type_slot(winner)?, Some(Slot::Captured));
        assert_eq!(view.type_slot(leaf)?, Some(Slot::Captured));
        for row in [a, b] {
            assert_eq!(view.row_slot(row)?, Some(Slot::Captured));
        }
    }
    assert_eq!(graph.initializer(alias)?.2, Some(shared));
    assert_eq!(graph.initializer(shadow)?.2, Some(id));
    let mut view = graph.correspondence(call.id, &mut work)?;
    let mut nested = Vec::new();
    view.nested(|instance, range| nested.push((instance.id, range)))?;
    assert_eq!(
        nested,
        [(weak_use.id, 0..0), (first.id, 0..0), (second.id, 0..0)]
    );
    Ok(())
}

#[test]
fn local_fixed_row_and_captured_pin_preserve_replay_order_and_conflict() -> Result<(), Error> {
    for make in POLICIES {
        for planner in [Planning::Full, Planning::Guarded] {
            let mut graph = make();
            let mut work = 4096;
            let mut tx = graph.begin_with_planning(&mut work, planner)?;
            let old = tx.alloc(Shape::I32)?;
            let evaluation = tx.concrete([], 0..1)?;
            let source = tx.declaration()?;
            let row = tx.unknown()?;
            tx.pure(row, 1..2)?;
            let ty = arrow(&mut tx, old, row, old)?;
            let id = tx.freeze(source, Function, Judgment { ty, evaluation }, 2..3)?;
            let alias = tx.alias(id, 3..4)?;
            let prior = tx.instantiate(alias, 4..5)?;
            let (_, captured, _) = parts(&mut tx, prior.ty)?;

            // This earlier merge would decline if the guard inspected the entire trail.
            let earlier = tx.alloc(Shape::Variable)?;
            tx.unify(old, earlier, 5..6)?;
            let start = tx.declaration()?;
            let local = tx.alloc(Shape::Variable)?;
            tx.unify(old, local, 5..6)?;
            let fixed = tx.concrete([], 6..7)?;
            let union = tx.union(captured, fixed, 7..8)?;
            let repeated = tx.union(union, union, 8..9)?;
            let leaf = tx.alloc(Shape::Variable)?;
            let tail = arrow(&mut tx, local, repeated, leaf)?;
            let ty = arrow(&mut tx, leaf, union, tail)?;
            let binding = tx.freeze(start, Function, Judgment { ty, evaluation }, 9..10)?;
            let usage = tx.instantiate(binding, 10..11)?;
            let (fresh, a, next) = parts(&mut tx, usage.ty)?;
            let (arg, b, result) = parts(&mut tx, next)?;
            assert_eq!((arg, result), (old, fresh));
            let stats = tx.scheme_stats();
            if planner == Planning::Guarded {
                // A no-new-rows gate would decline the second declaration.
                assert_eq!((stats.guard_attempts, stats.guard_fallbacks), (2, 1));
                assert_eq!((stats.guard_work, stats.guard_declined_work), (3, 1));
            }
            tx.commit()?;

            let mut view = graph.correspondence(usage.id, &mut work)?;
            assert_eq!(view.type_slot(old)?, Some(Slot::Captured));
            assert_eq!(view.row_slot(captured)?, Some(Slot::Captured));
            assert_eq!(view.row_slot(fixed)?, Some(Slot::Fixed));
            let mut types = Vec::new();
            let mut rows = Vec::new();
            view.visit(|item| match item {
                Mapping::Type {
                    original, fresh, ..
                } => types.push((original, fresh)),
                Mapping::Row { original, fresh } => rows.push((original, fresh)),
                _ => panic!("unexpected omission or obligation"),
            })?;
            assert_eq!(types, [(leaf, fresh), (tail, next), (ty, usage.ty)]);
            assert_eq!(rows, [(union, a), (repeated, b)]);

            let mut tx = graph.begin_with_planning(&mut work, planner)?;
            let write = tx.concrete([("fail", Some("WriteError"))], 11..12)?;
            tx.equal(b, write, 12..13)?;
            let Err(Error::Conflict(proof)) = tx.commit() else {
                panic!("lost captured pin")
            };
            assert_eq!(proof.primary, (12..13).into());
            assert_eq!(proof.required, (11..12).into());
            assert_eq!(
                (proof.label.name(), proof.label.argument()),
                ("fail", Some("WriteError"))
            );
            let pin = proof.pin().unwrap();
            assert_eq!(pin.origin, (1..2).into());
            assert!(!pin.multiple);
            let replay = pin.replay.as_ref().unwrap();
            assert_eq!(
                (replay.instance, replay.binding, replay.declaration),
                (prior.id, alias, id)
            );
            assert_eq!(replay.original, (1..2).into());
            assert_eq!(replay.declaration_origin, (2..3).into());
            assert_eq!(replay.binding_origin, (3..4).into());
            assert_eq!(replay.usage, (4..5).into());
            assert_eq!(proof.absence[0].replay.as_ref(), Some(replay));
        }
    }
    Ok(())
}

#[test]
fn unused_obligation_still_rejects_the_declaration() -> Result<(), Error> {
    for make in POLICIES {
        let check = |planner| {
            let mut graph = make();
            let mut work = 4096;
            let mut tx = graph.begin_with_planning(&mut work, planner)?;
            let start = tx.declaration()?;
            let ty = tx.alloc(Shape::Unit)?;
            let evaluation = tx.concrete([], 0..1)?;
            let output = tx.concrete([("output", None)], 1..2)?;
            tx.pure(output, 2..3)?;
            let id = tx.freeze(start, Function, Judgment { ty, evaluation }, 3..4)?;
            let Err(Error::Conflict(proof)) = tx.commit() else {
                panic!("unused obligation lost")
            };
            assert_eq!(graph.initializer(id), Err(Error::InvalidHandle));
            assert_eq!(proof.pin().unwrap().origin, (2..3).into());
            Ok::<_, Error>(proof)
        };
        assert_eq!(check(Planning::Full)?, check(Planning::Guarded)?);
    }
    Ok(())
}
