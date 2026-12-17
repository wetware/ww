use glia_frontend::types::{Shape::*, *};

fn arrow(tx: &mut Transaction<'_>, argument: Ty, latent: Row, result: Ty) -> Result<Ty, Error> {
    tx.alloc(Arrow {
        argument,
        latent,
        result,
    })
}

fn parts(tx: &mut Transaction<'_>, ty: Ty) -> Result<(Ty, Row, Ty), Error> {
    let Arrow {
        argument,
        latent,
        result,
    } = tx.resolve(ty)?.1
    else {
        panic!("expected arrow")
    };
    Ok((argument, latent, result))
}

fn site(source: u32) -> Origin {
    Origin {
        source,
        span: 10..20,
    }
}

#[test]
fn direct_alias_inherits_frozen_shape_and_stage_sharing() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let start = tx.declaration()?;
    let x = tx.alloc(Variable)?;
    let y = tx.alloc(Variable)?;
    let latent = tx.unknown()?;
    let inner = arrow(&mut tx, x, latent, y)?;
    let ty = arrow(&mut tx, inner, latent, inner)?;
    tx.unify(x, y, 0..1)?;
    let evaluation = tx.concrete([], 1..2)?;
    let id = tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        site(1),
    )?;
    let alias = tx.alias(id, site(2))?;
    let copy = tx.alias(alias, site(3))?;
    assert_ne!(id, alias);
    // Mutating a declaration handle later cannot change its frozen recipe.
    let byte = tx.alloc(Byte)?;
    tx.unify(x, byte, 2..3)?;
    tx.commit()?;
    assert_eq!(graph.initializer(copy)?.2, Some(alias));
    let mut tx = graph.begin(&mut work)?;
    let mut previous = None;
    for (binding, shape) in [(id, Unit), (copy, I32)] {
        let instance = tx.instantiate(binding, site(4))?;
        let (a, r, b) = parts(&mut tx, instance.ty)?;
        assert_eq!(a, b);
        let (v, s, w) = parts(&mut tx, a)?;
        assert_eq!((v, r), (w, s));
        assert_eq!(tx.resolve(v)?.1, Variable);
        assert_ne!(v, x);
        assert_ne!(r, latent);
        if let Some((old, row)) = previous {
            assert_ne!(old, v);
            assert_ne!(row, r);
            let output = tx.concrete([("output", None)], 3..4)?;
            tx.equal(r, output, 4..5)?;
        } else {
            tx.pure(r, 5..6)?;
        }
        let concrete = tx.alloc(shape)?;
        tx.unify(v, concrete, 6..7)?;
        previous = Some((v, r));
    }
    tx.commit()
}

#[test]
fn late_exterior_root_captures_composite_and_union_operands_before_copy() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let weak = tx.alloc(Variable)?;
    let older = tx.unknown()?;
    tx.pure(older, 0..1)?;
    let start = tx.declaration()?;
    let leaf = tx.alloc(Variable)?;
    let pair = tx.alloc(Pair(leaf))?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let union = tx.union(a, b, 1..2)?;
    let captured = arrow(&mut tx, pair, union, pair)?;
    // The local root wins the rank tie. Both leaf and a are also exposed
    // directly, before the traversal from the result encounters captured.
    tx.unify(captured, weak, 2..3)?;
    let local = tx.unknown()?;
    tx.equal(local, older, 3..4)?;
    let result = arrow(&mut tx, captured, local, leaf)?;
    let ty = arrow(&mut tx, leaf, a, result)?;
    let evaluation = tx.concrete([], 4..5)?;
    let id = tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        site(1),
    )?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let instance = tx.instantiate(id, site(2))?;
    let (x, row, next) = parts(&mut tx, instance.ty)?;
    let (boundary, fresh, y) = parts(&mut tx, next)?;
    assert_eq!((x, row, boundary, y), (leaf, a, captured, leaf));
    assert_ne!(fresh, local);
    assert_eq!(parts(&mut tx, boundary)?, (pair, union, pair));
    let unit = tx.alloc(Unit)?;
    tx.unify(x, unit, 5..6)?;
    tx.pure(row, 6..7)?;
    tx.commit()?;
    for old in [fresh, a] {
        let mut tx = graph.begin(&mut work)?;
        let output = tx.concrete([("output", None)], 7..8)?;
        tx.equal(old, output, 8..9)?;
        assert!(matches!(tx.probe(), Err(Error::Conflict(_))));
    }
    let mut tx = graph.begin(&mut work)?;
    let second = tx.instantiate(id, site(3))?;
    let (x, row, _) = parts(&mut tx, second.ty)?;
    assert_eq!(tx.resolve(x)?.1, Unit);
    assert_eq!(row, a);
    tx.commit()
}

