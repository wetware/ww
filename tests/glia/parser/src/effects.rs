//! Exercise commit, propagation, failure and retry in one ordinary Cell.
use glia_frontend::types::{
    Error, Graph, Identity, Initializer, JoinSource, Judgment, Mapping, RowExpr, Shape::*, Slot,
    MAX_EQUALITIES, MAX_NODES, MAX_ROWS,
};

#[path = "../../../../glia/frontend/tests/fixtures/families.rs"]
mod families;
#[path = "../../../../glia/frontend/tests/fixtures/measure.rs"]
mod measure;

const WORK: u32 = 1 << 21;

/// Run the native graph fixtures unchanged. Sample retained requests after
/// commit or rollback while the graph still owns its backing buffers.
pub fn measure(case: &str, mode: u8) -> (measure::Sample, usize) {
    use families::Family::*;
    let family = match case {
        "residual" => Residual,
        "purity" => Purity,
        "private12" => Private(12),
        "private24" => Private(24),
        "neutral" => Neutral,
        "input" => Input,
        "pins" => Pins,
        "unary256" => Unary(256),
        "unary512" => Unary(512),
        "unary1024" => Unary(1024),
        "mixed256" => Mixed(256),
        "mixed512" => Mixed(512),
        "mixed1024" => Mixed(1024),
        "capture256" => Capture(256),
        "capture512" => Capture(512),
        "late256" => Late(256),
        "fixed512" => Fixed(512),
        "pinned256" => Pinned(256),
        "nested256" => Nested(256),
        _ => panic!("unknown graph fixture"),
    };
    let before = super::LIVE.load(super::Relaxed);
    let mut graph = measure::graph(mode);
    let sample = measure::Sample::run(&mut graph, family, mode);
    (sample, super::LIVE.load(super::Relaxed) - before)
}

