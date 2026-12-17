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
    let c = tx.unknown()?;
    let exterior = if share_h { Some(tx.unknown()?) } else { None };
    let mark = tx.declaration()?;
    let unit = tx.alloc(Shape::Unit)?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let hidden = tx.declaration()?;
    let h = match exterior {
        Some(row) => row,
        None => tx.unknown()?,
    };
    let vars = [c, a, b, h];
    for (left, right) in equations {
        let x = term(tx, left, vars, constants)?;
        let y = term(tx, right, vars, constants)?;
        match encoding {
            Encoding::Direct => tx.equal(x, y, 2..3)?,
            Encoding::Continuation => {
                // k f and k g require both thunks to match one parameter.
                let parameter = tx.alloc(Shape::Variable)?;
                for row in [x, y] {
                    let thunk = arrow(tx, unit, row, unit)?;
                    tx.unify(parameter, thunk, 2..3)?;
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

fn callbacks(tx: &mut Transaction<'_>, id: BindingId) -> Result<[Row; 2], Error> {
    let mut ty = tx.instantiate(id, 3..4)?.ty;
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

fn admits(result: Result<(), Error>) -> Result<bool, Error> {
    match result {
        Ok(()) => Ok(true),
        Err(Error::Conflict(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

fn probe(
    graph: &mut Graph,
    work: &mut u32,
    constants: [Row; 2],
    rows: &[Row],
    bits: usize,
) -> Result<bool, Error> {
    let mut tx = graph.begin(work)?;
    for (i, &row) in rows.iter().enumerate() {
        tx.equal(row, constants[(bits >> i) & 1], 4..5)?;
    }
    admits(tx.probe())
}

#[test]
fn every_two_equation_relation() -> Result<(), Error> {
    let relations = relations();
    assert_eq!(relations.len(), 1807);
    for encoding in [Encoding::Direct, Encoding::Continuation] {
        let mut counts = (0, 0);
        for (&table, &equations) in &relations {
            let mut graph = Graph::default();
            let mut work = 2_000_000;
            let mut tx = graph.begin(&mut work)?;
            let (id, c, constants) = declare(&mut tx, equations, encoding, false)?;
            assert_eq!(admits(tx.commit())?, table != 0);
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
                    probe(&mut graph, &mut work, constants, &[c], capture)?,
                    expected,
                    "{encoding:?} {equations:?} C={capture}"
                );
                counts.0 += usize::from(expected);
            }

            let mut tx = graph.begin(&mut work)?;
            let [a, b] = callbacks(&mut tx, id)?;
            let [d, e] = callbacks(&mut tx, id)?;
            tx.commit()?;
            for bits in 0usize..32 {
                // Assign C,A1,B1,A2,B2. Only C is shared between uses.
                let expected = possible(bits & 7) && possible((bits & 1) | ((bits >> 2) & 6));
                assert_eq!(
                    probe(&mut graph, &mut work, constants, &[c, a, b, d, e], bits)?,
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
        let [a, b] = callbacks(&mut tx, id)?;
        let [d, e] = callbacks(&mut tx, id)?;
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
            let actual = probe(&mut graph, &mut work, constants, &[a, b, d, e], bits)?;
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
        let rows = callbacks(&mut tx, id)?;
        tx.commit()?;
        assert_eq!(probe(&mut graph, &mut work, constants, &rows, 0)?, expected);
    }
    Ok(())
}
