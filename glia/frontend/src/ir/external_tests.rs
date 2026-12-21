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
            let cost = (a.bindings().len() + a.file.expression_count()) as u32;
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

#[test]
fn registered_projections_stop_at_the_reference_or_direct_alias_edge() {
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
        ] {
            let a = with_projections(source, planner);
            let start = source.find(rejected).unwrap();
            let site = Origin {
                source: a.revision(),
                span: start..start + rejected.len(),
            };
            let cost = (a.bindings().len() + a.file.expression_count()) as u32;
            for (mut work, fail, expected) in [
                (cost - 1, 0, IrFailure::WorkLimit),
                (cost, 1, IrFailure::Allocation),
                (cost, 2, IrFailure::Allocation),
                (cost, 0, IrFailure::Unsupported(site)),
            ] {
                DELTA.set(0);
                TRIAL.set(Some((0, fail)));
                let result = Program::build(&a, &mut work).err();
                TRIAL.set(None);
                assert_eq!(result, Some(expected), "{source}");
                assert_eq!(DELTA.get(), 0);
                assert_eq!(work, 0);
            }
        }
    }
}

#[test]
fn a_missing_source_fact_is_not_a_projection() {
    for planner in PLANNERS {
        for (src, rhs) in [
            ("let first = () let main () = first", "first"),
            (
                "let first = () let unused = (first) let main () = ()",
                "(first)",
            ),
        ] {
            let mut a = with_projections(src, planner);
            let foreign = with_projections(src, planner);
            let id = a.bindings()[0].id;
            assert!(Program::build(&a, &mut 4096).is_ok());
            // Lose only exact membership. Keep the source slice length,
            // projection inventory, graph and reference or alias unchanged.
            a.tables.bindings[0].id = foreign.bindings()[0].id;
            assert!(a.graph().initializer(id).is_ok());
            assert!(a.binding(id).is_none());
            assert!(a.projection(id).is_none());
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
