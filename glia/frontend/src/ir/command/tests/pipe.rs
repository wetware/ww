use super::*;
use crate::analysis::{analyze_with_ordinary, Retention};
use crate::ir::sites;
use crate::types::Planning;

const SCALAR: &str = include_str!("../../../../tests/fixtures/emission/pipe-scalar.glia");
const EFFECTS: &str = include_str!("../../../../tests/fixtures/emission/pipe-effects.glia");
const CALLBACK: &str = include_str!("../../../../tests/fixtures/emission/pipe-callback.glia");

fn check<'a>(src: &'a str, planner: Planning, work: &mut u32) -> Analysis<'a> {
    analyze_with_ordinary(
        src,
        1,
        Some(sites::OPERATIONS),
        &sites::declarations(),
        work,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn max_locals(text: &str) -> usize {
    text.lines()
        .filter(|line| line.starts_with("  (func"))
        .map(|header| {
            let params = if header.contains("(param i32 i32)") {
                2
            } else if header.contains("(param i32)") {
                1
            } else {
                0
            };
            params + header.matches("(local i32)").count()
        })
        .max()
        .unwrap()
}

#[test]
fn pipe_emission_is_atomic_and_retryable() {
    for (source, callbacks) in [(SCALAR, false), (EFFECTS, true), (CALLBACK, true)] {
        for planner in [Full, Guarded] {
            let mut work = u32::MAX;
            let a = check(source, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            assert!(p.pipeline);
            let need = requirements(&p, &mut 65536).unwrap();
            assert!(need.write && need.entry_io && !need.read);
            assert!(need.pipes > 0);
            assert_eq!(need.callbacks > 0, callbacks);
            let before = work;
            let text = emit(&p, &mut work, LIMITS).unwrap();
            let cost = before - work;
            assert_eq!(
                text.lines().filter(|l| l.starts_with("    ")).count(),
                need.instructions,
                "{need:?}"
            );
            let exact = Limits {
                functions: p.bodies.len() + 1 + need.first_body(),
                locals: max_locals(&text),
                operations: p.ops.len(),
                scratch_bytes: scratch_bytes(a.bindings())
                    + need.folds * size_of::<Fold>()
                    + need.suspended * size_of::<&Step>()
                    + need.compares * size_of::<CompareFrame<'_>>()
                    + need.ifs * size_of::<IfRegion<'_>>()
                    + need.pipes * size_of::<PipeFrame<'_>>()
                    + need.callbacks * size_of::<PipeCallbackFrame<'_>>()
                    + need.branch_bindings * size_of::<BindingId>(),
                output_bytes: text.len(),
            };
            assert_eq!(emit(&p, &mut { cost }, exact).unwrap(), text);
            for (limits, failure) in [
                (
                    Limits {
                        functions: exact.functions - 1,
                        ..exact
                    },
                    FunctionLimit,
                ),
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
                assert_eq!(emit(&p, &mut { cost }, limits), Err(failure));
            }
            if exact.locals > 0 {
                assert_eq!(
                    emit(
                        &p,
                        &mut { cost },
                        Limits {
                            locals: exact.locals - 1,
                            ..exact
                        }
                    ),
                    Err(LocalLimit)
                );
            }
            let baseline = trial(&p, &text, cost, 0);
            assert_eq!(baseline.0, Ok(()));
            assert_eq!(trial(&p, &text, cost - 1, 0).0, Err(WorkLimit));
            for fail in 1..=baseline.2 {
                assert_eq!(trial(&p, &text, cost, fail).0, Err(Allocation));
                assert_eq!(trial(&p, &text, cost, 0), baseline);
            }
            eprintln!(
                "pipe {planner:?} src={} bodies={} ops={} emit={cost} wat={} {need:?} {exact:?}",
                source.len(),
                p.bodies.len(),
                p.ops.len(),
                text.len()
            );
        }
    }
}

#[test]
fn pure_pipes_remain_import_free_and_memory_free() {
    for source in [
        r#"let inc x = x + 1 let main () = let _ = 2 | inc | inc in ()"#,
        r#"let main () = let _ = "x" | (func s -> s) in ()"#,
    ] {
        for planner in [Full, Guarded] {
            let mut work = 4096;
            let a = check(source, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let need = requirements(&p, &mut 4096).unwrap();
            assert!(!need.write && !need.read && !need.equal && !need.entry_io);
            let text = emit(&p, &mut work, LIMITS).unwrap();
            assert!(!text.contains("import"));
            assert!(!text.contains("(memory "));
            assert_eq!(
                text.lines().filter(|l| l.starts_with("    ")).count(),
                need.instructions
            );
        }
    }
}

#[test]
fn pipe_actions_require_exact_stages_and_callbacks() {
    let a = check(EFFECTS, Guarded, &mut 10000);
    let ir = Program::build(&a, &mut 10000).unwrap();
    let mut p = Plan::build(&ir, &mut 10000, SpecializationLimits::default()).unwrap();
    let expected = emit(&p, &mut 10000, LIMITS).unwrap();
    let mut checked = 0;
    let suspend_first = p
        .ops
        .iter()
        .position(|op| matches!(op, Action::PipeSuspend { .. }))
        .unwrap();
    let suspend = p.ops[suspend_first];
    let Action::PipeSuspend { stage, input } = suspend else {
        unreachable!()
    };
    let wrong_input = if input == ValueKind::Scalar(Scalar::I32) {
        ValueKind::Scalar(Scalar::Bool)
    } else {
        ValueKind::Scalar(Scalar::I32)
    };
    p.ops[suspend_first] = Action::PipeSuspend {
        stage,
        input: wrong_input,
    };
    assert!(matches!(
        emit(&p, &mut 10000, LIMITS),
        Err(InvalidPlan { .. })
    ));
    p.ops[suspend_first] = suspend;
    checked += 1;
    let stages: Vec<&PipeStage<'_>> = p
        .ops
        .iter()
        .filter_map(|op| match op {
            Action::PipeCall { stage, .. } => Some(*stage),
            _ => None,
        })
        .collect();
    assert_eq!(stages.len(), 2);
    for i in 0..p.ops.len() {
        let original = p.ops[i];
        let Action::PipeCall {
            stage,
            instance,
            target,
            input,
            result,
        } = original
        else {
            continue;
        };
        let other = if std::ptr::eq(stage, stages[0]) {
            stages[1]
        } else {
            stages[0]
        };
        p.ops[i] = Action::PipeCall {
            stage: other,
            instance,
            target,
            input,
            result,
        };
        assert!(matches!(
            emit(&p, &mut 10000, LIMITS),
            Err(InvalidPlan { .. })
        ));
        p.ops[i] = original;
        checked += 1;
        if checked >= 3 {
            break;
        }
    }
    assert!(checked >= 2);
    assert_eq!(emit(&p, &mut 10000, LIMITS), Ok(expected));
}
