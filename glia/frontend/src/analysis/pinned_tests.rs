use super::*;
use crate::{
    faults::{DELTA, PEAK, TRIAL},
    ir,
    types::{Graph, Row, RowExpr, Shape, Ty},
};

const SCHEMES: &str =
    include_str!("../../tests/fixtures/collections/preludes/collections.schemes.tsv");
const PRELUDE: &str = include_str!("../../tests/fixtures/collections/preludes/collections.prelude");
const LIMIT: u32 = 1 << 21;

pub(super) fn declarations() -> [PinnedDeclaration; 4] {
    [
        (PinnedKind::ListMap, "List::map"),
        (PinnedKind::ListFold, "List::fold"),
        (PinnedKind::MapGet, "Map::get"),
        (PinnedKind::MapUpdate, "Map::update"),
    ]
    .map(|(kind, name)| {
        let start = SCHEMES.find(name).unwrap();
        PinnedDeclaration {
            kind,
            origin: Origin {
                source: 7,
                span: start..start + name.len(),
            },
        }
    })
}

fn run<'a>(
    source: &'a str,
    declarations: &[PinnedDeclaration],
    planner: Planning,
) -> Result<Analysis<'a>, Failure> {
    let mut work = LIMIT;
    analyze_with_pinned(
        source,
        1,
        Some(Prelude {
            source: PRELUDE,
            revision: 9,
            contracts: &[],
        }),
        declarations,
        &mut work,
        planner,
        Retention::Conservative,
    )
}

fn arrow(g: &Graph, ty: Ty, work: &mut u32) -> (Ty, Row, Ty) {
    let Shape::Arrow {
        argument,
        latent,
        result,
    } = g.resolve(ty, work).unwrap().1
    else {
        panic!("expected arrow")
    };
    (argument, latent, result)
}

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
fn schemes_match_the_pinned_collection_signatures() {
    let declarations = declarations();
    let a = run("let main () = ()", &declarations, Planning::Guarded).unwrap();
    let g = a.graph();
    let mut work = LIMIT;
    let shape = |work: &mut u32, ty| g.resolve(ty, work).unwrap().1;
    for item in a.pinneds() {
        let (judgment, origin, _) = g.initializer(item.id).unwrap();
        assert_eq!(origin, item.origin);
        let (first, top_latent, rest) = arrow(g, judgment.ty, &mut work);
        assert_eq!(top_latent, judgment.evaluation);
        match item.kind {
            PinnedKind::ListMap => {
                let (a_ty, e, b_ty) = arrow(g, first, &mut work);
                assert_eq!(shape(&mut work, a_ty), Shape::Variable);
                assert_eq!(shape(&mut work, b_ty), Shape::Variable);
                assert_ne!(a_ty, b_ty);
                assert!(matches!(g.inspect(e, &mut work).unwrap(), RowExpr::Unknown));
                let (list_a, apply_latent, list_b) = arrow(g, rest, &mut work);
                assert_eq!(shape(&mut work, list_a), Shape::List(a_ty));
                assert_eq!(shape(&mut work, list_b), Shape::List(b_ty));
                assert_eq!(apply_latent, e);
            }
            PinnedKind::ListFold => {
                let (s, step_latent, step_body) = arrow(g, first, &mut work);
                assert_eq!(step_latent, judgment.evaluation);
                let (a_ty, e, result_s) = arrow(g, step_body, &mut work);
                assert_eq!(shape(&mut work, s), Shape::Variable);
                assert_eq!(shape(&mut work, a_ty), Shape::Variable);
                assert_eq!(result_s, s);
                assert!(matches!(g.inspect(e, &mut work).unwrap(), RowExpr::Unknown));
                let (seed, seed_latent, apply) = arrow(g, rest, &mut work);
                assert_eq!(seed, s);
                assert_eq!(seed_latent, judgment.evaluation);
                let (list_a, apply_latent, result_s) = arrow(g, apply, &mut work);
                assert_eq!(shape(&mut work, list_a), Shape::List(a_ty));
                assert_eq!(result_s, s);
                assert_eq!(apply_latent, e);
            }
            PinnedKind::MapGet => {
                // The key is the first argument's variable; no string default.
                assert_eq!(shape(&mut work, first), Shape::Variable);
                let (map, lookup_latent, option) = arrow(g, rest, &mut work);
                assert_eq!(lookup_latent, judgment.evaluation);
                let Shape::Map(k, v) = shape(&mut work, map) else {
                    panic!()
                };
                assert_eq!(k, first);
                assert_eq!(shape(&mut work, v), Shape::Variable);
                assert_eq!(shape(&mut work, option), Shape::Option(v));
            }
            PinnedKind::MapUpdate => {
                assert_eq!(shape(&mut work, first), Shape::Variable);
                let (callback, update_latent, apply) = arrow(g, rest, &mut work);
                assert_eq!(update_latent, judgment.evaluation);
                let (arg, e, result) = arrow(g, callback, &mut work);
                let Shape::Option(v) = shape(&mut work, arg) else {
                    panic!()
                };
                assert_eq!(shape(&mut work, v), Shape::Variable);
                assert_eq!(result, arg);
                assert!(matches!(g.inspect(e, &mut work).unwrap(), RowExpr::Unknown));
                let (map, apply_latent, result_map) = arrow(g, apply, &mut work);
                let Shape::Map(k, value) = shape(&mut work, map) else {
                    panic!()
                };
                assert_eq!(k, first);
                assert_eq!(value, v);
                assert_eq!(result_map, map);
                assert_eq!(apply_latent, e);
            }
        }
    }
}

