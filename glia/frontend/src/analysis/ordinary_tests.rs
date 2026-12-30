use super::*;
#[path = "../../tests/fixtures/ordinary_cases.rs"]
pub(super) mod cases;
pub(super) mod checks {
    use crate as glia_frontend;
    include!("../../tests/fixtures/ordinary_checks.rs");
}
use crate::{
    faults::{DELTA, PEAK, TRIAL},
    types::{JoinSource, Mapping, RowExpr, Shape},
};

const LIMIT: u32 = 1 << 21;

fn case(id: &str) -> cases::Case {
    cases::matrix().find(|c| c.id == id).unwrap()
}

fn run(
    c: &cases::Case,
    profile: &[OrdinaryDeclaration],
    planner: Planning,
    work: &mut u32,
) -> Result<Analysis<'static>, Failure> {
    analyze_with_ordinary(
        c.source,
        1,
        Some(Prelude {
            source: c.prelude,
            revision: 9,
            contracts: &[],
        }),
        profile,
        work,
        planner,
        Retention::Conservative,
    )
}

fn checked(id: &str) -> Analysis<'static> {
    let c = case(id);
    let (items, n) = checks::inventory(c.profile);
    run(&c, &items[..n], Planning::Guarded, &mut (1 << 21)).unwrap()
}

#[test]
fn all_ordered_subsets_preserve_source_membership_and_projection_order() {
    fn visit(
        items: &mut [OrdinaryDeclaration],
        n: usize,
        foreign: &Analysis<'_>,
        planner: Planning,
    ) -> usize {
        let c = case("R13");
        let selected = &items[..n];
        let mut work = LIMIT;
        let a = run(&c, selected, planner, &mut work).unwrap();
        let mut left = selected
            .iter()
            .filter(|d| matches!(d.kind, OrdinaryKind::Projection(_)))
            .count();
        TRIAL.set(Some((0, 1)));
        for other in foreign.ordinaries() {
            assert!(a.ordinary(other.id).is_none());
            assert!(a.binding(other.id).is_none());
        }
        let mut views = a.projections();
        assert_eq!(a.ordinaries().len(), n);
        for (reg, d) in a.ordinaries().zip(selected) {
            assert_eq!(reg.origin, &d.origin);
            assert_eq!(reg.kind, d.kind);
            assert_eq!(a.ordinary(reg.id), Some(reg));
            assert!(a.binding(reg.id).is_none());
            assert_eq!(views.len(), left);
            if let OrdinaryKind::Projection(field) = d.kind {
                let p = views.next().unwrap();
                assert_eq!((p.id, p.field, p.origin), (reg.id, field, reg.origin));
                assert_eq!(a.projection(reg.id), Some(p));
                left -= 1;
            } else {
                assert!(a.projection(reg.id).is_none());
            }
        }
        assert_eq!(views.next(), None);
        assert_eq!(views.len(), 0);
        for (i, b) in a.bindings().iter().enumerate() {
            assert_eq!(b.id.index as usize, i + n);
            assert_eq!(a.binding(b.id).unwrap().id, b.id);
            assert!(a.ordinary(b.id).is_none());
        }
        assert_eq!(TRIAL.take(), Some((0, 1)));
        if n == selected
            .iter()
            .filter(|d| matches!(d.kind, OrdinaryKind::Projection(_)))
            .count()
        {
            let legacy: Vec<_> = a
                .projections()
                .map(|p| ProjectionDeclaration {
                    field: p.field,
                    origin: p.origin.clone(),
                })
                .collect();
            let mut other = LIMIT;
            let old = analyze_with_projections(
                c.source,
                1,
                a.prelude(),
                &legacy,
                &mut other,
                planner,
                Retention::Conservative,
            )
            .unwrap();
            assert_eq!(other, work);
            assert_eq!(old.stage_count(), a.stage_count());
            assert!(old
                .projections()
                .map(|p| (p.field, p.origin))
                .eq(a.projections().map(|p| (p.field, p.origin))));
        }
        let mut total = 1;
        for i in n..items.len() {
            items.swap(i, n);
            total += visit(items, n + 1, foreign, planner);
            items.swap(i, n);
        }
        total
    }
    for planner in [Planning::Full, Planning::Guarded] {
        assert_eq!(
            visit(&mut checks::inventory("All").0, 0, &checked("R13"), planner),
            326
        );
    }
}

