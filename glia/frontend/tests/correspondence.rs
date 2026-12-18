use glia_frontend::types::*;

// Two obligations with the same origin. Only the second is an explicit pin.
// The enclosing declarations forward both through a new alias at each level.
fn pinned(tx: &mut Transaction<'_>) -> Result<BindingId, Error> {
    let unit = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let start = tx.declaration()?;
    let latent = tx.unknown()?;
    let private = tx.unknown()?;
    tx.equal(latent, private, 1..2)?;
    tx.pure(latent, 1..2)?;
    let ty = tx.alloc(Shape::Arrow {
        argument: unit,
        latent,
        result: unit,
    })?;
    tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        2..3,
    )
}

#[test]
fn nested_aliases_trace_both_obligations_without_partial_output() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1 << 21;
    let mut tx = graph.begin(&mut work)?;
    let mut declaration = pinned(&mut tx)?;
    let evaluation = tx.concrete([], 3..4)?;
    let mut expected = Vec::new();
    for depth in 0..257 {
        let start = tx.declaration()?;
        let alias = tx.alias(declaration, 4..5)?;
        let instance = tx.instantiate(alias, 5 + depth..6 + depth)?;
        let ty = instance.ty;
        expected.push((instance, declaration));
        declaration = tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            6..7,
        )?;
    }
    tx.commit()?;
    let (outer, original) = expected.last().unwrap();
    let id = outer.id;
    let edges = graph.constraints();
    assert_eq!(edges.len(), 2 * (1 + expected.len()));
    assert_eq!(graph.initializer(outer.binding)?.2, Some(*original));
    assert_ne!(outer.binding, *original);
    assert!(matches!(
        graph.correspondence(id, &mut 0),
        Err(Error::WorkLimit)
    ));

    // One lookup, one type, two rows and two equations.
    for cap in [5, 6, 7] {
        let mut budget = cap;
        let mut view = graph.correspondence(id, &mut budget)?;
        assert_eq!(view.declaration(), *original);
        assert_eq!(view.root(), Some(expected[255].0.ty));
        let mut seen = [0; 3];
        let result = view.visit(|item| match item {
            Mapping::Type { .. } => seen[0] += 1,
            Mapping::Row { .. } => seen[1] += 1,
            Mapping::Equality(edge) => {
                let index = edges.len() - 2 + seen[2];
                assert_eq!(edge.pin, seen[2] == 1);
                seen[2] += 1;
                assert_eq!(edge.instance, outer);
                assert_eq!(edge.declaration, *original);
                assert_eq!(edge.original, &edges[index - 2]);
                assert_eq!(edge.replayed, &edges[index]);
            }
        });
        if cap < 6 {
            assert_eq!(result, Err(Error::WorkLimit));
            assert_eq!(seen, [0; 3]);
        } else {
            result?;
            assert_eq!(seen, [1, 2, 2]);
            assert_eq!(budget, cap - 6);
        }
    }

    for ordinal in 0..2 {
        let mut remaining = 100_000;
        let mut count = 0;
        assert!(graph
            .correspondence(id, &mut remaining)?
            .trace(ordinal, |edge| {
                let i = expected.len() - 1 - count;
                let (instance, declaration) = &expected[i];
                assert_eq!(edge.instance, instance);
                assert_eq!(edge.declaration, *declaration);
                assert_eq!(edge.ordinal, ordinal);
                assert_eq!(edge.pin, ordinal == 1);
                assert_eq!(edge.original, &edges[2 * i + ordinal]);
                assert_eq!(edge.replayed, &edges[2 * i + ordinal + 2]);
                count += 1;
            })?);
        assert_eq!(count, 257);
        let cost = 100_000 - remaining;
        println!("257 uses, equality {ordinal}, lookup and trace work {cost}");
        assert_eq!(cost, 518);
        let mut short = cost - 1;
        assert_eq!(
            graph
                .correspondence(id, &mut short)?
                .trace(ordinal, |_| panic!("partial trace")),
            Err(Error::WorkLimit)
        );
        let mut exact = cost;
        let mut seen = 0;
        assert!(graph
            .correspondence(id, &mut exact)?
            .trace(ordinal, |_| seen += 1)?);
        assert_eq!((seen, exact), (257, 0));
    }
    let mut view = graph.correspondence(id, &mut work)?;
    for absent in [2, usize::MAX] {
        assert!(!view.trace(absent, |_| panic!("absent equality"))?);
    }
    Ok(())
}

