use super::*;
use crate::analysis::analyze_with_planning;
use crate::ir::faults::{DELTA, TRIAL};
use crate::types::Planning;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const UNIT: &str = include_str!("../../../../../tests/glia/conformance/m1/unit-main.glia");
const POLY: &str = include_str!("../../../tests/fixtures/identity.glia");
const INIT: &str = include_str!("../../../tests/fixtures/specialize/initialize.glia");
const ORDER: &str = include_str!("../../../tests/fixtures/specialize/order.glia");
const ARITHMETIC: &str =
    "let mark x = x let main () = let _ = - -mark 1 - mark 2 * mark 3 - mark 4 in ()";
const PAIR: &str = "let mark x = x let main () =
    let p = (mark 7, let _ = ((), mark 3) in 9 - mark 4) in let _ = p in ()";

// Compare the original occurrences, including the exact borrowed call node.
// Use no heap storage inside the allocation trial.
fn same_if(a: IfAction<'_>, b: IfAction<'_>) -> bool {
    use std::ptr::eq;
    use IfAction::*;
    match (a, b) {
        (Begin(x, k), Begin(y, l)) | (Else(x, k), Else(y, l)) | (End(x, k), End(y, l)) => {
            eq(x, y) && k == l
        }
        _ => false,
    }
}

