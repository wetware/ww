use glia_frontend::types::*;

fn arrow(tx: &mut Transaction<'_>, unit: Ty, latent: Row) -> Result<Ty, Error> {
    tx.alloc(Shape::Arrow {
        argument: unit,
        latent,
        result: unit,
    })
}

#[test]
fn only_checked_identity_or_fixed_empty_can_fold() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    tx.pure(a, 0..1)?;
    let e = tx.concrete([], 1..2)?;
    let f = tx.concrete([], 2..3)?;
    tx.equal(b, e, 3..4)?;
    tx.equal(a, b, 3..4)?;
    let first = tx.concrete([("fail", Some("WriteError"))], 4..5)?;
    let second = tx.concrete([("fail", Some("WriteError"))], 5..6)?;
    let same_site = tx.concrete([("fail", Some("WriteError"))], 4..5)?;
    let base = tx.row_count();
    let pair = tx.join(a, b, 6..7)?;
    let operations = tx.join(first, second, 6..7)?;
    let other = tx.join(first, same_site, 6..7)?;
    let compound = tx.join(pair, operations, 6..7)?;
    assert_eq!(tx.row_count(), base + 4);
    for (row, left, right) in [
        (pair, a, b),
        (operations, first, second),
        (other, first, same_site),
        (compound, pair.row(), operations.row()),
    ] {
        assert!(
            matches!(tx.inspect(row.row())?, RowExpr::Union(l,r,at) if (l,r) == (left,right) && at.span == (6..7))
        );
    }
    for (row, origin) in [(e, 1), (f, 2), (first, 4), (second, 5)] {
        assert!(matches!(tx.inspect(row)?, RowExpr::Fixed(_,at) if at.span == (origin..origin+1)));
    }
    let left = tx.join(e, a, 7..8)?;
    let right = tx.join(left, f, 7..8)?;
    let both = tx.join(e, f, 7..8)?;
    let same = tx.join(left, right, 7..8)?;
    let repeated = tx.join(first, first, 7..8)?;
    let inner = tx.join(compound, compound, 7..8)?;
    let outer = tx.join(e, inner, 7..8)?;
    assert_eq!(left.row(), a);
    assert_eq!(right.row(), a);
    assert_eq!(both.row(), f);
    assert_eq!(same.row(), a);
    assert_eq!(repeated.row(), first);
    assert_eq!(outer.row(), compound.row());
    assert_eq!(tx.row_count(), base + 4);
    tx.commit()?;
    let joins = graph.joins();
    assert_eq!(joins.len(), 11);
    assert!(joins[..4].iter().all(|j| j.identity.is_none()));
    for (join, rule) in joins[4..].iter().zip([
        Identity::EmptyLeft,
        Identity::EmptyRight,
        Identity::EmptyLeft,
        Identity::Identical,
        Identity::Identical,
        Identity::Identical,
        Identity::EmptyLeft,
    ]) {
        assert_eq!(join.origin.span, 7..8);
        assert_eq!(join.identity, Some(rule));
    }
    assert_eq!((joins[7].left, joins[7].right), (left, right));
    assert_ne!(left, right);
    assert_eq!((joins[9].left, joins[9].right), (compound, compound));
    assert_eq!(joins[10].right, inner);
    Ok(())
}

#[test]
fn invalid_operands_poison_even_when_the_selected_row_is_live() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let live = tx.concrete([], 0..1)?;
    let unit = tx.alloc(Shape::Unit)?;
    let mark = tx.declaration()?;
    let ty = arrow(&mut tx, unit, live)?;
    let binding = tx.freeze(
        mark,
        Initializer::Function,
        Judgment {
            ty,
            evaluation: live,
        },
        1..2,
    )?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let abandoned = tx.join(live, live, 2..3)?;
    let instance = tx.instantiate(binding, 2..3)?;
    let stale_call = tx.call_effect(instance.id)?;
    let stale = tx.concrete([], 0..1)?;
    tx.probe()?;
    let mut other = Graph::default();
    let mut tx = other.begin(&mut work)?;
    let foreign = tx.concrete([], 0..1)?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let replacement = tx.join(live, live, 2..3)?;
    let instance = tx.instantiate(binding, 2..3)?;
    assert_ne!(tx.call_effect(instance.id)?, stale_call);
    assert_ne!(replacement, abandoned);
    tx.concrete([], 0..1)?;
    tx.commit()?;
    for bad in [abandoned, stale_call, stale.into(), foreign.into()] {
        for (a, b) in [(bad, replacement), (replacement, bad), (bad, bad)] {
            let mut tx = graph.begin(&mut work)?;
            assert_eq!(tx.join(a, b, 2..3), Err(Error::InvalidHandle));
            assert_eq!(tx.commit(), Err(Error::InvalidHandle));
        }
    }
    assert_eq!(graph.joins().len(), 1);
    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.join(replacement, live, 3..4)?.row(), live);
    tx.commit()
}

