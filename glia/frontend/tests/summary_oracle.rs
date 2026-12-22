//! Check projection by enumerating the private set, independently of the solver.
//! Each term mask selects rows. Each row value selects typed labels.
use glia_frontend::types::*;

const A: u8 = 1;
const B: u8 = 2;
const H: u8 = 4;
const O: u8 = 8;
type Equations = [(u8, u8); 2];
const RESIDUAL: Equations = [(A | H, O), (H | B, B)];

fn policies() -> [(Graph, bool); 5] {
    [
        (Graph::reference(), false),
        (Graph::factoring(), false),
        (Graph::summarizing(), true),
        (Graph::covering(), true),
        (Graph::endpoints(), true),
    ]
}

fn admits(equations: Equations, a: u8, b: u8, output: u8) -> bool {
    (0..4).any(|h| {
        let term = |mask: u8| {
            [(A, a), (B, b), (H, h), (O, output)]
                .into_iter()
                .filter(|&(bit, _)| mask & bit != 0)
                .fold(0, |set, (_, row)| set | row)
        };
        equations.iter().all(|&(x, y)| term(x) == term(y))
    })
}

fn term(tx: &mut Transaction<'_>, rows: [Row; 4], mask: u8) -> Result<Row, Error> {
    let mut operands = rows
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| (mask & (1 << i) != 0).then_some(r));
    let first = operands.next().unwrap();
    operands.try_fold(first, |left, right| tx.union(left, right, 2..3))
}

fn freeze(
    tx: &mut Transaction<'_>,
    mark: Declaration,
    [a, b]: [Row; 2],
) -> Result<BindingId, Error> {
    let unit = tx.alloc(Shape::Unit)?;
    let mut ty = unit;
    for latent in [b, a] {
        ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent,
            result: ty,
        })?;
    }
    let evaluation = tx.concrete([], 5..6)?;
    tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        0..6,
    )
}

fn constrain(
    tx: &mut Transaction<'_>,
    equations: Equations,
    output: Row,
) -> Result<[Row; 2], Error> {
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let h = tx.unknown()?;
    for (i, (x, y)) in equations.into_iter().enumerate() {
        let left = term(tx, [a, b, h, output], x)?;
        let right = term(tx, [a, b, h, output], y)?;
        tx.equal(left, right, 3 + i..4 + i)?;
    }
    Ok([a, b])
}

fn leaf(tx: &mut Transaction<'_>, equations: Equations) -> Result<BindingId, Error> {
    let mark = tx.declaration()?;
    let output = tx.concrete([("fail", Some("Write"))], 1..2)?;
    let public = constrain(tx, equations, output)?;
    freeze(tx, mark, public)
}

fn ports(tx: &mut Transaction<'_>, binding: BindingId) -> Result<[Row; 2], Error> {
    let mut ty = tx.instantiate(binding, 6..7)?.ty;
    let mut next = || {
        let Shape::Arrow { latent, result, .. } = tx.resolve(ty)?.1 else {
            panic!("missing public port");
        };
        ty = result;
        Ok::<_, Error>(latent)
    };
    Ok([next()?, next()?])
}

// Introduce Read only after freezing and instantiation. The two labels share
// a name, so either dropping the type argument or closing the universe fails.
fn constants(tx: &mut Transaction<'_>) -> Result<[Row; 4], Error> {
    let write = ("fail", Some("Write"));
    let read = ("fail", Some("Read"));
    Ok([
        tx.concrete([], 10..11)?,
        tx.concrete([write], 11..12)?,
        tx.concrete([read], 12..13)?,
        tx.concrete([write, read], 13..14)?,
    ])
}

