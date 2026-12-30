//! Hand-built graph controls shared by native tests and the P3 probe.
use glia_frontend::types::{Shape::*, *};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Residual,
    Purity,
    Unary(usize),
    Mixed(usize),
    Capture(usize),
    Late(usize),
    Fixed(usize),
    Pinned(usize),
    Nested(usize),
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

pub fn run(
    tx: &mut Transaction<'_>,
    family: Family,
    depth: &mut usize,
    identities: bool,
) -> Result<(), Error> {
    match family {
        Family::Residual | Family::Purity => {
            wrappers(tx, family == Family::Purity, depth, identities).map(|_| ())
        }
        Family::Private(levels) => private(tx, levels, depth),
        Family::Unary(n) => unary(tx, n, family, depth, identities).map(|_| ()),
        Family::Input => unary(tx, 4, family, depth, identities).map(|_| ()),
        Family::Neutral => unary(tx, 15, family, depth, identities).map(|_| ()),
        Family::Pins => unary(tx, 17, family, depth, identities).map(|_| ()),
        Family::Mixed(n)
        | Family::Capture(n)
        | Family::Late(n)
        | Family::Fixed(n)
        | Family::Pinned(n)
        | Family::Nested(n) => planning(tx, n, family, depth),
    }
}

// Start with an independent unary definition. Vary only the capture,
// row or declaration boundary. No calls or main in these controls.
fn planning(
    tx: &mut Transaction<'_>,
    count: usize,
    family: Family,
    depth: &mut usize,
) -> Result<(), Error> {
    let int = tx.alloc(Shape::I32)?;
    let empty = tx.concrete([], 0..1)?;
    let mut reverse = false;
    for level in 0..count {
        *depth = level;
        // A refinement that escapes the inner mark is local to the outer.
        let enclosing = if matches!(family, Family::Nested(_)) {
            Some(tx.declaration()?)
        } else {
            None
        };
        let older = match family {
            Family::Mixed(_) if level % 8 != 0 => None,
            Family::Fixed(_) | Family::Pinned(_) => None,
            _ => Some(tx.alloc(Variable)?),
        };
        let mark = tx.declaration()?;
        let x = tx.alloc(Variable)?;
        tx.unify(int, x, 0..1)?;
        tx.unify(int, int, 1..2)?;
        let mut row = tx.join(empty, empty, 2..3)?.row();
        if matches!(family, Family::Fixed(_)) {
            row = tx.concrete([], 1..2)?;
        }
        if matches!(family, Family::Pinned(_)) {
            row = tx.unknown()?;
            tx.pure(row, 1..2)?;
        }
        if let Some(old) = older {
            if !matches!(family, Family::Late(_)) {
                let operand = tx.unknown()?;
                row = tx.union(operand, empty, 2..3)?;
            }
            // Both merge orientations follow a benign merge. Late changes
            // an older type without creating any rows.
            let hidden = arrow(tx, int, row, int)?;
            if reverse {
                tx.unify(hidden, old, 3..4)?;
            } else {
                tx.unify(old, hidden, 3..4)?;
            }
            reverse = !reverse;
        }
        let ty = arrow(tx, x, row, int)?;
        let rhs = Judgment {
            ty,
            evaluation: empty,
        };
        tx.freeze(mark, Initializer::Function, rhs, 0..6)?;
        if let Some(outer) = enclosing {
            tx.freeze(outer, Initializer::Function, rhs, 0..6)?;
        }
    }
    *depth = count;
    Ok(())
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

// Only direct construction varies. Carry the preceding occurrence into
// the next join instead of discarding it when the physical result is shared.
fn join(
    tx: &mut Transaction<'_>,
    identities: bool,
    a: impl Into<JoinOperand>,
    b: impl Into<JoinOperand>,
    at: std::ops::Range<usize>,
) -> Result<JoinOperand, Error> {
    let (a, b) = (a.into(), b.into());
    if identities {
        tx.join(a, b, at)
    } else {
        Ok(tx.union(a.row(), b.row(), at)?.into())
    }
}

fn endpoint(
    tx: &mut Transaction<'_>,
    identities: bool,
    a: impl Into<JoinOperand>,
    b: impl Into<JoinOperand>,
    at: std::ops::Range<usize>,
) -> Result<JoinOperand, Error> {
    if identities {
        tx.join_constraint(a, b, at)
    } else {
        Ok(tx.union(a.into().row(), b.into().row(), at)?.into())
    }
}

// All unary calls in these controls consume exactly one arrow.
fn call(
    tx: &mut Transaction<'_>,
    identities: bool,
    binding: BindingId,
) -> Result<(Ty, JoinOperand, Ty), Error> {
    let instance = tx.instantiate(binding, 1..2)?;
    let (argument, latent, result) = parts(tx, instance.ty)?;
    let operand = if identities {
        tx.call_effect(instance.id)?
    } else {
        latent.into()
    };
    Ok((argument, operand, result))
}

// Reproduce the graph calls of Lincoln's unary client, including empty
// joins. Allocate all callees before checking arguments, then unwind.
pub fn unary(
    tx: &mut Transaction<'_>,
    count: usize,
    family: Family,
    depth: &mut usize,
    identities: bool,
) -> Result<BindingId, Error> {
    let int = tx.alloc(Shape::I32)?;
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
                (int, join(tx, identities, empty, empty, 2..3)?.row())
            }
            Family::Input if level == 0 => {
                tx.unify(int, x, 0..1)?;
                tx.unify(unit, unit, 1..2)?;
                let input = tx.concrete([("input", None)], 2..3)?;
                let read = join(tx, identities, input, empty, 3..4)?;
                tx.unify(int, int, 4..5)?;
                (int, join(tx, identities, empty, read, 5..6)?.row())
            }
            _ if level == 0 => (x, empty),
            _ => {
                let copies = if family == Family::Input { 32 } else { 2 };
                let mut calls = [(unit, JoinOperand::from(empty), unit); 32];
                for target in &mut calls[..copies] {
                    *target = call(tx, identities, previous.unwrap())?;
                }
                let mut arg = x;
                let mut row = JoinOperand::from(empty);
                for (i, &(argument, latent, result)) in calls[..copies].iter().enumerate().rev() {
                    tx.unify(argument, arg, 2..3)?;
                    arg = result;
                    // Preserve the pin's own endpoint. Using the fixed empty
                    // here can remove the selected pin from the conflict.
                    row = if family == Family::Pins && i == 0 {
                        endpoint(tx, identities, latent, row, 3..4)?
                    } else {
                        join(tx, identities, latent, row, 3..4)?
                    };
                }
                if family == Family::Pins {
                    tx.pure(row.row(), 4..5)?;
                }
                (arg, row.row())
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
        let (argument, latent, result) = call(tx, identities, binding)?;
        tx.unify(argument, int, 2..3)?;
        (result, join(tx, identities, latent, empty, 3..4)?)
    } else {
        (int, empty.into())
    };
    tx.unify(int, result, 4..5)?;
    let output = tx.concrete([("output", None)], 5..6)?;
    let latent = join(tx, identities, output, row, 6..7)?.row();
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
    Ok(previous.unwrap())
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
fn wrappers(
    tx: &mut Transaction<'_>,
    pins: bool,
    depth: &mut usize,
    identities: bool,
) -> Result<BindingId, Error> {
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
            let mut body = JoinOperand::from(a);
            for r in [b, a, b] {
                body = join(tx, identities, body, r, 4..5)?;
            }
            body = endpoint(tx, identities, body, a, 4..5)?;
            tx.pure(body.row(), 5..6)?;
        } else {
            let h = tx.unknown()?;
            let output = tx.concrete([("output", None)], 6..7)?;
            let ah = endpoint(tx, identities, a, h, 7..8)?;
            let hb = endpoint(tx, identities, h, b, 8..9)?;
            tx.equal(ah.row(), output, 9..10)?;
            tx.equal(hb.row(), b, 10..11)?;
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
    Ok(previous.unwrap())
}

// Separate from the cost sample. Instantiate level six, follow omitted
// occurrences to the original leaf, then constrain the committed use.
pub fn check_prefix() -> Result<u32, Error> {
    let mut graph = Graph::covering();
    let mut work = Family::Purity.budget();
    let mut tx = graph.begin(&mut work)?;
    let binding = wrappers(&mut tx, true, &mut 0, true)?;
    let instance = tx.instantiate(binding, 20..21)?;
    let (_, a, next) = parts(&mut tx, instance.ty)?;
    let (_, b, _) = parts(&mut tx, next)?;
    tx.commit()?;

    let mut id = instance.id;
    for depth in (1..=6).rev() {
        let mut view = graph.correspondence(id, &mut work)?;
        let mut children = Vec::new();
        view.nested(|child, range| children.push((child.id, range)))?;
        assert_eq!(children.len(), 5);
        let width = children[0].1.len();
        let stride = width + 2;
        let mut actuals = Vec::new();
        let mut removed = None;
        let mut equations = 0;
        view.visit(|item| match item {
            Mapping::Row { original, .. } if actuals.len() < 3 => actuals.push(original),
            Mapping::RemovedRow { original } => removed = Some(original),
            Mapping::Equality(edge) => {
                assert_eq!(edge.ordinal, equations);
                assert_eq!(edge.replayed.is_some(), edge.ordinal < 2 * stride);
                let role = edge.ordinal % stride;
                if role >= width {
                    let pair = [[0, 2], [2, 1], [2, 0], [1, 2], [2, 2]][edge.ordinal / stride];
                    assert_eq!(edge.original.left, actuals[pair[role - width]]);
                    assert!(!edge.pin);
                }
                equations += 1;
            }
            _ => {}
        })?;
        assert_eq!(equations, 5 * stride);
        assert_eq!(view.row_slot(removed.unwrap())?, Some(Slot::Removed));
        for (i, (child, range)) in children.iter().enumerate() {
            assert_eq!(range.clone(), i * stride..i * stride + width);
            assert!(!children[..i].iter().any(|(earlier, _)| earlier == child));
            let mut steps = 0;
            assert!(view.trace(range.start, |edge| {
                assert!(edge.pin);
                assert_eq!(edge.original.origin.span, 5..6);
                if steps == 0 {
                    assert_eq!(edge.instance.id, id);
                    assert_eq!(edge.replayed.is_some(), i < 2);
                } else if steps == 1 {
                    assert_eq!(edge.instance.id, *child);
                }
                steps += 1;
            })?);
            assert_eq!(steps, depth + 1);
        }
        id = children[4].0;
    }
    let mut joins = Vec::new();
    graph
        .correspondence(id, &mut work)?
        .joins(|j, _, _| joins.push(j))?;
    assert_eq!(joins.len(), 4);
    for pair in joins.windows(2) {
        assert_eq!(pair[0].result, pair[1].left);
    }
    assert_eq!(joins[0].left, joins[1].right);
    assert_eq!(joins[0].right, joins[2].right);
    assert_eq!(joins[0].left, joins[3].right);

    for mask in 1..=3 {
        let mut tx = graph.begin(&mut work)?;
        let write = tx.concrete([("fail", Some("Write"))], 21..22)?;
        let target = match mask {
            1 => a,
            2 => b,
            _ => tx.union(a, b, 22..23)?,
        };
        tx.equal(target, write, 23..24)?;
        let Err(Error::Conflict(proof)) = tx.commit() else {
            panic!("lost persistent pin")
        };
        assert_eq!(proof.required.span, 21..22);
        assert_eq!(proof.primary.span, 23..24);
        assert_eq!(proof.label.argument(), Some("Write"));
        let pin = proof.pin().unwrap();
        assert_eq!(pin.multiple, mask == 3);
        assert_eq!(pin.replay.as_ref().unwrap().instance, instance.id);
        let link = proof.absence[0].replay.as_ref().unwrap();
        assert_eq!(link.instance, instance.id);
        assert_eq!(link.original.span, if mask == 1 { 2..3 } else { 3..4 });
    }
    let mut tx = graph.begin(&mut work)?;
    let empty = tx.concrete([], 24..25)?;
    tx.equal(a, empty, 25..26)?;
    tx.equal(b, empty, 26..27)?;
    tx.commit()?;
    Ok(Family::Purity.budget() - work)
}

/// Inspect a path through all fifteen reductions without expanding the tree.
pub fn check_endpoint() -> Result<u32, Error> {
    let mut graph = Graph::endpoints();
    let mut work = Family::Pins.budget();
    let mut tx = graph.begin(&mut work)?;
    let binding = unary(&mut tx, 17, Family::Pins, &mut 0, true)?;
    assert_eq!(tx.scheme_stats().endpoint_plans, 15);
    let alias = tx.alias(binding, 20..21)?;
    let instance = tx.instantiate(alias, 21..22)?;
    let result = tx.call_effect(instance.id)?.row();
    assert!(tx.derived_union(result)?);
    let RowExpr::Union(left, right, at) = tx.inspect(result)? else {
        panic!("lost endpoint")
    };
    assert_eq!(at.span, 3..4);
    tx.commit()?;

    let mut id = instance.id;
    let mut row = result;
    for depth in (2..=16).rev() {
        let mut view = graph.correspondence(id, &mut work)?;
        let endpoint = view.endpoint()?.unwrap();
        assert_eq!(endpoint.fresh, row);
        assert_eq!(view.row_slot(endpoint.original)?, Some(Slot::Fresh(row)));
        if depth == 16 {
            assert_eq!(view.declaration(), binding);
            assert_eq!(endpoint.operands.map(|op| op.replacement), [left, right]);
        }
        let [a, b] = endpoint.operands;
        assert_ne!(a.child, b.child);
        let mut calls = 0;
        view.nested(|child, range| {
            assert_eq!(range, calls..calls + 1);
            assert_eq!(Some(child.id), endpoint.operands[calls].child);
            calls += 1;
        })?;
        assert_eq!(calls, 2);
        let mut joins = 0;
        view.joins(|join, uses, equations| {
            assert_eq!((uses, equations), (2, 2));
            if joins == 0 {
                assert_eq!(join.left.source(), JoinSource::Call(b.child.unwrap()));
                assert_eq!(join.result.row(), b.original);
            } else {
                assert_eq!(join.left.source(), JoinSource::Call(a.child.unwrap()));
                assert_eq!(join.right.row(), b.original);
                assert_eq!(join.result.row(), endpoint.original);
            }
            joins += 1;
        })?;
        assert_eq!(joins, 2);
        for (i, operand) in endpoint.operands.iter().enumerate() {
            assert_eq!(view.row_slot(operand.original)?, Some(Slot::Removed));
            assert_eq!(view.row_slot(operand.replacement)?, Some(Slot::Fixed));
            let mut steps = 0;
            assert!(view.trace(i, |edge| {
                assert!(edge.pin);
                assert_eq!(edge.original.origin.span, 4..5);
                if steps == 0 {
                    assert_eq!(edge.instance.id, id);
                    assert!(edge.replayed.is_none());
                } else {
                    assert_eq!(edge.instance.id, operand.child.unwrap());
                    assert_eq!(edge.replayed.unwrap().left, operand.original);
                }
                steps += 1;
            })?);
            assert_eq!(steps, 2);
        }
        assert!(view.trace(2, |edge| {
            assert!(edge.pin);
            assert_eq!(edge.original.left, endpoint.original);
            assert_eq!(edge.replayed.unwrap().left, row);
        })?);
        id = b.child.unwrap();
        row = b.original;
    }
    assert!(graph.correspondence(id, &mut work)?.endpoint()?.is_none());
    let mut tx = graph.begin(&mut work)?;
    let write = tx.concrete([("fail", Some("Write"))], 22..23)?;
    tx.equal(result, write, 23..24)?;
    let Err(Error::Conflict(proof)) = tx.commit() else {
        panic!("lost endpoint pin")
    };
    assert_eq!(proof.label.argument(), Some("Write"));
    assert_eq!(proof.required.span, 22..23);
    assert_eq!(proof.primary.span, 23..24);
    let pin = proof.pin().unwrap();
    assert!(!pin.multiple);
    assert_eq!(pin.origin.span, 4..5);
    let replay = pin.replay.as_ref().unwrap();
    assert_eq!(replay.instance, instance.id);
    assert_eq!(replay.binding, alias);
    assert_eq!(replay.declaration, binding);
    let mut tx = graph.begin(&mut work)?;
    let empty = tx.concrete([], 24..25)?;
    tx.equal(result, empty, 25..26)?;
    tx.commit()?;
    Ok(Family::Pins.budget() - work)
}
