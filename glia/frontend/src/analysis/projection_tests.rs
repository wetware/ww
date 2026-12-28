use super::*;
use crate::{
    faults::TRIAL,
    types::{JoinSource, RowExpr, Shape},
};
#[path = "../../tests/fixtures/projection_cases.rs"]
pub(super) mod cases;

pub(super) fn declarations() -> [ProjectionDeclaration; 2] {
    [ProjectionField::First, ProjectionField::Second].map(|field| ProjectionDeclaration {
        field,
        origin: Origin {
            source: 2,
            span: match field {
                ProjectionField::First => 0..11,
                ProjectionField::Second => 12..24,
            },
        },
    })
}

fn check<'s>(
    src: &'s str,
    selected: &[ProjectionDeclaration],
    planner: Planning,
) -> Result<Analysis<'s>, Failure> {
    analyze_with_projections(
        src,
        1,
        Some(Prelude {
            source: cases::PRELUDE,
            revision: 9,
                    contracts: &[],
        }),
        selected,
        &mut (1 << 21),
        planner,
        Retention::Conservative,
    )
}

#[test]
fn inventory_is_bounded_and_validated_before_the_rhs() {
    let [first, second] = declarations();
    let duplicate_field = ProjectionDeclaration {
        field: first.field,
        origin: second.origin.clone(),
    };
    let duplicate_site = ProjectionDeclaration {
        field: second.field,
        origin: first.origin.clone(),
    };
    let mut reversed = first.clone();
    reversed.origin.span.start = reversed.origin.span.end + 1;
    for invalid in [
        vec![reversed],
        vec![first.clone(), duplicate_field],
        vec![first.clone(), duplicate_site],
        vec![first.clone(), second, first],
    ] {
        assert_eq!(
            check("let main () = missing", &invalid, Planning::Guarded).err(),
            Some(Failure::InvalidHandle)
        );
    }
}

#[test]
fn exact_identity_survives_unused_prefix_and_reordering() {
    let src = "let pick = Pair::second let unused = (pick)
               let main () = let x = 1 in let _ = Pair::first (x, ()) in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let mut selected = declarations();
        let foreign = check(src, &selected, planner).unwrap();
        for _ in 0..2 {
            let a = check(src, &selected, planner).unwrap();
            assert_eq!(a.definitions().count(), 3);
            let mut work = 4096;
            TRIAL.set(Some((0, 0)));
            for other in foreign.projections() {
                assert!(a.projection(other.id).is_none());
                assert!(a.binding(other.id).is_none());
            }
            for b in a.bindings() {
                assert_eq!(a.binding(b.id).unwrap().id, b.id);
                assert!(a.projection(b.id).is_none());
                assert!(foreign.binding(b.id).is_none());
            }
            for (decl, view) in selected.iter().zip(a.projections()) {
                assert_eq!((view.field, view.origin), (decl.field, &decl.origin));
                assert_eq!(a.projection(view.id), Some(view));
                assert!(a.binding(view.id).is_none());
                let (j, site, alias) = a.graph().initializer(view.id).unwrap();
                assert_eq!(site, view.origin);
                assert!(alias.is_none());
                let Shape::Arrow {
                    argument,
                    latent,
                    result,
                } = a.graph().resolve(j.ty, &mut work).unwrap().1
                else {
                    panic!()
                };
                let Shape::Pair(l, r) = a.graph().resolve(argument, &mut work).unwrap().1 else {
                    panic!()
                };
                assert_ne!(l, r);
                assert_eq!(
                    result,
                    if view.field == ProjectionField::First {
                        l
                    } else {
                        r
                    }
                );
                assert_eq!(latent, j.evaluation);
                let RowExpr::Fixed(labels, _) = a.graph().inspect(latent, &mut work).unwrap()
                else {
                    panic!()
                };
                assert_eq!(labels.count(), 0);
            }
            let mut target = a
                .projections()
                .find(|p| p.field == ProjectionField::Second)
                .unwrap()
                .id;
            for (_, alias) in a.definitions().take(2) {
                assert_eq!(alias.kind, BindingKind::Alias(target));
                assert_eq!(a.graph().initializer(alias.id).unwrap().2, Some(target));
                target = alias.id;
            }
            assert_eq!(TRIAL.take().unwrap().0, 0);
            selected.reverse();
        }
        for (i, key) in ["Pair::first", "Pair::second"].into_iter().enumerate() {
            let src = format!("let main () = let _ = {key} (1, ()) in ()");
            for j in 0..2 {
                let checked = check(&src, &selected[j..=j], planner);
                if i == j {
                    assert!(checked.is_ok())
                } else {
                    assert!(matches!(checked, Err(Failure::Unsupported(_))))
                }
            }
        }
    }
}

