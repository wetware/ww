use super::*;
use crate::analysis::analyze_with_planning;
use crate::ir::faults::{DELTA, TRIAL};
use crate::types::Planning;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const UNIT: &str = include_str!("../../../../../tests/glia/conformance/m1/unit-main.glia");
const POLY: &str = include_str!("../../../tests/fixtures/identity.glia");
const INIT: &str = include_str!("../../../tests/fixtures/specialize/initialize.glia");
const ORDER: &str = include_str!("../../../tests/fixtures/specialize/order.glia");

// Compare the original occurrences, including the exact borrowed call node.
// Use no heap storage inside the allocation trial.
fn same_plan(a: &Plan<'_>, b: &Plan<'_>) {
    use std::ptr::eq;
    assert!(eq(a.program, b.program));
    assert_eq!((&a.init, a.entry), (&b.init, b.entry));
    assert_eq!(a.bodies.len(), b.bodies.len());
    for (x, y) in a.bodies.iter().zip(&b.bodies) {
        assert_eq!((x.key, &x.ops), (y.key, &y.ops));
        assert!(eq(x.def, y.def));
    }
    assert_eq!(a.ops.len(), b.ops.len());
    for (&x, &y) in a.ops.iter().zip(&b.ops) {
        use Action::*;
        assert!(match (x, y) {
            (Declare(d), Declare(e)) => eq(d, e),
            (Bind(d, s), Bind(e, t)) => eq(d, e) && s == t,
            (Value(n, s), Value(m, t)) => eq(n, m) && s == t,
            (
                Call {
                    site,
                    instance,
                    target,
                },
                Call {
                    site: n,
                    instance: i,
                    target: k,
                },
            ) => eq(site, n) && eq(instance, i) && target == k,
            _ => false,
        });
    }
}

// Count live allocation requests only during the attempt. Drop even a
// successful plan inside the window. No inference or formatting in the trial.
fn trial(expected: &Plan<'_>, allowance: u32, fail: usize) -> (Result<usize>, usize, u32) {
    let mut work = allowance;
    DELTA.set(0);
    TRIAL.set(Some((0, fail)));
    let result = Plan::build(expected.program, &mut work, Limits::default()).map(|p| {
        same_plan(expected, &p);
        let bytes =
            p.ops.capacity() * size_of::<Action>() + p.bodies.capacity() * size_of::<Body>();
        assert_eq!(DELTA.get(), bytes as isize);
        bytes
    });
    let requests = TRIAL.take().unwrap().0;
    assert_eq!(DELTA.get(), 0);
    (result, requests, allowance - work)
}

#[test]
fn every_cutoff_and_failed_allocation_permits_exact_retry() {
    for source in [UNIT, POLY, INIT, ORDER, &tests::doubling(12)] {
        for planner in PLANNERS {
            let mut work = u32::MAX;
            let analysis = analyze_with_planning(source, 1, &mut work, planner).unwrap();
            let ir = Program::build(&analysis, &mut work).unwrap();
            let expected = Plan::build(&ir, &mut 1_000_000, Limits::default()).unwrap();
            let baseline = trial(&expected, work, 0);
            let (Ok(bytes), requests, cost) = baseline else {
                panic!()
            };
            for cutoff in 0..cost {
                let (result, _, spent) = trial(&expected, cutoff, 0);
                assert_eq!(result, Err(Failure::WorkLimit));
                assert_eq!(spent, cutoff);
                assert_eq!(trial(&expected, cost, 0), baseline);
            }
            for fail in 1..=requests {
                let (result, count, _) = trial(&expected, cost, fail);
                assert_eq!(result, Err(Failure::Allocation));
                assert_eq!(count, fail);
                assert_eq!(trial(&expected, cost, 0), baseline);
            }
            // One cumulative allowance for checking, IR and specialization.
            let mut exact = u32::MAX - work + cost;
            let checked = analyze_with_planning(source, 1, &mut exact, planner).unwrap();
            let program = Program::build(&checked, &mut exact).unwrap();
            Plan::build(&program, &mut exact, Limits::default()).unwrap();
            assert_eq!(exact, 0);
            println!(
                "{planner:?} source={} work={cost} requests={requests} retained_heap={bytes}",
                source.len()
            );
        }
    }
}

#[test]
fn independently_exhaust_each_storage_and_expansion_bound() {
    let stacked = format!(
        "let id x = x let main () = {}(){}",
        "id (".repeat(1024),
        ")".repeat(1024)
    );
    for (source, bodies, calls, pending) in [
        (ORDER, 4, 3, 5),
        (&tests::doubling(12), 14, 25, 4),
        (&stacked, 2, 1024, 1025),
    ] {
        for planner in PLANNERS {
            let mut work = 1_000_000;
            let a = analyze_with_planning(source, 5, &mut work, planner).unwrap();
            let ir = Program::build(&a, &mut work).unwrap();
            let build = |limits| Plan::build(&ir, &mut 1_000_000, limits);
            let p = build(Limits::default()).unwrap();
            let exact = Limits {
                operations: p.ops.len(),
                calls: p.usage.calls,
                bodies: p.bodies.len(),
                pending: p.usage.peak_pending,
                bytes: p.usage.requested,
            };
            assert_eq!(
                (exact.bodies, exact.calls, exact.pending),
                (bodies, calls, pending)
            );
            for (limits, failure) in [
                (
                    Limits {
                        bodies: exact.bodies - 1,
                        ..exact
                    },
                    Failure::BodyLimit,
                ),
                (
                    Limits {
                        pending: exact.pending - 1,
                        ..exact
                    },
                    Failure::PendingLimit,
                ),
                (
                    Limits {
                        operations: exact.operations - 1,
                        ..exact
                    },
                    Failure::OperationLimit,
                ),
                (
                    Limits {
                        calls: exact.calls - 1,
                        ..exact
                    },
                    Failure::CallLimit,
                ),
                (
                    Limits {
                        bytes: exact.bytes - 1,
                        ..exact
                    },
                    Failure::StorageLimit,
                ),
            ] {
                assert_eq!(build(limits).err(), Some(failure));
                same_plan(&build(exact).unwrap(), &p);
            }
        }
    }
}

#[test]
fn depth_and_runtime_expansion_do_not_expand_the_native_stack_or_inline_calls() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let deep = format!("let main () = {}()", "let _ = () in ".repeat(6000));
            let wide = format!("{}let main () = ()", "let _ = 42 ".repeat(6000));
            for (src, bodies, calls) in [
                (deep, 1, 0),
                (wide, 1, 0),
                (tests::doubling(512), 514, 1025),
            ] {
                for planner in PLANNERS {
                    let mut work = 10_000_000;
                    let a = analyze_with_planning(&src, 1, &mut work, planner).unwrap();
                    let ir = Program::build(&a, &mut work).unwrap();
                    let p = Plan::build(&ir, &mut work, Limits::default()).unwrap();
                    assert_eq!(p.bodies.len(), bodies);
                    assert_eq!(p.usage.calls, calls);
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
