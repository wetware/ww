use super::*;
use crate::analysis::{
    analyze_with_ordinary, analyze_with_planning, Binding, Failure as Check, OrdinaryDeclaration,
    Retention,
};
use crate::ir::family;
use crate::ir::faults::{DELTA, PEAK, TRIAL};
use crate::types::Planning::{Full, Guarded};

const UNIT: &str = include_str!("../../../../../tests/glia/conformance/m1/unit-main.glia");
const POLY: &str = include_str!("../../../tests/fixtures/identity.glia");
const INIT: &str = include_str!("../../../tests/fixtures/specialize/initialize.glia");
const LIMITS: Limits = Limits {
    functions: 4097,
    operations: 65536,
    locals: 8192,
    scratch_bytes: 1 << 20,
    output_bytes: STAGE_LIMIT,
};

// Keep the original plan live across all failures. Track actual requests
// (including growth) and deallocation on this thread only.
fn trial(plan: &Plan<'_>, expected: &str, allowance: u32, fail: usize) -> (Result<()>, u32, usize) {
    let mut work = allowance;
    DELTA.set(0);
    TRIAL.set(Some((0, fail)));
    let result = emit(plan, &mut work, LIMITS).map(|text| {
        assert_eq!(text, expected);
        assert_eq!(DELTA.get() as usize, text.capacity());
    });
    let count = TRIAL.take().unwrap().0;
    assert_eq!(DELTA.get(), 0);
    (result, allowance - work, count)
}

#[test]
fn every_work_cutoff_and_allocation_failure_permits_exact_retry() {
    for source in [UNIT, POLY, INIT, NESTED] {
        for planner in [Guarded, Full] {
            let mut work = u32::MAX;
            let a = analyze_with_planning(source, 3, &mut work, planner).unwrap();
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let before = work;
            let expected = emit(&p, &mut work, LIMITS).unwrap();
            let cost = before - work;
            let baseline = trial(&p, &expected, cost, 0);
            let count = baseline.2;
            assert_eq!(baseline, (Ok(()), cost, count));
            for n in 0..cost {
                let (result, spent, _) = trial(&p, &expected, n, 0);
                assert_eq!((result, spent), (Err(WorkLimit), n));
                assert_eq!(trial(&p, &expected, cost, 0), baseline);
            }
            for n in 1..=count {
                let (result, _, calls) = trial(&p, &expected, cost, n);
                assert_eq!((result, calls), (Err(Allocation), n));
                assert_eq!(trial(&p, &expected, cost, 0), baseline);
            }
            let mut exact = u32::MAX - work;
            let fresh = analyze_with_planning(source, 3, &mut exact, planner).unwrap();
            assert_eq!(
                core_wat(&fresh, &mut exact, SpecializationLimits::default(), LIMITS).unwrap(),
                expected
            );
            assert_eq!(exact, 0);
            println!(
                "{planner:?} source={} bytes={} work={cost} requests={count}",
                source.len(),
                expected.len()
            );
        }
    }
}

#[test]
fn stage_ceiling_applies_even_with_unlimited_output_allowance() {
    let mut work = u32::MAX;
    let mut e = Emitter {
        work: &mut work,
        limits: Limits {
            output_bytes: usize::MAX,
            ..LIMITS
        },
        text_machine: false,
        if_depth: 0,
        branch_bindings: Vec::new(),
        locals: Vec::new(),
        text: String::new(),
        literal_cursor: None,
    };
    let chunk = " ".repeat(8192);
    for _ in 0..STAGE_LIMIT / chunk.len() {
        e.put(&chunk).unwrap();
    }
    assert_eq!(e.put(" "), Err(OutputLimit));
    assert_eq!(e.text.len(), STAGE_LIMIT);
}

#[test]
fn cumulative_work_reports_the_exhausted_phase() {
    let mut work = u32::MAX;
    let a = analyze_with_planning(INIT, 1, &mut work, Guarded).unwrap();
    let initial = work;
    let ir = Program::build(&a, &mut work).unwrap();
    let ir_cost = initial - work;
    let plan = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
    let before_emission = initial - work;
    let expected = emit(&plan, &mut work, LIMITS).unwrap();
    let total = initial - work;
    for (mut remaining, error) in [
        (ir_cost - 1, Failure::Ir(IrFailure::WorkLimit)),
        (
            before_emission - 1,
            Failure::Specialization(SpecializationFailure::WorkLimit),
        ),
        (total - 1, Failure::Emission(WorkLimit)),
    ] {
        assert_eq!(
            core_wat(&a, &mut remaining, SpecializationLimits::default(), LIMITS),
            Err(error)
        );
        assert_eq!(remaining, 0);
        let mut exact = total;
        assert_eq!(
            core_wat(&a, &mut exact, SpecializationLimits::default(), LIMITS).unwrap(),
            expected
        );
        assert_eq!(exact, 0);
    }
}

