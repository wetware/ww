use super::*;
use crate::types::{Initializer, Judgment, RowExpr};

// Exercise the test-only checks against live substitution tables, including
// holes in both intervals and two uses sharing a transaction birth stamp.
#[test]
fn replay_matches_substitutions_before_and_after_refinement() -> Result<(), Error> {
    println!(
        "Use {} bytes, Bases {} bytes",
        size_of::<Use>(),
        size_of::<Bases>()
    );
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let exterior = tx.alloc(Shape::Variable)?;
    let older = tx.unknown()?;
    let evaluation = tx.concrete([], 0..1)?;
    tx.equal(older, evaluation, 0..1)?;
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    let start = tx.declaration()?;
    let hidden = tx.alloc(Shape::Variable)?;
    let late = tx.unknown()?;
    let boundary = tx.union(late, older, 1..2)?;
    let captured = tx.alloc(Shape::Arrow {
        argument: hidden,
        latent: boundary,
        result: hidden,
    })?;
    tx.unify(captured, exterior, 1..2)?;
    let x = tx.alloc(Shape::Variable)?;
    let unused = tx.alloc(Shape::Variable)?;
    let latent = tx.unknown()?;
    let unused_row = tx.unknown()?;
    let witness = tx.unknown()?;
    let repeated = tx.union(witness, witness, 2..3)?;
    let sum = tx.union(repeated, late, 3..4)?;
    let fail = tx.concrete([("fail", Some("WriteError"))], 4..5)?;
    tx.equal(sum, fail, 5..6)?;
    tx.equal(latent, older, 6..7)?;
    tx.pure(late, 7..8)?;
    let inner = tx.alloc(Shape::Arrow {
        argument: x,
        latent,
        result: x,
    })?;
    let shared = Shape::Arrow {
        argument: inner,
        latent: boundary,
        result: inner,
    };
    let pair = tx.alloc(shared)?;
    let ty = tx.alloc(Shape::Arrow {
        argument: exterior,
        latent: sum,
        result: pair,
    })?;
    let rhs = Judgment { ty, evaluation };
    let binding = tx.freeze(start, Initializer::Function, rhs, 8..9)?;
    let alias = tx.alias(binding, 9..10)?;
    let a = tx.instantiate(binding, 10..11)?;
    tx.alloc(Shape::Byte)?;
    tx.unknown()?;
    let b = tx.instantiate(alias, 11..12)?;
    tx.commit()?;

    assert_eq!(graph.initializer(binding)?, (rhs, &(8..9).into(), None));
    assert_eq!(graph.initializer(alias)?.2, Some(binding));
    let inspect = |graph: &Graph, instance: &Instance, work: &mut u32| -> Result<_, Error> {
        let mut view = graph.correspondence(instance.id, work)?;
        assert_eq!(view.declaration(), binding);
        assert_eq!(view.root(), Some(ty));
        let mut types = Vec::new();
        let mut rows = Vec::new();
        view.visit(|item| match item {
            Mapping::Type {
                original,
                fresh,
                frozen,
            } => types.push((original, fresh, frozen)),
            Mapping::RemovedRow { .. } => panic!("unexpected omission"),
            Mapping::Row { original, fresh } => rows.push((original, fresh)),
            Mapping::Equality(edge) => assert_eq!(edge.instance, instance),
        })?;
        assert_eq!(
            types.iter().map(|t| t.0).collect::<Vec<_>>(),
            [x, inner, pair, ty]
        );
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            [latent, witness, repeated, sum]
        );
        assert_eq!(types[0].2, Shape::Variable);
        assert_eq!(types[2].2, shared);
        assert_eq!(types[3].1, instance.ty);
        assert_eq!(view.type_slot(x)?, Some(Slot::Fresh(types[0].1)));
        assert_eq!(view.type_slot(captured)?, Some(Slot::Captured));
        // Stop at the captured arrow. Never infer membership from a hole.
        assert_eq!(view.type_slot(hidden)?, None);
        assert_eq!(view.type_slot(unused)?, None);
        assert_eq!(view.row_slot(unused_row)?, None);
        assert_eq!(view.row_slot(evaluation)?, None);
        assert_eq!(view.row_slot(fail)?, Some(Slot::Fixed));
        assert_eq!(view.row_slot(witness)?, Some(Slot::Fresh(rows[1].1)));
        for row in [boundary, late, older] {
            assert_eq!(view.row_slot(row)?, Some(Slot::Captured));
        }
        Ok((types, rows))
    };
    let first = inspect(&graph, &a, &mut work)?;
    let second = inspect(&graph, &b, &mut work)?;
    assert!(first.0.iter().all(|t| second.0.iter().all(|u| t.1 != u.1)));
    assert!(first.1.iter().all(|r| second.1.iter().all(|s| r.1 != s.1)));

    let mut tx = graph.begin(&mut work)?;
    let RowExpr::Fixed(mut labels, _) = tx.inspect(fail)? else {
        unreachable!()
    };
    let label = labels.next().unwrap();
    assert_eq!(
        (label.name(), label.argument()),
        ("fail", Some("WriteError"))
    );
    let unit = tx.alloc(Shape::Unit)?;
    tx.unify(x, unit, 12..13)?;
    for (types, rows) in [&first, &second] {
        let t = |i: usize| types[i].1;
        let r = |i: usize| rows[i].1;
        assert_eq!(
            tx.resolve(t(1))?.1,
            Shape::Arrow {
                argument: t(0),
                latent: r(0),
                result: t(0)
            }
        );
        assert_eq!(
            tx.resolve(t(2))?.1,
            Shape::Arrow {
                argument: t(1),
                latent: boundary,
                result: t(1)
            }
        );
        assert_eq!(
            tx.resolve(t(3))?.1,
            Shape::Arrow {
                argument: captured,
                latent: r(3),
                result: t(2)
            }
        );
        assert!(matches!(tx.inspect(r(2))?, RowExpr::Union(l, h, _) if (l, h) == (r(1), r(1))));
        assert!(matches!(tx.inspect(r(3))?, RowExpr::Union(l, h, _) if (l, h) == (r(2), late)));
        tx.unify(t(0), unit, 13..14)?;
    }
    tx.unify(a.ty, b.ty, 14..15)?;
    assert_eq!(tx.resolve(a.ty)?, tx.resolve(b.ty)?);
    assert_eq!(tx.resolve(x)?.1, Shape::Unit);
    tx.commit()?;
    assert_eq!(inspect(&graph, &a, &mut work)?, first);
    assert_eq!(inspect(&graph, &b, &mut work)?, second);
    Ok(())
}

