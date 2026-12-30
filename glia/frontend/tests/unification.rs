use glia_frontend::types::{
    Constructor, Error, Graph, Judgment, Row, RowEquality, Shape, Shape::*, Ty, MAX_NODES,
};

fn arrow(argument: Ty, row: Row, result: Ty) -> Shape {
    Arrow {
        argument,
        latent: row,
        result,
    }
}

#[test]
fn fresh_shared_and_structural() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    let x = t.alloc(Variable)?;
    let y = t.alloc(Variable)?;
    let b = t.alloc(Shape::Byte)?;
    let other = t.alloc(Shape::Byte)?;
    t.unify(b, other, 0..1)?;
    let input = t.alloc(Option(x))?;
    let output = t.alloc(Pair(x, x))?;
    let r0 = t.unknown()?;
    let a = t.alloc(arrow(input, r0, output))?;
    let bytes = t.alloc(Option(b))?;
    let c = t.alloc(arrow(bytes, r0, output))?;
    t.unify(a, c, 0..1)?;
    let (_, Pair(element, other_field)) = t.resolve(output)? else {
        panic!()
    };
    assert_eq!(element, other_field);
    assert_eq!(t.resolve(element)?.1, Shape::Byte);
    assert_eq!(t.resolve(y)?, (y, Variable));
    assert!(t.constraints().is_empty());
    t.commit()
}

#[test]
fn incompatible_constructors_and_function_results() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    let n = t.alloc(Shape::I32)?;
    let u = t.alloc(Unit)?;
    let p = t.alloc(Pair(n, n))?;
    let o = t.alloc(Option(n))?;
    let r1 = t.unknown()?;
    let a = t.alloc(arrow(n, r1, n))?;
    let b = t.alloc(arrow(n, r1, u))?;
    t.commit()?;
    for (x, y, expected, actual) in [
        (p, o, Constructor::Pair, Constructor::Option),
        (a, n, Constructor::Function, Constructor::I32),
        (a, b, Constructor::I32, Constructor::Unit),
    ] {
        let mut budget = 100;
        let mut t = graph.begin(&mut budget)?;
        assert_eq!(
            t.unify(x, y, 0..1),
            Err(Error::Mismatch { expected, actual })
        );
    }
    Ok(())
}

#[test]
fn cycles_through_aliases_and_sibling_equations() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    let x = t.alloc(Variable)?;
    let y = t.alloc(Variable)?;
    let p = t.alloc(Pair(x, x))?;
    let o = t.alloc(Option(y))?;
    let r1 = t.unknown()?;
    let a = t.alloc(arrow(x, r1, y))?;
    let b = t.alloc(arrow(o, r1, p))?;
    t.commit()?;
    for (l, r) in [(x, p), (a, b)] {
        let mut budget = 100;
        let mut t = graph.begin(&mut budget)?;
        assert_eq!(t.unify(l, r, 0..1), Err(Error::InfiniteType));
    }
    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    t.unify(x, y, 0..1)?;
    assert_eq!(t.unify(y, p, 0..1), Err(Error::InfiniteType));
    Ok(())
}

#[test]
fn committed_monomorphic_refinements_survive_a_failed_batch() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    let x = t.alloc(Variable)?;
    let y = t.alloc(Variable)?;
    let z = t.alloc(Variable)?;
    let n = t.alloc(Shape::I32)?;
    let u = t.alloc(Unit)?;
    t.unify(x, y, 0..1)?;
    t.unify(z, n, 0..1)?;
    t.commit()?;

    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    let discarded = t.alloc(Shape::Byte)?;
    t.unify(y, u, 1..2)?;
    assert_eq!(t.resolve(x)?.1, Unit);
    let error = t.unify(x, z, 2..3).unwrap_err();
    assert!(matches!(error, Error::Mismatch { .. }));
    assert_eq!(t.commit(), Err(error));

    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    let pair = t.alloc(Pair(n, n))?;
    assert_eq!(t.resolve(x)?.1, Variable);
    assert_eq!(t.resolve(z)?.1, Shape::I32);
    t.unify(x, pair, 3..4)?;
    assert_eq!(t.resolve(y)?.1, Pair(n, n));
    t.commit()?;
    assert_eq!(
        graph.begin(&mut 10)?.resolve(discarded),
        Err(Error::InvalidHandle)
    );
    assert_eq!(
        Graph::default().begin(&mut 10)?.alloc(Pair(x, x)),
        Err(Error::InvalidHandle)
    );
    Ok(())
}