// Production tables use raw graph slots. A source-only slice need not
// start at slot zero when the checker reserves external declarations.
fn scratch_bytes(bindings: &[Binding]) -> usize {
    let last = bindings.iter().map(|b| b.id.index).max().unwrap();
    (last as usize + 1) * size_of::<Option<Local>>()
}

fn inventory() -> [OrdinaryDeclaration; 5] {
    use crate::analysis::{OrdinaryKind::*, ProjectionField::*};
    let inventory = [
        Projection(Second),
        Projection(First),
        ByteOfI32,
        OptionFold,
        ByteToI32,
    ];
    std::array::from_fn(|i| OrdinaryDeclaration {
        kind: inventory[i],
        origin: crate::types::Origin {
            source: 89,
            span: i..i + 1,
        },
    })
}

#[test]
fn unused_prefix_costs_scratch_and_work_without_changing_code() {
    let inventory = inventory();
    for source in [
        UNIT,
        "let id x = x let alias = id let _ = alias 42 let main () = alias ()",
    ] {
        let mut baseline = None;
        for planner in [Guarded, Full] {
            // Only the 512-slot scaling control uses synthetic roots.
            for (selected, padding) in [(0, 0), (2, 0), (5, 0), (0, 512)] {
                let prefix = selected + padding;
                let padded = "let _ = () ".repeat(padding) + source;
                let mut work = u32::MAX;
                let a = analyze_with_ordinary(
                    &padded,
                    3,
                    None,
                    &inventory[..selected],
                    &mut work,
                    planner,
                    Retention::Conservative,
                )
                .unwrap();
                assert_eq!(a.ordinaries().len(), selected);
                assert_eq!(a.bindings()[padding].id.index as usize, prefix);
                let mut ir = Program::build(&a, &mut work).unwrap();
                assert_eq!(ir.definitions.len(), ir.top_level);
                ir.definitions.drain(..padding);
                ir.top_level -= padding;

                let mut work = u32::MAX;
                let plan = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
                let planned = u32::MAX - work;
                let requested = plan.usage.requested;
                let exact = Limits {
                    scratch_bytes: scratch_bytes(&a.bindings()[padding..]),
                    ..LIMITS
                };
                let before = work;
                let text = emit(&plan, &mut work, exact).unwrap();
                let emitted = before - work;

                let (code, plan_work, emit_work, scratch) = baseline
                    .get_or_insert_with(|| (text.clone(), planned, emitted, exact.scratch_bytes));
                assert_eq!(&text, code);
                // Bound the overhead without requiring future plans to pay it.
                assert!(planned <= *plan_work + prefix as u32);
                assert!(emitted <= *emit_work + prefix as u32);
                assert!(exact.scratch_bytes <= *scratch + prefix * size_of::<Option<Local>>());
                println!(
                    "{planner:?} roots={} prefix={prefix} plan_requested={requested} \
                     plan_work={planned} emit_scratch={} emit_work={emitted}",
                    ir.top_level, exact.scratch_bytes
                );
                let limits = SpecializationLimits::default();
                let plan_at = |mut budget, bytes| {
                    let result =
                        Plan::build(&ir, &mut budget, SpecializationLimits { bytes, ..limits });
                    (result, budget)
                };
                assert_eq!(
                    plan_at(planned, requested - 1).0.err(),
                    Some(SpecializationFailure::StorageLimit)
                );
                assert_eq!(
                    plan_at(planned - 1, requested).0.err(),
                    Some(SpecializationFailure::WorkLimit)
                );
                let (retry, left) = plan_at(planned, requested);
                assert_eq!(left, 0);
                let retry = retry.unwrap();
                let emit_at = |mut budget, scratch_bytes| {
                    let result = emit(
                        &retry,
                        &mut budget,
                        Limits {
                            scratch_bytes,
                            ..exact
                        },
                    );
                    (result, budget)
                };
                assert_eq!(
                    emit_at(emitted, exact.scratch_bytes - 1).0,
                    Err(ScratchLimit)
                );
                assert_eq!(emit_at(emitted - 1, exact.scratch_bytes).0, Err(WorkLimit));
                assert_eq!(emit_at(emitted, exact.scratch_bytes), (Ok(text), 0));
            }
        }
    }
}