pub(super) fn same_plan(a: &Plan<'_>, b: &Plan<'_>) {
    use std::ptr::eq;
    assert!(eq(a.program, b.program));
    assert_eq!(a.text_calls, b.text_calls);
    assert_eq!(a.branching, b.branching);
    assert_eq!(a.pipeline, b.pipeline);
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
            (Byte(x), Byte(y)) => x == y,
            (Declare(d), Declare(e)) => eq(d, e),
            (Bind(d, s), Bind(e, t)) => eq(d, e) && s == t,
            (Value(n, s), Value(m, t)) => eq(n, m) && s == t,
            (SaveLeft(n), SaveLeft(m)) => eq(n, m),
            (FinishPair(n, s), FinishPair(m, t)) => eq(n, m) && s == t,
            (BeginRhs(s), BeginRhs(t)) | (Arithmetic(s), Arithmetic(t)) => eq(s, t),
            (CompareLeft(s, k), CompareLeft(t, l)) | (Compare(s, k), Compare(t, l)) => {
                eq(s, t) && k == l
            }
            (If(x), If(y)) => same_if(x, y),
            (PipeSuspend { stage: s, input: a }, PipeSuspend { stage: t, input: b }) =>
                eq(s, t) && a == b,
            (
                PipeCall {
                    stage: s,
                    instance: i,
                    target: k,
                    input: a,
                    result: b,
                },
                PipeCall {
                    stage: t,
                    instance: j,
                    target: l,
                    input: c,
                    result: d,
                },
            ) => eq(s, t) && eq(i, j) && k == l && a == c && b == d,
            (
                PipeCallbackBegin {
                    stage: s,
                    callback: c,
                    formal: f,
                    input: a,
                    result: b,
                },
                PipeCallbackBegin {
                    stage: t,
                    callback: d,
                    formal: g,
                    input: e,
                    result: h,
                },
            ) => eq(s, t) && eq(c, d) && f == g && a == e && b == h,
            (
                PipeCallbackEnd {
                    stage: s,
                    result: a,
                },
                PipeCallbackEnd {
                    stage: t,
                    result: b,
                },
            ) => eq(s, t) && a == b,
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
pub(super) fn trial(
    expected: &Plan<'_>,
    allowance: u32,
    fail: usize,
) -> (Result<usize>, usize, u32) {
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
    for source in [
        UNIT,
        POLY,
        tests::strings::REUSE,
        INIT,
        ORDER,
        ARITHMETIC,
        PAIR,
        tests::branching::BRANCHING,
        tests::pipe::PIPE,
        &tests::doubling(12),
    ] {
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
        (tests::strings::REUSE, 6, 8, 8),
        (ARITHMETIC, 2, 4, 8),
        (PAIR, 2, 3, 10),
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

#[test]
fn arithmetic_inconsistent_operands_and_ranges_are_not_unsupported() {
    let source = "let _ = () let main () = let _ = 1 + 2 + 3 in ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(source, 1, &mut 4096, planner).unwrap();
        let mut ir = Program::build(&a, &mut 4096).unwrap();
        let unit = Id(ir
            .nodes
            .iter()
            .position(|n| matches!(n.op, Op::Unit))
            .unwrap());
        let build = |ir: &Program<'_>| Plan::build(ir, &mut 4096, Limits::default()).err();
        let rhs = ir.steps[0].right;
        for bad in [
            None,
            Some(unit),
            Some(ir.steps[0].owner),
            Some(Id(usize::MAX)),
        ] {
            ir.steps[0].right = bad;
            assert_eq!(build(&ir), Some(Failure::InconsistentAnalysis));
        }
        ir.steps[0].right = rhs;
        let owner = ir.steps[0].owner.0;
        let Op::Arithmetic { first, start, end } = ir.nodes[owner].op else {
            panic!()
        };
        for (first, start, end) in [
            (first, start + 1, end),
            (first, start, end - 1),
            (first, start, usize::MAX),
            (first, end, end),
            (unit, start, end),
        ] {
            ir.nodes[owner].op = Op::Arithmetic { first, start, end };
            assert_eq!(build(&ir), Some(Failure::InconsistentAnalysis));
        }
    }
}

#[test]
fn arithmetic_flat_work_and_nested_pending_depth() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(measure_arithmetic)
        .unwrap()
        .join()
        .unwrap();
}

fn measure_arithmetic() {
    use crate::ir::faults::PEAK;
    println!(
        "node={} step={} task={} action={} body={}",
        size_of::<Node>(),
        size_of::<Step>(),
        size_of::<Task>(),
        size_of::<Action>(),
        size_of::<Body>()
    );
    let expr = |s: String| format!("let main () = let _ = {s} in ()");
    for (name, src, n) in [
        ("unit", UNIT.to_owned(), 0),
        ("calls", ARITHMETIC.to_owned(), 5),
        ("sum64", expr("0".to_owned() + &" + 1".repeat(64)), 64),
        ("sum512", expr("0".to_owned() + &" + 1".repeat(512)), 512),
        ("sum4096", expr("0".to_owned() + &" + 1".repeat(4096)), 4096),
        ("neg4096", expr("-".repeat(4096) + "(1)"), 4096),
        (
            "nested2048",
            expr("1 + (".repeat(2048) + "1" + &")".repeat(2048)),
            2048,
        ),
    ] {
        for planner in PLANNERS {
            let mut work = u32::MAX;
            DELTA.set(0);
            PEAK.set(0);
            TRIAL.set(Some((0, 0)));
            let a = analyze_with_planning(&src, 1, &mut work, planner).unwrap();
            let checked = DELTA.get();
            let check_work = u32::MAX - work;
            let before = work;
            let ir = Program::build(&a, &mut work).unwrap();
            let built = DELTA.get();
            let ir_work = before - work;
            let before = work;
            let p = Plan::build(&ir, &mut work, Limits::default()).unwrap();
            let total = DELTA.get();
            TRIAL.set(None);
            assert_eq!(ir.steps.len(), n);
            assert_eq!(
                p.ops
                    .iter()
                    .filter(|a| matches!(a, Action::Arithmetic(_)))
                    .count(),
                n
            );
            if name.starts_with("sum") {
                assert_eq!(p.usage.peak_pending, 5);
                assert_eq!(p.ops.len(), 4 + 3 * n);
            } else if name == "nested2048" {
                assert_eq!(p.usage.peak_pending, n + 3);
            }
            println!(
                "{planner:?} {name} steps={n} capacity={} bodies={} ops={} pending={} \
                    check_work={check_work} ir_work={ir_work} plan_work={} checked={checked} \
                    ir={} plan={} total={total} requested={} peak={}",
                ir.steps.capacity(),
                p.bodies.len(),
                p.ops.len(),
                p.usage.peak_pending,
                before - work,
                built - checked,
                total - built,
                p.usage.requested,
                PEAK.get()
            );
        }
    }
}

#[test]
fn inconsistent_pair_fields_are_not_unsupported() {
    let source = "let main () = let _ = (1, ()) in ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(source, 1, &mut 4096, planner).unwrap();
        let mut ir = Program::build(&a, &mut 4096).unwrap();
        let i = ir
            .nodes
            .iter()
            .position(|n| matches!(n.op, Op::Pair { .. }))
            .unwrap();
        let Op::Pair { left, right, join } = ir.nodes[i].op else {
            unreachable!()
        };
        let build = |ir: &Program<'_>| Plan::build(ir, &mut 4096, Limits::default()).err();
        for wrong in [right, Id(i), Id(usize::MAX)] {
            ir.nodes[i].op = Op::Pair {
                left: wrong,
                right,
                join,
            };
            assert_eq!(build(&ir), Some(Failure::InconsistentAnalysis));
        }
        ir.nodes[i].op = Op::Pair { left, right, join };
        assert_eq!(build(&ir), None);
        ir.nodes[left.0].scope = Some(ir.entry);
        assert_eq!(build(&ir), Some(Failure::InconsistentAnalysis));
    }
}