#[test]
fn invalid_sites_and_duplicate_kinds_fail_before_rhs_checking() {
    let (all, _) = checks::inventory("All");
    let mut invalid = case("R06");
    invalid.source = "let main () = missing";
    let mut reversed = all.clone();
    reversed[4].origin.span.start = 99;
    let mut same_key = all.clone();
    same_key[4].kind = all[0].kind;
    let mut same_site = all.clone();
    same_site[4].origin = all[0].origin.clone();
    let mut six = all.to_vec();
    six.push(all[0].clone());
    for bad in [&reversed[..], &same_key, &same_site, &six] {
        assert_eq!(
            run(&invalid, bad, Planning::Full, &mut (1 << 21)).err(),
            Some(Failure::InvalidHandle)
        );
    }
    same_site[4].origin.source += 1;
    run(&case("R06"), &same_site, Planning::Guarded, &mut (1 << 21)).unwrap();
}

#[test]
fn aliases_and_operations_keep_separate_identities() {
    for (name, kind, n) in [
        ("R07", OrdinaryKind::OptionFold, 2),
        ("R09", OrdinaryKind::ByteOfI32, 2),
        ("R10", OrdinaryKind::ByteToI32, 1),
    ] {
        let a = checked(name);
        let mut target = a.ordinaries().find(|d| d.kind == kind).unwrap().id;
        let aliases: Vec<_> = a
            .bindings()
            .iter()
            .filter(|b| matches!(b.kind, BindingKind::Alias(_)))
            .collect();
        assert_eq!(aliases.len(), n);
        for alias in aliases {
            assert_eq!(alias.kind, BindingKind::Alias(target));
            assert_eq!(a.graph().initializer(alias.id).unwrap().2, Some(target));
            assert!(a.ordinary(alias.id).is_none());
            target = alias.id;
        }
    }
    let a = checked("R12");
    checks::success(&a, "Fold");
    let op = a
        .file()
        .expressions()
        .find_map(|e| {
            a.performed(e)
                .filter(|p| a.source()[p.span.clone()].contains("Option::fold"))
        })
        .unwrap();
    assert!(a.operation(op.declaration).is_some());
    assert_eq!(a.prelude().unwrap().revision, 9);
    assert_eq!(a.ordinaries().next().unwrap().origin.source, 2);
    let err = run(&case("R12"), &[], Planning::Full, &mut (1 << 21))
        .err()
        .unwrap();
    assert_eq!(checks::rejection(&err), "Unsupported");
}

#[test]
fn unused_inventory_requests_and_exact_work() {
    for c in cases::controls().chain([case("R06"), case("R13")]) {
        let (items, n) = checks::inventory(c.profile);
        for p in [Planning::Full, Planning::Guarded] {
            let check = |work: &mut u32| run(&c, &items[..n], p, work);
            let mut work = LIMIT;
            DELTA.set(0);
            PEAK.set(0);
            TRIAL.set(Some((0, 0)));
            let mut a = check(&mut work).unwrap();
            let retained = DELTA.get();
            let requests = TRIAL.get().unwrap().0;
            let stats = a.stats();
            let eq = a.graph.constraints().len();
            let joins = a.graph.joins().len();
            let (types, rows) = {
                let mut inspect = LIMIT;
                let tx = a.graph.begin(&mut inspect).unwrap();
                (tx.node_count(), tx.row_count())
            };
            drop(a);
            TRIAL.set(None);
            assert_eq!(DELTA.get(), 0);
            let cost = LIMIT - work;
            println!("inventory {} {} {p:?} work={cost} types={types} rows={rows} eq={eq} joins={joins} requests={requests} peak={} retained={retained} fallback={}",c.id,c.profile,PEAK.get(),stats.guard_fallbacks);
            assert_eq!(
                check(&mut (cost - 1)).err(),
                Some(Failure::Resource(Error::WorkLimit))
            );
            let mut exact = cost;
            check(&mut exact).unwrap();
            assert_eq!(exact, 0);
        }
    }
}

// Observe the committed relation without relying on a particular satisfying
// assignment. Probe the expected set, each omission and an extra fresh label.
fn exact(g: &mut Graph, row: Row, labels: &[(&str, Option<&str>)]) {
    let mut probe = |set: &[(&str, Option<&str>)]| {
        let mut work = LIMIT;
        let mut tx = g.begin(&mut work).unwrap();
        let wanted = tx.concrete(set.iter().copied(), 0..0).unwrap();
        tx.equal(row, wanted, 0..0).unwrap();
        tx.probe()
    };
    probe(labels).unwrap();
    for i in 0..=labels.len() {
        let mut wrong = labels.to_vec();
        if i == labels.len() {
            wrong.push(("extra", None));
        } else {
            wrong.remove(i);
        }
        assert!(matches!(probe(&wrong), Err(Error::Conflict(_))));
    }
}