fn probe(
    graph: &mut Graph,
    constants: [Row; 4],
    equations: Equations,
    capture: Option<(Row, u8)>,
    uses: &[([Row; 2], u8, u8)],
) -> Result<bool, Error> {
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let output = if let Some((row, value)) = capture {
        tx.equal(row, constants[value as usize], 19..20)?;
        value
    } else {
        1 // The fixed Write label in leaf.
    };
    for &([x, y], a, b) in uses {
        tx.equal(x, constants[a as usize], 20..21)?;
        tx.equal(y, constants[b as usize], 21..22)?;
    }
    let expected = uses
        .iter()
        .all(|&(_, a, b)| admits(equations, a, b, output));
    let actual = match tx.probe() {
        Ok(()) => true,
        Err(Error::Conflict(proof)) => {
            assert_eq!(proof.label.name(), "fail");
            assert!(matches!(proof.primary.span.start, 19..=21));
            assert!(proof.pin().is_none());
            assert!(proof.absence[0].replay.is_some());
            let bit = match proof.label.argument() {
                Some("Write") => 1,
                Some("Read") => 2,
                other => panic!("unexpected typed label {other:?}"),
            };
            match proof.required.span.start {
                1 => assert_eq!(bit, 1),
                site @ 11..=13 => assert_ne!((site - 10) as u8 & bit, 0),
                other => panic!("missing operation site {other}"),
            }
            assert!(uses.iter().any(|&(_, a, b)| !admits(
                equations,
                a & bit,
                b & bit,
                output & bit
            )));
            false
        }
        Err(error) => return Err(error),
    };
    assert_eq!(actual, expected, "{equations:?} {capture:?} {uses:?}");
    Ok(actual)
}

// A proof subset must entail its particular inclusion without using any
// other equality. Interpret O as an independent port, even when fixed.
fn verify_proofs(
    tx: &mut Transaction<'_>,
    equations: Equations,
    ports: [Row; 2],
) -> Result<(), Error> {
    let port = |row| {
        if row == ports[0] {
            1
        } else if row == ports[1] {
            2
        } else {
            4
        }
    };
    let count = tx.constraints().len();
    assert!(count > 2);
    for i in 2..count {
        let d = tx.derivation(i).unwrap();
        assert_eq!(d.inclusion as usize, i - 2);
        let mut premises = equations;
        for (j, eq) in premises.iter_mut().enumerate() {
            if d.premises & (1 << j) == 0 {
                *eq = (A, A);
            }
        }
        let eq = &tx.constraints()[i];
        let (lhs, rhs) = (eq.left, eq.right);
        let RowExpr::Union(target, other, _) = tx.inspect(lhs)? else {
            panic!()
        };
        assert_eq!(other, rhs);
        let mask = if tx.derived_union(rhs)? {
            let RowExpr::Union(x, y, _) = tx.inspect(rhs)? else {
                panic!()
            };
            port(x) | port(y)
        } else {
            port(rhs)
        };
        for bits in 0u8..8 {
            if admits(premises, bits & 1, (bits >> 1) & 1, bits >> 2) && bits & mask == 0 {
                assert_eq!(bits & port(target), 0, "{equations:?} {d:?}");
            }
        }
    }
    Ok(())
}