#[test]
fn declarations_keep_explicit_origins_births_and_aliases() {
    let declarations = declarations();
    let source = "let main () = ()";
    let a = run(source, &declarations, Planning::Guarded).unwrap();
    let foreign = run(source, &declarations, Planning::Guarded).unwrap();
    TRIAL.set(Some((0, 0)));
    assert_eq!(a.pinneds().len(), declarations.len());
    for (index, (item, declaration)) in a.pinneds().zip(&declarations).enumerate() {
        assert_eq!(item.id.index as usize, index);
        assert_eq!(item.kind, declaration.kind);
        assert_eq!(item.origin, &declaration.origin);
        assert_eq!(a.pinned(item.id), Some(item));
        assert!(a.binding(item.id).is_none());
        assert_eq!(a.graph().initializer(item.id).unwrap().1, item.origin);
        assert!(a.pinned(foreign.pinneds().nth(index).unwrap().id).is_none());
    }
    for binding in a.bindings() {
        assert!(a.pinned(binding.id).is_none());
    }
    assert_eq!(TRIAL.take().unwrap().0, 0);

    let alias_source = "let m = List::map let main () = ()";
    let a = run(alias_source, &declarations, Planning::Guarded).unwrap();
    let target = a
        .pinneds()
        .find(|item| item.kind == PinnedKind::ListMap)
        .unwrap()
        .id;
    let alias = a
        .bindings()
        .iter()
        .find(|b| matches!(b.kind, BindingKind::Alias(_)))
        .unwrap();
    assert_eq!(alias.kind, BindingKind::Alias(target));
    assert_eq!(a.graph().initializer(alias.id).unwrap().2, Some(target));
    assert!(a.pinned(alias.id).is_none());
    assert_eq!(a.pinned(target).unwrap().kind, PinnedKind::ListMap);
}

#[test]
fn invalid_profiles_and_unselected_names_are_rejected() {
    let declarations = declarations();
    let mut reversed = declarations.clone();
    reversed[3].origin.span.start = 999;
    let mut duplicate_kind = declarations.clone();
    duplicate_kind[3].kind = declarations[0].kind;
    let mut duplicate_origin = declarations.clone();
    duplicate_origin[3].origin = declarations[0].origin.clone();
    let mut five = declarations.to_vec();
    five.push(declarations[0].clone());
    let bad_source = "let main () = missing";
    for planner in [Planning::Full, Planning::Guarded] {
        for bad in [&reversed[..], &duplicate_kind, &duplicate_origin, &five] {
            assert_eq!(
                run(bad_source, bad, planner).err(),
                Some(Failure::InvalidHandle)
            );
        }
    }
    let mut other_revision = declarations.clone();
    other_revision[3].origin.source += 1;
    run("let main () = ()", &other_revision, Planning::Guarded).unwrap();

    let source = "let main () = let _ = Map::get \"k\" {\"k\": 1} in ()";
    let Failure::Unsupported(origin) = run(source, &[], Planning::Guarded).err().unwrap() else {
        panic!()
    };
    assert_eq!(&source[origin.span], "Map::get");
    assert!(matches!(
        run(source, &declarations[..2], Planning::Guarded),
        Err(Failure::Unsupported(_))
    ));
    let only = [declarations[2].clone()];
    let a = run(source, &only, Planning::Guarded).unwrap();
    assert_eq!(a.pinneds().len(), 1);
    assert_eq!(a.pinneds().next().unwrap().kind, PinnedKind::MapGet);
}

