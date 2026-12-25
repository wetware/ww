//! Exhaust all depth-one terms over two variables and three primitives.
//! The reference rewrites tiny trees and shares no graph machinery.
use glia_frontend::types::{Error, Graph, Shape, Transaction, Ty};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Term {
    Var(u8),
    App(&'static str, Vec<Term>),
}
use Term::*;

impl Term {
    fn contains(&self, x: u8) -> bool {
        match self {
            Var(y) => *y == x,
            App(_, args) => args.iter().any(|arg| arg.contains(x)),
        }
    }

    fn substitute(&mut self, x: u8, value: &Term) {
        match self {
            Var(y) if *y == x => *self = value.clone(),
            Var(_) => {}
            App(_, args) => args.iter_mut().for_each(|arg| arg.substitute(x, value)),
        }
    }
}

fn solvable(mut equations: Vec<(Term, Term)>) -> bool {
    while let Some((a, b)) = equations.pop() {
        if a == b {
            continue;
        }
        match (a, b) {
            (Var(x), t) | (t, Var(x)) => {
                if t.contains(x) {
                    return false;
                }
                for (l, r) in &mut equations {
                    l.substitute(x, &t);
                    r.substitute(x, &t);
                }
            }
            (App(f, xs), App(g, ys)) if f == g && xs.len() == ys.len() => {
                equations.extend(xs.into_iter().zip(ys))
            }
            _ => return false,
        }
    }
    true
}

fn terms(tx: &mut Transaction<'_>) -> Vec<(Ty, Term)> {
    let latent = tx.unknown().unwrap();
    let leaves = [
        (tx.alloc(Shape::Variable).unwrap(), Var(0)),
        (tx.alloc(Shape::Variable).unwrap(), Var(1)),
        (tx.alloc(Shape::Unit).unwrap(), App("unit", vec![])),
        (tx.alloc(Shape::I32).unwrap(), App("i32", vec![])),
        (tx.alloc(Shape::Byte).unwrap(), App("Byte", vec![])),
    ];
    let mut all = leaves.to_vec();
    for (a, x) in &leaves {
        all.push((
            tx.alloc(Shape::Option(*a)).unwrap(),
            App("Option", vec![x.clone()]),
        ));
        all.push((
            tx.alloc(Shape::List(*a)).unwrap(),
            App("list", vec![x.clone()]),
        ));
        for (b, y) in &leaves {
            all.push((
                tx.alloc(Shape::Pair(*a, *b)).unwrap(),
                App("Pair", vec![x.clone(), y.clone()]),
            ));
            let arrow = Shape::Arrow {
                argument: *a,
                latent,
                result: *b,
            };
            all.push((
                tx.alloc(arrow).unwrap(),
                App("->", vec![x.clone(), y.clone()]),
            ));
        }
    }
    all
}

fn accepts(tx: &mut Transaction<'_>, a: Ty, b: Ty) -> bool {
    match tx.unify(a, b, 0..1) {
        Ok(()) => true,
        Err(Error::Mismatch { .. } | Error::InfiniteType) => false,
        Err(e) => panic!("unexpected failure: {e:?}"),
    }
}

#[test]
fn equations_and_subsequent_refinements_match_substitution() {
    let count = terms(&mut Graph::default().begin(&mut 100).unwrap()).len();
    assert_eq!(count, 65);
    for i in 0..count {
        for j in 0..count {
            let mut graph = Graph::default();
            let mut work = 1000;
            let mut tx = graph.begin(&mut work).unwrap();
            let all = terms(&mut tx);
            let first = (all[i].1.clone(), all[j].1.clone());
            let ok = accepts(&mut tx, all[i].0, all[j].0);
            assert_eq!(ok, solvable(vec![first.clone()]), "{first:?}");
            if !ok {
                continue;
            }
            tx.commit().unwrap();

            // Separate probes cannot detect lost sharing when x and y
            // each admit every primitive but must agree with one another.
            for (a, left) in &all[2..5] {
                for (b, right) in &all[2..5] {
                    let mut work = 1000;
                    let mut probe = graph.begin(&mut work).unwrap();
                    let ok = accepts(&mut probe, all[0].0, *a) && accepts(&mut probe, all[1].0, *b);
                    assert_eq!(
                        ok,
                        solvable(vec![
                            (Var(0), left.clone()),
                            (Var(1), right.clone()),
                            first.clone()
                        ]),
                        "{first:?}, then x = {left:?}, y = {right:?}",
                    );
                }
            }

            // Probe each variable independently. Drop each tentative refinement.
            for (var, x) in &all[..2] {
                for (ty, t) in &all {
                    let mut work = 1000;
                    let mut probe = graph.begin(&mut work).unwrap();
                    assert_eq!(
                        accepts(&mut probe, *var, *ty),
                        solvable(vec![(x.clone(), t.clone()), first.clone()]),
                        "{first:?}, then {x:?} = {t:?}",
                    );
                }
            }
        }
    }
}
