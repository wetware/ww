//! Directly enumerate all assignments of two labels to three variables.
//! Each side of an equation is a nonempty union of constants and variables.
use glia_frontend::types::{Error, Graph, JoinOperand, Origin, Row, Transaction};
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

fn fixed(tx: &mut Transaction<'_>, sites: &mut Vec<Set>, labels: Set) -> Result<Row, Error> {
    let i = sites.len();
    sites.push(labels);
    tx.concrete(labels.iter().map(|&s| (s, None)), 100 + i..101 + i)
}

#[derive(Clone, Copy)]
enum Construction {
    Reference,
    Constraint,
    Unguarded,
}

fn build(
    tx: &mut Transaction<'_>,
    vars: [Row; 3],
    side: &[Atom],
    sites: &mut Vec<Set>,
    mode: Construction,
) -> Result<Row, Error> {
    let mut result: Option<JoinOperand> = None;
    for &atom in side {
        let next = match atom {
            Variable(i) => vars[i],
            Constant(labels) => fixed(tx, sites, labels)?,
        };
        result = Some(match result {
            None => next.into(),
            Some(left) => match mode {
                Construction::Reference => tx.union(left.row(), next, 0..1)?.into(),
                Construction::Constraint => tx.join_constraint(left, next, 0..1)?,
                Construction::Unguarded => tx.join(left, next, 0..1)?,
            },
        });
    }
    Ok(result.unwrap().row())
}

#[derive(Debug, PartialEq, Eq)]
struct Cause {
    label: &'static str,
    primary: Origin,
    required: Origin,
}

// Independently check the chosen required site. Relax every other positive
// occurrence of that label to an independent Boolean. Each fixed occurrence
// appears on exactly one side, so its possible values can be checked locally.
fn check_cause(cause: &Cause, equations: &[(&[Atom], &[Atom])], probe: &[Set]) {
    for bits in 0..8 {
        let mut next_site = 100;
        let mut possibilities = |side: &[Atom]| {
            let mut forced = false;
            let mut optional = false;
            for atom in side {
                match atom {
                    Variable(i) => forced |= bits & (1 << i) != 0,
                    Constant(set) => {
                        if set.contains(&cause.label) {
                            if next_site == cause.required.span.start {
                                forced = true;
                            } else {
                                optional = true;
                            }
                        }
                        next_site += 1;
                    }
                }
            }
            // Bit zero admits absence, bit one admits presence.
            u8::from(!forced) | (u8::from(forced || optional) << 1)
        };
        let mut consistent = true;
        for &(lhs, rhs) in equations {
            consistent &= possibilities(lhs) & possibilities(rhs) != 0;
        }
        for (i, &labels) in probe.iter().enumerate() {
            consistent &= possibilities(&[Variable(i)]) & possibilities(&[Constant(labels)]) != 0;
        }
        assert!(!consistent, "selected origin permits assignment {bits:03b}");
    }
}

fn rejection(result: Result<(), Error>, sites: &[Set]) -> Result<Option<Cause>, Error> {
    match result {
        Ok(()) => Ok(None),
        Err(Error::Conflict(proof)) => {
            assert!(proof.pin().is_none() && proof.absence[0].replay.is_none());
            assert!(proof.label.argument().is_none());
            let label = SETS[3]
                .iter()
                .copied()
                .find(|&s| s == proof.label.name())
                .unwrap();
            let index = proof.required.span.start;
            assert_eq!(proof.required, (index..index + 1).into());
            assert!(sites[index - 100].contains(&label));
            Ok(Some(Cause {
                label,
                primary: proof.primary,
                required: proof.required,
            }))
        }
        Err(other) => Err(other),
    }
}

#[test]
fn incremental_constraints_preserve_exactly_the_remaining_assignments() -> Result<(), Error> {
    // No schemes here, so only construction varies.
    let reference = run(Construction::Reference)?;
    assert_eq!(reference, run(Construction::Constraint)?);
    // Negative control. Applying identities directly to solver premises
    // can change the selected derivation even with identical admissions.
    let simplified = run(Construction::Unguarded)?;
    let (mut sites, mut required) = (0, 0);
    for (a, b) in reference.iter().zip(simplified) {
        assert_eq!(a.label, b.label);
        sites += usize::from(a.primary != b.primary);
        required += usize::from(a.required != b.required);
    }
    println!(
        "{} conflicts, {sites} different primary sites, {required} different required sites",
        reference.len()
    );
    Ok(())
}

fn run(mode: Construction) -> Result<Vec<Cause>, Error> {
    let mut conflicts = Vec::new();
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
        let mut graph = if !matches!(mode, Construction::Reference) {
            Graph::default()
        } else {
            Graph::reference()
        };
        let mut sites = vec![];
        let mut equations = vec![];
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
            let before = sites.len();
            let l = build(&mut tx, vars, lhs, &mut sites, mode)?;
            let r = build(&mut tx, vars, rhs, &mut sites, mode)?;
            tx.equal(l, r, i..i + 1)?;
            equations.push((lhs.as_slice(), rhs.as_slice()));
            let cause = rejection(tx.commit(), &sites)?;
            let ok = cause.is_none();
            if let Some(cause) = cause {
                assert_eq!(cause.primary, (i..i + 1).into());
                check_cause(&cause, &equations, &[]);
                equations.pop();
                conflicts.push(cause);
                sites.truncate(before);
            }
            assert_eq!(ok, !reduced.is_empty(), "{prefix:?}");
            commits[usize::from(ok)] += 1;
            if ok {
                models = reduced;
            }

            // A failed commit leaves the old relation. Every probe must also
            // roll back, including successful assignments and new labels.
            for assignment in &all {
                let mut tx = graph.begin(&mut work)?;
                let mark = sites.len();
                for (j, (var, &labels)) in vars.into_iter().zip(assignment).enumerate() {
                    let fixed = fixed(&mut tx, &mut sites, labels)?;
                    tx.equal(var, fixed, 10 + j..11 + j)?;
                }
                let cause = rejection(tx.probe(), &sites)?;
                sites.truncate(mark);
                let ok = cause.is_none();
                if let Some(cause) = cause {
                    // Simultaneous violations permit more than one proof.
                    // Check the precise label using only assignments through
                    // the latest match selected by the proof.
                    let end = cause.primary.span.start;
                    assert!((10..13).contains(&end));
                    assert_eq!(cause.primary, (end..end + 1).into());
                    check_cause(&cause, &equations, &assignment[..=end - 10]);
                    conflicts.push(cause);
                }
                assert_eq!(ok, models.contains(assignment), "{prefix:?} {assignment:?}");
                probes[usize::from(ok)] += 1;
            }
        }
    }
    // Counts are [rejected, accepted].
    assert_eq!(commits, [317, 963]);
    assert_eq!(probes, [54_062, 27_858]);
    Ok(conflicts)
}
