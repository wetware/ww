//! A correlated leaf with a typed operation and two distinct premise sites.
use glia_frontend::types::*;

pub fn freeze(
    tx: &mut Transaction<'_>,
    mark: Declaration,
    rows: &[Row],
) -> Result<BindingId, Error> {
    let unit = tx.alloc(Shape::Unit)?;
    let mut ty = unit;
    for &latent in rows.iter().rev() {
        ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent,
            result: ty,
        })?;
    }
    let evaluation = tx.concrete([], 0..1)?;
    tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        0..10,
    )
}

pub fn leaf(tx: &mut Transaction<'_>) -> Result<(BindingId, Row), Error> {
    let mark = tx.declaration()?;
    let a = tx.unknown()?;
    let h = tx.unknown()?;
    let b = tx.unknown()?;
    let output = tx.concrete([("fail", Some("Write"))], 1..2)?;
    let ah = tx.join_constraint(a, h, 2..3)?;
    let hb = tx.join_constraint(h, b, 3..4)?;
    tx.equal(ah.row(), output, 4..5)?;
    tx.equal(hb.row(), b, 5..6)?;
    Ok((freeze(tx, mark, &[a, b])?, h))
}

pub fn ports(tx: &mut Transaction<'_>, call: &Instance) -> Result<[Row; 2], Error> {
    let mut ty = call.ty;
    let mut next = || {
        let Shape::Arrow { latent, result, .. } = tx.resolve(ty)?.1 else {
            panic!()
        };
        ty = result;
        Ok::<_, Error>(latent)
    };
    Ok([next()?, next()?])
}
