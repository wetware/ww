use glia_frontend::{parse_prelude, types::*};

const OUT: (&str, Option<&str>) = ("output", None);
const IN: (&str, Option<&str>) = ("input", None);
const READ: (&str, Option<&str>) = ("fail", Some("ReadError"));
const WRITE: (&str, Option<&str>) = ("fail", Some("WriteError"));
const SUSPEND: (&str, Option<&str>) = ("suspend", None);

fn conflict(result: Result<(), Error>) -> Conflict {
    match result {
        Err(Error::Conflict(proof)) => proof,
        other => panic!("expected an effect contradiction, got {other:?}"),
    }
}

#[test]
fn ambiguous_callbacks_survive_rejected_and_discarded_refinements() -> Result<(), Error> {
    let mut work = 10_000;
    for multiple in [false, true] {
        let mut graph = Graph::default();
        let mut tx = graph.begin(&mut work)?;
        let a = tx.unknown()?;
        let b = tx.unknown()?;
        let r = tx.unknown()?;
        let union = tx.union(a, b, 0..1)?;
        tx.equal(r, union, 1..2)?;
        let empty = tx.concrete([], 2..3)?;
        let output = tx.concrete([OUT], 3..4)?;
        let input = tx.concrete([IN], 4..5)?;
        let both = tx.concrete([OUT, IN], 5..6)?;
        let target = if multiple { both } else { output };
        tx.equal(r, target, 6..7)?;
        tx.commit()?;

        let mut tx = graph.begin(&mut work)?;
        tx.pure(a, 7..8)?;
        tx.pure(b, 8..9)?;
        let proof = conflict(tx.commit());
        assert!(proof.absence.iter().any(|s| s.reason == Reason::BothAbsent));
        assert!(!proof.truncated);
        for (x, y) in [(target, empty), (empty, target), (target, target)] {
            let mut tx = graph.begin(&mut work)?;
            tx.equal(a, x, 9..10)?;
            tx.equal(b, y, 10..11)?;
            tx.probe()?;
        }
        let mut tx = graph.begin(&mut work)?;
        tx.equal(a, input, 11..12)?;
        tx.equal(b, output, 12..13)?;
        if multiple {
            tx.probe()?;
        } else {
            conflict(tx.commit());
        }
        let mut tx = graph.begin(&mut work)?;
        tx.equal(a, output, 13..14)?;
        tx.equal(b, target, 14..15)?;
        tx.commit()?;
    }
    Ok(())
}

#[test]
fn declared_sets_are_exact_and_include_typed_arguments() -> Result<(), Error> {
    let ops = parse_prelude(
        "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
        operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}
        operation IO::read_digit : unit -> i32 !{input}
        operation IO::write_i32 : i32 -> unit !{output,output}
        operation extra : unit -> unit !{custom(X)}",
    )
    .unwrap();
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let mut declarations = vec![];
    for op in &ops {
        declarations.push(tx.declared(1, op)?);
    }
    let empty = tx.concrete([], 0..1)?;
    let read = tx.concrete([READ, SUSPEND, IN, READ], 0..1)?;
    let write = tx.concrete([SUSPEND, WRITE, OUT], 0..1)?;
    let input = tx.concrete([IN], 0..1)?;
    let output = tx.concrete([OUT], 0..1)?;
    for (row, fixed) in declarations.iter().zip([read, write, input, output]) {
        tx.equal(*row, fixed, 0..1)?;
    }
    let pair = tx.union(read, write, 0..1)?;
    let shared = tx.union(pair, pair, 0..1)?;
    let left = tx.union(shared, empty, 0..1)?;
    let inner = tx.union(empty, read, 0..1)?;
    let right = tx.union(write, inner, 0..1)?;
    tx.equal(left, right, 0..1)?;
    tx.commit()?;

    for label in [READ, WRITE, IN, OUT, SUSPEND, ("custom", Some("X"))] {
        let mut tx = graph.begin(&mut work)?;
        let all = tx.union(left, declarations[4], 0..1)?;
        let fewer = tx.concrete(
            [READ, WRITE, IN, OUT, SUSPEND, ("custom", Some("X"))]
                .into_iter()
                .filter(|l| *l != label),
            0..1,
        )?;
        tx.equal(all, fewer, 1..2)?;
        let proof = conflict(tx.commit());
        assert_eq!((proof.label.name(), proof.label.argument()), label);
    }
    let mut tx = graph.begin(&mut work)?;
    let a = tx.concrete([READ], 0..1)?;
    let b = tx.concrete([WRITE], 0..1)?;
    tx.equal(a, b, 1..2)?;
    conflict(tx.commit());
    Ok(())
}