#[test]
fn restricted_bindings_and_their_aliases_share_weak_handles() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    for kind in [
        Initializer::PartialApplication,
        Initializer::Effectful,
        Initializer::Other,
    ] {
        let mut tx = graph.begin(&mut work)?;
        let mark = tx.declaration()?;
        let x = tx.alloc(Variable)?;
        let row = tx.unknown()?;
        let ty = arrow(&mut tx, x, row, x)?;
        let evaluation = if kind == Initializer::Effectful {
            tx.concrete([("output", None)], 0..1)?
        } else {
            tx.concrete([], 0..1)?
        };
        let rhs = Judgment { ty, evaluation };
        let id = tx.freeze(mark, kind, rhs, site(1))?;
        let alias = tx.alias(id, site(1))?;
        assert_eq!(tx.instantiate(id, site(2))?.ty, ty);
        tx.pure(row, 1..2)?;
        let unit = tx.alloc(Unit)?;
        tx.unify(x, unit, 2..3)?;
        tx.commit()?;
        assert_eq!(graph.initializer(id)?.0, rhs);
        let mut tx = graph.begin(&mut work)?;
        let copy = tx.instantiate(alias, site(3))?;
        assert_eq!(copy.ty, ty);
        let (arg, r, _) = parts(&mut tx, copy.ty)?;
        assert_eq!(r, row);
        let n = tx.alloc(I32)?;
        assert!(matches!(
            tx.unify(arg, n, 3..4),
            Err(Error::Mismatch { .. })
        ));
        assert!(matches!(tx.commit(), Err(Error::Mismatch { .. })));
    }
    Ok(())
}

#[test]
fn unused_inconsistent_declaration_cannot_publish() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let mark = tx.declaration()?;
    let write = tx.concrete([("output", None)], site(1))?;
    tx.pure(write, site(2))?;
    let evaluation = tx.concrete([], 0..1)?;
    let x = tx.alloc(Unit)?;
    let ty = arrow(&mut tx, x, evaluation, x)?;
    let id = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        site(3),
    )?;
    assert!(matches!(tx.commit(), Err(Error::Conflict(_))));
    assert!(graph.constraints().is_empty());
    assert_eq!(graph.initializer(id), Err(Error::InvalidHandle));
    Ok(())
}

fn pinned(tx: &mut Transaction<'_>, weak: Ty) -> Result<(BindingId, BindingId), Error> {
    let start = tx.declaration()?;
    let latent = tx.unknown()?;
    let union = tx.union(latent, latent, site(1))?;
    tx.pure(union, site(2))?;
    let ty = arrow(tx, weak, latent, weak)?;
    let evaluation = tx.concrete([], site(3))?;
    let id = tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        site(3),
    )?;
    Ok((id, tx.alias(id, site(4))?))
}

#[test]
fn latent_pin_retains_origins_across_failed_instance_and_retry() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let weak = tx.alloc(Variable)?;
    let (id, alias) = pinned(&mut tx, weak)?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let bad = tx.instantiate(alias, site(5))?;
    let unit = tx.alloc(Unit)?;
    let write = tx.concrete([("fail", Some("WriteError"))], site(6))?;
    let expected = arrow(&mut tx, unit, write, unit)?;
    tx.unify(expected, bad.ty, site(7))?;
    assert_eq!(tx.resolve(weak)?.1, Unit);
    let Err(Error::Conflict(proof)) = tx.commit() else {
        panic!("lost purity pin")
    };
    assert_eq!((proof.primary, proof.required), (site(7), site(6)));
    assert_eq!(proof.label.argument(), Some("WriteError"));
    let pin = proof
        .absence
        .iter()
        .find(|step| step.origin == site(2))
        .unwrap();
    let replay = pin.replay.as_ref().unwrap();
    assert_eq!(
        (replay.instance, replay.binding, replay.declaration),
        (bad.id, alias, id)
    );
    assert_eq!(
        (
            &replay.usage,
            &replay.binding_origin,
            &replay.declaration_origin
        ),
        (&site(5), &site(4), &site(3))
    );
    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.resolve(weak)?.1, Variable);
    let good = tx.instantiate(alias, site(8))?;
    let n = tx.alloc(I32)?;
    tx.unify(weak, n, site(8))?;
    tx.commit()?;
    assert_eq!(graph.instance(good.id)?, &good);
    assert_eq!(graph.instance(bad.id), Err(Error::InvalidHandle));
    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.resolve(bad.ty), Err(Error::InvalidHandle));
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    Ok(())
}

