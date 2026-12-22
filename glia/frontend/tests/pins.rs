//! Hand-checked judgments. The latest replay can be the writer's wrapper,
//! while the decisive purity constraint belongs to a prior partial application.
use glia_frontend::types::{Shape::*, *};

const BASE: &str = "let w () = perform IO::write_i32 0 let h () = w () let p () f !pure = f () let a = p let q = p () let r = a ()";

const SOURCES: [&str; 7] = [
    BASE,
    "q w",
    "q h",
    "r w",
    "r h",
    "q (func () -> ())",
    "r (func () -> ())",
];

fn site(source: u32, text: &str) -> Origin {
    let start = SOURCES[source as usize].rfind(text).unwrap();
    Origin {
        source,
        span: start..start + text.len(),
    }
}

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
        panic!("expected function")
    };
    Ok((argument, latent, result))
}

#[derive(Clone, Copy)]
enum Construction {
    Original,
    Binary,
    Joined,
}

fn check_use(
    mut graph: Graph,
    alias: bool,
    wrapper: bool,
    links: usize,
    mode: Construction,
) -> Result<(), Error> {
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let unit = tx.alloc(Unit)?;
    let evaluation = tx.concrete([], site(0, "()"))?;
    let function = |tx: &mut Transaction<'_>, start, ty, name| {
        tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            site(0, name),
        )
    };
    let start = tx.declaration()?;
    let operation = site(0, "perform IO::write_i32 0");
    let output = tx.concrete([("output", None)], operation.clone())?;
    let ty = arrow(&mut tx, unit, output, unit)?;
    let w = function(&mut tx, start, ty, "w () =")?;

    let start = tx.declaration()?;
    let writer = tx.instantiate(w, site(0, "w ()"))?;
    let mut latent = tx.unknown()?;
    let callee = arrow(&mut tx, unit, latent, unit)?;
    tx.unify(writer.ty, callee, site(0, "w ()"))?;
    for _ in 0..links {
        let next = tx.unknown()?;
        tx.equal(next, latent, site(0, "w ()"))?;
        latent = next;
    }
    latent = match mode {
        Construction::Original => latent,
        Construction::Binary => {
            let left = tx.union(evaluation, latent, site(0, "w ()"))?;
            tx.union(left, left, site(0, "w ()"))?
        }
        Construction::Joined => {
            let left = tx.join(evaluation, latent, site(0, "w ()"))?;
            tx.join(left, left, site(0, "w ()"))?.row()
        }
    };
    let ty = arrow(&mut tx, unit, latent, unit)?;
    let h = function(&mut tx, start, ty, "h () =")?;

    let start = tx.declaration()?;
    // A disconnected pin with the same site precedes the selected pin.
    let hidden = tx.unknown()?;
    tx.pure(hidden, site(0, "!pure"))?;
    let effect = tx.unknown()?;
    let endpoint = match mode {
        Construction::Original => effect,
        Construction::Binary => tx.union(effect, evaluation, site(0, "f ()"))?,
        Construction::Joined => tx
            .join_constraint(effect, evaluation, site(0, "f ()"))?
            .row(),
    };
    tx.pure(endpoint, site(0, "!pure"))?;
    let callback = arrow(&mut tx, unit, effect, unit)?;
    let result = arrow(&mut tx, callback, effect, unit)?;
    let ty = arrow(&mut tx, unit, evaluation, result)?;
    let p = function(&mut tx, start, ty, "p () f")?;
    let (binding, application, name) = if alias {
        (tx.alias(p, site(0, "a = p"))?, "a ()", "r")
    } else {
        (p, "p ()", "q")
    };
    let start = tx.declaration()?;
    let partial = tx.instantiate(binding, site(0, application))?;
    let ty = parts(&mut tx, partial.ty)?.2;
    let q = tx.freeze(
        start,
        Initializer::PartialApplication,
        Judgment { ty, evaluation },
        site(0, name),
    )?;
    tx.commit()?;

    let baseline = graph.constraints().len();
    let source = 1 + 2 * u32::from(alias) + u32::from(wrapper);
    let call = SOURCES[source as usize];
    let mut first = None;
    let mut retained = None;
    // Sweep through the first decisive allowance and one additional step.
    // Also test a full optional prefix on the same committed graph.
    for cap in (0..4096).chain([100_000]) {
        if first.is_some_and(|n| cap > n + 1 && cap != 100_000) {
            continue;
        }
        let mut credits = cap;
        let mut tx = graph.begin(&mut credits)?;
        let mut stale = None;
        let attempt = (|| {
            let use_q = tx.instantiate(q, site(source, name))?;
            let actual = tx.instantiate(if wrapper { h } else { w }, site(source, &call[2..]))?;
            stale = Some((use_q.id, actual.id));
            let expected = parts(&mut tx, use_q.ty)?.0;
            tx.unify(expected, actual.ty, site(source, call))?;
            tx.commit()
        })();
        assert_eq!(graph.constraints().len(), baseline);
        let proof = match attempt {
            Err(Error::WorkLimit) if first.is_none() => {
                assert_eq!(credits, 0);
                continue;
            }
            Err(Error::Conflict(proof)) => proof,
            unexpected => panic!("{call} at {cap}: {unexpected:?}"),
        };
        let cutoff = *first.get_or_insert(cap);
        if cap == cutoff {
            assert!((1..4095).contains(&cutoff));
            println!("{call} links={links} first rejection={cutoff}");
        }
        assert_eq!(proof.primary, site(source, call));
        assert_eq!(proof.required, operation);
        assert_eq!(
            (proof.label.name(), proof.label.argument()),
            ("output", None)
        );
        let (old_q, stale) = stale.unwrap();
        let latest = proof.absence[0].replay.as_ref().unwrap();
        assert_eq!(latest.instance, if wrapper { stale } else { partial.id });
        if cap == cutoff {
            assert!(proof.truncated);
            assert_eq!(proof.absence.len(), 1);
        }
        if links > MAX_EVIDENCE {
            assert!(proof.truncated);
            if cap == 100_000 {
                assert_eq!(proof.absence.len(), MAX_EVIDENCE);
            }
            assert!(proof
                .absence
                .iter()
                .all(|step| step.origin != site(0, "!pure")));
        }
        let pin = proof.pin().unwrap();
        assert_eq!(pin.origin, site(0, "!pure"));
        assert!(!pin.multiple);
        let replay = pin.replay.as_ref().unwrap();
        assert_eq!(replay.original, pin.origin);
        assert_eq!(replay.instance, partial.id);
        assert_eq!(replay.usage, site(0, application));
        assert_eq!((replay.binding, replay.declaration), (binding, p));
        assert_eq!(
            replay.binding_origin,
            site(0, if alias { "a = p" } else { "p () f" })
        );
        assert_eq!(replay.declaration_origin, site(0, "p () f"));
        assert_eq!(graph.instance(stale), Err(Error::InvalidHandle));
        if cap == cutoff {
            retained = Some((proof, old_q));
        }
        if cap == 100_000 {
            let retry = 5 + u32::from(alias);
            let mut tx = graph.begin(&mut work)?;
            let good = tx.instantiate(q, site(retry, name))?;
            let expected = parts(&mut tx, good.ty)?.0;
            let pure = arrow(&mut tx, unit, evaluation, unit)?;
            tx.unify(expected, pure, site(retry, "func () -> ()"))?;
            tx.commit()?;
            assert_eq!(graph.instance(good.id)?, &good);
            assert_eq!(graph.instance(stale), Err(Error::InvalidHandle));
        }
    }
    // The first conflict outlives later conflicts, successful slot reuse
    // and finally the graph itself.
    let (proof, old_q) = retained.unwrap();
    assert_eq!(graph.instance(old_q), Err(Error::InvalidHandle));
    drop(graph);
    let evidence = proof.evidence();
    assert!(evidence.truncated);
    assert_eq!(evidence.label.name(), "output");
    assert_eq!(evidence.required, &operation);
    assert_eq!(evidence.steps.len(), 1);
    let latest = evidence.steps[0].replay.as_ref().unwrap();
    let pin = evidence.pin.unwrap();
    let earlier = pin.replay.as_ref().unwrap();
    assert_eq!(earlier.instance, partial.id);
    assert_eq!(earlier.usage, site(0, application));
    assert_eq!(pin.origin, site(0, "!pure"));
    assert_eq!(latest.instance != earlier.instance, wrapper);
    assert_eq!(proof.primary, site(source, call));
    assert_eq!(proof.required, operation);
    assert_eq!(
        proof.pin().unwrap().replay.as_ref().unwrap().instance,
        partial.id
    );
    Ok(())
}

