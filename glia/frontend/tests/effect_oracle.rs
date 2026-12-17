//! Directly enumerate all assignments of two labels to three variables.
//! Each side of an equation is a nonempty union of constants and variables.
use glia_frontend::types::{Error, Graph, Row, Transaction};
use std::collections::BTreeSet;

type Set = &'static [&'static str];
const SETS: [Set; 4] = [&[], &["input"], &["output"], &["input", "output"]];

#[derive(Clone, Copy, Debug)]
enum Atom {
    Variable(usize),
    Constant(Set),
}
use Atom::*;

fn evaluate(side: &[Atom], assignment: &[Set; 3]) -> BTreeSet<&'static str> {
    let mut result = BTreeSet::new();
    for &atom in side {
        let labels = match atom {
            Variable(i) => assignment[i],
            Constant(labels) => labels,
        };
        result.extend(labels.iter().copied());
    }
    result
}

fn build(tx: &mut Transaction<'_>, vars: [Row; 3], side: &[Atom]) -> Result<Row, Error> {
    let mut result = None;
    for &atom in side {
        let next = match atom {
            Variable(i) => vars[i],
            Constant(labels) => tx.concrete(labels.iter().map(|&s| (s, None)), 0..1)?,
        };
        result = Some(match result {
            None => next,
            Some(left) => tx.union(left, next, 0..1)?,
        });
    }
    Ok(result.unwrap())
}

fn accepted(result: Result<(), Error>) -> Result<bool, Error> {
    match result {
        Ok(()) => Ok(true),
        Err(Error::Conflict(_)) => Ok(false),
        Err(other) => Err(other),
    }
}

#[test]
fn incremental_constraints_preserve_exactly_the_remaining_assignments() -> Result<(), Error> {
    let mut all = Vec::new();
    for x in SETS {
        for y in SETS {
            for z in SETS {
                all.push([x, y, z]);
            }
        }
    }

    // First force an ambiguous split, a cycle, a rejected pin and a valid retry.
    let [x, y, z] = [Variable(0), Variable(1), Variable(2)];
    let cycle = [
        (vec![x], vec![y, z]),
        (vec![x], vec![Constant(&["output"])]),
        (vec![z], vec![x]),
        (vec![x], vec![Constant(&[])]),
        (vec![y], vec![Constant(&[])]),
    ];
    let mut seed = 866u32;
    let mut draw = |n| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed % n) as usize
    };
    let mut side = || {
        (0..=draw(4))
            .map(|_| match draw(7) {
                i @ 0..=2 => Variable(i),
                i => Constant(SETS[i - 3]),
            })
            .collect::<Vec<_>>()
    };
    let generated = (1..256).map(|_| std::array::from_fn(|_| (side(), side())));
    let mut commits = [0; 2];
    let mut probes = [0; 2];
    for system in std::iter::once(cycle).chain(generated) {
        let mut models = all.clone();
        let mut graph = Graph::default();
        let mut work = 1_000_000;
        let mut tx = graph.begin(&mut work)?;
        let vars = [tx.unknown()?, tx.unknown()?, tx.unknown()?];
        tx.commit()?;

        for (i, (lhs, rhs)) in system.iter().enumerate() {
            let prefix = &system[..=i];
            let reduced: Vec<_> = models
                .iter()
                .copied()
                .filter(|a| evaluate(lhs, a) == evaluate(rhs, a))
                .collect();
            let mut tx = graph.begin(&mut work)?;
            let l = build(&mut tx, vars, lhs)?;
            let r = build(&mut tx, vars, rhs)?;
            tx.equal(l, r, 0..1)?;
            let ok = accepted(tx.commit())?;
            assert_eq!(ok, !reduced.is_empty(), "{prefix:?}");
            commits[usize::from(ok)] += 1;
            if ok {
                models = reduced;
            }

            // A failed commit leaves the old relation. Every probe must also
            // roll back, including successful assignments and new labels.
            for assignment in &all {
                let mut tx = graph.begin(&mut work)?;
                for (var, &labels) in vars.into_iter().zip(assignment) {
                    let fixed = tx.concrete(labels.iter().map(|&s| (s, None)), 0..1)?;
                    tx.equal(var, fixed, 0..1)?;
                }
                let ok = accepted(tx.probe())?;
                assert_eq!(ok, models.contains(assignment), "{prefix:?} {assignment:?}");
                probes[usize::from(ok)] += 1;
            }
        }
    }
    // Counts are [rejected, accepted].
    assert_eq!(commits, [317, 963]);
    assert_eq!(probes, [54_062, 27_858]);
    Ok(())
}