#[test]
fn staged_application_and_rollback_at_every_work_boundary() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    let x = t.alloc(Variable)?;
    let n = t.alloc(Shape::I32)?;
    let [r0, r1, r2, r3, r4, r5] = [
        t.unknown()?,
        t.unknown()?,
        t.unknown()?,
        t.unknown()?,
        t.unknown()?,
        t.unknown()?,
    ];
    let second = t.alloc(arrow(x, r2, n))?;
    let first = t.alloc(arrow(n, r1, second))?;
    let value = Judgment {
        ty: first,
        evaluation: r0,
    };
    let inner = t.alloc(arrow(n, r4, n))?;
    let outer = t.alloc(arrow(n, r3, inner))?;
    let prior = t.alloc(arrow(n, r5, inner))?;
    t.unify(outer, prior, 1..2)?;
    t.commit()?;

    let mut budget = 100;
    let mut t = graph.begin(&mut budget)?;
    t.unify(value.ty, outer, 3..5)?;
    let cost = 100 - t.remaining();
    drop(t);
    for work in 0..cost {
        let mut budget = work;
        let mut t = graph.begin(&mut budget)?;
        assert_eq!(t.unify(value.ty, outer, 3..5), Err(Error::WorkLimit));
        assert_eq!(t.commit(), Err(Error::WorkLimit));
        assert_eq!(
            graph.constraints(),
            &[RowEquality {
                left: r3,
                right: r5,
                origin: (1..2).into()
            }]
        );
        let mut budget = 100;
        let mut check = graph.begin(&mut budget)?;
        assert_eq!(check.resolve(x)?, (x, Variable));
        assert_eq!(check.resolve(first)?, (first, arrow(n, r1, second)));
        assert_eq!(check.resolve(second)?, (second, arrow(x, r2, n)));
    }
    let mut budget = cost;
    let mut t = graph.begin(&mut budget)?;
    t.unify(value.ty, outer, 3..5)?;
    assert_eq!(t.remaining(), 0);
    assert_eq!(
        t.constraints(),
        &[
            RowEquality {
                left: r1,
                right: r3,
                origin: (3..5).into()
            },
            RowEquality {
                left: r2,
                right: r4,
                origin: (3..5).into()
            },
        ]
    );
    t.commit()?;
    assert_eq!(graph.constraints().len(), 3);
    Ok(())
}

#[test]
fn allocation_limit_restores_existing_variables() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut budget = 2;
    let mut t = graph.begin(&mut budget)?;
    let x = t.alloc(Variable)?;
    let n = t.alloc(Shape::I32)?;
    t.commit()?;
    let mut budget = MAX_NODES as u32 + 10;
    let mut t = graph.begin(&mut budget)?;
    t.unify(x, n, 0..1)?;
    for _ in 2..MAX_NODES {
        t.alloc(Variable)?;
    }
    assert_eq!(t.alloc(Unit), Err(Error::NodeLimit));
    drop(t);
    let mut budget = 2;
    let mut t = graph.begin(&mut budget)?;
    assert_eq!(t.resolve(x)?, (x, Variable));
    t.alloc(Shape::Byte)?;
    t.commit()
}

#[test]
fn shared_arrows_and_long_alias_sequence_on_small_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let mut graph = Graph::default();
            const N: u32 = 30_000;
            let mut budget = 32 * N;
            let mut t = graph.begin(&mut budget)?;
            let x = t.alloc(Variable)?;
            let mut last = x;
            for _ in 0..N {
                let next = t.alloc(Variable)?;
                t.unify(next, last, 0..1)?;
                last = next;
            }
            let r0 = t.unknown()?;
            let mut a = last;
            let mut b = t.alloc(Unit)?;
            for _ in 0..N {
                a = t.alloc(arrow(a, r0, a))?;
                b = t.alloc(arrow(b, r0, b))?;
            }
            t.commit()?;
            let mut budget = 10 * N;
            let mut t = graph.begin(&mut budget)?;
            let error = t.unify(x, a, 0..1).unwrap_err();
            assert_eq!(format!("{error:?}"), "InfiniteType");
            drop(t);
            let mut budget = 12 * N;
            let mut t = graph.begin(&mut budget)?;
            t.unify(a, b, 0..1)?;
            assert_eq!(t.resolve(x)?.1, Unit);
            t.commit()
        })
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
}