#[test]
fn captured_root_and_invalid_slot_queries() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1024;
    let mut make = |graph: &mut Graph, keep: bool| {
        let mut tx = graph.begin(&mut work)?;
        let ty = tx.alloc(Shape::Variable)?;
        let start = tx.declaration()?;
        let evaluation = tx.unknown()?;
        tx.pure(evaluation, 1..2)?;
        let binding = tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            2..3,
        )?;
        let instance = tx.instantiate(binding, 3..4)?;
        if keep {
            tx.commit()?
        } else {
            tx.probe()?
        }
        Ok::<_, Error>((instance, evaluation))
    };
    let stale = make(&mut graph, false)?;
    let foreign = make(&mut Graph::default(), true)?;
    let (live, row) = make(&mut graph, true)?;
    let mut view = graph.correspondence(live.id, &mut work)?;
    for (instance, evaluation) in [stale, foreign] {
        assert_eq!(view.type_slot(instance.ty), Err(Error::InvalidHandle));
        assert_eq!(view.row_slot(evaluation), Err(Error::InvalidHandle));
    }
    // Lookup plus two queries at one validation and two entries each.
    for cap in [6, 7, 8] {
        let mut budget = cap;
        let mut view = graph.correspondence(live.id, &mut budget)?;
        assert_eq!(view.type_slot(live.ty)?, Some(Slot::Captured));
        let result = view.row_slot(row);
        if cap < 7 {
            assert_eq!(result, Err(Error::WorkLimit));
        } else {
            assert!(matches!(result?, Some(Slot::Fresh(_))));
            assert_eq!(budget, cap - 7);
        }
    }
    Ok(())
}

