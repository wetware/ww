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
            Mapping::RemovedRow { .. } => panic!("unexpected omission"),
            Mapping::Row { .. } => seen[1] += 1,
            Mapping::Equality(edge) => {
                let index = edges.len() - 2 + seen[2];
                assert_eq!(edge.pin, seen[2] == 1);
                seen[2] += 1;
                assert_eq!(edge.instance, outer);
                assert_eq!(edge.declaration, *original);
                assert_eq!(edge.original, &edges[index - 2]);
                assert_eq!(edge.replayed.unwrap(), &edges[index]);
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
                assert_eq!(edge.replayed.unwrap(), &edges[2 * i + ordinal + 2]);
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

#[test]
fn empty_intervals_preserve_each_nested_use_without_expansion() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1 << 20;
    let mut tx = graph.begin(&mut work)?;
    let ty = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let rhs = Judgment { ty, evaluation };
    let mark = tx.declaration()?;
    let witness = tx.unknown()?;
    tx.pure(witness, 1..2)?;
    let mut binding = tx.freeze(mark, Initializer::Function, rhs, 2..3)?;
    let mut layers = vec![];
    for _ in 0..48 {
        let start = tx.declaration()?;
        let left = tx.instantiate(binding, 3..4)?;
        let right = tx.instantiate(binding, 3..4)?;
        layers.push(vec![left.id, right.id]);
        binding = tx.freeze(start, Initializer::Function, rhs, 4..5)?;
    }
    let top = tx.instantiate(binding, 5..6)?;
    tx.commit()?;
    assert_eq!(graph.constraints().len(), 1);
    // Count bottom up, visiting each child exactly once. No flat ordinal
    // or table proportional to 2^48 is required, even on a 32-bit target.
    let mut count = 0u64;
    let mut previous = None;
    layers.push(vec![top.id]);
    for ids in layers {
        let mut next = 0;
        for &id in &ids {
            let mut view = graph.correspondence(id, &mut work)?;
            let mut children = vec![];
            view.nested(|instance, range| {
                assert_eq!(range, 0..0);
                children.push(instance.id);
            })?;
            let mut pins = 0;
            view.visit(|item| {
                if let Mapping::Equality(edge) = item {
                    assert!(edge.pin && edge.replayed.is_none());
                    pins += 1;
                }
            })?;
            if let Some(expected) = &previous {
                assert_eq!(&children, expected);
                assert_eq!(pins, 0);
            } else {
                assert!(children.is_empty());
                assert_eq!(pins, 1);
                assert_eq!(view.row_slot(witness)?, Some(Slot::Removed));
            }
            next = pins + children.len() as u64 * count;
        }
        count = next;
        previous = Some(ids);
    }
    assert_eq!(count, 1 << 48);
    Ok(())
}

#[test]
fn inconsistent_hidden_witness_preserves_the_decisive_occurrence() -> Result<(), Error> {
    for used in [false, true] {
        let mut expected = None;
        for mut graph in [
            Graph::reference(),
            Graph::factoring(),
            Graph::summarizing(),
            Graph::covering(),
            Graph::endpoints(),
        ] {
            let mut work = 4096;
            let mut tx = graph.begin(&mut work)?;
            let ty = tx.alloc(Shape::Unit)?;
            let evaluation = tx.concrete([], 0..1)?;
            let mark = tx.declaration()?;
            let hidden = tx.unknown()?;
            let output = tx.concrete([("output", None)], 1..2)?;
            tx.pure(hidden, 2..3)?;
            tx.equal(hidden, output, 3..4)?;
            let id = tx.freeze(
                mark,
                Initializer::Function,
                Judgment { ty, evaluation },
                4..5,
            )?;
            let instance = used.then(|| tx.instantiate(id, 5..6)).transpose()?;
            assert_eq!(tx.scheme_stats().removed_equalities, 0);
            let Err(Error::Conflict(mut proof)) = tx.commit() else {
                panic!("missed hidden conflict")
            };
            assert!(graph.constraints().is_empty());
            assert_eq!(proof.pin().unwrap().origin.span, 2..3);
            // Normalize transaction stamps only, after validating identity.
            let root = &mut proof.absence[0];
            for link in root
                .replay
                .iter_mut()
                .chain(root.pin.iter_mut().filter_map(|p| p.replay.as_mut()))
            {
                assert_eq!(link.instance, instance.as_ref().unwrap().id);
                assert_eq!((link.binding, link.declaration), (id, id));
            }
            let key = (
                proof.primary,
                proof.required,
                proof.label,
                root.reason,
                root.origin.clone(),
                root.replay
                    .as_ref()
                    .map(|r| (r.usage.clone(), r.original.clone())),
                root.pin
                    .as_ref()
                    .map(|p| (p.origin.clone(), p.multiple, p.replay.is_some())),
            );
            assert_eq!(&key, expected.get_or_insert(key.clone()));
        }
    }
    Ok(())
}