#[test]
fn fold_arguments_precede_invocation_and_retain_ordered_occurrences() {
    let f = ("fallback", None);
    let b = ("build", None);
    let v = ("value", None);
    let k = ("call", None);
    for (name, expected) in [
        ("E01", vec![vec![f], vec![f, b], vec![f, b, v, k]]),
        ("E04", vec![vec![], vec![]]),
        ("E16", vec![vec![f], vec![f, b]]),
        ("E19", vec![vec![], vec![b], vec![b, v, k]]),
        ("E09", vec![vec![k], vec![k], vec![k]]),
        (
            "E13",
            vec![
                vec![],
                vec![],
                vec![
                    ("input", None),
                    ("output", None),
                    ("suspend", None),
                    ("fail", Some("ReadError")),
                    ("fail", Some("WriteError")),
                ],
            ],
        ),
    ] {
        let mut a = checked(name);
        let expr = a
            .file()
            .expressions()
            .find(|e| a.source()[e.span()].starts_with("Option::fold") && a.stages(*e).is_some())
            .unwrap();
        let Expression::Apply(callee, _) = expr.kind() else {
            panic!()
        };
        let prior = *a.fact(callee).unwrap();
        let use_id = prior.reference.unwrap();
        let mut prior_effect = prior.effect;
        let mut prior_judgment = prior.judgment;
        let join = |op: JoinOperand| {
            let JoinSource::Join { index, .. } = op.source() else {
                panic!()
            };
            let j = &a.graph().joins()[index as usize];
            assert_eq!(j.result, op);
            j
        };
        let stages = a.stages(expr).unwrap();
        assert_eq!(stages.len(), expected.len());
        let mut judgments = vec![];
        for (i, (arg, s)) in stages.enumerate() {
            assert_eq!(s.callee, prior_judgment);
            assert_eq!(s.argument, a.fact(arg).unwrap().judgment);
            assert_eq!(s.span, expr.span().start..arg.span().end);
            let invoke = join(s.effect);
            let arguments = join(invoke.left);
            assert_eq!(arguments.left, prior_effect);
            assert_eq!(arguments.right, a.fact(arg).unwrap().effect);
            assert_eq!(invoke.right.row(), s.latent);
            assert_eq!(
                invoke.right.source(),
                if i == 0 {
                    JoinSource::Call(use_id)
                } else {
                    JoinSource::Row
                }
            );
            prior_effect = s.effect;
            prior_judgment = s.result;
            judgments.push((s.result.evaluation, s.latent));
        }
        assert_eq!(a.fact(expr).unwrap().judgment, prior_judgment);
        for (i, ((result, latent), set)) in judgments.into_iter().zip(expected).enumerate() {
            exact(&mut a.graph, result, &set);
            if i < 2 {
                exact(&mut a.graph, latent, &[]);
            } else if name == "E13" {
                exact(
                    &mut a.graph,
                    latent,
                    &[
                        ("output", None),
                        ("suspend", None),
                        ("fail", Some("WriteError")),
                    ],
                );
            } else {
                exact(&mut a.graph, latent, &[k]);
            }
        }
        if name == "E09" || name == "E13" {
            let ops: Vec<_> = a
                .file()
                .expressions()
                .filter(|e| matches!(e.kind(), Expression::Perform(..)))
                .filter_map(|e| a.performed(e))
                // E09 also calls the empty Fixture::ints supplier.
                .filter(|op| {
                    name == "E13"
                        || a.source()[op.span.clone()].starts_with("perform Fixture::call")
                })
                .collect();
            assert_eq!(ops.len(), 2);
            assert_ne!(ops[0].span, ops[1].span);
            assert_ne!(ops[0].effect, ops[1].effect);
            assert_eq!(ops[0].declaration == ops[1].declaration, name == "E09");
        }
    }
}

