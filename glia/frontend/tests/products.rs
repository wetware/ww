//! Binary product types at the graph boundary. No source expressions required.
use glia_frontend::types::{
    Shape::{Arrow, Pair, Unit, Variable},
    *,
};

#[path = "fixtures/faults.rs"]
mod faults;
use faults::TRIAL;

const POLICIES: [fn() -> Graph; 5] = [
    Graph::reference,
    Graph::factoring,
    Graph::summarizing,
    Graph::covering,
    Graph::endpoints,
];

fn fields(tx: &mut Transaction<'_>, ty: Ty) -> Result<(Ty, Ty), Error> {
    let Pair(left, right) = tx.resolve(ty)?.1 else {
        panic!("expected pair")
    };
    Ok((left, right))
}

fn arrow(tx: &mut Transaction<'_>, t: Ty, latent: Row) -> Result<Ty, Error> {
    tx.alloc(Arrow {
        argument: t,
        result: t,
        latent,
    })
}

#[test]
fn both_edges_are_checked_and_cycles_roll_back() -> Result<(), Error> {
    let mut g = Graph::default();
    let mut work = 4096;
    let stale = g.begin(&mut work)?.alloc(Variable)?;
    let foreign = Graph::default().begin(&mut work)?.alloc(Variable)?;
    let mut tx = g.begin(&mut work)?;
    let x = tx.alloc(Variable)?;
    let y = tx.alloc(Variable)?;
    let unit = tx.alloc(Unit)?;
    let left = tx.alloc(Pair(x, unit))?;
    let right = tx.alloc(Pair(unit, x))?;
    let both = tx.alloc(Pair(x, y))?;
    let cycle = tx.alloc(Pair(y, right))?;
    tx.commit()?;

    for bad in [stale, foreign] {
        for shape in [Pair(x, bad), Pair(bad, x)] {
            let mut tx = g.begin(&mut work)?;
            assert_eq!(tx.alloc(shape), Err(Error::InvalidHandle));
            assert_eq!(tx.commit(), Err(Error::InvalidHandle));
        }
    }
    // The last equation first equates x and y. Only then is y = (unit, x) cyclic.
    for (a, b) in [(x, left), (x, right), (both, cycle)] {
        let mut tx = g.begin(&mut work)?;
        assert_eq!(tx.unify(a, b, 0..1), Err(Error::InfiniteType));
        assert_eq!(tx.commit(), Err(Error::InfiniteType));
        assert_eq!(g.resolve(x, &mut work)?, (x, Variable));
        assert_eq!(g.resolve(y, &mut work)?, (y, Variable));
    }
    Ok(())
}