#[test]
fn pin_survives_writer_replay_and_truncation() -> Result<(), Error> {
    for alias in [false, true] {
        for policy in [
            Graph::reference,
            Graph::factoring,
            Graph::summarizing,
            Graph::covering,
            Graph::endpoints,
        ] {
            for mode in [
                Construction::Original,
                Construction::Binary,
                Construction::Joined,
            ] {
                check_use(policy(), alias, false, 0, mode)?;
                check_use(policy(), alias, true, 0, mode)?;
                check_use(policy(), alias, true, 24, mode)?;
            }
        }
    }
    Ok(())
}

#[test]
fn multiple_distinguishes_joint_pins_from_alternative_derivations() -> Result<(), Error> {
    let payload = "x".repeat(MAX_LABEL_BYTES - "fail".len());
    let mut work = 100_000;
    for joint in [false, true] {
        for order in [[0, 1], [1, 0]] {
            for mask in 0usize..4 {
                let mut selected = None;
                for mut graph in [
                    Graph::reference(),
                    Graph::factoring(),
                    Graph::summarizing(),
                    Graph::covering(),
                    Graph::endpoints(),
                ] {
                    let mut tx = graph.begin(&mut work)?;
                    let start = tx.declaration()?;
                    let hidden = tx.unknown()?;
                    tx.pure(hidden, 10..11)?;
                    let x = tx.unknown()?;
                    let y = tx.unknown()?;
                    let target = if joint { tx.union(x, y, 0..1)? } else { x };
                    let required = tx.concrete([("fail", Some(payload.as_str()))], 2..3)?;
                    for i in order {
                        if mask & (1 << i) != 0 {
                            tx.pure(if joint && i == 1 { y } else { x }, 10 + i..11 + i)?;
                        }
                    }
                    let unit = tx.alloc(Unit)?;
                    let ty = arrow(&mut tx, unit, target, unit)?;
                    let evaluation = tx.concrete([], 0..1)?;
                    let binding = tx.freeze(
                        start,
                        Initializer::Function,
                        Judgment { ty, evaluation },
                        0..1,
                    )?;
                    let instance = tx.instantiate(binding, 1..2)?;
                    let fresh = parts(&mut tx, instance.ty)?.1;
                    tx.commit()?;
                    for (target, replay) in [(target, None), (fresh, Some(instance.id))] {
                        let mut tx = graph.begin(&mut work)?;
                        tx.equal(target, required, 14..15)?;
                        let rejects = if joint { mask == 3 } else { mask != 0 };
                        if !rejects {
                            tx.probe()?;
                            continue;
                        }
                        let Err(Error::Conflict(proof)) = tx.probe() else {
                            panic!("missing conflict")
                        };
                        let view = proof.evidence();
                        assert_eq!(view.label.argument(), Some(payload.as_str()));
                        assert_eq!(view.pin.unwrap().multiple, joint);
                        assert_eq!(proof.label.name(), "fail");
                        assert_eq!(proof.label.argument(), Some(payload.as_str()));
                        assert_eq!(proof.primary.span, 14..15);
                        assert_eq!(proof.required.span, 2..3);
                        let pin = proof.pin().unwrap();
                        assert!(order
                            .iter()
                            .any(|&i| mask & (1 << i) != 0 && pin.origin.span == (10 + i..11 + i)));
                        assert_eq!(pin.multiple, joint);
                        assert_eq!(pin.replay.as_ref().map(|r| r.instance), replay);
                        assert_eq!(&pin.origin, selected.get_or_insert(pin.origin.clone()));
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn inferred_empty_reuses_rolled_back_pin_slot_without_becoming_a_pin() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let x = tx.unknown()?;
    let output = tx.concrete([("output", None)], 0..1)?;
    // Keep an unrelated pin in the same word through rollback.
    let other = tx.unknown()?;
    tx.pure(other, 3..4)?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    tx.pure(x, 1..2)?;
    tx.probe()?;
    let mut tx = graph.begin(&mut work)?;
    let empty = tx.concrete([], 1..2)?;
    tx.equal(x, empty, 1..2)?;
    tx.equal(x, output, 2..3)?;
    let Err(Error::Conflict(proof)) = tx.commit() else {
        panic!("missing conflict")
    };
    assert!(proof.pin().is_none());
    let mut tx = graph.begin(&mut work)?;
    let twice = tx.union(other, other, 4..5)?;
    tx.equal(twice, output, 5..6)?;
    let Err(Error::Conflict(proof)) = tx.commit() else {
        panic!("lost committed pin")
    };
    let pin = proof.pin().unwrap();
    assert_eq!(pin.origin.span, 3..4);
    assert!(!pin.multiple);
    Ok(())
}
