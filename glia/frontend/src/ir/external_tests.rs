//! Exercise reference and alias inputs independently of reachability.
use super::*;
use crate::faults::{DELTA, TRIAL};
use crate::ir::{Failure as IrFailure, Program};
use crate::types::Initializer;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

// Commit a genuine declaration and occurrence, but no source binding. Reuse
// the checked type so that neither spelling nor type can identify the target.
fn external(a: &mut Analysis<'_>, planner: Planning) -> (usize, crate::types::Instance) {
    let expr = a
        .file
        .expressions()
        .find(|e| matches!(e.kind(), Expression::Name(_)))
        .unwrap();
    let index = expr.index();
    let judgment = a.fact(expr).unwrap().judgment;
    let site = Origin {
        source: a.revision,
        span: expr.span(),
    };
    let mut work = 4096;
    let mut tx = a.graph.begin_with_planning(&mut work, planner).unwrap();
    let mark = tx.declaration().unwrap();
    let id = tx
        .freeze(
            mark,
            Initializer::Other,
            judgment,
            Origin {
                source: 89,
                span: 4..9,
            },
        )
        .unwrap();
    let instance = tx.instantiate(id, site).unwrap();
    tx.commit().unwrap();
    assert!(a.binding(id).is_none());
    assert_eq!(a.graph.initializer(id).unwrap().1.source, 89);
    (index, instance)
}

#[test]
fn graph_only_references_stop_in_ir_even_in_dormant_bodies() {
    for planner in PLANNERS {
        for source in [
            "let first = () let main () = first",
            "let first () = () let main () = first ()",
            "let first = () let _ = first let main () = ()",
            "let first = () let unused () = (first) let main () = ()",
        ] {
            let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let (index, instance) = external(&mut a, planner);
            let fact = a.tables.facts[index].as_mut().unwrap();
            assert_eq!(fact.judgment.ty, instance.ty);
            fact.reference = Some(instance.id);
            let id = instance.binding;
            let origin = a.graph.initializer(id).unwrap().1;
            let inconsistent = Some(IrFailure::InconsistentAnalysis(instance.origin.clone()));
            assert_eq!(Program::build(&a, &mut 4096).err(), inconsistent);
            for (candidate, at) in [
                (a.entry(), origin.clone()),
                (
                    id,
                    Origin {
                        source: origin.source + 1,
                        ..origin.clone()
                    },
                ),
                (
                    id,
                    Origin {
                        span: 5..9,
                        ..origin.clone()
                    },
                ),
            ] {
                assert_eq!(
                    Program::build_with_external(&a, &mut 4096, (candidate, &at)).err(),
                    inconsistent
                );
            }
            assert_eq!(
                Program::build_with_external(&a, &mut 4096, (id, origin)).err(),
                Some(IrFailure::Unsupported(instance.origin))
            );
        }
    }
}

#[test]
fn a_source_binding_with_the_wrong_origin_is_inconsistent() {
    for planner in PLANNERS {
        let source = "let first = () let main () = first";
        let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
        let id = a.bindings()[0].id;
        let origin = a.graph.initializer(id).unwrap().1;
        a.tables.bindings[0].span = 0..1;
        let start = source.rfind("first").unwrap();
        assert_eq!(
            Program::build_with_external(&a, &mut 4096, (id, origin)).err(),
            Some(IrFailure::InconsistentAnalysis(Origin {
                source: 19,
                span: start..source.len(),
            }))
        );
    }
}