#[test]
fn original_reference_and_selected_field_agree() {
    for (name, src, _) in cases::cases().filter(|c| c.2 == "checked") {
        for planner in [Planning::Full, Planning::Guarded] {
            let a = check(src, &declarations(), planner).unwrap();
            let g = a.graph();
            let work = &mut (1 << 20);
            let mut aliases = Vec::new();
            for expr in a.file().expressions() {
                if let Expression::Name(n) = expr.kind() {
                    let id = a.fact(expr).unwrap().reference.unwrap();
                    let usage = g.instance(id).unwrap();
                    let original = g.correspondence(id, work).unwrap().declaration();
                    if n.module.is_some() {
                        let p = a.projection(usage.binding).unwrap();
                        assert_eq!(original, p.id);
                        assert_eq!(usage.origin.span, expr.span());
                        assert_eq!(
                            &a.source()[expr.span()],
                            match p.field {
                                ProjectionField::First => "Pair::first",
                                ProjectionField::Second => "Pair::second",
                            }
                        );
                    } else {
                        assert!(a.binding(usage.binding).is_some());
                        if name == "alias" && n.member.value == "p" {
                            let p = a.projection(original).unwrap();
                            assert_eq!(p.field, ProjectionField::Second);
                            let mut edge = usage.binding;
                            for expected in ["p", "pick"] {
                                let b = a.binding(edge).unwrap();
                                let (_, site, next) = g.initializer(edge).unwrap();
                                assert_eq!(site.source, a.revision());
                                assert_eq!(site.span, b.span);
                                assert_eq!(&src[b.span.clone()], expected);
                                edge = next.unwrap();
                                assert_eq!(b.kind, BindingKind::Alias(edge));
                            }
                            assert_eq!(edge, original);
                            aliases.push(id);
                        }
                    }
                }
                let Expression::Apply(callee, _) = expr.kind() else {
                    continue;
                };
                let Some(id) = a.fact(callee).unwrap().reference else {
                    continue;
                };
                let orig = g.correspondence(id, work).unwrap().declaration();
                let Some(projection) = a.projection(orig) else {
                    continue;
                };
                let (arg, first) = a.stages(expr).unwrap().next().unwrap();
                assert_eq!(first.argument, a.fact(arg).unwrap().judgment);
                assert_eq!(first.span, expr.span().start..arg.span().end);
                let JoinSource::Join { index, .. } = first.effect.source() else {
                    panic!()
                };
                let call = &g.joins()[index as usize];
                assert_eq!(call.right.source(), JoinSource::Call(id));
                let RowExpr::Fixed(labels, _) = g.inspect(first.latent, work).unwrap() else {
                    panic!()
                };
                assert_eq!(labels.count(), 0);
                let Shape::Pair(l, r) = g.resolve(first.argument.ty, work).unwrap().1 else {
                    panic!()
                };
                let chosen = match projection.field {
                    ProjectionField::First => l,
                    ProjectionField::Second => r,
                };
                assert_eq!(
                    g.resolve(first.result.ty, work).unwrap().0,
                    g.resolve(chosen, work).unwrap().0
                );
            }
            if name == "alias" {
                assert_eq!(aliases.len(), 2);
                assert_ne!(aliases[0], aliases[1]);
                assert_ne!(
                    g.instance(aliases[0]).unwrap().ty,
                    g.instance(aliases[1]).unwrap().ty
                );
            }
        }
    }
}

