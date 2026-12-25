use super::*;
use crate::analysis::analyze_with_planning;
use crate::types::{JoinSource, Planning, RowExpr, Shape};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

fn measure(src: &str, planner: Planning, label: &str, pairs: usize) {
    let mut work = u32::MAX;
    faults::DELTA.set(0);
    faults::PEAK.set(0);
    faults::TRIAL.set(Some((0, 0)));
    let a = analyze_with_planning(src, 19, &mut work, planner).unwrap();
    let analysis = faults::DELTA.get();
    let before = work;
    faults::PEAK.set(analysis);
    faults::TRIAL.set(Some((0, 0)));
    let ir = Program::build(&a, &mut work).unwrap();
    let requests = faults::TRIAL.get().unwrap().0;
    let retained = faults::DELTA.get() - analysis;
    let expected = ir.nodes.capacity() * size_of::<Node>()
        + ir.definitions.capacity() * size_of::<Definition>()
        + ir.steps.capacity() * size_of::<Step>();
    assert_eq!(retained as usize, expected);
    assert_eq!(faults::PEAK.get(), analysis + retained);
    assert_eq!(requests, 2);
    assert_eq!(
        before - work,
        (ir.nodes.len() + a.bindings().len() + 2 * pairs + a.file().expression_count()) as u32
    );
    let nodes = ir.nodes.len();
    drop(ir);
    drop(a);
    faults::TRIAL.set(None);
    assert_eq!(faults::DELTA.get(), 0);
    println!(
        "layout {planner:?} {label} pairs={pairs} nodes={nodes} analysis={analysis} ir={retained} \
         work={} program={} node={} definition={} op={} check={}",
        before - work,
        size_of::<Program>(),
        size_of::<Node>(),
        size_of::<Definition>(),
        size_of::<Op>(),
        u32::MAX - before
    );
}

