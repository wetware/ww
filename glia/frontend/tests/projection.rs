//! Exercise correspondence separately from the finite solution oracle.
#[path = "fixtures/projected.rs"]
mod projected;
use glia_frontend::types::*;
use projected::{freeze, leaf, ports};

#[test]
fn nested_derivations_name_original_premises_even_at_equal_sites() -> Result<(), Error> {
    let mut graph = Graph::summarizing();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let (binding, h) = leaf(&mut tx)?;
    let alias = tx.alias(binding, 10..11)?;
    let mut previous = alias;
    let mut children = Vec::new();
    for _ in 0..15 {
        let mark = tx.declaration()?;
        let public = [tx.unknown()?, tx.unknown()?];
        for _ in 0..2 {
            let call = tx.instantiate(previous, 11..12)?;
            for (fresh, local) in ports(&mut tx, &call)?.into_iter().zip(public) {
                tx.equal(fresh, local, 12..13)?;
            }
            children.push(call.id);
        }
        // Identical sites do not merge bindings or nested uses.
        previous = freeze(&mut tx, mark, &public)?;
    }
    let top = tx.instantiate(previous, 13..14)?;
    assert_eq!(tx.scheme_stats().summaries, 16);
    tx.commit()?;
    let mut short = 2;
    let mut view = graph.correspondence(top.id, &mut short)?;
    assert_eq!(
        view.projections(|_, _| panic!("partial callback")),
        Err(Error::WorkLimit)
    );
    let mut current = top.id;
    for pair in children.as_chunks::<2>().0.iter().rev() {
        let mut view = graph.correspondence(current, &mut work)?;
        let mut nested = vec![];
        view.nested(|instance, range| nested.push((instance.id, range)))?;
        assert_ne!(pair[0], pair[1]);
        assert_eq!(nested, [(pair[0], 0..2), (pair[1], 4..6)]);
        let mut coverage = 0;
        view.projections(|_, d| {
            assert_eq!(d.instance, current);
            coverage |= d.premises;
        })?;
        // Every selected child inclusion names its own declaration block.
        // Follow one path only. Both children are recoverable independently.
        let mut child = None;
        for i in 0..8 {
            let mut visits = 0;
            assert!(view.trace(i, |edge| {
                visits += 1;
                assert_eq!(edge.ordinal, i);
                assert!(edge.replayed.is_none());
                if i % 4 < 2 {
                    let d = edge.derivation.unwrap();
                    assert_eq!(d.instance, pair[i / 4]);
                    assert_eq!(d.inclusion as usize, i % 4);
                    if coverage & (1 << i) != 0 {
                        child = Some(d.instance);
                    }
                } else {
                    assert!(edge.derivation.is_none());
                }
            })?);
            assert_eq!(visits, 1);
        }
        current = child.expect("a projection needs a causal child");
    }
    let instance = graph.instance(current)?;
    assert_eq!(instance.binding, alias);
    let mut view = graph.correspondence(current, &mut work)?;
    assert_eq!(view.declaration(), binding);
    assert_eq!(view.row_slot(h)?, Some(Slot::Removed));
    let mut origins = vec![];
    view.visit(|item| {
        if let Mapping::Equality(edge) = item {
            assert!(edge.derivation.is_none() && edge.replayed.is_none());
            origins.push(edge.original.origin.span.clone());
        }
    })?;
    assert_eq!(origins, [4..5, 5..6]);
    let mut proofs = vec![];
    view.projections(|eq, d| proofs.push((d.premises, eq.origin.span.clone())))?;
    proofs.sort_by_key(|p| p.0);
    assert_eq!(proofs, [(1, 4..5), (3, 5..6)]);
    Ok(())
}

#[test]
fn a_pinned_wrapper_replays_its_child_proof_without_projecting_the_pin() -> Result<(), Error> {
    let mut graph = Graph::summarizing();
    let mut work = 40_000;
    let mut tx = graph.begin(&mut work)?;
    let (binding, _) = leaf(&mut tx)?;
    let mark = tx.declaration()?;
    let child = tx.instantiate(binding, 10..11)?;
    let [a, b] = ports(&mut tx, &child)?;
    tx.pure(a, 11..12)?;
    let wrapper = freeze(&mut tx, mark, &[a, b])?;
    assert_eq!(
        (
            tx.scheme_stats().summaries,
            tx.scheme_stats().summary_fallbacks
        ),
        (1, 1)
    );
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    let bad = tx.instantiate(wrapper, 12..13)?;
    for i in 0..2 {
        let d = tx.derivation(i).unwrap();
        assert_eq!(d.instance, child.id);
        assert!(tx.derived_union(tx.constraints()[i].left)?);
    }
    assert!(tx.derivation(2).is_none());
    let [_, b] = ports(&mut tx, &bad)?;
    let empty = tx.concrete([], 13..14)?;
    tx.equal(b, empty, 14..15)?;
    let Err(Error::Conflict(proof)) = tx.commit() else {
        panic!()
    };
    assert_eq!(proof.primary.span, 14..15);
    assert_eq!(proof.required.span, 1..2);
    let pin = proof.pin().unwrap();
    assert_eq!(pin.origin.span, 11..12);
    assert_eq!(pin.replay.as_ref().unwrap().instance, bad.id);
    assert_eq!(graph.instance(bad.id), Err(Error::InvalidHandle));
    assert!(graph.derivation(5).is_none());

    let mut tx = graph.begin(&mut work)?;
    let good = tx.instantiate(wrapper, 12..13)?;
    let [a, b] = ports(&mut tx, &good)?;
    tx.pure(a, 15..16)?;
    let output = tx.concrete([("fail", Some("Write"))], 16..17)?;
    tx.equal(b, output, 17..18)?;
    tx.commit()?;
    assert_ne!(good.id, bad.id);
    let mut view = graph.correspondence(good.id, &mut work)?;
    view.projections(|_, _| panic!("pinned wrapper was projected"))?;
    view.visit(|item| {
        if let Mapping::Equality(edge) = item {
            assert!(edge.replayed.is_some());
            if edge.pin {
                assert_eq!(edge.ordinal, 2)
            } else {
                assert_eq!(edge.derivation.unwrap().instance, child.id)
            }
        }
    })?;
    Ok(())
}

