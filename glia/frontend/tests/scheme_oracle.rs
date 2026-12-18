//! Enumerate one-label relations independently of freezing and solving.
//! One captured C, two public callbacks A and B, and one private witness H.
use glia_frontend::types::*;
use std::collections::BTreeMap;

const OUTPUT: usize = 16;
type Equations = [(usize, usize); 2];

// Each term selects a subset of C,A,B,H to union. The extra term is true.
// Deduplicate by the full truth table, before projecting away H.
fn relations() -> BTreeMap<u16, Equations> {
    let terms = 0..=OUTPUT;
    let pairs: Vec<_> = terms
        .flat_map(|x| (x..=OUTPUT).map(move |y| (x, y)))
        .collect();
    let mut relations = BTreeMap::new();
    for (i, &first) in pairs.iter().enumerate() {
        for &second in &pairs[i..] {
            let equations = [first, second];
            let mut table = 0;
            for assignment in 0usize..16 {
                let value = |term: usize| term == OUTPUT || term & assignment != 0;
                if equations.iter().all(|&(x, y)| value(x) == value(y)) {
                    table |= 1 << assignment;
                }
            }
            relations.entry(table).or_insert(equations);
        }
    }
    relations
}

fn term(
    tx: &mut Transaction<'_>,
    mask: usize,
    vars: [Row; 4],
    constants: [Row; 2],
) -> Result<Row, Error> {
    if mask == OUTPUT {
        return Ok(constants[1]);
    }
    let mut row = None;
    for (i, variable) in vars.into_iter().enumerate() {
        if mask & (1 << i) != 0 {
            row = Some(match row {
                None => variable,
                Some(previous) => tx.union(previous, variable, 1..2)?,
            });
        }
    }
    Ok(row.unwrap_or(constants[0]))
}

fn arrow(tx: &mut Transaction<'_>, argument: Ty, latent: Row, result: Ty) -> Result<Ty, Error> {
    tx.alloc(Shape::Arrow {
        argument,
        latent,
        result,
    })
}

#[derive(Clone, Copy, Debug)]
enum Encoding {
    Direct,
    Continuation,
    ExplicitPurity,
    LateCapture,
}

// The nested function is unused. H is public there but private in the
// enclosing function. The share_h control deliberately makes H exterior.
fn declare(
    tx: &mut Transaction<'_>,
    equations: Equations,
    encoding: Encoding,
    share_h: bool,
) -> Result<(BindingId, Row, [Row; 2]), Error> {
    let constants = [
        tx.concrete([], 0..1)?,
        tx.concrete([("output", None)], 0..1)?,
    ];
    let pure = constants[0];
    let exterior = if share_h { Some(tx.unknown()?) } else { None };
    let (mark, c, weak) = if matches!(encoding, Encoding::LateCapture) {
        let weak = tx.alloc(Shape::Variable)?;
        (tx.declaration()?, tx.unknown()?, Some(weak))
    } else {
        let c = tx.unknown()?;
        (tx.declaration()?, c, None)
    };
    // This independent restriction must disappear from physical replay
    // without changing which source equation supplies evidence.
    let private = tx.unknown()?;
    tx.pure(private, 8..9)?;
    let unit = tx.alloc(Shape::Unit)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let hidden = tx.declaration()?;
    let h = match exterior {
        Some(row) => row,
        None => tx.unknown()?,
    };
    let vars = [c, a, b, h];
    for (i, (left, right)) in equations.into_iter().enumerate() {
        let origin = 10 + i..11 + i;
        let x = term(tx, left, vars, constants)?;
        let y = term(tx, right, vars, constants)?;
        match encoding {
            Encoding::ExplicitPurity if left == 0 && right != 0 => tx.pure(y, origin)?,
            Encoding::Direct | Encoding::ExplicitPurity | Encoding::LateCapture => {
                tx.equal(x, y, origin)?
            }
            Encoding::Continuation => {
                // k f and k g require both thunks to match one parameter.
                let parameter = tx.alloc(Shape::Variable)?;
                for row in [x, y] {
                    let thunk = arrow(tx, unit, row, unit)?;
                    tx.unify(parameter, thunk, origin.clone())?;
                }
            }
        }
    }
    let callback = arrow(tx, unit, h, unit)?;
    let ty = arrow(tx, callback, pure, unit)?;
    tx.freeze(
        hidden,
        Initializer::Function,
        Judgment {
            ty,
            evaluation: pure,
        },
        1..3,
    )?;
    // Only the final refinement of an older type makes C exterior.
    // Reach it through two type constructors and a repeated union operand.
    if let Some(weak) = weak {
        let union = tx.union(c, c, 12..13)?;
        let function = arrow(tx, unit, union, unit)?;
        let option = tx.alloc(Shape::Option(function))?;
        tx.unify(option, weak, 13..14)?;
    }
    let mut ty = unit;
    for latent in [b, a] {
        let callback = arrow(tx, unit, latent, unit)?;
        ty = arrow(tx, callback, pure, ty)?;
    }
    let id = tx.freeze(
        mark,
        Initializer::Function,
        Judgment {
            ty,
            evaluation: pure,
        },
        0..3,
    )?;
    Ok((id, c, constants))
}