#[test]
fn purity_before_any_label_binds_both_operands_and_preserves_origins() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let union = tx.union(a, b, 1..2)?;
    let r = tx.unknown()?;
    tx.equal(r, union, 2..3)?;
    tx.pure(
        r,
        Origin {
            source: 2,
            span: 3..8,
        },
    )?;
    tx.commit()?;

    let mut proofs = vec![];
    for row in [a, b] {
        let mut tx = graph.begin(&mut work)?;
        let op = parse_prelude("operation f : i32 -> unit !{output}").unwrap();
        let output = tx.declared(3, &op[0])?;
        tx.equal(row, output, 9..10)?;
        proofs.push(conflict(tx.commit()));
    }
    let mut tx = graph.begin(&mut work)?;
    let replacement = tx.concrete([IN], 11..12)?;
    tx.union(a, replacement, 0..1)?;
    tx.commit()?;
    drop(graph);
    for proof in proofs {
        assert_eq!(proof.label.name(), "output");
        assert_eq!(
            proof.required,
            Origin {
                source: 3,
                span: 26..35
            }
        );
        assert!(!proof.truncated);
        let trace: Vec<_> = proof
            .absence
            .iter()
            .map(|s| (s.reason, s.origin.source, s.origin.span.clone()))
            .collect();
        use Reason::*;
        assert_eq!(
            trace,
            [
                (Equality, 0, 9..10),
                (AbsentResult, 0, 1..2),
                (Equality, 0, 2..3),
                (Equality, 2, 3..8),
                (Fixed, 2, 3..8)
            ]
        );
    }
    Ok(())
}

#[test]
fn cyclic_equations_allow_exactly_the_compatible_refinements() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1000;
    let mut tx = graph.begin(&mut work)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let output = tx.concrete([OUT], 0..1)?;
    let joined = tx.union(b, output, 1..2)?;
    tx.equal(a, joined, 2..3)?;
    tx.equal(b, a, 3..4)?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    tx.pure(b, 4..5)?;
    conflict(tx.commit());
    let mut tx = graph.begin(&mut work)?;
    tx.equal(b, output, 5..6)?;
    tx.probe()?;
    let mut tx = graph.begin(&mut work)?;
    let both = tx.concrete([IN, OUT], 6..7)?;
    tx.equal(a, both, 7..8)?;
    tx.commit()
}

#[test]
fn exact_stages_and_joint_rollback_in_both_orders() -> Result<(), Error> {
    use Shape::*;
    let mut graph = Graph::default();
    let mut work = 2000;
    let mut tx = graph.begin(&mut work)?;
    let x = tx.alloc(Variable)?;
    let n = tx.alloc(Shape::I32)?;
    let u = tx.alloc(Unit)?;
    let immediate = tx.concrete([IN], 1..2)?;
    let first = tx.unknown()?;
    let second = tx.unknown()?;
    let pure = tx.concrete([], 2..3)?;
    let output = tx.concrete([OUT], 3..4)?;
    let arrow = |argument, latent, result| Arrow {
        argument,
        latent,
        result,
    };
    let inner = tx.alloc(arrow(x, second, u))?;
    let value = Judgment {
        ty: tx.alloc(arrow(n, first, inner))?,
        evaluation: immediate,
    };
    let tail = tx.alloc(arrow(n, output, u))?;
    let expected = tx.alloc(arrow(n, pure, tail))?;
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    tx.unify(expected, value.ty, 4..5)?;
    assert_eq!(tx.constraints().len(), 2);
    assert_eq!(tx.resolve(x)?.1, Shape::I32);
    tx.pure(second, 5..6)?;
    let proof = conflict(tx.commit());
    assert!(proof.absence.iter().any(|s| s.origin.span == (4..5)));
    assert!(graph.constraints().is_empty());

    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.resolve(x)?.1, Variable);
    tx.pure(second, 6..7)?;
    assert!(matches!(tx.unify(n, u, 7..8), Err(Error::Mismatch { .. })));
    assert!(matches!(tx.commit(), Err(Error::Mismatch { .. })));
    let mut tx = graph.begin(&mut work)?;
    tx.unify(value.ty, expected, 8..9)?;
    tx.commit()?;

    for (row, incompatible) in [(first, output), (second, pure), (value.evaluation, pure)] {
        let mut tx = graph.begin(&mut work)?;
        tx.equal(row, incompatible, 9..10)?;
        conflict(tx.commit());
    }
    let mut tx = graph.begin(&mut work)?;
    let wider = tx.concrete([IN, OUT], 10..11)?;
    let wider_tail = tx.alloc(arrow(n, wider, u))?;
    tx.unify(inner, wider_tail, 11..12)?;
    conflict(tx.commit());
    Ok(())
}

