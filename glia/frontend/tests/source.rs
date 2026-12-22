use glia_frontend::{
    analysis::{analyze, analyze_with_planning, Analysis, BindingKind, Failure},
    types::{Error, JoinSource, Planning, Row, RowExpr, Shape, Ty},
    DiagnosticKind, Expression,
};

const ID: &str = include_str!("fixtures/identity.glia");
const UNIT: &str = include_str!("../../../tests/glia/conformance/m1/unit-main.glia");

fn shape(a: &Analysis<'_>, ty: Ty) -> Shape {
    a.graph().resolve(ty, &mut 32).unwrap().1
}

fn empty(a: &Analysis<'_>, row: Row) {
    let RowExpr::Fixed(mut labels, _) = a.graph().inspect(row, &mut 1).unwrap() else {
        panic!("expected an inferred empty row")
    };
    assert!(labels.next().is_none());
}

fn arrow(a: &Analysis<'_>, ty: Ty) -> (Ty, Ty) {
    let Shape::Arrow {
        argument,
        latent,
        result,
    } = shape(a, ty)
    else {
        panic!("not an arrow")
    };
    empty(a, latent);
    (argument, result)
}

#[test]
fn identity_and_unit_command_have_source_derived_judgments() {
    for source in [ID, UNIT] {
        for full in [false, true] {
            let mut work = 4096;
            let a = if full {
                analyze_with_planning(source, 19, &mut work, Planning::Full)
            } else {
                analyze(source, 19, &mut work)
            }
            .unwrap();
            assert_eq!(a.source(), source);
            assert_eq!(a.revision(), 19);
            let graph = a.graph();
            let mut defs = a.file().definitions();
            let main = defs.next_back().unwrap();
            let (entry, origin, _) = graph.initializer(a.entry()).unwrap();
            assert_eq!(origin.source, 19);
            assert_eq!(origin.span, main.binder.span);
            empty(&a, entry.evaluation);
            let (parameter, result) = arrow(&a, entry.ty);
            assert_eq!(shape(&a, parameter), Shape::Unit);
            assert_eq!(shape(&a, result), Shape::Unit);
            let body = a.fact(main.body).unwrap();
            empty(&a, body.judgment.evaluation);
            assert_eq!(body.judgment.ty, result);
            let stats = a.stats();
            assert_eq!(
                stats.guard_attempts as usize,
                if full { 0 } else { 1 + defs.len() }
            );
            assert_eq!(stats.guard_fallbacks, 0);
            println!(
                "source={} full={full} work={} stats={stats:?}",
                source.len(),
                4096 - work
            );
            for b in a.bindings() {
                println!(
                    "{} {:?} {:?}",
                    &source[b.span.clone()],
                    b.span,
                    b.allocation
                );
            }
            if source == UNIT {
                assert!(matches!(main.body.kind(), Expression::Unit));
                continue;
            }

            let id = defs.next().unwrap();
            let (definition, id_binding) = a.definitions().next().unwrap();
            assert_eq!(definition.span, id.span);
            assert_eq!(body.scope, Some(id_binding.id));
            assert_eq!(id_binding.span, id.binder.span);
            assert!(matches!(id_binding.kind, BindingKind::Function { .. }));
            let x = a.parameters(id_binding.id).unwrap()[0].binding.unwrap();
            let x_fact = a.fact(id.body).unwrap();
            assert_eq!(x_fact.scope, Some(x));
            let x_use = graph.instance(x_fact.reference.unwrap()).unwrap();
            assert_eq!(x_use.binding, x);
            assert_eq!(x_use.origin.span, id.body.span());
            let scheme = graph.initializer(id_binding.id).unwrap().0;
            let (arg, ret) = arrow(&a, scheme.ty);
            assert_eq!(arg, ret);
            assert_eq!(arg, x_use.ty);
            assert_eq!(shape(&a, arg), Shape::Variable);
            empty(&a, x_fact.judgment.evaluation);

            let Expression::Let(discard, tail) = main.body.kind() else {
                panic!()
            };
            assert_eq!(
                a.binding(body.binding.unwrap()).unwrap().span,
                discard.binder.span
            );
            let mut first = None;
            for (expr, expected) in [(discard.body, Shape::I32), (tail, Shape::Unit)] {
                let Expression::Apply(name, args) = expr.kind() else {
                    panic!()
                };
                let fact = a.fact(expr).unwrap();
                let (_, call) = a.stages(expr).unwrap().next().unwrap();
                let callee = a.fact(name).unwrap();
                assert_eq!(call.callee, callee.judgment);
                assert_eq!(
                    call.argument,
                    a.fact(args.iter().next().unwrap()).unwrap().judgment
                );
                let instance = graph.instance(callee.reference.unwrap()).unwrap();
                assert_eq!(instance.origin.source, 19);
                assert_eq!(instance.origin.span, name.span());
                assert_eq!(instance.binding, id_binding.id);
                assert_eq!(callee.scope, Some(id_binding.id));
                assert_eq!(instance.ty, call.callee.ty);
                let (arg, ret) = arrow(&a, instance.ty);
                assert_eq!(arg, ret);
                assert_eq!(shape(&a, arg), expected);
                assert_eq!(shape(&a, call.argument.ty), expected);
                assert_eq!(shape(&a, fact.judgment.ty), expected);
                for row in [
                    call.callee.evaluation,
                    call.argument.evaluation,
                    call.latent,
                    fact.judgment.evaluation,
                ] {
                    empty(&a, row);
                }
                assert!(graph
                    .joins()
                    .iter()
                    .any(|j| j.right.source() == JoinSource::Call(instance.id)));
                if let Some((id, ty)) = first {
                    assert_ne!(instance.id, id);
                    assert_ne!(arg, ty);
                }
                first = Some((instance.id, arg));
                println!(
                    "call {:?} {} -> {expected:?}",
                    expr.span(),
                    &source[expr.span()]
                );
            }
        }
    }
}