fn callbacks(tx: &mut Transaction<'_>, mut ty: Ty) -> Result<[Row; 2], Error> {
    let mut next = || {
        let Shape::Arrow {
            argument, result, ..
        } = tx.resolve(ty)?.1
        else {
            panic!()
        };
        ty = result;
        let Shape::Arrow { latent, .. } = tx.resolve(argument)?.1 else {
            panic!()
        };
        Ok::<_, Error>(latent)
    };
    Ok([next()?, next()?])
}

fn rejection(result: Result<(), Error>) -> Result<Option<Conflict>, Error> {
    match result {
        Ok(()) => Ok(None),
        Err(Error::Conflict(mut proof)) => {
            assert!(!proof.absence.is_empty());
            proof.absence.truncate(1);
            Ok(Some(proof))
        }
        Err(error) => Err(error),
    }
}

fn probe(
    graph: &mut Graph,
    work: &mut u32,
    constants: [Row; 2],
    rows: &[Row],
    bits: usize,
) -> Result<Option<Conflict>, Error> {
    let mut tx = graph.begin(work)?;
    for (i, &row) in rows.iter().enumerate() {
        tx.equal(row, constants[(bits >> i) & 1], 20 + i..21 + i)?;
    }
    rejection(tx.probe())
}

// Keep only the mandatory root. Compare identities by occurrence since
// transactions on different graphs never share birth stamps.
fn observations(
    mut graph: Graph,
    equations: Equations,
    encoding: Encoding,
    reference: Option<&[Instance]>,
) -> Result<(Vec<Option<Conflict>>, Vec<Instance>), Error> {
    let mut work = 2_000_000;
    let mut tx = graph.begin(&mut work)?;
    let (id, c, constants) = declare(&mut tx, equations, encoding, false)?;
    let mut answers = vec![rejection(tx.commit())?];
    if answers[0].is_some() {
        return Ok((answers, vec![]));
    }
    for capture in 0..2 {
        answers.push(probe(&mut graph, &mut work, constants, &[c], capture)?);
    }
    let before = graph.constraints().len();
    let mut tx = graph.begin(&mut work)?;
    let uses = vec![tx.instantiate(id, 3..4)?, tx.instantiate(id, 5..6)?];
    let [a, b] = callbacks(&mut tx, uses[0].ty)?;
    let [d, e] = callbacks(&mut tx, uses[1].ty)?;
    tx.commit()?;
    // Both replays must omit the independent pin, including when every
    // equation in the truth table connects to the interface.
    let pins = graph
        .constraints()
        .iter()
        .filter(|e| e.origin.span == (8..9))
        .count();
    assert_eq!(pins, if reference.is_some() { 1 } else { 3 });
    if reference.is_none() {
        assert_eq!(graph.constraints().len(), 3 * before);
    }
    for bits in 0..32 {
        let mut answer = probe(&mut graph, &mut work, constants, &[c, a, b, d, e], bits)?;
        if let (Some(proof), Some(reference)) = (&mut answer, reference) {
            let root = &mut proof.absence[0];
            for link in root
                .replay
                .iter_mut()
                .chain(root.pin.iter_mut().filter_map(|p| p.replay.as_mut()))
            {
                let i = uses.iter().position(|u| u.id == link.instance).unwrap();
                assert_eq!(link.usage, uses[i].origin);
                assert_eq!((link.binding, link.declaration), (id, id));
                link.instance = reference[i].id;
                link.binding = reference[i].binding;
                link.declaration = reference[i].binding;
            }
        }
        answers.push(answer);
    }
    Ok((answers, uses))
}