#[test]
fn alias_targets_are_checked_independently_of_rhs_and_reachability() {
    for planner in PLANNERS {
        for (source, rhs) in [
            (
                "let first () = () let unused = (first) let main () = ()",
                "(first)",
            ),
            (
                "let first = () let a = first let b = a let main () = b",
                "first",
            ),
            (
                "let first = () let main () = let unused = first in ()",
                "first",
            ),
        ] {
            let mut a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let foreign = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
            let target = a.bindings()[0].id;
            let stale = foreign.bindings()[0].id;
            assert_eq!(stale.index, target.index);
            assert_ne!(stale, target);
            let (_, instance) = external(&mut a, planner);
            let start = source.rfind(rhs).unwrap();
            let site = Origin {
                source: a.revision,
                span: start..start + rhs.len(),
            };
            // Keep the RHS occurrence source-local to isolate the alias edge.
            let alias = a
                .tables
                .bindings
                .iter()
                .position(|b| b.kind == BindingKind::Alias(target))
                .unwrap();
            a.tables.bindings[alias].kind = BindingKind::Alias(stale);
            assert_eq!(
                Program::build(&a, &mut 4096).err(),
                Some(IrFailure::InconsistentAnalysis(site.clone()))
            );
            a.tables.bindings[alias].kind = BindingKind::Alias(instance.binding);
            assert_eq!(
                Program::build(&a, &mut 4096).err(),
                Some(IrFailure::InconsistentAnalysis(site.clone()))
            );
            let origin = a.graph.initializer(instance.binding).unwrap().1;
            let cost = (a.bindings().len() + 2 * a.file.expression_count()) as u32;
            for (mut work, fail, expected) in [
                (cost - 1, 0, IrFailure::WorkLimit),
                (cost, 1, IrFailure::Allocation),
                (cost, 2, IrFailure::Allocation),
                (cost, 0, IrFailure::Unsupported(site)),
            ] {
                DELTA.set(0);
                TRIAL.set(Some((0, fail)));
                let result =
                    Program::build_with_external(&a, &mut work, (instance.binding, origin)).err();
                TRIAL.set(None);
                assert_eq!(result, Some(expected));
                assert_eq!(DELTA.get(), 0);
                assert_eq!(work, 0);
            }
            a.tables.bindings[alias].kind = BindingKind::Alias(target);
            assert!(Program::build(&a, &mut 4096).is_ok());
        }
    }
}

