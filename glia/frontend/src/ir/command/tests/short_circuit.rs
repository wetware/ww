use super::*;
use crate::analysis::{analyze_with_ordinary, Retention};
use crate::ir::sites;
use crate::types::Planning;

const EFFECTS: &str = r#"let main () =
  let _ = (let _ = perform IO::write_string "L" in true)
      || (let saved = let _ = perform IO::write_string "R" in false in saved) in
  let _ = false && (let saved = true in saved) in
  ()"#;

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
fn short_circuit_emission_is_atomic_and_retryable() {
    for planner in [Full, Guarded] {
        let mut work = u32::MAX;
        let a = check(EFFECTS, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
        assert!(p.branching);
        let need = requirements(&p, &mut 65536).unwrap();
        assert!(need.write && need.entry_io && !need.read);
        assert!(need.short_circuits > 0);
        assert!(need.branch_bindings > 0);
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
                + need.short_circuits * size_of::<ShortCircuitRegion<'_>>()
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
            "short-circuit {planner:?} src={} bodies={} ops={} emit={cost} wat={} {need:?} {exact:?}",
            EFFECTS.len(),
            p.bodies.len(),
            p.ops.len(),
            text.len()
        );
    }
}

#[test]
fn pure_short_circuits_need_no_io_authority_or_memory() {
    for (source, nested) in [
        ("let main () = let _ = true && false in ()", false),
        ("let main () = let _ = false || (true && false) in ()", true),
        ("let main () = let _ = (true || false) && true in ()", false),
    ] {
        for planner in [Full, Guarded] {
            let mut work = 4096;
            let a = check(source, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let need = requirements(&p, &mut 4096).unwrap();
            assert!(!need.write && !need.read && !need.entry_io);
            assert!(need.short_circuits > 0);
            if nested {
                assert!(need.short_circuits >= 2);
            }
            let text = emit(&p, &mut work, LIMITS).unwrap();
            assert!(!text.contains("import"));
            assert!(!text.contains("(memory "));
            assert!(text.contains("    if (result i32)\n"));
            assert!(text.contains("    else\n"));
            assert!(text.contains("    end\n"));
            assert_eq!(
                text.lines().filter(|l| l.starts_with("    ")).count(),
                need.instructions
            );
        }
    }
}

#[test]
fn short_circuit_actions_require_exact_identity_and_phase() {
    let a = check(EFFECTS, Guarded, &mut 10000);
    let ir = Program::build(&a, &mut 10000).unwrap();
    let mut p = Plan::build(&ir, &mut 10000, SpecializationLimits::default()).unwrap();
    let expected = emit(&p, &mut 10000, LIMITS).unwrap();
    let mut checked = 0;
    let begins: Vec<_> = p
        .ops
        .iter()
        .filter_map(|op| match op {
            Action::ShortCircuit(ShortCircuitAction::Begin(node)) => Some(*node),
            _ => None,
        })
        .collect();
    assert!(begins.len() >= 2);
    for i in 0..p.ops.len() {
        let original = p.ops[i];
        let corrupt = match original {
            Action::ShortCircuit(ShortCircuitAction::Value(node, value)) => {
                Action::ShortCircuit(ShortCircuitAction::Value(node, !value))
            }
            Action::ShortCircuit(ShortCircuitAction::Begin(node)) => {
                let Some(other) = begins.iter().copied().find(|n| !std::ptr::eq(*n, node)) else {
                    continue;
                };
                Action::ShortCircuit(ShortCircuitAction::Begin(other))
            }
            Action::ShortCircuit(ShortCircuitAction::Else(node)) => {
                Action::ShortCircuit(ShortCircuitAction::Begin(node))
            }
            Action::ShortCircuit(ShortCircuitAction::End(node)) => {
                Action::ShortCircuit(ShortCircuitAction::Else(node))
            }
            _ => continue,
        };
        p.ops[i] = corrupt;
        assert!(matches!(
            emit(&p, &mut 10000, LIMITS),
            Err(InvalidPlan { .. })
        ));
        p.ops[i] = original;
        checked += 1;
    }
    assert!(checked >= 3);
    assert_eq!(emit(&p, &mut 10000, LIMITS), Ok(expected));
}