#[test]
fn independent_uses_freshen_types_and_rows_while_partials_stay_weak() {
    let declarations = declarations();
    for planner in [Planning::Full, Planning::Guarded] {
        let source = "let main () = let a = List::map (func x -> x) [\"a\"] in \
                      let b = List::map (func x -> x) [1] in ()";
        let a = run(source, &declarations, planner).unwrap();
        let g = a.graph();
        let mut work = LIMIT;
        let mut results = Vec::new();
        let mut instances = Vec::new();
        for expr in a.file().expressions() {
            let Expression::Apply(callee, _) = expr.kind() else {
                continue;
            };
            if &source[callee.span()] != "List::map" {
                continue;
            }
            let Shape::List(element) = g
                .resolve(a.fact(expr).unwrap().judgment.ty, &mut work)
                .unwrap()
                .1
            else {
                panic!()
            };
            results.push(g.resolve(element, &mut work).unwrap().1);
            let reference = a.fact(callee).unwrap().reference.unwrap();
            let instance = g.instance(reference).unwrap();
            assert_eq!(
                a.pinned(instance.binding).unwrap().kind,
                PinnedKind::ListMap
            );
            instances.push(reference);
        }
        assert_eq!(results, [Shape::String, Shape::I32]);
        assert_ne!(instances[0], instances[1]);

        let effects = "let writer x = let _ = perform emit x in x\n\
            let main () = let _ = List::map (func x -> x) [1] in \
            let _ = List::map writer [1] in ()";
        let mut work = LIMIT;
        let mut a = analyze_with_pinned(
            effects,
            1,
            Some(Prelude {
                source: "operation emit : i32 -> unit !{output}",
                revision: 9,
                contracts: &[],
            }),
            &declarations,
            &mut work,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let rows: Vec<_> = a
            .file()
            .expressions()
            .filter_map(|expr| {
                let Expression::Apply(callee, _) = expr.kind() else {
                    return None;
                };
                (&effects[callee.span()] == "List::map"
                    && a.stages(expr).is_some_and(|s| s.len() == 2))
                .then(|| a.effect(expr).unwrap().row())
            })
            .collect();
        assert_eq!(rows.len(), 2);
        exact(&mut a.graph, rows[0], &[]);
        exact(&mut a.graph, rows[1], &[("output", None)]);
    }

    for (source, bad) in [
        (
            "let visit = List::map (func x -> x) let main () = let _ = visit [\"a\"] in visit [1]",
            "[1]",
        ),
        (
            "let fold = List::fold (func acc x -> acc) let main () = let _ = fold 0 [1] in fold \"seed\" [\"a\"]",
            "\"seed\"",
        ),
    ] {
        for planner in [Planning::Full, Planning::Guarded] {
            let Err(Failure::Mismatch { site, .. }) = run(source, &declarations, planner) else {
                panic!("{source}")
            };
            assert_eq!(&source[site.span], bad);
            assert_eq!(site.source, 1);
        }
    }
    for source in [
        "let visit = List::map (func x -> x) let main () = let _ = visit [\"a\"] in let _ = visit [\"b\"] in ()",
        "let fold = List::fold (func acc x -> acc) let main () = let _ = fold 0 [1] in let _ = fold 1 [2] in ()",
    ] {
        for planner in [Planning::Full, Planning::Guarded] {
            run(source, &declarations, planner).unwrap();
        }
    }
}

#[test]
fn checked_ir_rejects_pinned_names_as_unsupported() {
    let declarations = declarations();
    for planner in [Planning::Full, Planning::Guarded] {
        let source = "let f = List::map let main () = ()";
        let a = run(source, &declarations, planner).unwrap();
        let start = source.find("List::map").unwrap();
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(origin)) if origin.span == (start..start + "List::map".len())
        ));
        let unused = run("let main () = ()", &declarations, planner).unwrap();
        assert!(ir::Program::build(&unused, &mut 10000).is_ok());
    }
}