#[test]
fn abandoned_rows_and_foreign_handles_never_alias_live_slots() -> Result<(), Error> {
    let mut work = 1_000;
    let mut graph = Graph::default();
    let mut tx = graph.begin(&mut work)?;
    let v = tx.unknown()?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let stale = tx.concrete([], 0..1)?;
    tx.equal(stale, v, 0..1)?;
    drop(tx);
    let mut tx = graph.begin(&mut work)?;
    assert!(matches!(tx.inspect(stale), Err(Error::InvalidHandle)));
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    let mut tx = graph.begin(&mut work)?;
    let live = tx.concrete([OUT], 1..2)?;
    assert_ne!(stale, live);
    tx.equal(live, v, 2..3)?;
    let unit = tx.alloc(Shape::Unit)?;
    tx.commit()?;
    let mut other = Graph::default();
    let mut tx = other.begin(&mut work)?;
    let foreign = tx.unknown()?;
    tx.commit()?;
    for bad in [stale, foreign] {
        let mut tx = graph.begin(&mut work)?;
        assert!(matches!(tx.inspect(bad), Err(Error::InvalidHandle)));
        assert_eq!(tx.commit(), Err(Error::InvalidHandle));
        let mut tx = graph.begin(&mut work)?;
        assert_eq!(tx.union(live, bad, 0..1), Err(Error::InvalidHandle));
        assert_eq!(tx.commit(), Err(Error::InvalidHandle));
        let mut tx = graph.begin(&mut work)?;
        assert_eq!(tx.equal(bad, bad, 0..1), Err(Error::InvalidHandle));
        drop(tx);
        let mut tx = graph.begin(&mut work)?;
        assert_eq!(
            tx.alloc(Shape::Arrow {
                argument: unit,
                latent: bad,
                result: unit
            }),
            Err(Error::InvalidHandle)
        );
    }
    Ok(())
}

#[test]
fn every_label_position_is_checked_and_overflow_rolls_back() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1_000_000;
    let mut tx = graph.begin(&mut work)?;
    let v = tx.unknown()?;
    tx.pure(v, 0..1)?;
    let names: Vec<_> = (0..MAX_LABELS).map(|i| format!("E{i}")).collect();
    let mut rows = vec![];
    for name in &names {
        rows.push(tx.concrete([("fail", Some(name.as_str()))], 1..2)?);
    }
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    tx.equal(v, rows[0], 2..3)?;
    assert_eq!(tx.concrete([OUT], 3..4), Err(Error::LabelLimit));
    assert_eq!(tx.commit(), Err(Error::LabelLimit));
    for (name, row) in names.iter().zip(rows) {
        let mut tx = graph.begin(&mut work)?;
        let RowExpr::Fixed(mut labels, _) = tx.inspect(row)? else {
            panic!("expected fixed set")
        };
        assert_eq!(labels.next().unwrap().argument(), Some(name.as_str()));
        assert_eq!(labels.next(), None);
        tx.equal(v, row, 4..5)?;
        assert_eq!(conflict(tx.commit()).label.argument(), Some(name.as_str()));
    }
    let mut tx = graph.begin(&mut work)?;
    tx.pure(v, 5..6)?;
    tx.commit()?;

    let mut graph = Graph::default();
    let mut tx = graph.begin(&mut work)?;
    let exact = "e".repeat(MAX_LABEL_BYTES);
    tx.concrete([(exact.as_str(), None)], 1..2)?;
    assert_eq!(
        tx.concrete([(exact.as_str(), Some("x"))], 1..2),
        Err(Error::LabelSizeLimit)
    );
    assert_eq!(tx.commit(), Err(Error::LabelSizeLimit));
    let mut tx = graph.begin(&mut work)?;
    tx.concrete(names.iter().map(|name| (name.as_str(), None)), 1..2)?;
    tx.commit()
}