#[test]
fn exact_limits_and_malformed_plans() {
    let mut work = 1_000_000;
    let a = analyze_with_planning(INIT, 1, &mut work, Guarded).unwrap();
    let ir = Program::build(&a, &mut work).unwrap();
    let mut p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
    let text = emit(&p, &mut work, LIMITS).unwrap();
    let exact = Limits {
        functions: 3,
        operations: p.ops.len(),
        locals: 1,
        scratch_bytes: scratch_bytes(a.bindings()),
        output_bytes: text.len(),
    };
    for (limits, error) in [
        (
            Limits {
                functions: 2,
                ..exact
            },
            FunctionLimit,
        ),
        (Limits { locals: 0, ..exact }, LocalLimit),
        (
            Limits {
                operations: exact.operations - 1,
                ..exact
            },
            OperationLimit,
        ),
        (
            Limits {
                scratch_bytes: exact.scratch_bytes - 1,
                ..exact
            },
            ScratchLimit,
        ),
        (
            Limits {
                output_bytes: exact.output_bytes - 1,
                ..exact
            },
            OutputLimit,
        ),
    ] {
        assert_eq!(emit(&p, &mut work, limits), Err(error));
        assert_eq!(emit(&p, &mut work, exact).unwrap(), text);
    }
    let invalid = |p: &Plan<'_>| {
        assert!(matches!(
            emit(p, &mut 100_000, LIMITS),
            Err(InvalidPlan { .. })
        ))
    };
    let call = p
        .ops
        .iter()
        .position(|op| matches!(op, Action::Call { .. }))
        .unwrap();
    let saved = p.ops[call];
    for wrong in [usize::MAX, p.entry] {
        if let Action::Call { target, .. } = &mut p.ops[call] {
            *target = wrong;
        }
        invalid(&p);
    }
    p.ops[call] = saved;
    let load = p
        .ops
        .iter()
        .rposition(|op| matches!(op,Action::Value(n,_) if matches!(n.op,Op::Reference(_))))
        .unwrap();
    p.ops.swap(load, call - 1);
    invalid(&p);
    p.ops.swap(load, call - 1);
    p.bodies[1].ops.end -= 1;
    invalid(&p);
    p.bodies[1].ops.end = usize::MAX;
    invalid(&p);
}

#[test]
fn lowering_classifies_rejection_before_emission() {
    for planner in [Guarded, Full] {
        let run = |s: &str| {
            let mut work = 100_000;
            let a = analyze_with_planning(s, 5, &mut work, planner)?;
            Ok::<_, Check>(core_wat(
                &a,
                &mut work,
                SpecializationLimits::default(),
                Limits {
                    output_bytes: 0,
                    ..LIMITS
                },
            ))
        };
        macro_rules! case {
            ($name:literal) => {
                run(include_str!(concat!(
                    "../../../tests/fixtures/specialize/",
                    $name,
                    ".glia"
                )))
            };
        }
        assert!(matches!(
            case!("bad-source"),
            Err(Check::NotCallable { .. })
        ));
        assert!(matches!(case!("weak-error"), Err(Check::Mismatch { .. })));
        assert!(matches!(
            case!("staged"),
            Ok(Err(Failure::Ir(IrFailure::Unsupported(_))))
        ));
        for r in [case!("capture"), case!("computed"), case!("callback")] {
            assert!(matches!(
                r,
                Ok(Err(Failure::Specialization(
                    SpecializationFailure::Unsupported(_)
                )))
            ));
        }
        assert_eq!(run(UNIT).unwrap(), Err(Failure::Emission(OutputLimit)));
        let a = crate::analysis::analyze_with_prelude_and_planning(
            "let main () = perform IO::write_i32 7",
            5,
            crate::analysis::Prelude {
                source: "operation IO::write_i32 : i32 -> unit !{output}",
                revision: 4,
            },
            &mut 100_000,
            planner,
        )
        .unwrap();
        assert!(matches!(
            core_wat(&a, &mut 100_000, SpecializationLimits::default(), LIMITS),
            Err(Failure::Ir(IrFailure::Unsupported(_)))
        ));
    }
}

