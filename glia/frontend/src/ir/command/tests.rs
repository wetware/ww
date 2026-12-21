use super::*;
use crate::analysis::{analyze_with_planning, Binding, Failure as Check};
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
    for source in [UNIT, POLY, INIT] {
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
        locals: Vec::new(),
        text: String::new(),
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

#[test]
fn unused_prefix_costs_scratch_and_work_without_changing_code() {
    use crate::analysis::{
        analyze_with_ordinary, OrdinaryDeclaration, OrdinaryKind::*, ProjectionField::*, Retention,
    };
    let inventory = [
        Projection(Second),
        Projection(First),
        ByteOfI32,
        OptionFold,
        ByteToI32,
    ];
    let inventory = std::array::from_fn::<_, 5, _>(|i| OrdinaryDeclaration {
        kind: inventory[i],
        origin: crate::types::Origin {
            source: 89,
            span: i..i + 1,
        },
    });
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
        assert!(matches!(case!("bad-source"), Err(Check::NotCallable(_))));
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

#[test]
fn arithmetic_stops_before_emission_even_in_dormant_bodies() {
    for planner in [Full, Guarded] {
        for (src, rejected) in [
            ("let main () = let _ = 1 + 1 in ()", "1 + 1"),
            ("let neg x = -x let main () = ()", "-x"),
            ("let main () = let _ = 1 + 2 - 3 in ()", "1 + 2 - 3"),
        ] {
            let a = analyze_with_planning(src, 19, &mut 4096, planner).unwrap();
            let Err(Failure::Ir(IrFailure::Unsupported(site))) =
                core_wat(&a, &mut 4096, SpecializationLimits::default(), LIMITS)
            else {
                panic!("expected arithmetic rejection")
            };
            assert_eq!(site.source, 19);
            assert_eq!(&src[site.span], rejected);
        }
    }
}