#[test]
fn pair_storage_and_work() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            for planner in PLANNERS {
                measure("let main () = ()", planner, "unit", 0);
                measure(
                    &format!("let main () = () {}", "let _ = 42 ".repeat(4096)),
                    planner,
                    "scalar",
                    0,
                );
                for n in [1, 64, 512, 4096] {
                    let deep = format!(
                        "let main () = let _ = {}(){} in ()",
                        "(1, ".repeat(n),
                        ")".repeat(n)
                    );
                    measure(&deep, planner, "deep", n);
                    if n <= 512 {
                        let wide = format!("let main () = () {}", "let _ = (1, ()) ".repeat(n));
                        measure(&wide, planner, "wide", n);
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
#[ignore = "the Full checker scans earlier definitions at each freeze"]
fn wide_pair_measurement() {
    let wide = format!("let main () = () {}", "let _ = (1, ()) ".repeat(4096));
    for planner in PLANNERS {
        measure(&wide, planner, "wide", 4096);
    }
}

fn check(src: &str, inspect: impl Fn(&Program<'_>)) {
    for planner in PLANNERS {
        let a = analyze_with_planning(src, 19, &mut 65536, planner).unwrap();
        let ir = Program::build(&a, &mut 65536).unwrap();
        let mut first = None;
        for expr in a.file().expressions() {
            let node = ir.node(Id(expr.index()));
            let Some(p) = a.pair(expr) else {
                assert!(!matches!(node.op, Op::Pair { .. }));
                continue;
            };
            let Op::Pair { left, right, join } = node.op else {
                panic!()
            };
            first.get_or_insert(&join.origin);
            assert_eq!(node.span, p.span);
            assert_eq!(node.judgment, p.judgment);
            assert_eq!(join.origin.source, ir.revision);
            assert_eq!(join.origin.span, p.span);
            assert_eq!(join.result, p.effect);
            let JoinSource::Join { index, .. } = p.effect.source() else {
                panic!()
            };
            assert!(std::ptr::eq(join, &a.graph().joins()[index as usize]));
            let resolve = |ty| ir.graph.resolve(ty, &mut 64).unwrap();
            let Shape::Pair(l, r) = resolve(node.judgment.ty).1 else {
                panic!()
            };
            for (id, field, operand, ty) in [
                (left, p.left, join.left, l),
                (right, p.right, join.right, r),
            ] {
                assert_eq!(id, Id(field.expr.index()));
                let child = ir.node(id);
                assert_eq!(child.judgment, field.judgment);
                assert_eq!(resolve(child.judgment.ty).0, resolve(ty).0);
                assert_eq!(child.scope, node.scope);
                assert_eq!(child.span, field.expr.span());
                assert_eq!(operand, field.effect);
            }
        }
        assert!(first.is_some());
        assert_eq!(first, ir.first_pair);
        inspect(&ir);
    }
}

#[test]
fn independent_components_and_intentional_sharing() {
    check(
        "let dup x = (x, x) let p = (1, ()) let rev = ((), 1)
        let a = dup let main () = let _ = (a 7, a ()) in ()",
        |ir| {
            let [dup, pair, rev, alias, _] = ir.roots() else {
                panic!()
            };
            let Op::Pair { left, right, .. } = ir.node(dup.body).op else {
                panic!()
            };
            assert_ne!(left, right);
            let reference = |id| {
                let Op::Reference(r) = ir.node(id).op else {
                    panic!()
                };
                r
            };
            let (x, y) = (reference(left), reference(right));
            assert_eq!(x.binding, y.binding);
            assert_ne!(x.id, y.id);
            assert_eq!(x.ty, y.ty);
            assert!(matches!(alias.kind, Initializer::Alias(id) if id == dup.binding));
            for (def, expected) in [
                (pair, (Shape::I32, Shape::Unit)),
                (rev, (Shape::Unit, Shape::I32)),
            ] {
                let shape = |id| {
                    ir.graph
                        .resolve(ir.node(id).judgment.ty, &mut 64)
                        .unwrap()
                        .1
                };
                let Op::Pair { left, right, .. } = ir.node(def.body).op else {
                    panic!()
                };
                assert_eq!((shape(left), shape(right)), expected);
            }
        },
    );
}

#[test]
fn fields_keep_exact_calls_arithmetic_and_nested_joins() {
    check(
        "let mark x = x let p = ((mark 7, mark 3), 9 - mark 2)
        let main () = let x = 1 in let _ = ((let x = () in x), x) in ()",
        |ir| {
            let Op::Pair { left, right, join } = ir.node(ir.roots()[1].body).op else {
                panic!()
            };
            let Op::Pair {
                left: a,
                right: b,
                join: inner,
            } = ir.node(left).op
            else {
                panic!()
            };
            assert_eq!(inner.result, join.left);
            assert_eq!(inner.left.row(), inner.right.row());
            assert_ne!(inner.left, inner.right);
            for (call, operand, expected) in [(a, inner.left, 7), (b, inner.right, 3)] {
                let Op::Apply {
                    argument, effect, ..
                } = ir.node(call).op
                else {
                    panic!()
                };
                assert_eq!(*effect, operand);
                let Op::Integer(value) = ir.node(argument).op else {
                    panic!()
                };
                assert_eq!(value, expected);
            }
            let Op::Arithmetic { end, .. } = ir.node(right).op else {
                panic!()
            };
            assert_eq!(ir.steps[end - 1].effect, join.right);
        },
    );
}

#[test]
fn storing_functions_preserves_separate_latent_rows() {
    check(
        "let apply f = f () let p = (apply, apply) let main () = ()",
        |ir| {
            let Op::Pair { left, right, join } = ir.node(ir.roots()[1].body).op else {
                panic!()
            };
            let latent = |id| {
                let Op::Reference(instance) = ir.node(id).op else {
                    panic!()
                };
                assert_eq!(instance.binding, ir.roots()[0].binding);
                let Shape::Arrow { latent, .. } = ir.graph.resolve(instance.ty, &mut 64).unwrap().1
                else {
                    panic!()
                };
                assert_ne!(latent, ir.node(id).judgment.evaluation);
                assert!(matches!(
                    ir.graph.inspect(latent, &mut 8),
                    Ok(RowExpr::Unknown)
                ));
                latent
            };
            assert_ne!(latent(left), latent(right));
            assert_eq!(join.left.row(), join.right.row());
            assert_eq!(join.result.row(), join.left.row());
        },
    );
}

#[test]
fn pair_failures_release_all_storage_and_retry_exactly() {
    let source = "let p = ((1 + 2, ()), (4, 5)) let main () = ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
        let mut work = 4096;
        let expected = Program::build(&a, &mut work).unwrap();
        let cost = 4096 - work;
        let trial = |mut budget, fail| {
            faults::DELTA.set(0);
            faults::TRIAL.set(Some((0, fail)));
            let result = Program::build(&a, &mut budget).map(|p| {
                assert!(std::ptr::eq(p.graph, expected.graph));
                assert_eq!(p.steps, expected.steps);
                assert_eq!(p.nodes.len(), expected.nodes.len());
                for (n, m) in p.nodes.iter().zip(&expected.nodes) {
                    if let Op::Pair { left, right, join } = m.op {
                        let Op::Pair {
                            left: l,
                            right: r,
                            join: j,
                        } = n.op
                        else {
                            panic!()
                        };
                        assert_eq!((left, right), (l, r));
                        assert!(std::ptr::eq(join, j));
                    }
                }
            });
            let requests = faults::TRIAL.take().unwrap().0;
            assert_eq!(faults::DELTA.get(), 0);
            (result, budget, requests)
        };
        let exact = trial(cost, 0);
        assert_eq!(exact, (Ok(()), 0, 3));
        for cutoff in 0..cost {
            let (result, remaining, _) = trial(cutoff, 0);
            assert_eq!((result, remaining), (Err(Failure::WorkLimit), 0));
            assert_eq!(trial(cost, 0), exact);
        }
        for fail in 1..=exact.2 {
            let (result, _, count) = trial(cost, fail);
            assert_eq!((result, count), (Err(Failure::Allocation), fail));
            assert_eq!(trial(cost, 0), exact);
        }
    }
}