#[test]
fn shared_inside_each_fold_but_fresh_between_uses() {
    for name in ["F11", "F13", "F14", "F15"] {
        let a = checked(name);
        let g = a.graph();
        let d = a
            .ordinaries()
            .find(|d| d.kind == OrdinaryKind::OptionFold)
            .unwrap();
        let root = g.initializer(d.id).unwrap().0;
        let arrow = |ty| {
            let Shape::Arrow {
                argument,
                latent,
                result,
            } = g.resolve(ty, &mut 512).unwrap().1
            else {
                panic!()
            };
            (argument, latent, result)
        };
        let (b, first, tail) = arrow(root.ty);
        let (callback, second, last) = arrow(tail);
        let (input, e, result) = arrow(callback);
        let (opt, latent, end) = arrow(last);
        assert_eq!(g.resolve(opt, &mut 512).unwrap().1, Shape::Option(input));
        assert_ne!(input, b);
        assert_eq!((result, end), (b, b));
        assert_eq!((first, second), (root.evaluation, root.evaluation));
        assert_eq!(latent, e);
        assert!(matches!(g.inspect(e, &mut 512).unwrap(), RowExpr::Unknown));
        let mut sites = vec![];
        for id in a
            .file()
            .expressions()
            // Count only the two actual names, not grouped observations
            // of the same expression or either alias initializer.
            .filter(|x| {
                matches!(x.kind(), Expression::Name(_))
                    && &a.source()[x.span()] == if name == "F11" { "g" } else { "Option::fold" }
            })
            .filter_map(|x| a.fact(x).unwrap().reference)
        {
            let mut work = LIMIT;
            let mut view = g.correspondence(id, &mut work).unwrap();
            if view.declaration() != d.id {
                continue;
            }
            let mut vars = vec![];
            let mut rows = vec![];
            view.visit(|m| match m {
                Mapping::Type {
                    original, fresh, ..
                } if original == input || original == b => vars.push(fresh),
                Mapping::Row { original, fresh } if original == e => rows.push(fresh),
                _ => {}
            })
            .unwrap();
            assert_eq!(vars.len(), 2);
            assert_ne!(vars[0], vars[1]);
            assert_eq!(rows.len(), 1);
            sites.push((id, vars, rows[0]));
        }
        assert_eq!(sites.len(), 2, "{name}");
        assert_ne!(sites[0].0, sites[1].0);
        assert!(sites[0].1.iter().all(|v| !sites[1].1.contains(v)));
        assert_ne!(sites[0].2, sites[1].2);
    }
}

#[test]
fn byte_conversions_and_callback_restrictions() {
    for name in ["B01", "B02", "B03", "B04", "B05", "B06", "B15"] {
        let a = checked(name);
        let g = a.graph();
        let mut calls = 0;
        for stage in &a.tables.stages {
            if a.source()[stage.span.clone()].starts_with("Byte::of_i32") {
                calls += 1;
                let Shape::Option(t) = g.resolve(stage.result.ty, &mut 512).unwrap().1 else {
                    panic!()
                };
                assert_eq!(g.resolve(t, &mut 512).unwrap().1, Shape::Byte);
                assert_eq!(
                    g.resolve(stage.argument.ty, &mut 512).unwrap().1,
                    Shape::I32
                );
            }
        }
        assert_eq!(calls, if name == "B15" { 2 } else { 1 });
    }
    for (name, writer) in [
        ("E02", "fallback"),
        ("E03", "build"),
        ("E05", "call"),
        ("E17", "value"),
        ("E18", "build"),
        ("V06", "call"),
        ("V03", "call"),
        ("V09", "call"),
    ] {
        let c = case(name);
        let (items, n) = checks::inventory(c.profile);
        let Some(Failure::Conflict(conflict)) =
            run(&c, &items[..n], Planning::Guarded, &mut (1 << 21)).err()
        else {
            panic!()
        };
        assert_eq!(conflict.label.name(), writer);
        assert!(c.source[conflict.required.span.clone()].contains(writer));
        if matches!(name, "V03" | "V09") {
            assert!(conflict.pin().is_none());
        } else {
            assert_eq!(
                &c.source[conflict.pin().unwrap().origin.span.clone()],
                "!pure"
            );
        }
    }
}