fn prepare(tx: &mut crate::types::Transaction<'_>, file: &File, src: &str) -> (BindingId, Tables) {
    check::command(
        tx,
        file,
        src,
        1,
        &mut (0..src.len()),
        check::Declarations {
            operations: Some((9, crate::parse_prelude(cases::PRELUDE).unwrap())),
            selection: Selection::Projections(&declarations()),
                    contracts: &[],
        },
        Retention::Conservative,
    )
    .ok()
    .unwrap()
}

#[test]
fn retry_reuses_slots_but_rejects_aborted_external_ids() {
    let source = "let pick = Pair::first let main () = ()";
    let file = parse_file(source).unwrap();
    let mut graph = Graph::default();
    let mut work = 1 << 20;
    let target = |t: &Tables| match t.bindings[0].kind {
        BindingKind::Alias(id) => id,
        _ => panic!(),
    };
    let stale = {
        let mut tx = graph.begin(&mut work).unwrap();
        target(&prepare(&mut tx, &file, source).1)
    };
    let mut tx = graph.begin(&mut work).unwrap();
    let (entry, tables) = prepare(&mut tx, &file, source);
    let stats = tx.scheme_stats();
    tx.commit().unwrap();
    let fresh = target(&tables);
    assert_eq!(stale.index, fresh.index);
    assert_ne!(stale, fresh);
    let a = Analysis {
        source,
        revision: 1,
        meta: None,
        file,
        graph,
        entry,
        tables,
        stats,
        prelude: Some(Prelude {
            source: cases::PRELUDE,
            revision: 9,
                    contracts: &[],
        }),
    };
    assert_eq!(a.graph().initializer(stale), Err(Error::InvalidHandle));
    assert!(a.projection(stale).is_none());
    assert_eq!(a.projection(fresh).unwrap().field, ProjectionField::First);
}

#[test]
fn map_shares_the_callback_and_propagates_its_effect_into_compute() {
    for (name, src, _) in cases::cases().filter(|c| c.0.starts_with("m1-")) {
        let file = parse_file(src).unwrap();
        for planner in [Planning::Full, Planning::Guarded] {
            let mut graph = Graph::default();
            let mut work = 1 << 21;
            let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
            let (_, t) = prepare(&mut tx, &file, src);
            let Shape::Arrow {
                argument,
                result,
                latent,
            } = tx.resolve(t.parameters[0].ty).unwrap().1
            else {
                panic!()
            };
            let Shape::Pair(l, r) = tx.resolve(t.parameters[1].ty).unwrap().1 else {
                panic!()
            };
            let mut calls = t
                .stages
                .iter()
                .filter(|s| src[s.span.clone()].starts_with("f ("));
            for (field, call) in [(l, "f (Pair::first p)"), (r, "f (Pair::second p)")] {
                let stage = calls.next().unwrap();
                assert_eq!(&src[stage.span.clone()], call);
                assert_eq!(
                    tx.resolve(field).unwrap().0,
                    tx.resolve(argument).unwrap().0
                );
                assert_eq!(
                    tx.resolve(stage.result.ty).unwrap().0,
                    tx.resolve(result).unwrap().0
                );
                assert_eq!(latent, stage.latent);
            }
            assert!(calls.next().is_none());
            // Only the accepted output fixture lacks a pin on compute. Probe
            // that exact judgment before commit, without constraining main.
            let compute = file.definitions().nth_back(1).unwrap();
            if name == "m1-map-output" {
                let evaluation = t.facts[compute.body.index()].unwrap().judgment.evaluation;
                tx.pure(
                    evaluation,
                    Origin {
                        source: 1,
                        span: compute.body.span(),
                    },
                )
                .unwrap();
            }
            if name == "m1-map" {
                tx.commit().unwrap();
            } else {
                let Err(Error::Conflict(c)) = tx.commit() else {
                    panic!()
                };
                if name == "m1-reject-transitive-output" {
                    assert!(!c.truncated);
                    assert!(c
                        .absence
                        .iter()
                        .any(|s| s.reason == crate::types::Reason::Equality
                            && &src[s.origin.span.clone()] == "tap"));
                    for site in ["f (Pair::second p)", "map tap (n, n + 1)"] {
                        assert!(c
                            .absence
                            .iter()
                            .any(|s| &src[s.origin.span.clone()] == site));
                    }
                }
                assert_eq!(c.label.name(), "output");
                assert_eq!(&src[c.required.span], "perform IO::write_i32 x");
                assert_eq!(
                    c.primary.span,
                    compute.pure.unwrap_or_else(|| compute.body.span())
                );
            }
        }
    }
}