// A pinned fixed-empty accumulator has two possible proofs of absence.
// Preserve the actual binary endpoint so the selected replay remains causal.
#[test]
fn a_pinned_endpoint_needs_the_constraint_constructor() -> Result<(), Error> {
    for mode in ["reference", "guarded", "unguarded", "shared"] {
        let mut graph = Graph::default();
        let mut work = 4096;
        let mut tx = graph.begin(&mut work)?;
        let unit = tx.alloc(Shape::Unit)?;
        let empty = tx.concrete([], 0..1)?;
        let mark = tx.declaration()?;
        let latent = match mode {
            "shared" => empty,
            "reference" => tx.union(empty, empty, 1..2)?,
            "guarded" => tx.join_constraint(empty, empty, 1..2)?.row(),
            _ => tx.join(empty, empty, 1..2)?.row(),
        };
        tx.pure(latent, 2..3)?;
        let ty = arrow(&mut tx, unit, latent)?;
        let binding = tx.freeze(
            mark,
            Initializer::Function,
            Judgment {
                ty,
                evaluation: empty,
            },
            3..4,
        )?;
        let alias = tx.alias(binding, 4..5)?;
        let instance = tx.instantiate(alias, 5..6)?;
        let actual = tx.call_effect(instance.id)?.row();
        let rows = tx.row_count();
        tx.commit()?;
        println!("leaf {mode} rows={rows} work={}", 4096 - work);
        let mut tx = graph.begin(&mut work)?;
        let required = tx.concrete([("input", None)], 6..7)?;
        tx.equal(actual, required, 7..8)?;
        let Err(Error::Conflict(proof)) = tx.commit() else {
            panic!("missed contradiction")
        };
        assert_eq!(proof.required.span, 6..7);
        assert_eq!(proof.primary.span, 7..8);
        assert_eq!(proof.label.name(), "input");
        if matches!(mode, "unguarded" | "shared") {
            assert!(proof.pin().is_none());
        } else {
            let pin = proof.pin().unwrap();
            assert_eq!(pin.origin.span, 2..3);
            let replay = pin.replay.as_ref().unwrap();
            assert_eq!(
                (replay.instance, replay.binding, replay.declaration),
                (instance.id, alias, binding)
            );
        }
    }
    Ok(())
}

#[test]
fn joins_follow_aliases_and_independent_substitutions_without_new_slots() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let unit = tx.alloc(Shape::Unit)?;
    let empty = tx.concrete([], 0..1)?;
    let output = tx.concrete([("output", None)], 1..2)?;
    let weak = tx.unknown()?;
    let older = tx.unknown()?;
    tx.equal(older, weak, 2..3)?;
    let start = tx.declaration()?;
    let initial = tx.join(empty, weak, 2..3)?;
    let ty = arrow(&mut tx, unit, initial.row())?;
    let binding = tx.freeze(
        start,
        Initializer::PartialApplication,
        Judgment {
            ty,
            evaluation: empty,
        },
        3..4,
    )?;
    let alias = tx.alias(binding, 4..5)?;
    let start = tx.declaration()?;
    let use_a = tx.instantiate(alias, 5..6)?;
    let use_b = tx.instantiate(binding, 5..6)?;
    let a = tx.call_effect(use_a.id)?;
    let b = tx.call_effect(use_b.id)?;
    let shared = tx.join(a, b, 6..7)?;
    assert_eq!(shared.row(), weak);
    assert_ne!(a, b);
    let public = tx.unknown()?;
    let folded = tx.join(public, empty, 7..8)?;
    let hidden = tx.unknown()?;
    let removed = tx.join_constraint(hidden, hidden, 8..9)?;
    tx.pure(removed.row(), 9..10)?;
    let retained = tx.join(folded, shared, 10..11)?;
    let ty = arrow(&mut tx, unit, retained.row())?;
    let binding = tx.freeze(
        start,
        Initializer::Function,
        Judgment {
            ty,
            evaluation: empty,
        },
        3..4,
    )?;
    let alias = tx.alias(binding, 4..5)?;
    let alias = tx.alias(alias, 4..5)?;
    let first = tx.instantiate(alias, 11..12)?;
    let second = tx.instantiate(binding, 11..12)?;
    let x = tx.call_effect(first.id)?;
    let y = tx.call_effect(second.id)?;
    assert_ne!(x.row(), y.row());
    // Later type merges must not retarget an earlier call to the winner's arrow.
    let other = arrow(&mut tx, unit, empty)?;
    tx.unify(other, first.ty, 12..13)?;
    assert_eq!(tx.call_effect(first.id)?, x);
    tx.equal(y.row(), output, 13..14)?;
    tx.commit()?;
    assert_eq!(graph.joins().len(), 5);
    assert_eq!(graph.initializer_joins(use_b.binding)?[0].result, initial);
    assert!(graph.initializer_joins(use_a.binding)?.is_empty());
    assert_eq!(graph.initializer_joins(binding)?.len(), 4);
    let mut short = 4;
    assert_eq!(
        graph
            .correspondence(first.id, &mut short)?
            .joins(|_, _, _| panic!("partial")),
        Err(Error::WorkLimit)
    );
    for (instance, call) in [(first, x), (second, y)] {
        let mut view = graph.correspondence(instance.id, &mut work)?;
        assert_eq!(view.declaration(), binding);
        let mut seen = 0;
        view.joins(|join, uses, equations| {
            assert_eq!(uses, 2);
            assert_eq!(equations, usize::from(seen == 3));
            assert_eq!(join.result, [shared, folded, removed, retained][seen]);
            seen += 1;
        })?;
        assert_eq!(seen, 4);
        assert_eq!(view.row_slot(weak)?, Some(Slot::Captured));
        assert_eq!(view.row_slot(hidden)?, Some(Slot::Removed));
        assert_eq!(view.row_slot(removed.row())?, Some(Slot::Removed));
        assert_eq!(
            view.row_slot(retained.row())?,
            Some(Slot::Fresh(call.row()))
        );
        let Some(Slot::Fresh(mapped)) = view.row_slot(public)? else {
            panic!("missing public row")
        };
        let mut tx = graph.begin(&mut work)?;
        assert!(
            matches!(tx.inspect(call.row())?,RowExpr::Union(l,r,_) if l == mapped && r == weak)
        );
        tx.probe()?;
    }
    let mut tx = graph.begin(&mut work)?;
    tx.equal(older, output, 14..15)?;
    assert!(matches!(tx.commit(), Err(Error::Conflict(_))));
    Ok(())
}