#[test]
fn original_m1_stages_entry_types_and_error_sites() {
    use crate::diagnostic::{Class, Detail, Stage};
    use crate::types::Constructor;
    for c in cases::m1() {
        let (items, n) = checks::inventory(c.profile);
        for p in [Planning::Full, Planning::Guarded] {
            let result = run(&c, &items[..n], p, &mut (1 << 21));
            let (stages, span) = match c.id {
                "m1-unit-main" | "m1-wrap" => (0, None),
                "m1-map" => (10, None),
                "m1-map-output" => (11, None),
                "m1-ignore-callback" | "m1-partial" | "m1-echo-byte" => (3, None),
                "m1-polymorphic-value" => (2, None),
                "m1-explicit-argument" => (4, None),
                "m1-operand-order" => (7, None),
                "m1-reject-transitive-output" => (0, Some(196..201)),
                "m1-reject-generalization" => (0, Some(144..145)),
                "m1-reject-pure-partial" => (0, Some(101..102)),
                "m1-reject-application" => (0, Some(52..53)),
                "m1-reject-perform-function" => (0, Some(66..72)),
                "m1-reject-syntax" => (0, Some(41..42)),
                _ => panic!(),
            };
            if let Some(expected) = span {
                let error = result.err().unwrap();
                assert_eq!(checks::rejection(&error), c.expected);
                TRIAL.set(Some((0, 1)));
                let observed = error.observation();
                assert_eq!(TRIAL.take().unwrap().0, 0);
                assert_eq!(observed.class, Class::SourceError);
                assert_eq!(
                    observed.primary,
                    Some(Origin {
                        source: 1,
                        span: expected
                    })
                );
                assert_eq!(
                    observed.stage,
                    if c.expected == "Parse" {
                        Stage::Parse
                    } else {
                        Stage::Check
                    }
                );
                match (c.id, observed.detail) {
                    ("m1-reject-syntax", Detail::Parse(d)) => {
                        assert_eq!(d.found.as_deref(), Some(")"));
                        assert_eq!(
                            d.expected,
                            "an operand (name, integer, bool, string or parenthesized expression)"
                        );
                        assert_eq!((d.line, d.column), (1, 42));
                    }
                    ("m1-reject-transitive-output", Detail::Conflict(e)) => {
                        assert_eq!(e.label.name(), "output");
                        assert_eq!(
                            e.required,
                            &Origin {
                                source: 1,
                                span: 153..176
                            }
                        );
                        assert_eq!(e.pin.unwrap().origin.span, 196..201);
                        assert!(!e.truncated);
                        assert_eq!(e.steps.len(), 11);
                        assert_eq!(e.steps[2].origin.span, 217..220);
                        assert_eq!(e.steps[3].origin.span, 55..73);
                        assert_eq!(e.steps[6].origin.span, 213..231);
                    }
                    (
                        "m1-reject-pure-partial" | "m1-reject-generalization",
                        Detail::Mismatch {
                            expected: Constructor::Unit,
                            actual: Constructor::I32,
                        },
                    )
                    | (
                        "m1-reject-application",
                        Detail::NotCallable {
                            actual: Constructor::I32,
                        },
                    )
                    | ("m1-reject-perform-function", Detail::Unresolved) => (),
                    other => panic!("unexpected evidence {other:?}"),
                }
            } else {
                let a = result.unwrap();
                assert_eq!(a.stage_count(), stages);
                let g = a.graph();
                let ty = g.initializer(a.entry()).unwrap().0.ty;
                let Shape::Arrow {
                    argument, result, ..
                } = g.resolve(ty, &mut 512).unwrap().1
                else {
                    panic!()
                };
                for t in [argument, result] {
                    assert_eq!(g.resolve(t, &mut 512).unwrap().1, Shape::Unit);
                }
                if c.id == "m1-echo-byte" {
                    assert!(
                        matches!(run(&c,&[],p,&mut (1<<21)), Err(Failure::Unsupported(o)) if o.span==(16..28))
                    );
                }
            }
        }
    }
}

#[test]
fn not_callable_reports_the_resolved_constructor_and_exact_callee() {
    use crate::diagnostic::{Class, Detail, Stage};
    use Constructor::*;

    let (items, _) = checks::inventory("All");
    for (source, callee, actual) in [
        ("let main () = (1 + 2) ()", "(1 + 2)", Constructor::I32),
        ("let f () = () let main () = f () 1 missing", "f ()", Unit),
        (
            "let n x = x let main () = let n = ((), 1) in n ()",
            "n",
            Pair,
        ),
        ("let main () = Byte::of_i32 7 ()", "Byte::of_i32 7", Option),
        (
            "let main () = (perform get ()) ()",
            "(perform get ())",
            Constructor::Byte,
        ),
        // The fresh integer wins against x. The alias still names x.
        (
            "let f x = let alias = x in let _ = x + 1 in alias () let main () = ()",
            "alias",
            Constructor::I32,
        ),
        // Unifying y with x first gives their variable root higher rank.
        (
            "let f x = let _ = (func y -> y) x in let _ = x + 1 in x () let main () = ()",
            "x",
            Constructor::I32,
        ),
    ] {
        for planner in [Planning::Guarded, Planning::Full] {
            let failure = analyze_with_ordinary(
                source,
                19,
                Some(Prelude {
                    source: "operation get : unit -> Byte !{input}",
                    revision: 91,
                    contracts: &[],
                }),
                &items,
                &mut (1 << 21),
                planner,
                Retention::Conservative,
            )
            .err()
            .unwrap();
            let start = source.rfind(callee).unwrap();
            let site = Origin {
                source: 19,
                span: start..start + callee.len(),
            };
            assert_eq!(
                failure,
                Failure::NotCallable {
                    site: site.clone(),
                    actual
                },
                "{source}"
            );
            TRIAL.set(Some((0, 1)));
            let view = failure.observation();
            assert_eq!(TRIAL.take().unwrap().0, 0);
            assert_eq!(view.stage, Stage::Check);
            assert_eq!(view.class, Class::SourceError);
            assert_eq!(view.primary, Some(site));
            assert_eq!(view.detail, Detail::NotCallable { actual });
        }
    }
}