#[test]
fn failure_at_each_work_boundary_preserves_prior_state_and_spends_work() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1_000;
    let mut tx = graph.begin(&mut work)?;
    let x = tx.alloc(Shape::Variable)?;
    let n = tx.alloc(Shape::I32)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let r = tx.union(a, b, 0..1)?;
    let output = tx.concrete([OUT], 1..2)?;
    tx.equal(r, output, 2..3)?;
    tx.commit()?;

    let refine = |graph: &mut Graph, budget: &mut u32, probe: bool| {
        let mut tx = graph.begin(budget)?;
        tx.unify(x, n, 3..4)?;
        tx.pure(a, 4..5)?;
        tx.concrete([IN], 5..6)?;
        if probe {
            tx.probe()
        } else {
            tx.commit()
        }
    };
    let before = work;
    refine(&mut graph, &mut work, true)?;
    let cost = before - work;
    for mut budget in 0..cost {
        assert_eq!(
            refine(&mut graph, &mut budget, false),
            Err(Error::WorkLimit)
        );
        assert_eq!(budget, 0);
        assert_eq!(graph.constraints().len(), 1);
        let mut check = graph.begin(&mut work)?;
        assert_eq!(check.resolve(x)?.1, Shape::Variable);
        check.equal(a, output, 6..7)?;
        check.probe()?;
    }
    let mut budget = cost;
    refine(&mut graph, &mut budget, false)?;
    assert_eq!(budget, 0);
    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.resolve(x)?.1, Shape::I32);
    tx.pure(b, 7..8)?;
    conflict(tx.commit());
    Ok(())
}

#[test]
fn bounded_proof_of_a_deep_shared_contradiction() -> Result<(), Error> {
    let mut work = 1_000_000;
    let mut graph = Graph::default();
    let mut tx = graph.begin(&mut work)?;
    let output = tx.concrete([OUT], 0..1)?;
    let mut r = tx.concrete([], 1..2)?;
    for _ in 2..MAX_ROWS {
        r = tx.union(r, r, 2..3)?;
    }
    tx.equal(output, r, 3..4)?;
    let proof = conflict(tx.commit());
    assert!(proof.truncated);
    assert_eq!(proof.absence.len(), MAX_EVIDENCE);
    assert_eq!(proof.absence[1].reason, Reason::BothAbsent);
    assert!(graph.constraints().is_empty());
    let mut tx = graph.begin(&mut work)?;
    tx.unknown()?;
    tx.commit()
}

#[test]
fn wide_union_and_storage_boundaries_on_small_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| -> Result<(), Error> {
            let mut graph = Graph::default();
            let mut work = 3_000_000;
            let mut tx = graph.begin(&mut work)?;
            let a = tx.unknown()?;
            let b = tx.concrete([OUT], 0..1)?;
            tx.commit()?;
            let mut tx = graph.begin(&mut work)?;
            for _ in 2..MAX_ROWS {
                let union = tx.union(a, b, 0..1)?;
                tx.equal(union, b, 1..2)?;
            }
            tx.probe()?;
            let mut tx = graph.begin(&mut work)?;
            for _ in 2..MAX_ROWS {
                tx.unknown()?;
            }
            assert_eq!(tx.unknown(), Err(Error::RowLimit));
            assert_eq!(tx.commit(), Err(Error::RowLimit));
            let mut tx = graph.begin(&mut work)?;
            for _ in 0..MAX_EQUALITIES {
                tx.equal(a, b, 1..2)?;
            }
            assert_eq!(tx.equal(a, b, 2..3), Err(Error::EqualityLimit));
            assert_eq!(tx.commit(), Err(Error::EqualityLimit));
            let mut tx = graph.begin(&mut work)?;
            tx.pure(a, 3..4)?;
            tx.commit()
        })
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
}

#[test]
fn truncated_conflict_keeps_the_causal_origin_from_the_failed_transaction() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 2000;
    let mut tx = graph.begin(&mut work)?;
    let mut last = tx.concrete([OUT], 0..1)?;
    for _ in 0..MAX_EVIDENCE + 1 {
        let next = tx.unknown()?;
        tx.equal(last, next, 1..2)?;
        last = next;
    }
    tx.commit()?;
    let pin = Origin {
        source: 42,
        span: 40..45,
    };
    let mut limited = false;
    for mut allowance in 0..500 {
        let mut tx = graph.begin(&mut allowance)?;
        let result = (|| {
            tx.pure(last, pin.clone())?;
            // This unrelated equation comes after the pin.
            let unrelated = tx.unknown()?;
            tx.equal(last, unrelated, 50..51)?;
            tx.commit()
        })();
        match result {
            Err(Error::WorkLimit) => continue,
            Err(Error::Conflict(proof)) => {
                assert_eq!(proof.primary, pin);
                assert_eq!(proof.required.span, 0..1);
                assert!(proof.truncated);
                if proof.absence.len() == 1 {
                    limited = true;
                }
                if proof.absence.len() == MAX_EVIDENCE {
                    assert!(limited);
                    return Ok(());
                }
            }
            other => panic!("unexpected result {other:?}"),
        }
    }
    panic!("failed to reach the explanation limit")
}