#[test]
fn projection_of_a_function_delays_output_until_the_next_stage() {
    let (_, src, _) = cases::cases().find(|c| c.0 == "delayed").unwrap();
    let file = parse_file(src).unwrap();
    for invoke in [false, true] {
        let mut graph = Graph::default();
        let mut work = 1 << 21;
        let mut tx = graph.begin(&mut work).unwrap();
        let (_, t) = prepare(&mut tx, &file, src);
        let mut stages = t
            .stages
            .iter()
            .filter(|s| src[s.span.clone()].starts_with("Pair::second"));
        let select = stages.next().unwrap();
        let call = stages.next().unwrap();
        assert_eq!(call.callee, select.result);
        let stage = if invoke { call } else { select };
        tx.pure(
            stage.result.evaluation,
            Origin {
                source: 1,
                span: stage.span.clone(),
            },
        )
        .unwrap();
        if invoke {
            let Err(Error::Conflict(c)) = tx.commit() else {
                panic!()
            };
            assert_eq!(&src[c.required.span], "perform IO::write_i32 n");
        } else {
            tx.commit().unwrap();
        }
    }
}

#[test]
fn argument_joins_precede_the_projection_even_with_identical_labels() {
    let (_, src, _) = cases::cases().find(|c| c.0 == "order").unwrap();
    let a = check(src, &declarations(), Planning::Guarded).unwrap();
    let g = a.graph();
    let pair = a.file().expressions().find_map(|e| a.pair(e)).unwrap();
    let join = |operand: JoinOperand| {
        let JoinSource::Join { index, .. } = operand.source() else {
            panic!()
        };
        &g.joins()[index as usize]
    };
    let construction = join(pair.effect);
    assert_eq!(construction.left, pair.left.effect);
    assert_eq!(construction.right, pair.right.effect);
    let mut calls = g.joins().iter().filter_map(|j| match j.right.source() {
        JoinSource::Call(id) => Some((j, g.instance(id).unwrap())),
        _ => None,
    });
    let (left, first) = calls.next().unwrap();
    let (right, second) = calls.next().unwrap();
    assert_eq!(&src[left.origin.span.clone()], "mark 1");
    assert_eq!(&src[right.origin.span.clone()], "mark 2");
    assert_ne!(first.id, second.id);
    assert_eq!(first.binding, second.binding);
    assert_eq!(
        (left.result, right.result),
        (pair.left.effect, pair.right.effect)
    );
    let (select, usage) = calls.next().unwrap();
    assert_eq!(
        a.projection(usage.binding).unwrap().field,
        ProjectionField::Second
    );
    assert_eq!(join(select.left).right, pair.effect);
    assert!(calls.next().is_none());
}

#[test]
fn first_class_projection_and_local_invocation_have_separate_occurrences() {
    let (_, src, _) = cases::cases().find(|c| c.0 == "higher").unwrap();
    let a = check(src, &declarations(), Planning::Guarded).unwrap();
    let name = |key| {
        a.file()
            .expressions()
            .find(|e| &src[e.span()] == key)
            .unwrap()
    };
    let external = a.fact(name("Pair::first")).unwrap().reference.unwrap();
    let local = a.fact(name("f")).unwrap().reference.unwrap();
    let g = a.graph();
    assert_eq!(
        a.projection(g.instance(external).unwrap().binding)
            .unwrap()
            .field,
        ProjectionField::First
    );
    assert_eq!(
        a.binding(g.instance(local).unwrap().binding).unwrap().kind,
        BindingKind::Parameter
    );
    assert!(g
        .joins()
        .iter()
        .any(|j| j.right.source() == JoinSource::Call(local)));
    assert!(g
        .joins()
        .iter()
        .all(|j| j.right.source() != JoinSource::Call(external)));
    let result = a
        .fact(name("apply Pair::first (3, 4)"))
        .unwrap()
        .judgment
        .ty;
    assert_eq!(g.resolve(result, &mut 128).unwrap().1, Shape::I32);
}