#[test]
fn abort_then_retry_does_not_revalidate_ordinary_ids() {
    let c = case("R07");
    let (items, _) = checks::inventory("All");
    for planner in [Planning::Full, Planning::Guarded] {
        let file = parse_file(c.source).unwrap();
        let mut graph = Graph::default();
        let mut work = LIMIT;
        let build = |tx: &mut crate::types::Transaction<'_>| {
            check::command(
                tx,
                &file,
                c.source,
                1,
                &mut (0..c.source.len()),
                check::Declarations {
                    operations: None,
                    selection: Selection::Ordinary(&items),
                    contracts: &[],
                },
                Retention::Conservative,
            )
            .ok()
            .unwrap()
        };
        let stale = {
            let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
            build(&mut tx).1.ordinary
        };
        let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
        let (entry, tables) = build(&mut tx);
        let stats = tx.scheme_stats();
        tx.commit().unwrap();
        let a = Analysis {
            source: c.source,
            revision: 1,
            meta: None,
            prelude: None,
            file,
            entry,
            tables,
            graph,
            stats,
        };
        for (old, new) in stale.iter().zip(a.ordinaries()) {
            assert_eq!(old.id.index, new.id.index);
            assert_eq!(a.graph().initializer(old.id), Err(Error::InvalidHandle));
            assert!(a.ordinary(old.id).is_none());
            assert!(a.projection(old.id).is_none());
            assert!(a.binding(old.id).is_none());
        }
    }
}

#[test]
fn interleaved_projection_iterator_honors_skipped_items() {
    let a = checked("R06");
    assert_eq!(
        a.projections().nth(1).unwrap().field,
        ProjectionField::First
    );
    assert_eq!(
        a.projections().last().unwrap().field,
        ProjectionField::First
    );
}

#[test]
fn partial_initializer_effect_does_not_repeat_at_later_calls() {
    let mut a = checked("E06");
    let partial = a.definitions().next().unwrap().1.id;
    let (init, _, _) = a.graph().initializer(partial).unwrap();
    exact(&mut a.graph, init.evaluation, &[("fallback", None)]);
    let calls: Vec<_> = a
        .tables
        .stages
        .iter()
        .filter(|s| a.source()[s.span.clone()].starts_with("f "))
        .map(|s| (s.effect, s.latent))
        .collect();
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].0, calls[1].0);
    for (effect, latent) in calls {
        exact(&mut a.graph, latent, &[("call", None)]);
        exact(&mut a.graph, effect.row(), &[("call", None)]);
    }
    let mut returned = checked("E07");
    let last = returned.tables.stages.last().unwrap().result;
    let Shape::Arrow { latent, .. } = returned.graph().resolve(last.ty, &mut 512).unwrap().1 else {
        panic!()
    };
    exact(&mut returned.graph, last.evaluation, &[]);
    exact(&mut returned.graph, latent, &[("call", None)]);
}

#[test]
fn separate_folds_at_equal_types_keep_independent_callback_rows_in_both_orders() {
    let mut c = case("F14");
    for reversed in [false, true] {
        if reversed {
            c.source="let main () = let _ = Option::fold 0 (func n -> perform Fixture::call n) (perform Fixture::ints ()) in let _ = Option::fold 0 (func n -> n) (perform Fixture::ints ()) in ()";
        }
        let (items, n) = checks::inventory(c.profile);
        for p in [Planning::Full, Planning::Guarded] {
            let mut a = run(&c, &items[..n], p, &mut (1 << 21)).unwrap();
            assert_eq!(a.stage_count(), 6);
            for (i, s) in a.tables.stages.as_chunks::<3>().0.iter().enumerate() {
                let call = [("call", None)];
                exact(
                    &mut a.graph,
                    s[2].latent,
                    if (i == 0) == reversed { &call } else { &[] },
                );
            }
        }
    }
}