// Compare live substitutions for interleaved retained and removed indices.
// The second use of the same alias has no exposed result in the parent.
#[test]
fn nested_holes_preserve_source_order_and_alias_identity() -> Result<(), Error> {
    for (reference, mut graph) in [
        (true, Graph::reference()),
        (false, Graph::factoring()),
        (false, Graph::summarizing()),
        (false, Graph::covering()),
        (false, Graph::endpoints()),
    ] {
        let mut work = 100_000;
        let mut tx = graph.begin(&mut work)?;
        let unit = tx.alloc(Shape::Unit)?;
        let evaluation = tx.concrete([], 0..1)?;
        let output = tx.concrete([("output", None)], 0..1)?;
        let start = tx.declaration()?;
        let hidden = tx.unknown()?;
        tx.pure(hidden, 1..2)?;
        let latent = tx.unknown()?;
        tx.equal(latent, evaluation, 1..2)?;
        let repeated = tx.union(hidden, hidden, 1..2)?;
        tx.pure(repeated, 1..2)?;
        let private = tx.unknown()?;
        tx.equal(output, private, 1..2)?;
        let connected = tx.unknown()?;
        let joint = tx.union(connected, latent, 1..2)?;
        tx.pure(joint, 1..2)?;
        tx.pure(hidden, 1..2)?;
        let ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent,
            result: unit,
        })?;
        let leaf = tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            2..3,
        )?;
        let alias = tx.alias(leaf, 3..4)?;
        let name = tx.alias(alias, 3..4)?;
        let mark = tx.declaration()?;
        let first = tx.instantiate(name, 4..5)?;
        let second = tx.instantiate(name, 4..5)?;
        let name = tx.freeze(
            mark,
            Initializer::Function,
            Judgment {
                ty: first.ty,
                evaluation,
            },
            3..4,
        )?;
        let outer = tx.instantiate(name, 5..6)?;
        tx.commit()?;
        assert_eq!(graph.initializer(first.binding)?.2, Some(alias));
        assert_eq!(graph.initializer(alias)?.2, Some(leaf));
        assert_ne!(outer.binding, first.binding);
        let mut children = vec![];
        let mut outer_work = 512;
        let mut parent = graph.correspondence(outer.id, &mut outer_work)?;
        let n = if reference { 6 } else { 2 };
        parent.nested(|instance, range| children.push((instance.id, range)))?;
        assert_eq!(children, [(first.id, 0..n), (second.id, n..2 * n)]);
        let mut short = 2;
        assert_eq!(
            graph
                .correspondence(outer.id, &mut short)?
                .nested(|_, _| panic!("partial")),
            Err(Error::WorkLimit)
        );
        for (child, range) in children {
            let mut view = graph.correspondence(child, &mut work)?;
            assert_eq!(view.declaration(), leaf);
            assert_eq!(view.row_slot(output)?, Some(Slot::Fixed));
            for row in [hidden, repeated, private] {
                assert_eq!(view.row_slot(row)? == Some(Slot::Removed), !reference);
            }
            for row in [latent, connected, joint] {
                assert!(matches!(view.row_slot(row)?, Some(Slot::Fresh(_))));
            }
            let mut retained = range;
            for (ordinal, pin) in [true, false, true, false, true, true]
                .into_iter()
                .enumerate()
            {
                let present = reference || matches!(ordinal, 1 | 4);
                assert!(view.trace(ordinal, |edge| {
                    assert_eq!((edge.ordinal, edge.pin), (ordinal, pin));
                    assert_eq!(edge.original, &graph.constraints()[ordinal]);
                    assert_eq!(edge.replayed.is_some(), present);
                })?);
                if present {
                    let source = retained.next().unwrap();
                    let mut path = vec![];
                    assert!(parent.trace(source, |edge| path.push((
                        edge.instance.id,
                        edge.ordinal,
                        edge.replayed.is_some()
                    )))?);
                    assert_eq!(
                        path,
                        [
                            (outer.id, source, reference || child == first.id),
                            (child, ordinal, true)
                        ]
                    );
                }
            }
            assert!(retained.is_empty());
        }
    }
    Ok(())
}