#[test]
fn ordered_fields_preserve_sharing_within_each_alias_instance() -> Result<(), Error> {
    for make in POLICIES {
        for planner in [Planning::Full, Planning::Guarded] {
            let mut g = make();
            let mut work = 4096;
            let mut tx = g.begin_with_planning(&mut work, planner)?;
            let evaluation = tx.concrete([], 0..1)?;
            let start = tx.declaration()?;
            let x = tx.alloc(Variable)?;
            let y = tx.alloc(Variable)?;
            let xy = tx.alloc(Pair(x, y))?;
            let xx = tx.alloc(Pair(x, x))?;
            let ty = tx.alloc(Pair(xy, xx))?;
            let id = tx.freeze(
                start,
                Initializer::Function,
                Judgment { ty, evaluation },
                1..2,
            )?;
            let alias = tx.alias(id, 2..3)?;
            // A later merge must not rewrite the frozen shape.
            tx.unify(x, y, 3..4)?;
            let a = tx.instantiate(alias, 4..5)?;
            let b = tx.instantiate(id, 5..6)?;
            let i = tx.alloc(Shape::I32)?;
            let u = tx.alloc(Unit)?;
            for (instance, first, second) in [(&a, i, u), (&b, u, i)] {
                let (distinct, shared) = fields(&mut tx, instance.ty)?;
                let (l, r) = fields(&mut tx, distinct)?;
                assert_ne!(l, r);
                assert_eq!(fields(&mut tx, shared)?, (l, l));
                tx.unify(l, first, 6..7)?;
                tx.unify(r, second, 7..8)?;
            }
            tx.commit()?;
            for instance in [a, b] {
                let mut view = g.correspondence(instance.id, &mut work)?;
                assert_eq!(view.declaration(), id);
                let mut slots = Vec::new();
                view.visit(|item| {
                    if let Mapping::Type {
                        original,
                        fresh,
                        frozen,
                    } = item
                    {
                        slots.push((original, fresh, frozen));
                    }
                })?;
                assert_eq!(
                    slots.iter().map(|s| s.0).collect::<Vec<_>>(),
                    [x, y, xy, xx, ty]
                );
                assert_eq!(slots[2].2, Pair(x, y));
                assert_eq!(slots[3].2, Pair(x, x));
                assert_eq!(
                    g.resolve(instance.ty, &mut work)?.1,
                    Pair(slots[2].1, slots[3].1)
                );
                let mixed = slots[2].1;
                let shared = slots[3].1;
                let mut tx = g.begin(&mut work)?;
                assert!(matches!(
                    tx.unify(shared, mixed, 8..9),
                    Err(Error::Mismatch { .. })
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn left_refinement_and_latent_equation_rollback_on_right_mismatch() -> Result<(), Error> {
    let mut g = Graph::default();
    let mut work = 1024;
    let mut tx = g.begin(&mut work)?;
    let x = tx.alloc(Variable)?;
    let i = tx.alloc(Shape::I32)?;
    let u = tx.alloc(Unit)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let f = arrow(&mut tx, x, a)?;
    let h = arrow(&mut tx, i, b)?;
    let lhs = tx.alloc(Pair(f, i))?;
    let rhs = tx.alloc(Pair(h, u))?;
    let wrong = tx.alloc(Pair(u, u))?;
    let variable = tx.alloc(Pair(x, u))?;
    let ints = tx.alloc(Pair(i, i))?;
    tx.commit()?;
    let mut tx = g.begin(&mut work)?;
    let mismatch = Error::Mismatch {
        expected: Constructor::Unit,
        actual: Constructor::I32,
    };
    assert_eq!(tx.unify(variable, ints, 0..1), Err(mismatch.clone()));
    assert_eq!(tx.commit(), Err(mismatch));
    assert_eq!(g.resolve(x, &mut work)?, (x, Variable));
    let mut tx = g.begin(&mut work)?;
    assert_eq!(
        tx.unify(lhs, wrong, 1..2),
        Err(Error::Mismatch {
            expected: Constructor::Function,
            actual: Constructor::Unit
        })
    );
    drop(tx);
    let mut tx = g.begin(&mut work)?;
    let error = tx.unify(lhs, rhs, 2..3).unwrap_err();
    assert_eq!(
        error,
        Error::Mismatch {
            expected: Constructor::I32,
            actual: Constructor::Unit
        }
    );
    assert_eq!(
        tx.constraints(),
        &[RowEquality {
            left: a,
            right: b,
            origin: (2..3).into()
        }]
    );
    assert_eq!(tx.commit(), Err(error));
    assert!(g.constraints().is_empty());
    assert_eq!(g.resolve(x, &mut work)?, (x, Variable));
    assert_eq!(g.resolve(rhs, &mut work)?.0, rhs);
    Ok(())
}

#[test]
fn late_capture_through_either_field_keeps_union_operands() -> Result<(), Error> {
    for make in POLICIES {
        for planner in [Planning::Full, Planning::Guarded] {
            for reverse in [false, true] {
                let mut g = make();
                let mut work = 4096;
                let mut tx = g.begin_with_planning(&mut work, planner)?;
                let older = tx.alloc(Variable)?;
                let unit = tx.alloc(Unit)?;
                let evaluation = tx.concrete([], 0..1)?;
                let start = tx.declaration()?;
                let x = tx.alloc(Variable)?;
                let a = tx.unknown()?;
                let b = tx.unknown()?;
                let latent = tx.union(a, b, 1..2)?;
                let captured = arrow(&mut tx, x, latent)?;
                let fresh = tx.alloc(Variable)?;
                // Expose the type and a union operand independently of the older root.
                let local = arrow(&mut tx, fresh, a)?;
                let (outside, ty) = if reverse {
                    (tx.alloc(Pair(unit, captured))?, tx.alloc(Pair(local, x))?)
                } else {
                    (tx.alloc(Pair(captured, unit))?, tx.alloc(Pair(x, local))?)
                };
                if reverse {
                    tx.unify(older, outside, 2..3)?;
                } else {
                    tx.unify(outside, older, 2..3)?;
                }
                let id = tx.freeze(
                    start,
                    Initializer::Function,
                    Judgment { ty, evaluation },
                    3..4,
                )?;
                let outer = tx.declaration()?;
                let instance = tx.instantiate(id, 4..5)?;
                let (left, right) = fields(&mut tx, instance.ty)?;
                let (shared, copy) = if reverse {
                    (right, left)
                } else {
                    (left, right)
                };
                assert_eq!(shared, x);
                let Arrow {
                    argument, latent, ..
                } = tx.resolve(copy)?.1
                else {
                    unreachable!()
                };
                assert_ne!(argument, fresh);
                assert_eq!(latent, a);
                // Replaying the enclosing declaration must preserve the same
                // captures while freshening the inner use's private argument.
                let wrapper = tx.freeze(
                    outer,
                    Initializer::Function,
                    Judgment {
                        ty: instance.ty,
                        evaluation,
                    },
                    5..6,
                )?;
                let replay = tx.instantiate(wrapper, 6..7)?;
                let (l, r) = fields(&mut tx, replay.ty)?;
                let (shared, copied) = if reverse { (r, l) } else { (l, r) };
                assert_eq!(shared, x);
                let Arrow {
                    argument: new,
                    latent,
                    ..
                } = tx.resolve(copied)?.1
                else {
                    unreachable!()
                };
                assert_ne!(new, argument);
                assert_eq!(latent, a);
                tx.commit()?;
                let mut view = g.correspondence(instance.id, &mut work)?;
                assert_eq!(view.type_slot(x)?, Some(Slot::Captured));
                assert_eq!(view.type_slot(fresh)?, Some(Slot::Fresh(argument)));
                assert_eq!(view.row_slot(a)?, Some(Slot::Captured));
                assert_eq!(view.type_slot(unit)?, None);
                let mut view = g.correspondence(replay.id, &mut work)?;
                assert_eq!(view.type_slot(x)?, Some(Slot::Captured));
                assert_eq!(view.type_slot(argument)?, Some(Slot::Fresh(new)));
                assert_eq!(view.row_slot(a)?, Some(Slot::Captured));
                let mut nested = vec![];
                view.nested(|child, range| nested.push((child.id, range)))?;
                assert_eq!(nested, [(instance.id, 0..0)]);
            }
        }
    }
    Ok(())
}

#[test]
fn shared_and_independent_latent_rows_admit_exactly_the_expected_assignments() -> Result<(), Error>
{
    for make in POLICIES {
        for planner in [Planning::Full, Planning::Guarded] {
            for (shared, capture_left) in [(false, false), (true, false), (false, true)] {
                let mut g = make();
                let mut work = 100_000;
                let mut tx = g.begin_with_planning(&mut work, planner)?;
                let unit = tx.alloc(Unit)?;
                let i = tx.alloc(Shape::I32)?;
                let evaluation = tx.concrete([], 0..1)?;
                let ambient = tx.unknown()?;
                let start = tx.declaration()?;
                let a = if capture_left { ambient } else { tx.unknown()? };
                let b = if shared { a } else { tx.unknown()? };
                let f = arrow(&mut tx, unit, a)?;
                let h = arrow(&mut tx, i, b)?;
                let ty = tx.alloc(Pair(f, h))?;
                let id = tx.freeze(
                    start,
                    Initializer::Function,
                    Judgment { ty, evaluation },
                    1..2,
                )?;
                let one = tx.instantiate(id, 2..3)?;
                let two = tx.instantiate(id, 3..4)?;
                tx.commit()?;
                // Each bit chooses one of two labels introduced after freezing.
                // Match whole products so dropping either equation changes admission.
                for mask in 0u8..16 {
                    let mut tx = g.begin(&mut work)?;
                    let labels = [
                        tx.concrete([("input", None)], 4..5)?,
                        tx.concrete([("output", None)], 5..6)?,
                    ];
                    for (n, instance) in [&one, &two].into_iter().enumerate() {
                        let bits = mask >> (2 * n);
                        let left = arrow(&mut tx, unit, labels[usize::from(bits & 1)])?;
                        let right = arrow(&mut tx, i, labels[usize::from((bits >> 1) & 1)])?;
                        let target = tx.alloc(Pair(left, right))?;
                        tx.unify(instance.ty, target, 6..7)?;
                    }
                    assert_eq!(tx.constraints().len(), 4);
                    // A shared local connects siblings within each instance.
                    // A capture connects the left fields across instances.
                    let siblings_agree = (mask ^ (mask >> 1)) & 0b0101 == 0;
                    let lefts_agree = (mask ^ (mask >> 2)) & 1 == 0;
                    if (shared && !siblings_agree) || (capture_left && !lefts_agree) {
                        assert!(matches!(tx.probe(), Err(Error::Conflict(_))));
                    } else {
                        tx.probe()?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn pin_on_second_component_survives_alias_replay() -> Result<(), Error> {
    for make in POLICIES {
        for planner in [Planning::Full, Planning::Guarded] {
            let mut g = make();
            let mut work = 4096;
            let mut tx = g.begin_with_planning(&mut work, planner)?;
            let unit = tx.alloc(Unit)?;
            let evaluation = tx.concrete([], 0..1)?;
            let start = tx.declaration()?;
            let a = tx.unknown()?;
            let b = tx.unknown()?;
            tx.pure(b, 1..2)?;
            let left = arrow(&mut tx, unit, a)?;
            let right = arrow(&mut tx, unit, b)?;
            let ty = tx.alloc(Pair(left, right))?;
            let id = tx.freeze(
                start,
                Initializer::Function,
                Judgment { ty, evaluation },
                2..3,
            )?;
            let alias = tx.alias(id, 3..4)?;
            let instance = tx.instantiate(alias, 4..5)?;
            tx.commit()?;
            for pinned in [false, true] {
                let mut tx = g.begin(&mut work)?;
                let write = tx.concrete([("output", None)], 5..6)?;
                let writer = arrow(&mut tx, unit, write)?;
                let pure = arrow(&mut tx, unit, evaluation)?;
                let target = tx.alloc(if pinned {
                    Pair(pure, writer)
                } else {
                    Pair(writer, pure)
                })?;
                tx.unify(instance.ty, target, 6..7)?;
                if !pinned {
                    tx.probe()?;
                    continue;
                }
                let Err(Error::Conflict(c)) = tx.commit() else {
                    panic!("missing product conflict")
                };
                assert_eq!(c.label.name(), "output");
                assert_eq!(c.primary.span, 6..7);
                assert_eq!(c.required.span, 5..6);
                let pin = c.pin().unwrap();
                assert!(!pin.multiple);
                assert_eq!(pin.origin.span, 1..2);
                let proof = pin.replay.as_ref().unwrap();
                assert_eq!(c.absence[0].replay.as_ref(), Some(proof));
                assert_eq!(c.absence[0].origin, c.primary);
                assert_eq!(c.absence[1].origin, pin.origin);
                assert_eq!(
                    (proof.declaration, proof.binding, proof.instance),
                    (id, alias, instance.id)
                );
                assert_eq!(proof.usage.span, 4..5);
            }
        }
    }
    Ok(())
}

fn seed(make: fn() -> Graph) -> Result<(Graph, Ty), Error> {
    let mut g = make();
    let mut work = 32;
    let mut tx = g.begin(&mut work)?;
    let older = tx.alloc(Variable)?;
    tx.commit()?;
    Ok((g, older))
}

fn trial(
    g: &mut Graph,
    planning: Planning,
    older: Ty,
    work: &mut u32,
    stale: &mut Option<Ty>,
) -> Result<InstanceId, Error> {
    let mut tx = g.begin_with_planning(work, planning)?;
    let unit = tx.alloc(Unit)?;
    *stale = Some(unit);
    let evaluation = tx.concrete([], 0..1)?;
    let start = tx.declaration()?;
    let x = tx.alloc(Variable)?;
    let row = tx.unknown()?;
    tx.pure(row, 1..2)?;
    let f = arrow(&mut tx, x, row)?;
    let ty = tx.alloc(Pair(x, f))?;
    let id = tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        2..3,
    )?;
    let instance = tx.instantiate(id, 3..4)?;
    *stale = Some(instance.ty);
    let empty = arrow(&mut tx, unit, evaluation)?;
    let target = tx.alloc(Pair(older, empty))?;
    tx.unify(instance.ty, target, 4..5)?;
    tx.concrete([("late", None)], 5..6)?;
    tx.commit()?;
    Ok(instance.id)
}

#[test]
fn product_faults_restore_older_refinements_and_retry_at_exact_cost() -> Result<(), Error> {
    let mut totals = (0, 0);
    for make in POLICIES {
        for planner in [Planning::Full, Planning::Guarded] {
            let (mut baseline, older) = seed(make)?;
            let mut work = 4096;
            TRIAL.set(Some((0, 0)));
            let result = trial(&mut baseline, planner, older, &mut work, &mut None);
            let (requests, _) = TRIAL.take().unwrap();
            result?;
            let cost = 4096 - work;
            totals.0 += requests;
            totals.1 += cost;
            for (fail, mut budget) in (1..=requests)
                .map(|i| (i, cost))
                .chain((0..cost).map(|n| (0, n)))
            {
                let (mut g, older) = seed(make)?;
                let mut stale = None;
                TRIAL.set(Some((0, fail)));
                let result = trial(&mut g, planner, older, &mut budget, &mut stale);
                TRIAL.set(None);
                if fail == 0 {
                    assert_eq!(result, Err(Error::WorkLimit));
                    assert_eq!(budget, 0);
                } else {
                    assert_eq!(result, Err(Error::Allocation));
                }
                assert!(g.constraints().is_empty());
                assert_eq!(g.resolve(older, &mut 10)?, (older, Variable));
                let mut exact = cost;
                let id = trial(&mut g, planner, older, &mut exact, &mut None)?;
                assert_eq!(exact, 0);
                assert_eq!(g.resolve(older, &mut 10)?.1, Unit);
                assert_eq!(g.constraints().len(), baseline.constraints().len());
                g.correspondence(id, &mut 10)?;
                if let Some(t) = stale {
                    assert_eq!(g.resolve(t, &mut 10), Err(Error::InvalidHandle));
                }
            }
        }
    }
    eprintln!(
        "product retry cuts: {} allocations, {} work budgets",
        totals.0, totals.1
    );
    Ok(())
}