#[test]
fn emission_stays_iterative_and_keeps_function_boundaries() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let mut cases = vec![
                (
                    format!("let main () = {}()", "let _ = () in ".repeat(6000)),
                    1,
                    0,
                ),
                (
                    format!("{}let main () = ()", "let _ = 42 ".repeat(6000)),
                    1,
                    0,
                ),
                (
                    format!(
                        "let id x = x let main () = {}(){}",
                        "id (".repeat(1024),
                        ")".repeat(1024)
                    ),
                    2,
                    1024,
                ),
            ];
            for depth in [0, 1, 2, 4, 8, 12, 128, 512] {
                cases.push((family::doubling(depth), depth + 2, 2 * depth + 1));
            }
            for n in [64, 256, 1024] {
                let mut src = String::new();
                for i in 0..n {
                    src.push_str(&format!("let f{i} x = x let _ = f{i} 7\n"));
                }
                src.push_str("let main () = ()");
                cases.push((src, n + 1, n));
            }
            // Each use of id visits the entire correspondence in specialization.
            for n in [16, 64, 128] {
                let src = format!(
                    "let apply f = f () let done () = () let id x = {}x {}let main () = ()",
                    "let dormant () = apply done in ".repeat(n),
                    "let _ = id 7 ".repeat(n)
                );
                cases.push((src, 2, n));
            }
            for (src, bodies, calls) in cases {
                let mut first = None;
                for planner in [Guarded, Full] {
                    let mut work = u32::MAX;
                    let analysis = analyze_with_planning(&src, 1, &mut work, planner).unwrap();
                    let ir = Program::build(&analysis, &mut work).unwrap();
                    let checked = work;
                    let plan =
                        Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
                    let before = work;
                    DELTA.set(0);
                    PEAK.set(0);
                    TRIAL.set(Some((0, 0)));
                    let text = emit(&plan, &mut work, LIMITS).unwrap();
                    TRIAL.set(None);
                    assert_eq!(DELTA.get() as usize, text.capacity());
                    assert_eq!(text.matches("(func").count(), bodies + 1);
                    assert_eq!(text.matches("    call ").count(), calls + 1);
                    println!(
                        "{planner:?} bodies={bodies} calls={calls} bytes={} capacity={} peak={} plan_work={} work={}",
                        text.len(),
                        text.capacity(),
                        PEAK.get(),
                        checked - before,
                        before - work
                    );
                    assert_eq!(first.get_or_insert_with(|| text.clone()), &text);
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

const NESTED: &str = include_str!("../../../tests/fixtures/emission/arithmetic.glia");

#[test]
fn arithmetic_depth_and_exact_limits() {
    for planner in [Full, Guarded] {
        let a = analyze_with_planning(NESTED, 1, &mut 4096, planner).unwrap();
        let ir = Program::build(&a, &mut 4096).unwrap();
        let p = Plan::build(&ir, &mut 4096, SpecializationLimits::default()).unwrap();
        let need = requirements(&p, &mut 4096).unwrap();
        assert_eq!((need.suspended, need.logical, need.machine), (2, 3, 4));
        let text = emit(&p, &mut 4096, LIMITS).unwrap();
        assert_eq!(
            text.lines().filter(|l| l.starts_with("    ")).count(),
            need.instructions
        );
        assert!(text.contains("    i32.const -1\n    i32.mul\n    i32.mul\n    i32.sub\n"));
        let exact = Limits {
            operations: p.ops.len(),
            scratch_bytes: scratch_bytes(a.bindings()) + 2 * size_of::<&Step>(),
            output_bytes: text.len(),
            ..LIMITS
        };
        let mut work = u32::MAX;
        assert_eq!(
            core_wat(&a, &mut work, SpecializationLimits::default(), exact).unwrap(),
            text
        );
        let cost = u32::MAX - work;
        for (limit, allowance, why) in [
            (
                Limits {
                    operations: exact.operations - 1,
                    ..exact
                },
                cost,
                OperationLimit,
            ),
            (
                Limits {
                    scratch_bytes: exact.scratch_bytes - 1,
                    ..exact
                },
                cost,
                ScratchLimit,
            ),
            (
                Limits {
                    output_bytes: exact.output_bytes - 1,
                    ..exact
                },
                cost,
                OutputLimit,
            ),
            (exact, cost - 1, WorkLimit),
        ] {
            assert_eq!(
                core_wat(
                    &a,
                    &mut { allowance },
                    SpecializationLimits::default(),
                    limit
                ),
                Err(Failure::Emission(why))
            );
            let mut work = cost;
            assert_eq!(
                core_wat(&a, &mut work, SpecializationLimits::default(), exact).unwrap(),
                text
            );
            assert_eq!(work, 0);
        }
    }
}

#[test]
fn arithmetic_rejects_malformed_suspensions_and_unit_operands() {
    let a = analyze_with_planning(NESTED, 1, &mut 4096, Guarded).unwrap();
    let ir = Program::build(&a, &mut 4096).unwrap();
    let mut p = Plan::build(&ir, &mut 4096, SpecializationLimits::default()).unwrap();
    let first = p
        .ops
        .iter()
        .position(|op| matches!(op, Action::BeginRhs(_)))
        .unwrap();
    let last = p
        .ops
        .iter()
        .rposition(|op| matches!(op, Action::Arithmetic(_)))
        .unwrap();
    let unit = *p
        .ops
        .iter()
        .find(|op| matches!(op, Action::Value(_, ValueKind::Scalar(Unit))))
        .unwrap();
    let Action::BeginRhs(outer) = p.ops[first] else {
        panic!()
    };
    let Action::Arithmetic(neg) = p.ops[last - 2] else {
        panic!()
    };
    let original = p.ops.clone();
    for (index, bad, action) in [
        (first, Action::BeginRhs(neg), first),
        (last - 1, Action::Arithmetic(outer), last - 1),
        (last - 3, unit, last - 3),
        (first - 2, unit, first - 1),
        (first, Action::Arithmetic(outer), first),
        (last - 2, Action::Arithmetic(outer), last),
    ] {
        p.ops[index] = bad;
        assert_eq!(
            emit(&p, &mut 4096, LIMITS),
            Err(InvalidPlan { action }),
            "index {index}"
        );
        p.ops[index] = original[index];
    }
    // Replace the last RHS and its marker call with a logical unit and
    // the unit-consuming tick call. Negation must not pop a suspended i32.
    p.ops[last - 4] = unit;
    p.ops[last - 3] = original.iter().copied().find(|action|
        matches!(action,Action::Call {target,..} if p.bodies[*target].key.result == Unit)
    ).unwrap();
    assert_eq!(
        emit(&p, &mut 4096, LIMITS),
        Err(InvalidPlan { action: last - 2 })
    );
    p.ops.clone_from(&original);
    // Move the entire tail into another activation. Even with the correct
    // logical return value, a body cannot return with a saved operand.
    let boundary = p
        .ops
        .iter()
        .position(|a| matches!(a, Action::Value(_, ValueKind::Scalar(Unit))))
        .unwrap()
        + 1;
    p.bodies[0].ops.end = boundary;
    p.bodies[1].ops.start = boundary;
    assert_eq!(
        emit(&p, &mut 4096, LIMITS),
        Err(InvalidPlan { action: boundary })
    );
}

#[test]
fn arithmetic_operators_do_not_admit_products() {
    for planner in [Full, Guarded] {
        for (src, rejected) in [
            (
                "let p = (1 + 2 + 3, ()) let main () = ()",
                "(1 + 2 + 3, ())",
            ),
            (
                "let p = ((), 2147483647 + 1) let main () = ()",
                "((), 2147483647 + 1)",
            ),
            (
                "let mark x = x let p = (- -mark 7, ()) let main () = ()",
                "(- -mark 7, ())",
            ),
            (
                "let mark x = x let p = (mark 1 - mark 2 * mark 3 - mark 4, ()) let main () = ()",
                "(mark 1 - mark 2 * mark 3 - mark 4, ())",
            ),
            (
                "let p = ((1 + 2, ()), 3 * 4) let main () = ()",
                "(1 + 2, ())",
            ),
            (
                "let inc x = x + 1 let p = (inc, ()) let main () = ()",
                "(inc, ())",
            ),
            (
                "let neg x = -x let alias = neg let p = (3 - 1, alias) let main () = ()",
                "(3 - 1, alias)",
            ),
            (
                "let inc x = x + 1 let n () = 1 - 4 let p = (inc, n) let main () = ()",
                "(inc, n)",
            ),
            (
                "let p = ((func x -> x + 1), ()) let main () = ()",
                "func x -> x + 1",
            ),
            ("let main () = let _ = ((), 4 - 1) in ()", "((), 4 - 1)"),
            ("let unused x = ((), x * 2) let main () = ()", "((), x * 2)"),
        ] {
            let a = analyze_with_planning(src, 19, &mut 4096, planner).unwrap();
            let Err(Failure::Ir(IrFailure::Unsupported(site))) =
                core_wat(&a, &mut 4096, SpecializationLimits::default(), LIMITS)
            else {
                panic!("expected unsupported product in {src}")
            };
            assert_eq!(site.source, 19);
            assert_eq!(&src[site.span], rejected);
        }
    }
}

#[test]
fn arithmetic_emission_scales_with_actions_and_rhs_depth() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(measure_arithmetic)
        .unwrap()
        .join()
        .unwrap();
}

fn measure_arithmetic() {
    let expr = |x: String| format!("let main () = let _ = {x} in ()");
    for (name, src, saved, machine) in [
        ("nested", NESTED.to_owned(), 2, 4),
        ("sum64", expr("0".to_owned() + &" + 1".repeat(64)), 1, 2),
        ("sum512", expr("0".to_owned() + &" + 1".repeat(512)), 1, 2),
        ("sum4096", expr("0".to_owned() + &" + 1".repeat(4096)), 1, 2),
        ("neg4096", expr("-".repeat(4096) + "(1)"), 0, 2),
        (
            "nested2048",
            expr("1 + (".repeat(2048) + "1" + &")".repeat(2048)),
            2048,
            2049,
        ),
    ] {
        let mut expected = None;
        for planner in [Full, Guarded] {
            let mut work = u32::MAX;
            let a = analyze_with_planning(&src, 1, &mut work, planner).unwrap();
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let need = requirements(&p, &mut 100_000).unwrap();
            assert_eq!((need.suspended, need.machine), (saved, machine));
            let scratch = scratch_bytes(a.bindings()) + saved * size_of::<&Step>();
            let exact = Limits {
                scratch_bytes: scratch,
                ..LIMITS
            };
            let before = work;
            DELTA.set(0);
            PEAK.set(0);
            TRIAL.set(Some((0, 0)));
            let text = emit(&p, &mut work, exact).unwrap();
            let peak = PEAK.get();
            let requests = TRIAL.take().unwrap().0;
            assert_eq!(DELTA.get() as usize, text.capacity());
            assert_eq!(
                text.lines().filter(|l| l.starts_with("    ")).count(),
                need.instructions
            );
            assert_eq!(expected.get_or_insert_with(|| text.clone()), &text);
            assert_eq!(
                emit(
                    &p,
                    &mut { before },
                    Limits {
                        scratch_bytes: scratch - 1,
                        ..exact
                    }
                ),
                Err(ScratchLimit)
            );
            println!("{name} {planner:?} ops={} {need:?} scratch={scratch} wat={} work={} peak={peak} requests={requests}",p.ops.len(),text.len(),before-work);
        }
    }
}

#[test]
fn logical_pair_plans_cannot_reach_scalar_output() {
    let source = "let main () = let p = ((), 1) in let q = p in let _ = q in ()";
    let declarations = inventory();
    let mut baseline = None;
    for planner in [Full, Guarded] {
        for prefix in [0, 2, 5] {
            let a = analyze_with_ordinary(
                source,
                1,
                None,
                &declarations[..prefix],
                &mut 4096,
                planner,
                Retention::Conservative,
            )
            .unwrap();
            let ir = Program::build(&a, &mut 4096).unwrap();
            let mut work = 4096;
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            // The dense table alone pays one extra work unit per unused declaration.
            let counts = (
                p.ops.len(),
                p.usage.peak_pending,
                4096 - work - prefix as u32,
            );
            assert_eq!(*baseline.get_or_insert(counts), counts);
            let action = p
                .ops
                .iter()
                .position(|op| matches!(op, Action::SaveLeft(_)))
                .unwrap();
            assert_eq!(emit(&p, &mut 4096, LIMITS), Err(InvalidPlan { action }));
            assert!(matches!(
                core_wat(&a, &mut 4096, SpecializationLimits::default(), LIMITS),
                Err(Failure::Ir(IrFailure::Unsupported(_)))
            ));
        }
    }
}

mod branching;
mod pipe;
mod short_circuit;
mod write;
