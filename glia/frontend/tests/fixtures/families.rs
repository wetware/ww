//! Hand-built graph controls shared by native tests and the P3 probe.
use glia_frontend::types::{Shape::*, *};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Residual,
    Purity,
    Unary(usize),
    Neutral,
    Input,
    Pins,
    Private(usize),
}

impl Family {
    pub fn budget(self) -> u32 {
        match self {
            Self::Residual | Self::Purity => 1 << 21,
            _ => 8_000_000,
        }
    }
}

pub fn run(tx: &mut Transaction<'_>, family: Family, depth: &mut usize) -> Result<(), Error> {
    match family {
        Family::Residual | Family::Purity => wrappers(tx, family == Family::Purity, depth),
        Family::Private(levels) => private(tx, levels, depth),
        Family::Unary(n) => unary(tx, n, family, depth),
        Family::Input => unary(tx, 4, family, depth),
        Family::Neutral => unary(tx, 15, family, depth),
        Family::Pins => unary(tx, 17, family, depth),
    }
}

// One hidden pin at the leaf. The two uses at each level share no
// variables. Full replay copies 2^level pins into the new declaration.
fn private(tx: &mut Transaction<'_>, levels: usize, depth: &mut usize) -> Result<(), Error> {
    let unit = tx.alloc(Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let mut previous = None;
    for level in 0..=levels {
        *depth = level;
        let mark = tx.declaration()?;
        if let Some(binding) = previous {
            tx.instantiate(binding, 1..2)?;
            tx.instantiate(binding, 2..3)?;
        } else {
            let witness = tx.unknown()?;
            tx.pure(witness, 3..4)?;
        }
        let ty = arrow(tx, unit, evaluation, unit)?;
        previous = Some(tx.freeze(
            mark,
            Initializer::Function,
            Judgment { ty, evaluation },
            0..4,
        )?);
    }
    Ok(())
}

// Reproduce the graph calls of Lincoln's unary client, including empty
// joins. Allocate all callees before checking arguments, then unwind.
fn unary(
    tx: &mut Transaction<'_>,
    count: usize,
    family: Family,
    depth: &mut usize,
) -> Result<(), Error> {
    let int = tx.alloc(I32)?;
    let unit = tx.alloc(Unit)?;
    let empty = tx.concrete([], 0..0)?;
    let mut previous = None;
    let mut main_call = None;
    for level in 0..count {
        *depth = level;
        let mark = tx.declaration()?;
        let x = tx.alloc(Variable)?;
        let (result, latent) = match family {
            Family::Unary(_) => {
                tx.unify(int, x, 0..1)?;
                tx.unify(int, int, 1..2)?;
                (int, tx.union(empty, empty, 2..3)?)
            }
            Family::Input if level == 0 => {
                tx.unify(int, x, 0..1)?;
                tx.unify(unit, unit, 1..2)?;
                let input = tx.concrete([("input", None)], 2..3)?;
                let read = tx.union(input, empty, 3..4)?;
                tx.unify(int, int, 4..5)?;
                (int, tx.union(empty, read, 5..6)?)
            }
            _ if level == 0 => (x, empty),
            _ => {
                let copies = if family == Family::Input { 32 } else { 2 };
                let mut calls = [(unit, empty, unit); 32];
                for call in &mut calls[..copies] {
                    let ty = tx.instantiate(previous.unwrap(), 1..2)?.ty;
                    *call = parts(tx, ty)?;
                }
                let mut arg = x;
                let mut row = empty;
                for &(argument, latent, result) in calls[..copies].iter().rev() {
                    tx.unify(argument, arg, 2..3)?;
                    arg = result;
                    row = tx.union(latent, row, 3..4)?;
                }
                if family == Family::Pins {
                    tx.pure(row, 4..5)?;
                }
                (arg, row)
            }
        };
        let ty = arrow(tx, x, latent, result)?;
        previous = Some(tx.freeze(
            mark,
            Initializer::Function,
            Judgment {
                ty,
                evaluation: empty,
            },
            0..6,
        )?);
        let called_from_main = match family {
            Family::Unary(_) => level == 1,
            Family::Input => false,
            _ => level + 1 == count,
        };
        if called_from_main {
            main_call = previous;
        }
    }

    *depth = count;
    let mark = tx.declaration()?;
    let (result, row) = if let Some(binding) = main_call {
        let ty = tx.instantiate(binding, 1..2)?.ty;
        let (argument, latent, result) = parts(tx, ty)?;
        tx.unify(argument, int, 2..3)?;
        (result, tx.union(latent, empty, 3..4)?)
    } else {
        (int, empty)
    };
    tx.unify(int, result, 4..5)?;
    let output = tx.concrete([("output", None)], 5..6)?;
    let latent = tx.union(output, row, 6..7)?;
    tx.unify(unit, unit, 7..8)?;
    let ty = arrow(tx, unit, latent, unit)?;
    tx.freeze(
        mark,
        Initializer::Function,
        Judgment {
            ty,
            evaluation: empty,
        },
        0..8,
    )?;
    Ok(())
}

fn arrow(tx: &mut Transaction<'_>, argument: Ty, latent: Row, result: Ty) -> Result<Ty, Error> {
    tx.alloc(Arrow {
        argument,
        latent,
        result,
    })
}

fn parts(tx: &mut Transaction<'_>, ty: Ty) -> Result<(Ty, Row, Ty), Error> {
    let Arrow {
        argument,
        latent,
        result,
    } = tx.resolve(ty)?.1
    else {
        panic!("expected arrow")
    };
    Ok((argument, latent, result))
}

// Hand-built effect graphs for the original two fixtures. Use two staged
// latent rows as the ordered A,B interface. Omit syntax and call lowering.
fn wrappers(tx: &mut Transaction<'_>, pins: bool, depth: &mut usize) -> Result<(), Error> {
    let unit = tx.alloc(Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let mut previous = None;
    for level in 0..=if pins { 6 } else { 15 } {
        *depth = level;
        let mark = tx.declaration()?;
        let a = tx.unknown()?;
        let b = tx.unknown()?;
        if let Some(binding) = previous {
            let c;
            let calls = if pins {
                c = tx.unknown()?;
                &[(a, c), (c, b), (c, a), (b, c), (c, c)][..]
            } else {
                &[(a, b), (a, b)][..]
            };
            for &(left, right) in calls {
                let call = tx.instantiate(binding, 1..2)?;
                let (_, x, next) = parts(tx, call.ty)?;
                let (_, y, _) = parts(tx, next)?;
                tx.equal(left, x, 2..3)?;
                tx.equal(right, y, 3..4)?;
            }
        } else if pins {
            let mut body = a;
            for r in [b, a, b, a] {
                body = tx.union(body, r, 4..5)?;
            }
            tx.pure(body, 5..6)?;
        } else {
            let h = tx.unknown()?;
            let output = tx.concrete([("output", None)], 6..7)?;
            let ah = tx.union(a, h, 7..8)?;
            let hb = tx.union(h, b, 8..9)?;
            tx.equal(ah, output, 9..10)?;
            tx.equal(hb, b, 10..11)?;
        }
        let next = arrow(tx, unit, b, unit)?;
        let ty = arrow(tx, unit, a, next)?;
        previous = Some(tx.freeze(
            mark,
            Initializer::Function,
            Judgment { ty, evaluation },
            0..11,
        )?);
    }
    Ok(())
}
