use super::*;
use crate::analysis::{analyze_with_ordinary, Retention};
use crate::ir::sites;
use crate::types::Planning;

const OUTGOING: &str = include_str!("../../../../tests/fixtures/emission/outgoing-links.glia");
const EFFECTS: &str = include_str!("../../../../tests/fixtures/emission/branch-effects.glia");
const UNSELECTED: &str = include_str!("../../../../tests/fixtures/emission/unselected-effect.glia");
const COMPARISONS: &str =
    include_str!("../../../../tests/fixtures/emission/branching-comparisons.glia");
const LOCALS: &str = include_str!("../../../../tests/fixtures/emission/branch-locals.glia");
const INITIALIZERS: &str =
    include_str!("../../../../tests/fixtures/emission/branch-initializers.glia");
const LINKS: &str = include_str!("../../../../tests/fixtures/links.glia");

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
fn branch_emission_is_atomic_and_retryable() {
    for (source, comparison, compares) in [
        (OUTGOING, true, true),
        (EFFECTS, true, true),
        (UNSELECTED, false, false),
        (COMPARISONS, true, true),
        (LOCALS, false, false),
        (INITIALIZERS, true, true),
    ] {
        for planner in [Full, Guarded] {
            let mut work = u32::MAX;
            let a = check(source, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            assert!(p.branching);
            let need = requirements(&p, &mut 65536).unwrap();
            assert!(need.write && need.entry_io && !need.read);
            assert_eq!(need.equal, comparison);
            assert_eq!(need.compares > 0, compares);
            assert!(need.ifs > 0);
            if source == LOCALS {
                assert!(need.branch_bindings > 0);
            }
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
                "branch {planner:?} src={} bodies={} ops={} emit={cost} wat={} {need:?} {exact:?}",
                source.len(),
                p.bodies.len(),
                p.ops.len(),
                text.len()
            );
        }
    }
}

#[test]
fn pure_comparisons_need_no_io_authority_and_define_memory_only_for_strings() {
    for (source, memory, equal) in [
        (r#"let main () = let _ = 1 < 2 in ()"#, false, false),
        (r#"let main () = let _ = "a" == "a" in ()"#, true, true),
        (r#"let main () = let _ = "" == "" in ()"#, true, true),
    ] {
        for planner in [Full, Guarded] {
            let mut work = 4096;
            let a = check(source, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let need = requirements(&p, &mut 4096).unwrap();
            assert!(!need.write && !need.read && need.equal == equal);
            let text = emit(&p, &mut work, LIMITS).unwrap();
            assert!(!text.contains("import"));
            assert_eq!(text.contains("(memory "), memory);
            assert_eq!(text.contains("(func $bytes_equal"), equal);
            assert_eq!(
                text.lines().filter(|l| l.starts_with("    ")).count(),
                need.instructions
            );
        }
    }
}

#[test]
fn branch_actions_require_exact_markers_and_order() {
    let a = check(EFFECTS, Guarded, &mut 10000);
    let ir = Program::build(&a, &mut 10000).unwrap();
    let mut p = Plan::build(&ir, &mut 10000, SpecializationLimits::default()).unwrap();
    let expected = emit(&p, &mut 10000, LIMITS).unwrap();
    let mut checked = 0;
    for i in 0..p.ops.len() {
        let original = p.ops[i];
        let corrupt = match original {
            Action::Compare(node, kind) => match p.ops.iter().copied().find_map(|op| match op {
                Action::CompareLeft(other, k) if k == kind && !std::ptr::eq(other, node) => {
                    Some(Action::Compare(other, k))
                }
                _ => None,
            }) {
                Some(action) => action,
                None => continue,
            },
            Action::If(IfAction::Else(node, kind)) => {
                let alternative = p.ops.iter().copied().find_map(|op| match op {
                    Action::If(IfAction::Begin(other, k))
                        if k == kind && !std::ptr::eq(other, node) =>
                    {
                        Some(Action::If(IfAction::Else(other, k)))
                    }
                    _ => None,
                });
                match alternative {
                    Some(action) => action,
                    None => continue,
                }
            }
            Action::If(IfAction::Begin(node, kind)) => {
                let alternative = p.ops.iter().copied().find_map(|op| match op {
                    Action::If(IfAction::Else(other, k))
                        if k == kind && !std::ptr::eq(other, node) =>
                    {
                        Some(Action::If(IfAction::Begin(other, k)))
                    }
                    _ => None,
                });
                match alternative {
                    Some(action) => action,
                    None => continue,
                }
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
        if checked == 8 {
            break;
        }
    }
    assert!(checked >= 3);
    assert_eq!(emit(&p, &mut 10000, LIMITS), Ok(expected));
}

#[test]
fn crawler_probe_with_products_uses_managed_lowering() {
    for planner in [Full, Guarded] {
        let mut work = 100_000;
        let a = check(LINKS, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        assert!(ir.first_pair.is_some());
        let wat = core_wat(&a, &mut work, SpecializationLimits::default(), LIMITS).unwrap();
        assert!(wat.contains("struct.new"));
        assert!(wat.contains("$bytes_equal"));
    }
}