#[test]
fn every_pair_of_nontrivial_union_equations() -> Result<(), Error> {
    // All nonempty subsets of A,B,H,O. Ignore only operand order, reflexive
    // equalities and equation order. Include repeated equations and fallback.
    let pairs: Vec<_> = (1..16)
        .flat_map(|x| (x + 1..16).map(move |y| (x, y)))
        .collect();
    let mut shapes = 0;
    let mut summaries = 0;
    let mut accepted = [0; 5];
    for (i, &first) in pairs.iter().enumerate() {
        for &second in &pairs[i..] {
            let equations = [first, second];
            shapes += 1;
            for (count, (mut graph, summarized)) in accepted.iter_mut().zip(policies()) {
                let mut work = 100_000;
                let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
                let id = leaf(&mut tx, equations)?;
                if summarized {
                    summaries += tx.scheme_stats().summaries;
                } else {
                    assert_eq!(tx.scheme_stats().summaries, 0);
                }
                let instance = ports(&mut tx, id)?;
                if tx.scheme_stats().summaries != 0 {
                    verify_proofs(&mut tx, equations, instance)?;
                }
                let sets = constants(&mut tx)?;
                // Assigning O to every unknown satisfies every declaration.
                tx.commit()?;
                for a in 0..4 {
                    for b in 0..4 {
                        let assignment = (instance, a, b);
                        if probe(&mut graph, sets, equations, None, &[assignment])? {
                            *count += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(shapes, 5565);
    // A rewrite limited to the residual fixture cannot meet this check.
    assert!(summaries > 1);
    println!("{summaries} summaries across {shapes} shapes, {accepted:?} admissible assignments");
    Ok(())
}

#[test]
fn residual_composes_and_each_use_chooses_its_own_witness() -> Result<(), Error> {
    for output in 0..4 {
        for a in 0..4 {
            for b in 0..4 {
                assert_eq!(
                    admits(RESIDUAL, a, b, output),
                    a & !output == 0 && output & !(a | b) == 0
                );
            }
        }
    }
    assert!(admits(RESIDUAL, 0, 3, 1)); // Read allowed in B.
    assert!(!admits(RESIDUAL, 3, 0, 1)); // Read forbidden in A.
    for (mut graph, summarized) in policies() {
        let mut work = 100_000;
        let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
        let mut id = leaf(&mut tx, RESIDUAL)?;
        for _ in 0..2 {
            let mark = tx.declaration()?;
            let public = [tx.unknown()?, tx.unknown()?];
            for _ in 0..2 {
                let [a, b] = ports(&mut tx, id)?;
                tx.equal(a, public[0], 7..8)?;
                tx.equal(b, public[1], 8..9)?;
            }
            id = freeze(&mut tx, mark, public)?;
        }
        assert_eq!(tx.scheme_stats().summaries, if summarized { 3 } else { 0 });
        let alias = tx.alias(id, 9..10)?;
        let first = ports(&mut tx, id)?;
        let second = ports(&mut tx, alias)?;
        let sets = constants(&mut tx)?;
        tx.commit()?;
        for bits in 0..=u8::MAX {
            let pairs = [
                (first, bits & 3, bits >> 2 & 3),
                (second, bits >> 4 & 3, bits >> 6),
            ];
            probe(&mut graph, sets, RESIDUAL, None, &pairs)?;
        }
    }
    Ok(())
}

#[test]
fn the_third_port_can_be_an_older_operand_or_a_late_capture() -> Result<(), Error> {
    for late in [false, true] {
        for (mut graph, summarized) in policies() {
            let mut work = 100_000;
            let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
            let (mark, output, observed, exterior) = if late {
                let older = tx.alloc(Shape::Variable)?;
                let mark = tx.declaration()?;
                let local = tx.unknown()?;
                (mark, local, local, Some(older))
            } else {
                let older = tx.unknown()?;
                let other = tx.unknown()?;
                tx.equal(older, other, 0..1)?;
                (tx.declaration()?, older, other, None)
            };
            let public = constrain(&mut tx, RESIDUAL, output)?;
            if let Some(older) = exterior {
                // O becomes observable only through this final refinement.
                let unit = tx.alloc(Shape::Unit)?;
                let arrow = tx.alloc(Shape::Arrow {
                    argument: unit,
                    latent: output,
                    result: unit,
                })?;
                tx.unify(older, arrow, 4..5)?;
            }
            let id = freeze(&mut tx, mark, public)?;
            assert_eq!(tx.scheme_stats().summaries, u32::from(summarized));
            let instance = ports(&mut tx, id)?;
            tx.commit()?; // No labels at declaration or instantiation.
            let mut tx = graph.begin(&mut work)?;
            let sets = constants(&mut tx)?;
            tx.commit()?;
            for bits in 0..64 {
                let capture = Some((observed, bits >> 4));
                let assignment = (instance, bits & 3, bits >> 2 & 3);
                probe(&mut graph, sets, RESIDUAL, capture, &[assignment])?;
            }
        }
    }
    Ok(())
}
