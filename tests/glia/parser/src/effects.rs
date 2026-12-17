//! Exercise commit, propagation, failure and retry in one ordinary Cell.
use glia_frontend::types::{Error, Graph, RowExpr, Shape::*, MAX_EQUALITIES, MAX_NODES, MAX_ROWS};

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
                    assert!(proof.truncated);
                }
                "work" => assert_eq!(tx.commit(), Err(Error::WorkLimit)),
                "allocation" => {
                    // The first allocation at commit reserves solver scratch.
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