#[test]
fn every_two_equation_relation() -> Result<(), Error> {
    let relations = relations();
    assert_eq!(relations.len(), 1807);
    for encoding in [
        Encoding::Direct,
        Encoding::Continuation,
        Encoding::ExplicitPurity,
        Encoding::LateCapture,
    ] {
        let mut counts = (0, 0);
        for (&table, &equations) in &relations {
            let (reference, uses) = observations(Graph::reference(), equations, encoding, None)?;
            let (answers, _) = observations(Graph::default(), equations, encoding, Some(&uses))?;
            assert_eq!(answers, reference, "{encoding:?} {equations:?}");
            assert_eq!(answers[0].is_none(), table != 0);
            if table == 0 {
                // A failed declaration rejects all 34 observations.
                continue;
            }

            // A visible assignment indexes both H=0 and H=1 eight bits apart.
            // Each use can satisfy either choice independently.
            let possible = |index: usize| table & (0x101u16 << index) != 0;
            for capture in 0usize..2 {
                let expected = (0..4).any(|ab| possible(capture | (ab << 1)));
                assert_eq!(
                    answers[1 + capture].is_none(),
                    expected,
                    "{encoding:?} {equations:?} C={capture}"
                );
                counts.0 += usize::from(expected);
            }

            for bits in 0usize..32 {
                // Assign C,A1,B1,A2,B2. Only C is shared between uses.
                let expected = possible(bits & 7) && possible((bits & 1) | ((bits >> 2) & 6));
                assert_eq!(
                    answers[3 + bits].is_none(),
                    expected,
                    "{encoding:?} {equations:?} {bits:05b}"
                );
                counts.1 += usize::from(expected);
            }
        }
        assert_eq!(counts, (3519, 34191));
    }
    Ok(())
}

#[test]
fn sharing_a_private_witness_loses_both_mixed_orders() -> Result<(), Error> {
    // A ∪ H = output, H ∪ B = B. Each use permits (0,1), (1,0), (1,1).
    let witness = [(2 | 8, OUTPUT), (8 | 4, 4)];
    let mut work = 2_000_000;
    for (shared, share_h, count) in [(0, false, 9), (1, false, 5), (2, false, 3), (0, true, 7)] {
        let mut graph = Graph::default();
        let mut tx = graph.begin(&mut work)?;
        let (id, _, constants) = declare(&mut tx, witness, Encoding::Direct, share_h)?;
        let first = tx.instantiate(id, 3..4)?;
        let second = tx.instantiate(id, 5..6)?;
        let [a, b] = callbacks(&mut tx, first.ty)?;
        let [d, e] = callbacks(&mut tx, second.ty)?;
        for (x, y) in [(a, d), (b, e)].into_iter().take(shared) {
            tx.equal(x, y, 4..5)?;
        }
        tx.commit()?;
        let mut accepted = 0;
        for bits in 0usize..16 {
            let expected = bits & 3 != 0
                && bits >> 2 != 0
                && (bits ^ (bits >> 2)) & ((1 << shared) - 1) == 0
                && !(share_h && matches!(bits, 0b0110 | 0b1001));
            let actual = probe(&mut graph, &mut work, constants, &[a, b, d, e], bits)?.is_none();
            assert_eq!(
                actual, expected,
                "shared={shared} share_h={share_h} {bits:04b}"
            );
            accepted += usize::from(actual);
        }
        assert_eq!(accepted, count);
    }
    Ok(())
}

#[test]
fn replacing_a_union_endpoint_with_an_unknown_admits_two_pure_callbacks() -> Result<(), Error> {
    let mut work = 2_000_000;
    for (term, expected) in [(2 | 4, false), (8, true)] {
        // Keep the equality to output. H stands in for a replay that lost
        // both edges from the union endpoint to A and B.
        let mut graph = Graph::default();
        let mut tx = graph.begin(&mut work)?;
        let (id, _, constants) =
            declare(&mut tx, [(term, OUTPUT), (0, 0)], Encoding::Direct, false)?;
        let instance = tx.instantiate(id, 3..4)?;
        let rows = callbacks(&mut tx, instance.ty)?;
        tx.commit()?;
        assert_eq!(
            probe(&mut graph, &mut work, constants, &rows, 0)?.is_none(),
            expected
        );
    }
    Ok(())
}
