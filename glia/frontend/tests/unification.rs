use glia_frontend::types::{
    Constructor, Error, Graph, Judgment, Row, RowEquality, Shape, Shape::*, Ty, MAX_NODES,
};

fn arrow(argument: Ty, row: u32, result: Ty) -> Shape {
    Arrow {
        argument,
        latent: Row(row),
        result,
    }
}

#[test]
fn fresh_shared_and_structural() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut t = graph.begin(100)?;
    let x = t.alloc(Variable)?;
    let y = t.alloc(Variable)?;
    let b = t.alloc(Byte)?;
    let other = t.alloc(Byte)?;
    t.unify(b, other, 0..1)?;
    let input = t.alloc(Option(x))?;
    let output = t.alloc(Pair(x))?;
    let a = t.alloc(arrow(input, 0, output))?;
    let bytes = t.alloc(Option(b))?;
    let c = t.alloc(arrow(bytes, 0, output))?;
    t.unify(a, c, 0..1)?;
    let (_, Pair(element)) = t.resolve(output)? else {
        panic!()
    };
    assert_eq!(t.resolve(element)?.1, Byte);
    assert_eq!(t.resolve(y)?, (y, Variable));
    assert!(t.constraints().is_empty());
    t.commit()
}

#[test]
fn incompatible_constructors_and_function_results() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut t = graph.begin(100)?;
    let n = t.alloc(I32)?;
    let u = t.alloc(Unit)?;
    let p = t.alloc(Pair(n))?;
    let o = t.alloc(Option(n))?;
    let a = t.alloc(arrow(n, 1, n))?;
    let b = t.alloc(arrow(n, 1, u))?;
    t.commit()?;
    for (x, y, expected, actual) in [
        (p, o, Constructor::Pair, Constructor::Option),
        (a, n, Constructor::Function, Constructor::I32),
        (a, b, Constructor::I32, Constructor::Unit),
    ] {
        let mut t = graph.begin(100)?;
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
    let mut t = graph.begin(100)?;
    let x = t.alloc(Variable)?;
    let y = t.alloc(Variable)?;
    let p = t.alloc(Pair(x))?;
    let o = t.alloc(Option(y))?;
    let a = t.alloc(arrow(x, 1, y))?;
    let b = t.alloc(arrow(o, 1, p))?;
    t.commit()?;
    for (l, r) in [(x, p), (a, b)] {
        let mut t = graph.begin(100)?;
        assert_eq!(t.unify(l, r, 0..1), Err(Error::InfiniteType));
    }
    let mut t = graph.begin(100)?;
    t.unify(x, y, 0..1)?;
    assert_eq!(t.unify(y, p, 0..1), Err(Error::InfiniteType));
    Ok(())
}

#[test]
fn committed_monomorphic_refinements_survive_a_failed_batch() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut t = graph.begin(100)?;
    let x = t.alloc(Variable)?;
    let y = t.alloc(Variable)?;
    let z = t.alloc(Variable)?;
    let n = t.alloc(I32)?;
    let u = t.alloc(Unit)?;
    t.unify(x, y, 0..1)?;
    t.unify(z, n, 0..1)?;
    t.commit()?;

    let mut t = graph.begin(100)?;
    let discarded = t.alloc(Byte)?;
    t.unify(y, u, 1..2)?;
    assert_eq!(t.resolve(x)?.1, Unit);
    let error = t.unify(x, z, 2..3).unwrap_err();
    assert!(matches!(error, Error::Mismatch { .. }));
    assert_eq!(t.commit(), Err(error));

    let mut t = graph.begin(100)?;
    let pair = t.alloc(Pair(n))?;
    assert_eq!(t.resolve(x)?.1, Variable);
    assert_eq!(t.resolve(z)?.1, I32);
    t.unify(x, pair, 3..4)?;
    assert_eq!(t.resolve(y)?.1, Pair(n));
    t.commit()?;
    assert_eq!(
        graph.begin(10)?.resolve(discarded),
        Err(Error::InvalidHandle)
    );
    assert_eq!(
        Graph::default().begin(10)?.alloc(Pair(x)),
        Err(Error::InvalidHandle)
    );
    Ok(())
}

#[test]
fn staged_application_and_rollback_at_every_work_boundary() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut t = graph.begin(100)?;
    let x = t.alloc(Variable)?;
    let n = t.alloc(I32)?;
    let second = t.alloc(arrow(x, 2, n))?;
    let first = t.alloc(arrow(n, 1, second))?;
    let value = Judgment {
        ty: first,
        evaluation: Row(0),
    };
    let inner = t.alloc(arrow(n, 4, n))?;
    let outer = t.alloc(arrow(n, 3, inner))?;
    let prior = t.alloc(arrow(n, 5, inner))?;
    t.unify(outer, prior, 1..2)?;
    t.commit()?;

    let mut t = graph.begin(100)?;
    t.unify(value.ty, outer, 3..5)?;
    let cost = 100 - t.remaining();
    drop(t);
    for work in 0..cost {
        let mut t = graph.begin(work)?;
        assert_eq!(t.unify(value.ty, outer, 3..5), Err(Error::WorkLimit));
        assert_eq!(t.commit(), Err(Error::WorkLimit));
        assert_eq!(
            graph.constraints(),
            &[RowEquality {
                left: Row(3),
                right: Row(5),
                span: 1..2
            }]
        );
        let mut check = graph.begin(100)?;
        assert_eq!(check.resolve(x)?, (x, Variable));
        assert_eq!(check.resolve(first)?, (first, arrow(n, 1, second)));
        assert_eq!(check.resolve(second)?, (second, arrow(x, 2, n)));
    }
    let mut t = graph.begin(cost)?;
    t.unify(value.ty, outer, 3..5)?;
    assert_eq!(t.remaining(), 0);
    assert_eq!(
        t.constraints(),
        &[
            RowEquality {
                left: Row(1),
                right: Row(3),
                span: 3..5
            },
            RowEquality {
                left: Row(2),
                right: Row(4),
                span: 3..5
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
    let mut t = graph.begin(2)?;
    let x = t.alloc(Variable)?;
    let n = t.alloc(I32)?;
    t.commit()?;
    let mut t = graph.begin(MAX_NODES as u32 + 10)?;
    t.unify(x, n, 0..1)?;
    for _ in 2..MAX_NODES {
        t.alloc(Variable)?;
    }
    assert_eq!(t.alloc(Unit), Err(Error::NodeLimit));
    drop(t);
    let mut t = graph.begin(2)?;
    assert_eq!(t.resolve(x)?, (x, Variable));
    t.alloc(Byte)?;
    t.commit()
}

#[test]
fn shared_arrows_and_long_alias_sequence_on_small_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let mut graph = Graph::default();
            const N: u32 = 30_000;
            let mut t = graph.begin(32 * N)?;
            let x = t.alloc(Variable)?;
            let mut last = x;
            for _ in 0..N {
                let next = t.alloc(Variable)?;
                t.unify(next, last, 0..1)?;
                last = next;
            }
            let mut a = last;
            let mut b = t.alloc(Unit)?;
            for _ in 0..N {
                a = t.alloc(arrow(a, 0, a))?;
                b = t.alloc(arrow(b, 0, b))?;
            }
            t.commit()?;
            let mut t = graph.begin(10 * N)?;
            let error = t.unify(x, a, 0..1).unwrap_err();
            assert_eq!(format!("{error:?}"), "InfiniteType");
            drop(t);
            let mut t = graph.begin(12 * N)?;
            t.unify(a, b, 0..1)?;
            assert_eq!(t.resolve(x)?.1, Unit);
            t.commit()
        })
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
}