#[test]
fn conservative_boundaries_retain_witnesses_and_all_equations() -> Result<(), Error> {
    for case in [
        "interface",
        "rows",
        "equations",
        "public union",
        "public witness",
    ] {
        let mut graph = Graph::summarizing();
        let mut work = 20_000;
        let mut tx = graph.begin(&mut work)?;
        let mark = tx.declaration()?;
        let a = tx.unknown()?;
        let b = tx.unknown()?;
        let h = tx.unknown()?;
        let output = tx.concrete([("output", None)], 0..1)?;
        let ah = tx.union(a, h, 1..2)?;
        let hb = tx.union(h, b, 2..3)?;
        tx.equal(ah, output, 3..4)?;
        tx.equal(hb, b, 4..5)?;
        let mut visible = vec![a, b];
        match case {
            "interface" => visible.push(tx.unknown()?),
            "rows" => {
                for _ in 0..19 {
                    tx.unknown()?;
                }
            }
            "equations" => {
                for _ in 0..15 {
                    tx.equal(hb, b, 5..6)?;
                }
            }
            "public union" => visible.push(ah),
            "public witness" => visible.push(h),
            _ => unreachable!(),
        }
        let count = tx.constraints().len();
        let binding = freeze(&mut tx, mark, &visible)?;
        let call = tx.instantiate(binding, 10..11)?;
        assert_eq!(
            (
                tx.scheme_stats().summaries,
                tx.scheme_stats().summary_fallbacks
            ),
            (0, 1),
            "{case}"
        );
        tx.commit()?;
        assert_eq!(graph.constraints().len(), count * 2);
        let mut view = graph.correspondence(call.id, &mut work)?;
        assert!(matches!(view.row_slot(h)?,Some(Slot::Fresh(fresh)) if fresh!=h));
    }
    Ok(())
}

#[test]
fn weak_alias_stays_shared_even_when_the_declaration_is_unused() -> Result<(), Error> {
    let mut graph = Graph::summarizing();
    let mut work = 40_000;
    let mut tx = graph.begin(&mut work)?;
    let start = tx.declaration()?;
    let weak = tx.unknown()?;
    let unit = tx.alloc(Shape::Unit)?;
    let ty = tx.alloc(Shape::Arrow {
        argument: unit,
        latent: weak,
        result: unit,
    })?;
    let evaluation = tx.concrete([], 0..1)?;
    let binding = tx.freeze(
        start,
        Initializer::PartialApplication,
        Judgment { ty, evaluation },
        1..2,
    )?;
    let alias = tx.alias(binding, 2..3)?;
    tx.pure(weak, 3..4)?;
    tx.commit()?;

    for unused in [true, false] {
        let mut tx = graph.begin(&mut work)?;
        let mark = tx.declaration()?;
        let shared = tx.instantiate(alias, 4..5)?;
        assert_eq!(shared.ty, ty);
        let b = tx.unknown()?;
        let h = tx.unknown()?;
        let output = tx.concrete([("output", None)], 5..6)?;
        let ah = tx.union(weak, h, 6..7)?;
        let hb = tx.union(h, b, 7..8)?;
        tx.equal(ah, output, 8..9)?;
        tx.equal(hb, b, 9..10)?;
        if unused {
            // The projected relation forces the previously pinned weak
            // callback to write. Commit must still check this definition.
            tx.equal(b, weak, 10..11)?;
        }
        let public = [weak, b];
        let id = freeze(&mut tx, mark, if unused { &public[..1] } else { &public })?;
        assert_eq!(tx.scheme_stats().summaries, 1);
        if unused {
            let Err(Error::Conflict(proof)) = tx.commit() else {
                panic!()
            };
            assert_eq!(proof.required.span, 5..6);
            assert_eq!(proof.primary.span, 10..11);
            assert_eq!(proof.pin().unwrap().origin.span, 3..4);
            assert_eq!(graph.initializer(id), Err(Error::InvalidHandle));
        } else {
            let call = tx.instantiate(id, 11..12)?;
            let [a, b] = ports(&mut tx, &call)?;
            assert_eq!(a, weak);
            tx.equal(b, output, 12..13)?;
            tx.commit()?;
            let mut view = graph.correspondence(call.id, &mut work)?;
            assert_eq!(view.row_slot(weak)?, Some(Slot::Captured));
            assert_eq!(view.row_slot(h)?, Some(Slot::Removed));
        }
    }
    Ok(())
}
