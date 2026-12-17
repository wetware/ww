//! Exercise the frontend without source inference. Each case returns charged work.
use glia_frontend::types::{Error, Graph, Shape::*, MAX_NODES};

pub fn run(case: &str) -> u32 {
    const WORK: u32 = 1 << 21;
    let mut graph = Graph::default();
    let mut work = WORK;
    let mut tx = graph.begin(&mut work).unwrap();
    let x = tx.alloc(Variable).unwrap();
    let unit = tx.alloc(Unit).unwrap();
    let r1 = tx.unknown().unwrap();
    let r2 = tx.unknown().unwrap();
    let arrow = |argument, latent, result| Arrow {
        argument,
        latent,
        result,
    };
    match case {
        "stages" => {
            let r3 = tx.unknown().unwrap();
            let byte = tx.alloc(Byte).unwrap();
            let option = tx.alloc(Option(byte)).unwrap();
            let inner = tx.alloc(arrow(option, r2, unit)).unwrap();
            let outer = tx.alloc(arrow(unit, r1, inner)).unwrap();
            let call = tx.alloc(arrow(unit, r3, x)).unwrap();
            tx.unify(outer, call, 0..1).unwrap();
            assert_eq!(tx.resolve(x).unwrap().1, arrow(option, r2, unit));
            assert_eq!(tx.constraints().len(), 1);
        }
        "aliases" => {
            let mut last = x;
            for _ in 2..MAX_NODES {
                let next = tx.alloc(Variable).unwrap();
                tx.unify(next, last, 0..1).unwrap();
                last = next;
            }
            tx.unify(last, unit, 0..1).unwrap();
            assert_eq!(tx.resolve(x).unwrap().1, Unit);
        }
        "shared" | "deep" => {
            let mut a = x;
            let mut b = unit;
            for _ in 1..MAX_NODES / 2 {
                let (r, s) = if case == "shared" {
                    (a, b)
                } else {
                    (unit, unit)
                };
                a = tx.alloc(arrow(a, r1, r)).unwrap();
                b = tx.alloc(arrow(b, r2, s)).unwrap();
            }
            tx.unify(a, b, 0..1).unwrap();
            assert_eq!(tx.resolve(x).unwrap().1, Unit);
            assert_eq!(tx.constraints().len(), MAX_NODES / 2 - 1);
        }
        "cycle" | "exhaust" => {
            let mut deep = x;
            for _ in 2..MAX_NODES {
                deep = tx.alloc(arrow(deep, r1, unit)).unwrap();
            }
            tx.commit().unwrap();

            let (limit, expected) = if case == "cycle" {
                (WORK, Error::InfiniteType)
            } else {
                (MAX_NODES as u32 / 2, Error::WorkLimit)
            };
            let mut allowance = limit;
            let mut tx = graph.begin(&mut allowance).unwrap();
            assert_eq!(tx.unify(x, deep, 0..1), Err(expected.clone()));
            let spent = limit - tx.remaining();
            assert_eq!(tx.commit(), Err(expected));
            let mut retry = graph.begin(&mut work).unwrap();
            assert_eq!(retry.resolve(x).unwrap().1, Variable);
            retry.unify(x, unit, 0..1).unwrap();
            let total = spent + (WORK - retry.remaining());
            retry.commit().unwrap();
            return total;
        }
        _ => panic!("unknown type case"),
    }
    tx.commit().unwrap();
    WORK - work
}