#[test]
fn lookups_are_revision_local_and_read_only() {
    let a = analyze(ID, 1, &mut 4096).unwrap();
    let b = analyze(ID, 2, &mut 4096).unwrap();
    assert!(b
        .fact(a.file().definitions().next().unwrap().body)
        .is_none());
    assert!(b.binding(a.entry()).is_none());
    let judgment = a.graph().initializer(a.entry()).unwrap().0;
    for (graph, mut work, expected) in [
        (a.graph(), 0, Error::WorkLimit),
        (b.graph(), 16, Error::InvalidHandle),
    ] {
        assert_eq!(graph.resolve(judgment.ty, &mut work), Err(expected.clone()));
        assert_eq!(
            graph.inspect(judgment.evaluation, &mut work).err(),
            Some(expected)
        );
    }
    arrow(&a, judgment.ty);
}

#[test]
fn direct_alias_inherits_the_scheme_but_a_computed_value_is_weak() {
    let src = "let id x = x let main () = let f = (id) in let _ = f 1 in f ()";
    let a = analyze(src, 1, &mut 4096).unwrap();
    let alias = a
        .bindings()
        .iter()
        .find(|b| &src[b.span.clone()] == "f")
        .unwrap();
    let BindingKind::Alias(target) = alias.kind else {
        panic!()
    };
    assert_eq!(a.graph().initializer(alias.id).unwrap().2, Some(target));
    let src = "let id x = x let main () = let f = id id in let _ = f 1 in f ()";
    assert!(matches!(
        analyze(src, 1, &mut 4096),
        Err(Failure::Mismatch { .. })
    ));
}

#[test]
fn deep_grouping_and_nested_lets_use_a_bounded_native_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            for expr in [
                format!("{}(){}", "(".repeat(12000), ")".repeat(12000)),
                format!("{}()", "let _ = () in ".repeat(6000)),
            ] {
                let src = format!("let main () = {expr}");
                let a = analyze(&src, 7, &mut 1_000_000).unwrap();
                let body = a.file().definitions().next().unwrap().body;
                assert_eq!(shape(&a, a.fact(body).unwrap().judgment.ty), Shape::Unit);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn parser_and_occurs_errors_do_not_become_resource_failures() {
    assert!(
        matches!(analyze("let main () = ", 3, &mut 0), Err(Failure::Parse{revision:3,diagnostic}) if diagnostic.kind==DiagnosticKind::Syntax)
    );
    assert!(matches!(
        analyze("let omega x = x x let main () = ()", 4, &mut 4096),
        Err(Failure::InfiniteType(_))
    ));
}