#[test]
fn every_freeze_and_replay_cutoff_aborts_without_refund() -> Result<(), Error> {
    for budget in 0..256 {
        let mut graph = Graph::default();
        let mut work = budget;
        let mut tx = graph.begin(&mut work)?;
        let mut attempt = || {
            let weak = tx.alloc(Variable)?;
            let (_, alias) = pinned(&mut tx, weak)?;
            let x = tx.alloc(Byte)?;
            tx.unify(weak, x, site(5))?;
            tx.instantiate(alias, site(6))?;
            let label = tx.concrete([("input", None)], site(7))?;
            tx.equal(label, label, site(8))
        };
        let result = attempt();
        let commit = tx.commit();
        if commit.is_ok() {
            result?;
            assert_eq!(work, 0);
            return Ok(());
        }
        assert_eq!(commit, Err(Error::WorkLimit));
        assert_eq!(work, 0);
        assert!(graph.constraints().is_empty());
    }
    panic!("no successful cutoff")
}

#[test]
fn invalid_scopes_and_foreign_or_reused_binding_ids_block_commit() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let weak = tx.alloc(Variable)?;
    let (stale, _) = pinned(&mut tx, weak)?;
    tx.probe()?;
    let mut tx = graph.begin(&mut work)?;
    let weak = tx.alloc(Variable)?;
    let (live, _) = pinned(&mut tx, weak)?;
    tx.commit()?;
    let mut other = Graph::default();
    for (graph, id) in [(&mut other, live), (&mut graph, stale)] {
        let mut tx = graph.begin(&mut work)?;
        assert_eq!(tx.instantiate(id, site(1)), Err(Error::InvalidHandle));
        assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    }
    let mut tx = graph.begin(&mut work)?;
    let outer = tx.declaration()?;
    let _inner = tx.declaration()?;
    let evaluation = tx.unknown()?;
    assert_eq!(
        tx.freeze(
            outer,
            Initializer::Other,
            Judgment {
                ty: weak,
                evaluation
            },
            site(2)
        ),
        Err(Error::InvalidHandle)
    );
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    Ok(())
}

#[test]
fn shared_type_dag_is_linear() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1 << 21;
    let mut tx = graph.begin(&mut work)?;
    let mark = tx.declaration()?;
    let evaluation = tx.concrete([], 0..1)?;
    let mut ty = tx.alloc(Variable)?;
    for _ in 0..32768 {
        ty = arrow(&mut tx, ty, evaluation, ty)?;
    }
    let id = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        site(1),
    )?;
    let mut fresh = tx.instantiate(id, site(2))?.ty;
    for _ in 0..32768 {
        let (left, _, right) = parts(&mut tx, fresh)?;
        assert_eq!(left, right);
        fresh = left;
    }
    assert_eq!(tx.resolve(fresh)?.1, Variable);
    tx.commit()
}

#[test]
fn first_decisive_budget_keeps_replayed_pin_and_current_use() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let unit = tx.alloc(Unit)?;
    let (_, alias) = pinned(&mut tx, unit)?;
    let use_site = tx.instantiate(alias, site(5))?;
    let (_, latent, _) = parts(&mut tx, use_site.ty)?;
    tx.commit()?;
    // One committed graph, independent trials at each cutoff. The first
    // proof step is the current equality. The pin is two steps deeper.
    for budget in 0..256 {
        let mut trial = budget;
        let mut tx = graph.begin(&mut trial)?;
        let attempt = tx
            .concrete([("output", None)], site(6))
            .and_then(|out| tx.equal(latent, out, site(7)));
        match tx.commit() {
            Err(Error::WorkLimit) => continue,
            Err(Error::Conflict(proof)) => {
                attempt?;
                assert_eq!(trial, 0);
                assert_eq!(proof.primary, site(7));
                assert!(proof.truncated);
                assert_eq!(proof.absence.len(), 1);
                let prior = proof.absence[0].replay.as_ref().unwrap();
                assert_eq!(prior.instance, use_site.id);
                assert_eq!(prior.original, site(2));
                assert_eq!(prior.usage, site(5));
                return Ok(());
            }
            other => panic!("unexpected result {other:?}"),
        }
    }
    panic!("no conflict")
}