#[test]
fn older_equations_and_weak_aliases_keep_reverse_union_dependencies() -> Result<(), Error> {
    for mut graph in [
        Graph::reference(),
        Graph::factoring(),
        Graph::summarizing(),
        Graph::covering(),
        Graph::endpoints(),
    ] {
        let mut work = 4096;
        let mut tx = graph.begin(&mut work)?;
        let unit = tx.alloc(Shape::Unit)?;
        let evaluation = tx.concrete([], 0..1)?;
        let mark = tx.declaration()?;
        let older = tx.unknown()?;
        let weak = tx.unknown()?;
        tx.equal(older, weak, 1..2)?;
        let ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent: weak,
            result: unit,
        })?;
        let weak_binding = tx.freeze(
            mark,
            Initializer::PartialApplication,
            Judgment { ty, evaluation },
            2..3,
        )?;
        let alias = tx.alias(weak_binding, 3..4)?;
        tx.commit()?;
        let mut tx = graph.begin(&mut work)?;
        let start = tx.declaration()?;
        let private = tx.unknown()?;
        tx.pure(private, 3..4)?;
        let local = tx.unknown()?;
        let pair = tx.union(local, older, 4..5)?;
        let indirect = tx.unknown()?;
        tx.equal(indirect, pair, 5..6)?;
        tx.pure(indirect, 6..7)?;
        let binding = tx.freeze(
            start,
            Initializer::Function,
            Judgment {
                ty: unit,
                evaluation,
            },
            7..8,
        )?;
        let instance = tx.instantiate(binding, 8..9)?;
        tx.commit()?;
        let mut view = graph.correspondence(instance.id, &mut work)?;
        assert_eq!(view.row_slot(older)?, Some(Slot::Captured));
        for row in [local, pair, indirect] {
            assert!(matches!(view.row_slot(row)?, Some(Slot::Fresh(_))));
        }
        let mut tx = graph.begin(&mut work)?;
        assert_eq!(tx.instantiate(alias, 9..10)?.ty, ty);
        let output = tx.concrete([("output", None)], 10..11)?;
        tx.equal(weak, output, 11..12)?;
        let Err(Error::Conflict(proof)) = tx.commit() else {
            panic!("lost indirect restriction")
        };
        assert_eq!(proof.primary.span, 11..12);
        assert_eq!(proof.pin().unwrap().origin.span, 6..7);
    }
    Ok(())
}

#[test]
fn uncertain_components_and_excess_mapping_storage_keep_full_replay() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1 << 23;
    let mut tx = graph.begin(&mut work)?;
    let ty = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let rhs = Judgment { ty, evaluation };
    let start = tx.declaration()?;
    let output = tx.concrete([("output", None)], 0..1)?;
    let hidden = tx.unknown()?;
    tx.pure(hidden, 1..2)?;
    let joint = tx.union(hidden, output, 2..3)?;
    tx.equal(joint, output, 3..4)?;
    // This private component is satisfiable but has two different constants.
    let mixed = tx.freeze(start, Initializer::Function, rhs, 4..5)?;
    let call = tx.instantiate(mixed, 5..6)?;
    tx.commit()?;
    let mut view = graph.correspondence(call.id, &mut work)?;
    assert!(matches!(view.row_slot(hidden)?, Some(Slot::Fresh(_))));
    assert!(matches!(view.row_slot(joint)?, Some(Slot::Fresh(_))));

    let mut graph = Graph::default();
    let mut tx = graph.begin(&mut work)?;
    let ty = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let rhs = Judgment { ty, evaluation };
    let mut marks = vec![];
    for _ in 0..4 {
        marks.push(tx.declaration()?);
    }
    let private = tx.unknown()?;
    for _ in 0..MAX_ROWS / 2 {
        tx.equal(private, evaluation, 6..7)?;
        tx.equal(evaluation, private, 6..7)?;
    }
    let mut bindings = vec![];
    while let Some(mark) = marks.pop() {
        bindings.push(tx.freeze(mark, Initializer::Function, rhs, 7..8)?);
    }
    // Only the first two maps fit. Even the declined plan is usable.
    let small = tx.instantiate(bindings[0], 8..9)?;
    let full = tx.instantiate(bindings[3], 8..9)?;
    tx.commit()?;
    assert_eq!(
        graph
            .correspondence(small.id, &mut work)?
            .row_slot(private)?,
        Some(Slot::Removed)
    );
    assert!(matches!(
        graph
            .correspondence(full.id, &mut work)?
            .row_slot(private)?,
        Some(Slot::Fresh(_))
    ));
    Ok(())
}