fn with_projections(source: &str, planner: Planning) -> Analysis<'_> {
    analyze_with_projections(
        source,
        19,
        None,
        &projection_tests::declarations(),
        &mut 4096,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn with_ordinary(source: &str, planner: Planning) -> Analysis<'_> {
    let (items, n) = ordinary_tests::checks::inventory("All");
    analyze_with_ordinary(
        source,
        19,
        None,
        &items[..n],
        &mut 4096,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

#[test]
fn registered_declarations_stop_at_the_reference_or_direct_alias_edge() {
    for planner in PLANNERS {
        for (source, rejected) in [
            (
                "let main () = let _ = Pair::first (1, ()) in ()",
                "Pair::first",
            ),
            (
                "let unused x = Pair::second x let main () = ()",
                "Pair::second",
            ),
            (
                "let main () = let unused = Pair::second in ()",
                "Pair::second",
            ),
            // The whole grouped RHS establishes that the alias edge itself
            // was checked before the inner name, even without an invocation.
            (
                "let pick = (Pair::first) let unused = pick let main () = ()",
                "(Pair::first)",
            ),
            (
                "let unused n = Byte::of_i32 n let main () = ()",
                "Byte::of_i32",
            ),
            (
                "let unused b = Byte::to_i32 b let main () = ()",
                "Byte::to_i32",
            ),
            ("let main () = let _ = Option::fold 0 in ()", "Option::fold"),
            (
                "let from = (Byte::of_i32) let unused = from let main () = ()",
                "(Byte::of_i32)",
            ),
            (
                "let main () = let unused = (Byte::to_i32) in ()",
                "Byte::to_i32",
            ),
            (
                "let f = (Option::fold) let g = f let main () = ()",
                "(Option::fold)",
            ),
        ] {
            // Exercise the original entry point as well as the mixed registry.
            if rejected.contains("Pair::") {
                assert_stop(&with_projections(source, planner), rejected);
            }
            assert_stop(&with_ordinary(source, planner), rejected);
        }
    }
}

fn assert_stop(a: &Analysis<'_>, rejected: &str) {
    let source = a.source();
    let start = source.find(rejected).unwrap();
    let site = Origin {
        source: a.revision(),
        span: start..start + rejected.len(),
    };
    let cost = (a.bindings().len() + 2 * a.file.expression_count()) as u32;
    for (mut work, fail, expected) in [
        (cost - 1, 0, IrFailure::WorkLimit),
        (cost, 1, IrFailure::Allocation),
        (cost, 2, IrFailure::Allocation),
        (cost, 0, IrFailure::Unsupported(site)),
    ] {
        DELTA.set(0);
        TRIAL.set(Some((0, fail)));
        let result = Program::build(a, &mut work).err();
        TRIAL.set(None);
        assert_eq!(result, Some(expected), "{source}");
        assert_eq!(DELTA.get(), 0);
        assert_eq!(work, 0);
    }
}

#[test]
fn a_missing_source_fact_is_not_an_ordinary_declaration() {
    for planner in PLANNERS {
        for (src, rhs) in [
            ("let first = () let main () = first", "first"),
            (
                "let first = () let unused = (first) let main () = ()",
                "(first)",
            ),
        ] {
            for analyze in [with_projections, with_ordinary] {
                let mut a = analyze(src, planner);
                let foreign = analyze(src, planner);
                let id = a.bindings()[0].id;
                assert!(Program::build(&a, &mut 4096).is_ok());
                // Lose only exact membership. Keep the source slice length,
                // ordinary inventory, graph and reference or alias unchanged.
                a.tables.bindings[0].id = foreign.bindings()[0].id;
                assert!(a.graph().initializer(id).is_ok());
                assert!(a.binding(id).is_none());
                assert!(a.ordinary(id).is_none());
                let start = src.rfind(rhs).unwrap();
                assert_eq!(
                    Program::build(&a, &mut 4096).err(),
                    Some(IrFailure::InconsistentAnalysis(Origin {
                        source: a.revision(),
                        span: start..start + rhs.len(),
                    }))
                );
            }
        }
    }
}

#[test]
fn registered_alias_requires_the_exact_id_and_origin() {
    let src = "let unused = (Byte::of_i32) let main () = ()";
    for planner in PLANNERS {
        let mut a = with_ordinary(src, planner);
        let other = with_ordinary(src, planner);
        let BindingKind::Alias(id) = a.bindings()[0].kind else {
            panic!()
        };
        let BindingKind::Alias(stale) = other.bindings()[0].kind else {
            panic!()
        };
        assert_eq!(id.index, stale.index);
        assert_ne!(id, stale);
        let site = Origin {
            source: 19,
            span: 13..27,
        };
        assert_eq!(&src[site.span.clone()], "(Byte::of_i32)");
        let origin = a.ordinary(id).unwrap().origin.clone();
        let mismatched = Origin {
            source: origin.source + 1,
            ..origin.clone()
        };
        for candidate in [(stale, &origin), (id, &mismatched)] {
            assert_eq!(
                Program::build_with_external(&a, &mut 4096, candidate).err(),
                Some(IrFailure::InconsistentAnalysis(site.clone()))
            );
        }
        a.tables.bindings[0].kind = BindingKind::Alias(stale);
        assert_eq!(
            Program::build(&a, &mut 4096).err(),
            Some(IrFailure::InconsistentAnalysis(site.clone()))
        );
        a.tables.bindings[0].kind = BindingKind::Alias(id);
        assert_eq!(
            Program::build(&a, &mut 4096).err(),
            Some(IrFailure::Unsupported(site))
        );
    }
}

#[test]
fn stale_byte_operations_and_exchanged_equal_row_stages_are_inconsistent() {
    // Use the independent M1 fixture and the image's fold site. No conversion
    // declaration is required. Fold is the first external in this inventory.
    let echo = ordinary_tests::cases::matrix()
        .find(|c| c.id == "E13")
        .unwrap();
    let check = |planner| {
        analyze_with_ordinary(
            echo.source,
            1,
            Some(Prelude {
                source: echo.prelude,
                revision: 2,
            }),
            &[OrdinaryDeclaration {
                kind: OrdinaryKind::OptionFold,
                origin: Origin {
                    source: 3,
                    span: 26..38,
                },
            }],
            &mut 4096,
            planner,
            Retention::Conservative,
        )
        .unwrap()
    };
    for planner in PLANNERS {
        let mut a = check(planner);
        let other = check(planner);
        assert!(Program::build(&a, &mut 4096).is_ok());
        let stale = other.tables.operations.as_ref().unwrap().uses[0].declaration;
        assert!(a.operation(stale).is_none());
        let valid = a.tables.operations.as_ref().unwrap().uses[0].declaration;
        let wrong = a.tables.operations.as_ref().unwrap().uses[1].declaration;
        for id in [stale, wrong] {
            a.tables.operations.as_mut().unwrap().uses[0].declaration = id;
            assert!(matches!(
                Program::build(&a, &mut 4096),
                Err(IrFailure::InconsistentAnalysis(_))
            ));
        }
        a.tables.operations.as_mut().unwrap().uses[0].declaration = valid;
        assert!(Program::build(&a, &mut 4096).is_ok());
        let first = a.tables.stages[0].effect;
        let second = a.tables.stages[1].effect;
        assert_ne!(first, second);
        assert_eq!(first.row(), second.row());
        a.tables.stages[0].effect = second;
        assert!(matches!(
            Program::build(&a, &mut 4096),
            Err(IrFailure::InconsistentAnalysis(_))
        ));
    }
}