#[test]
fn unsuccessful_member_comparison_is_charged_before_rejection() {
    let (all, _) = checks::inventory("All");
    for p in [Planning::Full, Planning::Guarded] {
        let mut c = case("R08");
        // Both keys miss. Only the equal-length member compares four bytes.
        let mut costs = vec![];
        for src in ["let main () = Option::bad", "let main () = Option::miss"] {
            c.source = src;
            let mut work = LIMIT;
            let expected = run(&c, &all, p, &mut work).err().unwrap();
            assert!(matches!(expected, Failure::Unsupported(_)));
            let spent = LIMIT - work;
            costs.push(spent);
            assert_eq!(
                run(&c, &all, p, &mut (spent - 1)).err(),
                Some(Failure::Resource(Error::WorkLimit))
            );
            let mut exact = spent;
            assert_eq!(run(&c, &all, p, &mut exact).err(), Some(expected));
            assert_eq!(exact, 0);
        }
        assert_eq!(costs[1] - costs[0], 4);
    }
}

#[test]
fn full_integer_registry_charges_exact_work() {
    use crate::numeric::BitOp;
    let mut entries = checks::inventory("All").0.to_vec();
    for op in [
        BitOp::And,
        BitOp::Or,
        BitOp::Xor,
        BitOp::Shl,
        BitOp::Shr,
        BitOp::Popcount,
    ] {
        let start = entries.last().unwrap().origin.span.end + 1;
        entries.push(OrdinaryDeclaration {
            kind: OrdinaryKind::I32Bit(op),
            origin: Origin {
                source: 3,
                span: start..start + "I32::".len() + op.name().len(),
            },
        });
    }
    for op in [
        BitOp::And,
        BitOp::Or,
        BitOp::Xor,
        BitOp::Shl,
        BitOp::Shr,
        BitOp::Popcount,
    ] {
        let start = entries.last().unwrap().origin.span.end + 1;
        entries.push(OrdinaryDeclaration {
            kind: OrdinaryKind::U32Bit(op),
            origin: Origin {
                source: 3,
                span: start..start + "U32::".len() + op.name().len(),
            },
        });
    }
    let mut c = case("R13");
    c.source = "let main () !pure = let _ = Byte::of_i32 (I32::popcount (I32::shr 31 (-1))) in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let check = |work: &mut u32| run(&c, &entries, planner, work);
        let mut work = LIMIT;
        assert_eq!(check(&mut work).unwrap().ordinaries().len(), 17);
        let mut exact = LIMIT - work;
        assert_eq!(
            check(&mut (exact - 1)).err(),
            Some(Failure::Resource(Error::WorkLimit))
        );
        check(&mut exact).unwrap();
        assert_eq!(exact, 0);
    }
}

#[test]
fn integer_conversions_are_closed_pure_and_reject_fallible_from() {
    use crate::numeric::IntegerKind::*;
    use IntegerFunction::*;
    let kinds = [U8, I32, U32, I64, U64];
    for planner in [Planning::Full, Planning::Guarded] {
        for target in kinds {
            for source in kinds {
                let lossless = source != target
                    && source.min_value().convert(target).is_some()
                    && source.max_value().convert(target).is_some();
                for (op, accepted) in [
                    (From(source), lossless),
                    (WrappingFrom(source), source != target),
                ] {
                    let kind = OrdinaryKind::Integer(target, op);
                    let (module, name) = kind.name();
                    let src = format!("let main () !pure = let _ = {module}::{name} 0 in ()");
                    let entries = [OrdinaryDeclaration {
                        kind,
                        origin: Origin {
                            source: 2,
                            span: 0..name.len(),
                        },
                    }];
                    let mut work = LIMIT;
                    let result = analyze_with_ordinary(
                        &src,
                        1,
                        None,
                        &entries,
                        &mut work,
                        planner,
                        Retention::Conservative,
                    );
                    if !accepted {
                        assert!(
                            matches!(result, Err(Failure::InvalidHandle)),
                            "{module}::{name}"
                        );
                        continue;
                    }
                    let mut a = result.unwrap();
                    assert_eq!(a.ordinaries().next().unwrap().kind, kind);
                    let stages: Vec<_> = a
                        .file()
                        .expressions()
                        .find_map(|e| a.stages(e))
                        .unwrap()
                        .map(|(_, stage)| (stage.argument.ty, stage.latent, stage.result.ty))
                        .collect();
                    assert_eq!(stages.len(), 1, "{module}::{name}");
                    assert_eq!(
                        a.graph().resolve(stages[0].0, &mut 512).unwrap().1,
                        Shape::Integer(source),
                        "{module}::{name}"
                    );
                    assert_eq!(
                        a.graph().resolve(stages[0].2, &mut 512).unwrap().1,
                        Shape::Integer(target),
                        "{module}::{name}"
                    );
                    exact(&mut a.graph, stages[0].1, &[]);
                }
            }
        }
    }
}

