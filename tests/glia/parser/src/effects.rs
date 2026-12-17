//! Exercise commit, propagation, failure and retry in one ordinary Cell.
use glia_frontend::types::{
    Error, Graph, Initializer, Judgment, Mapping, RowExpr, Shape::*, MAX_EQUALITIES, MAX_NODES,
    MAX_ROWS,
};

const WORK: u32 = 1 << 21;

pub fn run(case: &str) -> Result<u32, Error> {
    let mut graph = Graph::default();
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
                    Mapping::Equality(edge) => {
                        let slot = usize::from(edge.pin);
                        assert_eq!(edge.original, &graph.constraints()[slot]);
                        assert_eq!(edge.replayed, &graph.constraints()[slot + 2]);
                        assert!(edges[slot].replace(edge.replayed.left).is_none());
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