#[test]
fn pair_reads_require_the_bound_type_and_full_identity() {
    let src = "let p = (1, ()) let _ = p let main () = ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(src, 1, &mut 4096, planner).unwrap();
        let other = analyze_with_planning(src, 1, &mut 4096, planner).unwrap();
        let foreign = Program::build(&other, &mut 4096).unwrap();
        let mut ir = Program::build(&a, &mut 4096).unwrap();
        let read = ir.roots()[1].body;
        let binding = ir.roots()[0].binding;
        let Op::Reference(instance) = foreign.node(read).op else {
            unreachable!()
        };
        assert_eq!(instance.binding.index, binding.index);
        assert_ne!(instance.binding, binding);
        let build = |ir: &Program<'_>| Plan::build(ir, &mut 4096, Limits::default()).err();
        let original = ir.node(read).op;
        ir.nodes[read.0].op = Op::Reference(instance);
        assert_eq!(build(&ir), Some(Failure::InconsistentAnalysis));
        ir.nodes[read.0].op = original;
        ir.nodes[read.0].judgment.ty = ir.node(ir.roots()[2].body).judgment.ty;
        assert_eq!(build(&ir), Some(Failure::InconsistentAnalysis));
    }
}

#[test]
fn flat_pairs_charge_every_construction_and_pending_completion() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(measure_pairs)
        .unwrap()
        .join()
        .unwrap();
}

fn measure_pairs() {
    use crate::ir::faults::PEAK;
    println!(
        "pair layout binding={} task={} action={} body={}",
        size_of::<Binding>(),
        size_of::<Task>(),
        size_of::<Action>(),
        size_of::<Body>()
    );
    for n in [1, 64, 512, 1024] {
        let deep = format!("{}0{}", "let _ = ((), 0 - (".repeat(n), ")) in 0".repeat(n));
        for (case, source, pairs, depth) in [
            (
                "flat",
                format!("let main () = {}()", "let _ = (1, ()) in ".repeat(n)),
                n,
                1,
            ),
            (
                "reads",
                format!(
                    "let main () = let p = (1, ()) in {}()",
                    "let _ = p in ".repeat(n)
                ),
                1,
                1,
            ),
            (
                "mixed",
                format!("let main () = let _ = ({deep}) in ()"),
                n,
                n,
            ),
            (
                "dormant",
                format!("{}let main () = ()", "let f () = (1, ()) ".repeat(n)),
                0,
                0,
            ),
        ] {
            let mut baseline = None;
            for planner in PLANNERS {
                let mut work = u32::MAX;
                let a = analyze_with_planning(&source, 1, &mut work, planner).unwrap();
                let check = u32::MAX - work;
                let ir = Program::build(&a, &mut work).unwrap();
                let construction = u32::MAX - work - check;
                let before = work;
                DELTA.set(0);
                PEAK.set(0);
                TRIAL.set(Some((0, 0)));
                let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
                TRIAL.set(None);
                let peak = PEAK.get();
                let retained = DELTA.get();
                let cost = before - work;
                let usage = &plan.usage;
                let mut saved = 0usize;
                let mut maximum = 0;
                let mut completed = 0;
                for action in &plan.ops {
                    match action {
                        Action::SaveLeft(_) => {
                            saved += 1;
                            maximum = maximum.max(saved);
                        }
                        Action::FinishPair(..) => {
                            saved = saved.checked_sub(1).unwrap();
                            completed += 1;
                        }
                        _ => {}
                    }
                }
                assert_eq!((completed, maximum, saved), (pairs, depth, 0));
                assert!(maximum <= usage.peak_pending);
                assert_eq!(plan.bodies.len(), 1);
                let counts = (
                    plan.ops.len(),
                    usage.peak_pending,
                    cost,
                    usage.requested,
                    peak,
                    retained,
                );
                assert_eq!(*baseline.get_or_insert(counts), counts);
                println!("pair-plan,{case},{n},{planner:?},{check},{construction},{cost},{},{maximum},{},{},{peak},{retained}",
                    plan.ops.len(),usage.peak_pending,usage.requested);
            }
        }
    }
}