#[test]
fn unused_inventory_requests_and_exact_work() {
    let declarations = declarations();
    let source = "let main () = ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let check = |work: &mut u32| {
            analyze_with_pinned(
                source,
                1,
                None,
                &declarations,
                work,
                planner,
                Retention::Conservative,
            )
        };
        let mut work = LIMIT;
        DELTA.set(0);
        PEAK.set(0);
        TRIAL.set(Some((0, 0)));
        let a = check(&mut work).unwrap();
        let retained = DELTA.get();
        let requests = TRIAL.get().unwrap().0;
        assert_eq!(a.pinneds().len(), 4);
        drop(a);
        TRIAL.set(None);
        assert_eq!(DELTA.get(), 0);
        let cost = LIMIT - work;
        let peak = PEAK.get();
        println!("pinned inventory {planner:?} work={cost} requests={requests} peak={peak} retained={retained}");
        assert_eq!(
            check(&mut (cost - 1)).err(),
            Some(Failure::Resource(Error::WorkLimit))
        );
        let mut exact = cost;
        check(&mut exact).unwrap();
        assert_eq!(exact, 0);
    }
}

#[test]
fn folded_and_updated_calls_propagate_callback_effects() {
    let declarations = declarations();
    let cases = [
        (
            include_str!("../../tests/fixtures/collections/programs/fold-order.glia"),
            "List::fold",
            3,
            &[("call", None), ("step", None)][..],
        ),
        (
            include_str!("../../tests/fixtures/collections/programs/map-update-failure.glia"),
            "Map::update",
            3,
            &[("fail", Some("WriteError"))][..],
        ),
    ];
    for planner in [Planning::Full, Planning::Guarded] {
        for (source, callee_name, arity, expected) in cases {
            let mut a = run(source, &declarations, planner).unwrap();
            let rows: Vec<_> = a
                .file()
                .expressions()
                .filter_map(|expr| {
                    let Expression::Apply(callee, _) = expr.kind() else {
                        return None;
                    };
                    (&source[callee.span()] == callee_name
                        && a.stages(expr).is_some_and(|s| s.len() == arity))
                    .then(|| a.effect(expr).unwrap().row())
                })
                .collect();
            assert_eq!(rows.len(), 1, "{callee_name}");
            exact(&mut a.graph, rows[0], expected);
        }
    }
}

#[test]
fn checked_ir_pinned_names_use_source_spans_and_exact_registration() {
    let declarations = declarations();
    for planner in [Planning::Full, Planning::Guarded] {
        for (source, name) in [
            ("let main () = let _ = List::map in ()", "List::map"),
            (
                "let f = List::map let unused = f let main () = ()",
                "List::map",
            ),
            (
                "let main () = let unused = Map::update in ()",
                "Map::update",
            ),
            (
                "let f x = x let main () = let _ = f List::fold in ()",
                "List::fold",
            ),
        ] {
            let start = source.find(name).unwrap();
            let site = Origin {
                source: 1,
                span: start..start + name.len(),
            };
            let a = run(source, &declarations, planner).unwrap();
            assert_eq!(
                ir::Program::build(&a, &mut 10000).err(),
                Some(ir::Failure::Unsupported(site)),
                "{source}"
            );
        }

        let source = "let f = List::map let main () = ()";
        let start = source.find("List::map").unwrap();
        let site = Origin {
            source: 1,
            span: start..start + "List::map".len(),
        };
        let mut a = run(source, &declarations, planner).unwrap();
        let other = run(source, &declarations, planner).unwrap();
        a.tables.pinned[0].id = other.pinneds().next().unwrap().id;
        assert_eq!(
            ir::Program::build(&a, &mut 10000).err(),
            Some(ir::Failure::InconsistentAnalysis(site.clone()))
        );

        let mut a = run(source, &declarations, planner).unwrap();
        a.tables.pinned[0].declaration.origin.source += 1;
        assert_eq!(
            ir::Program::build(&a, &mut 10000).err(),
            Some(ir::Failure::InconsistentAnalysis(site.clone()))
        );

        let mut a = run(source, &declarations, planner).unwrap();
        a.tables.pinned.clear();
        assert_eq!(
            ir::Program::build(&a, &mut 10000).err(),
            Some(ir::Failure::InconsistentAnalysis(site))
        );

        let a = run(source, &declarations, planner).unwrap();
        let cost = (a.bindings().len() + 2 * a.file().expression_count()) as u32;
        assert_eq!(
            ir::Program::build(&a, &mut (cost - 1)).err(),
            Some(ir::Failure::WorkLimit)
        );
        let mut work = cost;
        TRIAL.set(Some((0, 1)));
        let result = ir::Program::build(&a, &mut work).err();
        TRIAL.set(None);
        assert_eq!(result, Some(ir::Failure::Allocation));
    }
}