#[test]
fn nested_trace_uses_each_declarations_own_ordinal() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let binding = pinned(&mut tx)?;
    let evaluation = tx.concrete([], 0..1)?;
    let start = tx.declaration()?;
    let row = tx.unknown()?;
    // Two indistinguishable equations precede the nested replay.
    tx.equal(row, evaluation, 1..2)?;
    tx.equal(row, evaluation, 1..2)?;
    let inner = tx.instantiate(binding, 2..3)?;
    let outer = tx.freeze(
        start,
        Initializer::Function,
        Judgment {
            ty: inner.ty,
            evaluation,
        },
        3..4,
    )?;
    let instance = tx.instantiate(outer, 4..5)?;
    tx.commit()?;
    let mut view = graph.correspondence(instance.id, &mut work)?;
    for ordinal in 0..4 {
        let mut path = Vec::new();
        assert!(view.trace(ordinal, |edge| {
            path.push((edge.instance.id, edge.ordinal, edge.pin));
        })?);
        let mut expected = vec![(instance.id, ordinal, ordinal == 3)];
        if ordinal >= 2 {
            expected.push((inner.id, ordinal - 2, ordinal == 3));
        }
        assert_eq!(path, expected);
    }
    Ok(())
}

#[test]
fn weak_binding_and_alias_have_no_substitution() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let start = tx.declaration()?;
    let ty = tx.alloc(Shape::Variable)?;
    let evaluation = tx.unknown()?;
    tx.pure(evaluation, 1..2)?;
    let binding = tx.freeze(
        start,
        Initializer::PartialApplication,
        Judgment { ty, evaluation },
        2..3,
    )?;
    let alias = tx.alias(binding, 3..4)?;
    let uses = [tx.instantiate(binding, 4..5)?, tx.instantiate(alias, 5..6)?];
    tx.commit()?;
    assert_ne!(uses[0].id, uses[1].id);
    assert_eq!(graph.initializer(alias)?.2, Some(binding));
    for instance in uses {
        assert_eq!(instance.ty, ty);
        let mut view = graph.correspondence(instance.id, &mut work)?;
        assert_eq!(view.declaration(), binding);
        assert_eq!(view.root(), None);
        view.visit(|_| panic!("manufactured mapping"))?;
        assert!(!view.trace(0, |_| panic!("replayed weak obligation"))?);
    }
    Ok(())
}

#[test]
fn reused_slots_never_publish_stale_or_foreign_mappings() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let discarded = pinned(&mut tx)?;
    let abandoned = tx.instantiate(discarded, 3..4)?;
    tx.probe()?;

    let mut tx = graph.begin(&mut work)?;
    let bad = pinned(&mut tx)?;
    let failed = tx.instantiate(bad, 4..5)?;
    let wrong = tx.concrete([("output", None)], 5..6)?;
    let Shape::Arrow { latent, .. } = tx.resolve(failed.ty)?.1 else {
        unreachable!()
    };
    tx.equal(latent, wrong, 6..7)?;
    let Err(Error::Conflict(proof)) = tx.commit() else {
        panic!("expected rejection")
    };
    assert!(graph.constraints().is_empty());

    // The local retry and a foreign graph now have identical slot layouts.
    let mut other = Graph::default();
    let mut fresh = |graph: &mut Graph| {
        let mut tx = graph.begin(&mut work)?;
        let binding = pinned(&mut tx)?;
        let live = tx.instantiate(binding, 7..8)?;
        tx.commit()?;
        Ok::<_, Error>(live)
    };
    let foreign = fresh(&mut other)?;
    let live = fresh(&mut graph)?;
    for stale in [&abandoned, &failed, &foreign] {
        assert!(matches!(
            graph.correspondence(stale.id, &mut work),
            Err(Error::InvalidHandle)
        ));
        assert_eq!(graph.initializer(stale.binding), Err(Error::InvalidHandle));
    }
    let mut view = graph.correspondence(live.id, &mut work)?;
    assert!(view.trace(1, |edge| assert_eq!(edge.instance, &live))?);
    drop(graph);
    let pin = proof.pin().unwrap();
    assert_eq!(pin.origin.span, 1..2);
    assert_eq!(pin.replay.as_ref().unwrap().instance, failed.id);
    Ok(())
}