#[test]
fn sparse_signature_index_distinguishes_both_axes_and_reuses_leaves() {
    // Exercise the index directly. No single inferred function needs to
    // inhabit this Cartesian product. Body IDs must survive every split.
    let a = analyze_with_planning(UNIT, 1, &mut 4096, Planning::Full).unwrap();
    let ir = Program::build(&a, &mut 4096).unwrap();
    let def = &ir.roots()[0];
    let mut work = 4096;
    let mut b = Builder {
        program: &ir,
        budget: Budget::new(&mut work, Limits::default()),
        bindings: vec![Binding::Vacant; def.binding.index as usize + 1],
        forks: Vec::new(),
        text_calls: false,
        branching: false,
        pipeline: false,
        tasks: Vec::new(),
        ops: Vec::new(),
        bodies: Vec::new(),
        next: 0,
        frame: None,
        callback: None,
        equalities: Vec::new(),
    };
    b.bindings[def.binding.index as usize] = Binding::Function(def, Target::Vacant);
    let mut oracle = Vec::new();
    let kinds = [Scalar::Unit, Scalar::I32, Scalar::Text, Scalar::Bool];
    for argument in kinds {
        for result in kinds {
            let key = Key {
                declaration: def.binding,
                argument,
                result,
            };
            assert_eq!(b.register(key), Ok(oracle.len()));
            oracle.push(key);
            assert_eq!(b.forks.len(), oracle.len() - 1);
            let requested = b.budget.usage.requested;
            for (expected, &old) in oracle.iter().enumerate().rev() {
                let before = *b.budget.work;
                assert_eq!(b.register(old), Ok(expected));
                assert!(before - *b.budget.work <= 17);
            }
            assert_eq!(b.budget.usage.requested, requested);
            assert_eq!(b.bodies.len(), oracle.len());
        }
    }
}

#[test]
fn branching_plans_report_exact_limits_and_retry() {
    for planner in PLANNERS {
        let mut work = u32::MAX;
        let analysis =
            analyze_with_planning(tests::branching::BRANCHING, 1, &mut work, planner).unwrap();
        let ir = Program::build(&analysis, &mut work).unwrap();
        let expected = Plan::build(&ir, &mut work, Limits::default()).unwrap();
        let operations = expected.ops.len();
        let bodies = expected.bodies.len();
        let pending = expected.usage.peak_pending;
        let calls = expected.usage.calls;
        let bytes = expected.usage.requested;
        let exact = Limits {
            bodies,
            pending,
            operations,
            calls,
            bytes,
        };
        for (limits, failure) in [
            (
                Limits {
                    operations: operations - 1,
                    ..exact
                },
                Failure::OperationLimit,
            ),
            (
                Limits {
                    bodies: bodies - 1,
                    ..exact
                },
                Failure::BodyLimit,
            ),
            (
                Limits {
                    pending: pending - 1,
                    ..exact
                },
                Failure::PendingLimit,
            ),
            (
                Limits {
                    calls: calls - 1,
                    ..exact
                },
                Failure::CallLimit,
            ),
            (
                Limits {
                    bytes: bytes - 1,
                    ..exact
                },
                Failure::StorageLimit,
            ),
        ] {
            assert_eq!(
                Plan::build(&ir, &mut 1_000_000, limits).err(),
                Some(failure)
            );
        }
        let retry = Plan::build(&ir, &mut 1_000_000, exact).unwrap();
        same_plan(&expected, &retry);
    }
}

#[test]
fn pipeline_plans_report_exact_limits_and_retry() {
    for planner in PLANNERS {
        let mut work = u32::MAX;
        let analysis = analyze_with_planning(tests::pipe::PIPE, 1, &mut work, planner).unwrap();
        let ir = Program::build(&analysis, &mut work).unwrap();
        let expected = Plan::build(&ir, &mut work, Limits::default()).unwrap();
        let operations = expected.ops.len();
        let bodies = expected.bodies.len();
        let pending = expected.usage.peak_pending;
        let calls = expected.usage.calls;
        let bytes = expected.usage.requested;
        let exact = Limits {
            bodies,
            pending,
            operations,
            calls,
            bytes,
        };
        for (limits, failure) in [
            (
                Limits {
                    operations: operations - 1,
                    ..exact
                },
                Failure::OperationLimit,
            ),
            (
                Limits {
                    bodies: bodies - 1,
                    ..exact
                },
                Failure::BodyLimit,
            ),
            (
                Limits {
                    pending: pending - 1,
                    ..exact
                },
                Failure::PendingLimit,
            ),
            (
                Limits {
                    calls: calls - 1,
                    ..exact
                },
                Failure::CallLimit,
            ),
            (
                Limits {
                    bytes: bytes - 1,
                    ..exact
                },
                Failure::StorageLimit,
            ),
        ] {
            assert_eq!(
                Plan::build(&ir, &mut 1_000_000, limits).err(),
                Some(failure)
            );
        }
        let retry = Plan::build(&ir, &mut 1_000_000, exact).unwrap();
        same_plan(&expected, &retry);
    }
}