pub fn run(case: &str) -> Result<u32, Error> {
    if case == "endpoint" {
        return families::check_endpoint();
    }
    if case == "prefix" {
        return families::check_prefix();
    }
    let mut graph = match case {
        "factoring" => Graph::factoring(),
        "projection" => Graph::summarizing(),
        _ => Graph::default(),
    };
    let mut work = WORK;
    let mut tx = graph.begin(&mut work)?;
    let x = tx.alloc(Variable)?;
    let unit = tx.alloc(Unit)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let output = tx.concrete([("output", None)], 0..1)?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    match case {
        "combined" => {
            // Keep type trail, traversal capacities and all effect tables
            // live through the consistency check. Fill both graph quotas.
            let (mut l, mut r) = (x, unit);
            for _ in 1..MAX_NODES / 2 {
                l = tx.alloc(Arrow {
                    argument: l,
                    latent: a,
                    result: unit,
                })?;
                r = tx.alloc(Arrow {
                    argument: r,
                    latent: b,
                    result: unit,
                })?;
            }
            tx.unify(l, r, 1..2)?;
            assert_eq!(tx.resolve(x)?.1, Unit);
            tx.pure(a, 2..3)?;
            for _ in 4..MAX_ROWS {
                let union = tx.union(a, b, 3..4)?;
                tx.equal(union, a, 4..5)?;
            }
            while tx.constraints().len() < MAX_EQUALITIES {
                tx.equal(a, b, 5..6)?;
            }
            tx.commit()?;
        }
        "inspect" => {
            let mut root = a;
            for _ in 3..MAX_ROWS {
                root = tx.union(root, root, 1..2)?;
            }
            tx.commit()?;

            // Exhaust a partial walk, then retry from the committed root.
            for limit in [1024, MAX_ROWS as u32 - 2] {
                let mut allowance = limit;
                let mut tx = graph.begin(&mut allowance)?;
                let mut row = root;
                loop {
                    match tx.inspect(row) {
                        Ok(RowExpr::Union(left, right, _)) => {
                            assert_eq!(left, right);
                            row = left;
                        }
                        Ok(RowExpr::Unknown) => {
                            assert_eq!(row, a);
                            tx.commit()?;
                            break;
                        }
                        Err(Error::WorkLimit) if limit == 1024 => {
                            assert_eq!(tx.commit(), Err(Error::WorkLimit));
                            break;
                        }
                        _ => panic!("unexpected inspection result"),
                    }
                }
                assert_eq!(allowance, 0);
                work -= limit;
            }
        }
        "scheme" => {
            // Each copy needs one fresh leaf and a quarter of the row table
            // for unions. The declaration and two copies fit. A third cannot.
            let mark = tx.declaration()?;
            let mut latent = tx.unknown()?;
            for _ in 0..MAX_ROWS / 4 {
                latent = tx.union(latent, latent, 1..2)?;
            }
            let ty = tx.alloc(Arrow {
                argument: unit,
                latent,
                result: x,
            })?;
            let evaluation = tx.concrete([], 2..3)?;
            let binding = tx.freeze(
                mark,
                Initializer::Function,
                Judgment { ty, evaluation },
                0..3,
            )?;
            tx.commit()?;

            let mut tx = graph.begin(&mut work)?;
            tx.unify(x, unit, 3..4)?;
            tx.pure(a, 4..5)?;
            tx.instantiate(binding, 5..6)?;
            tx.instantiate(binding, 6..7)?;
            assert!(matches!(
                tx.instantiate(binding, 7..8),
                Err(Error::RowLimit)
            ));
            assert_eq!(tx.commit(), Err(Error::RowLimit));

            // Retry in the same graph with the remaining work. Both copies
            // share the captured type but admit opposite effect choices.
            let mut tx = graph.begin(&mut work)?;
            assert_eq!(tx.resolve(x)?.1, Variable);
            tx.equal(a, output, 8..9)?;
            for writing in [false, true] {
                let instance = tx.instantiate(binding, 9..10)?;
                let Arrow {
                    mut latent, result, ..
                } = tx.resolve(instance.ty)?.1
                else {
                    panic!("missing replayed arrow");
                };
                assert_eq!(result, x);
                for _ in 0..MAX_ROWS / 4 {
                    let RowExpr::Union(left, right, _) = tx.inspect(latent)? else {
                        panic!("missing replayed union");
                    };
                    assert_eq!(left, right);
                    latent = left;
                }
                assert!(matches!(tx.inspect(latent)?, RowExpr::Unknown));
                if writing {
                    tx.equal(latent, output, 10..11)?;
                } else {
                    tx.pure(latent, 11..12)?;
                }
            }
            tx.commit()?;
        }
        "identities" => {
            // Refuse the first occurrence record, then reuse the rolled-back
            // empty row's slot. Even a discarded operand needs a valid stamp.
            let stale = tx.concrete([], 1..2)?;
            super::FAIL_NEXT.store(true, super::Relaxed);
            assert!(matches!(tx.join(stale, a, 2..3), Err(Error::Allocation)));
            assert_eq!(tx.commit(), Err(Error::Allocation));
            assert!(graph.joins().is_empty());
            let mut tx = graph.begin(&mut work)?;
            let empty = tx.concrete([], 1..2)?;
            tx.commit()?;
            let mut tx = graph.begin(&mut work)?;
            assert!(matches!(
                tx.join(empty, stale, 2..3),
                Err(Error::InvalidHandle)
            ));
            assert_eq!(tx.commit(), Err(Error::InvalidHandle));
            let mut exhausted = 0;
            let mut tx = graph.begin(&mut exhausted)?;
            assert!(matches!(tx.join(empty, a, 2..3), Err(Error::WorkLimit)));
            assert_eq!(tx.commit(), Err(Error::WorkLimit));
            assert!(graph.joins().is_empty());

            let mut tx = graph.begin(&mut work)?;
            let start = tx.declaration()?;
            let hidden = tx.unknown()?;
            let private = tx.join(hidden, hidden, 2..3)?;
            tx.pure(private.row(), 3..4)?;
            let latent = tx.unknown()?;
            let rows = tx.row_count();
            let left = tx.join(empty, latent, 4..5)?;
            let right = tx.join(left, empty, 4..5)?;
            assert_eq!((left.row(), right.row()), (latent, latent));
            assert_eq!(tx.row_count(), rows);
            tx.pure(right.row(), 5..6)?;
            let ty = tx.alloc(Arrow {
                argument: unit,
                latent: right.row(),
                result: unit,
            })?;
            let binding = tx.freeze(
                start,
                Initializer::Function,
                Judgment {
                    ty,
                    evaluation: empty,
                },
                1..6,
            )?;
            let start = tx.declaration()?;
            let alias = tx.alias(binding, 6..7)?;
            let child = tx.instantiate(alias, 7..8)?;
            let call = tx.call_effect(child.id)?;
            assert_eq!(call.source(), JoinSource::Call(child.id));
            let parent = tx.join(call, empty, 7..8)?;
            let ty = tx.alloc(Arrow {
                argument: unit,
                latent: parent.row(),
                result: unit,
            })?;
            let wrapper = tx.freeze(
                start,
                Initializer::Function,
                Judgment {
                    ty,
                    evaluation: empty,
                },
                6..8,
            )?;
            let outer = tx.instantiate(wrapper, 8..9)?;
            let Arrow { latent: fresh, .. } = tx.resolve(outer.ty)?.1 else {
                panic!("missing wrapper arrow")
            };
            tx.commit()?;
            assert_eq!(graph.joins().len(), 4);
            assert_eq!(graph.joins()[2].left, left);
            assert_eq!(graph.joins()[2].right.row(), empty);
            assert_ne!(left, right);
            let mut view = graph.correspondence(child.id, &mut work)?;
            assert_eq!(view.row_slot(hidden)?, Some(Slot::Removed));
            let mut seen = 0;
            view.joins(|join, uses, equations| {
                let (rule, result, at) = [
                    (Identity::Identical, private, 0),
                    (Identity::EmptyLeft, left, 1),
                    (Identity::EmptyRight, right, 1),
                ][seen];
                assert_eq!(join.identity, Some(rule));
                assert_eq!(join.result, result);
                assert_eq!((uses, equations), (0, at));
                seen += 1;
            })?;
            assert_eq!(seen, 3);
            let mut path = 0;
            let mut view = graph.correspondence(outer.id, &mut work)?;
            view.joins(|join, uses, equations| {
                assert_eq!((uses, equations), (1, 1));
                assert_eq!((join.left, join.result), (call, parent));
                seen += 1;
            })?;
            assert_eq!(seen, 4);
            assert!(view.trace(0, |edge| {
                assert!(edge.pin);
                assert_eq!(edge.instance.id, [outer.id, child.id][path]);
                assert_eq!(edge.ordinal, path);
                path += 1;
            })?);
            assert_eq!(path, 2);
            let mut tx = graph.begin(&mut work)?;
            tx.equal(fresh, output, 9..10)?;
            let Err(Error::Conflict(proof)) = tx.commit() else {
                panic!("lost nested pin")
            };
            assert_eq!(proof.label.name(), "output");
            assert_eq!(proof.required.span, 0..1);
            assert_eq!(proof.primary.span, 9..10);
            let pin = proof.pin().unwrap();
            assert_eq!(pin.origin.span, 5..6);
            assert_eq!(pin.replay.as_ref().unwrap().instance, outer.id);
        }
        "projection" => {
            let empty = tx.concrete([], 1..2)?;
            let mark = tx.declaration()?;
            let first = tx.unknown()?;
            let second = tx.unknown()?;
            let hidden = tx.unknown()?;
            let left = tx.union(first, hidden, 2..3)?;
            let right = tx.union(hidden, second, 3..4)?;
            tx.equal(left, output, 4..5)?;
            tx.equal(right, second, 5..6)?;
            let mut ty = unit;
            for latent in [second, first] {
                ty = tx.alloc(Arrow {
                    argument: unit,
                    latent,
                    result: ty,
                })?;
            }
            let binding = tx.freeze(
                mark,
                Initializer::Function,
                Judgment {
                    ty,
                    evaluation: empty,
                },
                1..6,
            )?;
            tx.commit()?;

            // A = B = empty loses the required output. The rejected use
            // rolls back, but its proof must still identify both premises.
            let apply = |tx: &mut glia_frontend::types::Transaction<'_>, value| {
                let call = tx.instantiate(binding, 6..7)?;
                let mut ty = call.ty;
                for (expected, site) in [(empty, 7..8), (value, 8..9)] {
                    let Arrow { latent, result, .. } = tx.resolve(ty)?.1 else {
                        panic!("missing public row");
                    };
                    tx.equal(latent, expected, site)?;
                    ty = result;
                }
                Ok::<_, Error>(call.id)
            };
            let mut tx = graph.begin(&mut work)?;
            let stale = apply(&mut tx, empty)?;
            let Err(Error::Conflict(proof)) = tx.commit() else {
                panic!("lost projected obligation");
            };
            assert_eq!(proof.primary.span, 8..9);
            assert_eq!(proof.required.span, 0..1);
            let replay = proof.absence[0].replay.as_ref().unwrap();
            let derived = replay.derivation.unwrap();
            assert_eq!((derived.instance, derived.premises), (stale, 0b11));
            assert_eq!(graph.derivation(2), None);

            // Retry with output and a new typed label on B only.
            let mut tx = graph.begin(&mut work)?;
            let extra = tx.concrete([("output", None), ("fail", Some("Read"))], 9..10)?;
            let valid = apply(&mut tx, extra)?;
            tx.commit()?;
            assert_eq!(graph.instance(stale), Err(Error::InvalidHandle));
            let mut view = graph.correspondence(valid, &mut work)?;
            assert_eq!(view.row_slot(hidden)?, Some(Slot::Removed));
            let mut count = 0;
            view.projections(|eq, derivation| {
                assert_eq!(derivation.instance, valid);
                assert_eq!(graph.derivation(2 + count), Some(derivation));
                assert_eq!(eq, &graph.constraints()[2 + count]);
                count += 1;
            })?;
            assert_eq!(count, 2);
        }
        "factoring" => {
            let mark = tx.declaration()?;
            let private = tx.unknown()?;
            let hidden = tx.union(private, private, 1..2)?;
            tx.pure(hidden, 2..3)?;
            let latent = tx.unknown()?;
            tx.pure(latent, 3..4)?;
            let ty = tx.alloc(Arrow {
                argument: unit,
                latent,
                result: unit,
            })?;
            let evaluation = tx.concrete([], 4..5)?;
            let binding = tx.freeze(
                mark,
                Initializer::Function,
                Judgment { ty, evaluation },
                0..5,
            )?;
            tx.commit()?;

            let mut tx = graph.begin(&mut work)?;
            let stale = tx.instantiate(binding, 5..6)?;
            super::FAIL_NEXT.store(true, super::Relaxed);
            assert_eq!(tx.instantiate(binding, 6..7), Err(Error::Allocation));
            assert_eq!(tx.commit(), Err(Error::Allocation));
            assert_eq!(graph.constraints().len(), 2);

            let mut tx = graph.begin(&mut work)?;
            let instance = tx.instantiate(binding, 7..8)?;
            tx.commit()?;
            assert_eq!(graph.instance(stale.id), Err(Error::InvalidHandle));
            assert_eq!(graph.constraints().len(), 3);
            let mut view = graph.correspondence(instance.id, &mut work)?;
            assert_eq!(view.row_slot(private)?, Some(Slot::Removed));
            assert_eq!(view.row_slot(hidden)?, Some(Slot::Removed));
            let Some(Slot::Fresh(fresh)) = view.row_slot(latent)? else {
                panic!("missing public row")
            };
            let mut count = 0;
            view.visit(|item| {
                if let Mapping::Equality(edge) = item {
                    assert_eq!(edge.ordinal, count);
                    assert!(edge.pin);
                    assert_eq!(edge.original, &graph.constraints()[count]);
                    assert_eq!(
                        edge.replayed,
                        (count == 1).then_some(&graph.constraints()[2])
                    );
                    count += 1;
                }
            })?;
            assert_eq!(count, 2);
            let mut tx = graph.begin(&mut work)?;
            tx.equal(fresh, output, 8..9)?;
            let Err(Error::Conflict(proof)) = tx.commit() else {
                panic!("lost public pin")
            };
            let pin = proof.pin().unwrap();
            assert_eq!(pin.origin.span, 3..4);
            assert_eq!(pin.replay.as_ref().unwrap().instance, instance.id);
        }
        "correspondence" => {
            let mark = tx.declaration()?;
            let latent = tx.unknown()?;
            let witness = tx.unknown()?;
            let union = tx.union(latent, witness, 1..2)?;
            let pinned = tx.union(witness, a, 2..3)?;
            tx.equal(union, output, 3..4)?;
            tx.pure(pinned, 4..5)?;
            let arrow = Arrow {
                argument: unit,
                latent,
                result: unit,
            };
            let ty = tx.alloc(arrow)?;
            let evaluation = tx.concrete([], 5..6)?;
            let binding = tx.freeze(
                mark,
                Initializer::Function,
                Judgment { ty, evaluation },
                0..6,
            )?;
            let instance = tx.instantiate(binding, 6..7)?;
            tx.commit()?;

            // Lookup, one type, four rows and two equalities. Reserve one
            // unit too few from the same budget. No callback may run.
            const COST: u32 = 1 + 1 + 4 + 2;
            let mut allowance = COST - 1;
            work -= allowance;
            let mut short = graph.correspondence(instance.id, &mut allowance)?;
            assert_eq!(
                short.visit(|_| panic!("partial mapping")),
                Err(Error::WorkLimit)
            );
            assert_eq!(allowance, 0);

            let before = work;
            let mut view = graph.correspondence(instance.id, &mut work)?;
            let mut rows = [None; 4];
            let mut edges = [None; 2];
            let mut count = 0;
            view.visit(|item| {
                count += 1;
                match item {
                    Mapping::Type {
                        original,
                        fresh,
                        frozen,
                    } => {
                        assert_eq!((original, fresh, frozen), (ty, instance.ty, arrow));
                    }
                    Mapping::Row { original, fresh } => {
                        let slot = [latent, witness, union, pinned]
                            .iter()
                            .position(|&r| r == original)
                            .unwrap();
                        assert_ne!(original, fresh);
                        assert!(rows[slot].replace(fresh).is_none());
                    }
                    Mapping::RemovedRow { .. } => panic!("removed connected row"),
                    Mapping::Equality(edge) => {
                        let slot = usize::from(edge.pin);
                        assert_eq!(edge.original, &graph.constraints()[slot]);
                        let replayed = edge.replayed.unwrap();
                        assert_eq!(replayed, &graph.constraints()[slot + 2]);
                        assert!(edges[slot].replace(replayed.left).is_none());
                    }
                }
            })?;
            assert_eq!((count, before - work), (COST - 1, COST));
            let [effect, hidden, sum, pin] = rows.map(|row| row.unwrap());
            assert_eq!(edges, [Some(sum), Some(pin)]);
            let mut tx = graph.begin(&mut work)?;
            assert!(matches!(tx.resolve(instance.ty)?.1, Arrow { latent, .. } if latent == effect));
            assert!(
                matches!(tx.inspect(sum)?, RowExpr::Union(x, y, _) if (x, y) == (effect, hidden))
            );
            assert!(matches!(tx.inspect(pin)?, RowExpr::Union(x, y, _) if (x, y) == (hidden, a)));
            tx.commit()?;
        }
        "wide" => {
            for _ in 4..MAX_ROWS {
                let r = tx.union(a, b, 1..2)?;
                tx.equal(r, output, 2..3)?;
            }
            tx.commit()?;
            for row in [a, b] {
                let mut tx = graph.begin(&mut work)?;
                tx.pure(row, 3..4)?;
                tx.probe()?;
            }
        }
        "repeated" => {
            let ops = glia_frontend::parse_prelude(
                "operation read : unit -> Option Byte !{input,suspend,fail(ReadError)}
                 operation write : Byte -> unit !{output,suspend,fail(WriteError)}",
            )
            .unwrap();
            for op in &ops {
                tx.declared(1, op)?;
            }
            let mut last = a;
            for _ in 0..2048 {
                let next = tx.unknown()?;
                tx.equal(last, next, 1..2)?;
                last = next;
            }
            tx.commit()?;
            for _ in 0..32 {
                let mut tx = graph.begin(&mut work)?;
                tx.pure(last, 2..3)?;
                tx.probe()?;
            }
            let mut tx = graph.begin(&mut work)?;
            tx.equal(a, output, 3..4)?;
            tx.commit()?;
        }
        "chain" | "conflict" | "work" | "storage" | "allocation" => {
            let mut last = a;
            for _ in 4..MAX_ROWS {
                let next = tx.unknown()?;
                tx.equal(last, next, 1..2)?;
                last = next;
            }
            tx.commit()?;
            // Cut the work case short during propagation, after the type
            // merge, adjacency build and first label initialization.
            let limit = if case == "work" {
                4 * MAX_ROWS as u32
            } else {
                work
            };
            let mut allowance = limit;
            let mut tx = graph.begin(&mut allowance)?;
            tx.unify(x, unit, 2..3)?;
            tx.pure(last, 3..4)?;
            match case {
                "chain" => {
                    tx.commit()?;
                    work -= limit - allowance;
                    let mut tx = graph.begin(&mut work)?;
                    tx.equal(a, output, 4..5)?;
                    assert!(matches!(tx.commit(), Err(Error::Conflict(_))));
                    return Ok(WORK - work);
                }
                "conflict" => {
                    tx.equal(a, output, 4..5)?;
                    let Err(Error::Conflict(proof)) = tx.commit() else {
                        panic!("missing contradiction")
                    };
                    assert_eq!(proof.label.name(), "output");
                    assert_eq!(proof.primary.span, 4..5);
                    let pin = proof.pin().unwrap();
                    assert_eq!(pin.origin.span, 3..4);
                    assert!(!pin.multiple);
                    assert!(proof.truncated);
                }
                "work" => assert_eq!(tx.commit(), Err(Error::WorkLimit)),
                "allocation" => {
                    // Refuse the mandatory label reservation before propagation.
                    super::FAIL_NEXT.store(true, super::Relaxed);
                    assert_eq!(tx.commit(), Err(Error::Allocation));
                }
                "storage" => {
                    assert_eq!(tx.unknown(), Err(Error::RowLimit));
                    assert_eq!(tx.commit(), Err(Error::RowLimit));
                }
                _ => unreachable!(),
            }
            work -= limit - allowance;
            let mut tx = graph.begin(&mut work)?;
            assert_eq!(tx.resolve(x)?.1, Variable);
            tx.equal(a, output, 5..6)?;
            tx.unify(x, unit, 6..7)?;
            tx.commit()?;
        }
        _ => panic!("unknown effect case"),
    }
    Ok(WORK - work)
}