#[test]
fn conversion_registry_fits_existing_limit_and_charges_exact_work() {
    use crate::numeric::IntegerKind::*;
    use IntegerFunction::*;
    let kinds = [U8, I32, U32, I64, U64];
    let mut entries = Vec::new();
    let add = |kind: OrdinaryKind, entries: &mut Vec<OrdinaryDeclaration>| {
        let (_, member) = kind.name();
        let start = entries.len() * 32;
        entries.push(OrdinaryDeclaration {
            kind,
            origin: Origin {
                source: 3,
                span: start..start + member.len(),
            },
        });
    };
    for target in kinds {
        for source in kinds {
            if source != target
                && source.min_value().convert(target).is_some()
                && source.max_value().convert(target).is_some()
            {
                add(OrdinaryKind::Integer(target, From(source)), &mut entries);
            }
        }
    }
    for target in kinds {
        for source in kinds {
            if source != target {
                add(
                    OrdinaryKind::Integer(target, WrappingFrom(source)),
                    &mut entries,
                );
            }
        }
    }
    assert_eq!(entries.len(), 27);
    let selected = &entries[..17];
    let src = "let main () !pure = let _ = I32::from_u8 255 in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let check = |items: &[OrdinaryDeclaration], work: &mut u32| {
            analyze_with_ordinary(src, 1, None, items, work, planner, Retention::Conservative)
        };
        let mut work = LIMIT;
        let a = check(selected, &mut work).unwrap();
        assert_eq!(a.ordinaries().len(), 17);
        let exact = LIMIT - work;
        assert_eq!(
            check(selected, &mut (exact - 1)).err(),
            Some(Failure::Resource(Error::WorkLimit))
        );
        let mut remaining = exact;
        check(selected, &mut remaining).unwrap();
        assert_eq!(remaining, 0);
        let mut over = LIMIT;
        assert_eq!(
            check(&entries[..18], &mut over).err(),
            Some(Failure::InvalidHandle)
        );
    }
}

#[test]
fn validate_selected_ordinary_count_and_work_before_spelling() {
    let mut table = SourceTable::new(crate::lookup::MODULE_LIMITS);
    let name = "I32::from_u8";
    let entry = OrdinaryDeclaration {
        kind: OrdinaryKind::Integer(
            crate::numeric::IntegerKind::I32,
            IntegerFunction::From(crate::numeric::IntegerKind::U8),
        ),
        origin: Origin {
            source: table.push_auxiliary(name).unwrap(),
            span: 0..name.len(),
        },
    };
    let items = vec![entry; ordinary::MAX_ORDINARY + 1];
    let validate = |n, work: &mut u32| {
        validate_source_selection(&table, SourceSelection::Ordinary(&items[..n]), work)
    };
    assert_eq!(validate(items.len(), &mut 0), Err(Failure::InvalidHandle));
    assert_eq!(
        validate(1, &mut 0),
        Err(Failure::Resource(Error::WorkLimit))
    );
    let mut work = 1;
    validate(1, &mut work).unwrap();
    assert_eq!(work, 0);
}

#[test]
fn byte_ranges_and_conversions_share_the_selected_registry() {
    use crate::numeric::IntegerKind::{I32, U64, U8};
    let entries = [
        OrdinaryKind::Range(ordinary::RangeOp::StringBytes),
        OrdinaryKind::Range(ordinary::RangeOp::BytesGet),
        OrdinaryKind::OptionFold,
        OrdinaryKind::Integer(I32, IntegerFunction::From(U8)),
        OrdinaryKind::Integer(U64, IntegerFunction::From(U8)),
        OrdinaryKind::Integer(U8, IntegerFunction::WrappingFrom(I32)),
    ];
    let declarations: Vec<_> = entries
        .into_iter()
        .enumerate()
        .map(|(i, kind)| {
            let start = i * 32;
            let (module, member) = kind.name();
            OrdinaryDeclaration {
                kind,
                origin: Origin {
                    source: 2,
                    span: start..start + module.len() + 2 + member.len(),
                },
            }
        })
        .collect();
    let source = r#"let main () !pure =
        let byte = Bytes::get (String::bytes "Â") 0 in
        let n = Option::fold 0 I32::from_u8 byte in
        let _ = U64::from_u8 (U8::wrapping_from_i32 n) in ()"#;
    for planner in [Planning::Guarded, Planning::Full] {
        let a = analyze_with_ordinary(
            source,
            1,
            None,
            &declarations,
            &mut { LIMIT },
            planner,
            Retention::Conservative,
        )
        .unwrap();
        assert!(a.ordinaries().map(|d| d.kind).eq(entries));
    }
}