#[test]
fn compact_occurrences_survive_repeated_calls_and_stop_at_the_graph_bound() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1 << 21;
    let mut tx = graph.begin(&mut work)?;
    let unit = tx.alloc(Shape::Unit)?;
    let empty = tx.concrete([], 0..1)?;
    let input = tx.concrete([("input", None)], 1..2)?;
    let start = tx.declaration()?;
    let ty = arrow(&mut tx, unit, input)?;
    let mut binding = tx.freeze(
        start,
        Initializer::Function,
        Judgment {
            ty,
            evaluation: empty,
        },
        2..3,
    )?;
    let mut layers = vec![];
    for _ in 0..48 {
        let start = tx.declaration()?;
        let left = tx.instantiate(binding, 3..4)?;
        let right = tx.instantiate(binding, 3..4)?;
        layers.push([left.id, right.id]);
        let a = tx.call_effect(left.id)?;
        let b = tx.call_effect(right.id)?;
        let result = tx.join(a, b, 4..5)?;
        let ty = arrow(&mut tx, unit, result.row())?;
        binding = tx.freeze(
            start,
            Initializer::Function,
            Judgment {
                ty,
                evaluation: empty,
            },
            2..3,
        )?;
    }
    let top = tx.instantiate(binding, 5..6)?;
    assert_eq!(tx.row_count(), 2);
    tx.commit()?;
    assert_eq!(graph.joins().len(), 48);
    let mut current = top.id;
    for pair in layers.iter().rev() {
        let mut view = graph.correspondence(current, &mut work)?;
        let mut uses = vec![];
        view.nested(|instance, _| uses.push(instance.id))?;
        assert_eq!(&uses[..], pair);
        let mut count = 0;
        view.joins(|j, before, eq| {
            assert_eq!((before, eq), (2, 0));
            assert_eq!(j.identity, Some(Identity::Identical));
            assert_eq!(j.left.source(), JoinSource::Call(pair[0]));
            assert_eq!(j.right.source(), JoinSource::Call(pair[1]));
            assert_eq!(j.result.row(), input);
            count += 1;
        })?;
        assert_eq!(count, 1);
        current = pair[0];
    }
    let mut tx = graph.begin(&mut work)?;
    for _ in 48..MAX_NODES {
        tx.join(input, input, 6..7)?;
    }
    assert_eq!(tx.join(input, input, 7..8), Err(Error::SchemeLimit));
    assert_eq!(tx.commit(), Err(Error::SchemeLimit));
    assert_eq!(graph.joins().len(), 48);
    let mut tx = graph.begin(&mut work)?;
    tx.join(input, empty, 8..9)?;
    tx.commit()
}
