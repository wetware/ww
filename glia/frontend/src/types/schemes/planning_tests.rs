use super::*;

// Compare the same checked RHS, including birth stamps and absolute ranges.
// Rewind only the oracle's plan output. Neither pass gets a work refund.
fn compare(
    tx: &mut Transaction<'_>,
    start: Declaration,
    rhs: Judgment,
    decline: bool,
) -> Result<BindingId, Error> {
    let mark = tx.graph.schemes.mark();
    tx.planning = Planning::Full;
    let attempts = tx.stats.guard_attempts;
    let expected = tx.plan(&start, rhs)?;
    assert_eq!(tx.stats.guard_attempts, attempts);
    let store = &mut tx.graph.schemes;
    let types = store.types[mark.types..].to_vec();
    let rows = store.rows[mark.rows..].to_vec();
    let omitted = store.omitted[mark.omitted..].to_vec();
    let summaries = store.summaries[mark.summaries..].to_vec();
    store.restore(mark);

    tx.planning = Planning::Guarded;
    let fallbacks = tx.stats.guard_fallbacks;
    let id = tx.freeze(start, Initializer::Function, rhs, 1..2)?;
    assert_eq!(tx.stats.guard_attempts, attempts + 1);
    assert_eq!(tx.stats.guard_fallbacks, fallbacks + u32::from(decline));
    let store = &tx.graph.schemes;
    assert_eq!(store.binding(id)?.plan.as_ref(), Some(&expected));
    assert_eq!(store.types[mark.types..], types);
    assert_eq!(store.rows[mark.rows..], rows);
    assert_eq!(store.omitted[mark.omitted..], omitted);
    assert_eq!(store.summaries[mark.summaries..], summaries);
    Ok(id)
}

#[test]
fn identical_frozen_plans_including_nested_replay() -> Result<(), Error> {
    for make in [
        Graph::reference,
        Graph::factoring,
        Graph::summarizing,
        Graph::covering,
        Graph::endpoints,
    ] {
        for mask in 0..96 {
            let mut graph = make();
            let mut work = 100_000;
            let mut tx = graph.begin(&mut work)?;
            assert_eq!(tx.planning, Planning::Guarded);
            let evaluation = tx.concrete([], 0..1)?;
            let ambient = tx.unknown()?;
            let old = tx.alloc(Shape::I32)?;
            let outer = tx.declaration()?;
            let variable = tx.alloc(Shape::Variable)?;
            let inner = tx.declaration()?;
            let resolved = tx.alloc(Shape::Variable)?;
            tx.unify(old, resolved, 1..2)?;
            let local = tx.unknown()?;
            let right = if mask & 1 == 0 {
                ambient
            } else {
                tx.concrete([], 1..2)?
            };
            let latent = tx.union(local, right, 1..2)?;
            let arrow = tx.alloc(Shape::Arrow {
                argument: resolved,
                latent,
                result: resolved,
            })?;
            let refine = mask & 2 != 0;
            if refine {
                if mask & 4 == 0 {
                    tx.unify(arrow, variable, 1..2)?;
                } else {
                    tx.unify(variable, arrow, 1..2)?;
                }
            }
            let equality = mask & 8 != 0;
            if equality {
                let witness = tx.unknown()?;
                tx.equal(witness, local, 1..2)?;
            }
            let ty = if mask & 16 == 0 {
                tx.alloc(Shape::Arrow {
                    argument: arrow,
                    latent: local,
                    result: arrow,
                })?
            } else {
                variable
            };
            // Keep the original plans and expose an older representative
            // through a local handle in each product position.
            let ty = match mask >> 5 {
                0 => ty,
                1 => tx.alloc(Shape::Pair(ty, resolved))?,
                _ => tx.alloc(Shape::Pair(resolved, ty))?,
            };
            let id = compare(
                &mut tx,
                inner,
                Judgment { ty, evaluation },
                refine || equality,
            )?;
            let alias = tx.alias(id, 1..2)?;
            let a = tx.instantiate(alias, 1..2)?;
            let b = tx.instantiate(id, 1..2)?;
            let ty = tx.alloc(Shape::Arrow {
                argument: a.ty,
                latent,
                result: b.ty,
            })?;
            let wrapper = compare(&mut tx, outer, Judgment { ty, evaluation }, equality)?;
            tx.instantiate(wrapper, 1..2)?;
            tx.commit()?;
        }
    }
    Ok(())
}