#[test]
fn inspecting_a_retained_union_preserves_every_solution() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1000;
    let mut tx = graph.begin(&mut work)?;
    let a = tx.unknown()?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let b = tx.unknown()?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let origin = Origin {
        source: 7,
        span: 2..8,
    };
    let r = tx.union(a, b, origin.clone())?;
    let output = tx.concrete([OUT], 9..10)?;
    let empty = tx.concrete([], 10..11)?;
    tx.equal(r, output, 11..12)?;
    tx.commit()?;

    let [eq] = graph.constraints() else {
        panic!("expected one equality")
    };
    assert_eq!((eq.left, eq.right), (r, output));
    let root = eq.left;
    let mut tx = graph.begin(&mut work)?;
    let RowExpr::Union(left, right, at) = tx.inspect(root)? else {
        panic!("expected union")
    };
    assert_eq!(at, &origin);
    assert_eq!((left, right), (a, b));
    for operand in [left, right] {
        assert!(matches!(tx.inspect(operand)?, RowExpr::Unknown));
    }
    let RowExpr::Fixed(mut labels, _) = tx.inspect(empty)? else {
        panic!("expected fixed set")
    };
    assert_eq!(labels.next(), None);
    tx.commit()?;
    assert_eq!(graph.constraints().len(), 1);

    for (x, y) in [
        (empty, empty),
        (output, empty),
        (empty, output),
        (output, output),
    ] {
        let mut tx = graph.begin(&mut work)?;
        tx.equal(left, x, 12..13)?;
        tx.equal(right, y, 13..14)?;
        if x == empty && y == empty {
            conflict(tx.probe());
        } else {
            tx.probe()?;
        }
    }
    Ok(())
}

#[test]
fn inspection_prepays_distinct_labels_and_aborts_on_exhaustion() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1000;
    let mut tx = graph.begin(&mut work)?;
    let origin = Origin {
        source: 9,
        span: 1..5,
    };
    tx.concrete([IN], 0..1)?;
    let fixed = tx.concrete([READ, OUT, WRITE, READ], origin.clone())?;
    tx.commit()?;

    // One tentative allocation, one inspection and three distinct labels.
    for mut budget in 1..5 {
        let mut tx = graph.begin(&mut budget)?;
        let tentative = tx.unknown()?;
        assert!(matches!(tx.inspect(fixed), Err(Error::WorkLimit)));
        assert_eq!(tx.commit(), Err(Error::WorkLimit));
        assert_eq!(budget, 0);
        let mut tx = graph.begin(&mut work)?;
        assert!(matches!(tx.inspect(tentative), Err(Error::InvalidHandle)));
    }
    let mut budget = 4;
    let mut tx = graph.begin(&mut budget)?;
    let RowExpr::Fixed(labels, at) = tx.inspect(fixed)? else {
        panic!("expected fixed set")
    };
    assert_eq!(at, &origin);
    let members: Vec<_> = labels.map(|l| (l.name(), l.argument())).collect();
    assert_eq!(members.len(), 3);
    for expected in [READ, WRITE, OUT] {
        assert!(members.contains(&expected));
    }
    tx.commit()?;
    assert_eq!(budget, 0);
    Ok(())
}

#[test]
fn inspect_shared_diamonds_once_per_row() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 2 * MAX_ROWS as u32;
    let mut tx = graph.begin(&mut work)?;
    let leaf = tx.unknown()?;
    let mut root = leaf;
    for _ in 0..(MAX_ROWS - 1) / 3 {
        let left = tx.union(root, leaf, 0..1)?;
        let right = tx.union(leaf, root, 1..2)?;
        root = tx.union(left, right, 2..3)?;
    }
    let mut pending = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(row) = pending.pop() {
        if seen.insert(row) {
            match tx.inspect(row)? {
                RowExpr::Union(a, b, _) => pending.extend([a, b]),
                RowExpr::Unknown => assert_eq!(row, leaf),
                RowExpr::Fixed(..) | RowExpr::Difference(..) => panic!("unexpected row"),
            }
        }
    }
    assert_eq!(seen.len(), MAX_ROWS);
    assert_eq!(tx.remaining(), 0);
    tx.probe()
}