// Hand-built effect graphs for the two Lincoln fixtures. Use two staged
// latent rows as the ordered A,B interface. Omit syntax and call lowering.
fn wrappers(tx: &mut Transaction<'_>, pins: bool, depth: &mut usize) -> Result<(), Error> {
    let unit = tx.alloc(Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let mut previous = None;
    for level in 0..=if pins { 6 } else { 15 } {
        *depth = level;
        let mark = tx.declaration()?;
        let a = tx.unknown()?;
        let b = tx.unknown()?;
        if let Some(binding) = previous {
            let c;
            let calls = if pins {
                c = tx.unknown()?;
                &[(a, c), (c, b), (c, a), (b, c), (c, c)][..]
            } else {
                &[(a, b), (a, b)][..]
            };
            for &(left, right) in calls {
                let call = tx.instantiate(binding, 1..2)?;
                let (_, x, next) = parts(tx, call.ty)?;
                let (_, y, _) = parts(tx, next)?;
                tx.equal(left, x, 2..3)?;
                tx.equal(right, y, 3..4)?;
            }
        } else if pins {
            let mut body = a;
            for r in [b, a, b, a] {
                body = tx.union(body, r, 4..5)?;
            }
            tx.pure(body, 5..6)?;
        } else {
            let h = tx.unknown()?;
            let output = tx.concrete([("output", None)], 6..7)?;
            let ah = tx.union(a, h, 7..8)?;
            let hb = tx.union(h, b, 8..9)?;
            tx.equal(ah, output, 9..10)?;
            tx.equal(hb, b, 10..11)?;
        }
        let next = arrow(tx, unit, b, unit)?;
        let ty = arrow(tx, unit, a, next)?;
        previous = Some(tx.freeze(
            mark,
            Initializer::Function,
            Judgment { ty, evaluation },
            0..11,
        )?);
    }
    Ok(())
}

#[test]
fn lincoln_expansion_limits_are_not_language_rejections() -> Result<(), Error> {
    for (src, len, pins) in [
        (include_str!("fixtures/residual15.glia"), 867, false),
        (include_str!("fixtures/pin348.glia"), 348, true),
    ] {
        assert_eq!(src.len(), len);
        glia_frontend::parse_file(src).unwrap();
        let mut graph = Graph::default();
        let mut work = 1 << 21;
        let mut tx = graph.begin(&mut work)?;
        let mut depth = 0;
        let failure = wrappers(&mut tx, pins, &mut depth);
        println!(
            "{len} bytes, level {depth}, {} equations, {} work, {failure:?}",
            tx.constraints().len(),
            (1 << 21) - tx.remaining()
        );
        assert_eq!(failure, Err(Error::RowLimit));
        assert_eq!(tx.commit(), failure);
        assert!(graph.constraints().is_empty());
    }
    Ok(())
}

#[test]
fn nested_plans_share_a_single_storage_cap() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1 << 21;
    let mut tx = graph.begin(&mut work)?;
    let outer = tx.declaration()?;
    let inner = tx.declaration()?;
    let mut latent = tx.unknown()?;
    for _ in 0..MAX_ROWS / 2 {
        latent = tx.union(latent, latent, 0..1)?;
    }
    let unit = tx.alloc(Unit)?;
    let ty = arrow(&mut tx, unit, latent, unit)?;
    let rhs = Judgment {
        ty,
        evaluation: tx.concrete([], 1..2)?,
    };
    let id = tx.freeze(inner, Initializer::Function, rhs, site(1))?;
    assert_eq!(
        tx.freeze(outer, Initializer::Function, rhs, site(2)),
        Err(Error::SchemeLimit)
    );
    assert_eq!(tx.commit(), Err(Error::SchemeLimit));
    assert_eq!(graph.initializer(id), Err(Error::InvalidHandle));
    let mut tx = graph.begin(&mut work)?;
    let unit = tx.alloc(Unit)?;
    pinned(&mut tx, unit)?;
    tx.commit()
}
