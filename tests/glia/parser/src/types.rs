//! Exercise the frontend without source inference. Each case returns charged work.
use glia_frontend::types::{Error, Graph, Row, Shape::*, MAX_NODES};

pub fn run(case: &str) -> u32 {
    const WORK: u32 = 1 << 21;
    let mut graph = Graph::default();
    let mut tx = graph.begin(WORK).unwrap();
    let x = tx.alloc(Variable).unwrap();
    let unit = tx.alloc(Unit).unwrap();
    let arrow = |argument, latent, result| Arrow {
        argument,
        latent: Row(latent),
        result,
    };
    match case {
        "stages" => {
            let byte = tx.alloc(Byte).unwrap();
            let option = tx.alloc(Option(byte)).unwrap();
            let inner = tx.alloc(arrow(option, 2, unit)).unwrap();
            let outer = tx.alloc(arrow(unit, 1, inner)).unwrap();
            let call = tx.alloc(arrow(unit, 3, x)).unwrap();
            tx.unify(outer, call, 0..1).unwrap();
            assert_eq!(tx.resolve(x).unwrap().1, arrow(option, 2, unit));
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
                a = tx.alloc(arrow(a, 1, r)).unwrap();
                b = tx.alloc(arrow(b, 2, s)).unwrap();
            }
            tx.unify(a, b, 0..1).unwrap();
            assert_eq!(tx.resolve(x).unwrap().1, Unit);
            assert_eq!(tx.constraints().len(), MAX_NODES / 2 - 1);
        }
        "cycle" | "exhaust" => {
            let mut deep = x;
            for _ in 2..MAX_NODES {
                deep = tx.alloc(arrow(deep, 1, unit)).unwrap();
            }
            let setup = WORK - tx.remaining();
            tx.commit().unwrap();
            let (limit, expected) = if case == "cycle" {
                (WORK, Error::InfiniteType)
            } else {
                (MAX_NODES as u32 / 2, Error::WorkLimit)
            };
            let mut tx = graph.begin(limit).unwrap();
            assert_eq!(tx.unify(x, deep, 0..1), Err(expected));
            let spent = limit - tx.remaining();
            assert_eq!(tx.commit(), Err(expected));
            let mut retry = graph.begin(WORK).unwrap();
            assert_eq!(retry.resolve(x).unwrap().1, Variable);
            retry.unify(x, unit, 0..1).unwrap();
            let total = setup + spent + (WORK - retry.remaining());
            retry.commit().unwrap();
            return total;
        }
        _ => panic!("unknown type case"),
    }
    let spent = WORK - tx.remaining();
    tx.commit().unwrap();
    spent
}
