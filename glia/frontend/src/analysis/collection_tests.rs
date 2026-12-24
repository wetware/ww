use super::*;
#[path = "../../tests/fixtures/collections_cases.rs"]
mod bandung_cases;
use crate::{
    faults::TRIAL,
    ir,
    types::{JoinSource, Planning, Shape},
};

const SCHEMES: &str =
    include_str!("../../tests/fixtures/collections/preludes/collections.schemes.tsv");
const PRELUDE: &str = include_str!("../../tests/fixtures/collections/preludes/collections.prelude");
const LIMIT: u32 = 1 << 21;

fn declarations() -> [PinnedDeclaration; 4] {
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

fn run<'a>(source: &'a str, planner: Planning) -> Analysis<'a> {
    let mut work = LIMIT;
    analyze_with_pinned(
        source,
        1,
        Some(Prelude {
            source: PRELUDE,
            revision: 9,
        }),
        &declarations(),
        &mut work,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn call_expr<'a>(a: &'a Analysis<'a>, source: &str, callee: &str, arity: usize) -> Expr<'a> {
    a.file()
        .expressions()
        .find(|expr| {
            let Expression::Apply(callee_expr, _) = expr.kind() else {
                return false;
            };
            &source[callee_expr.span()] == callee
                && a.stages(*expr).is_some_and(|stages| stages.len() == arity)
        })
        .unwrap_or_else(|| panic!("missing {callee} arity {arity}"))
}

fn expr_at<'a>(a: &'a Analysis<'a>, span: &Span) -> Expr<'a> {
    a.file()
        .expressions()
        .find(|expr| &expr.span() == span)
        .unwrap()
}

#[test]
fn collection_arguments_and_invocation_join_chain_are_exact() {
    let source =
        "let main () = let _ = List::map (func x -> let _ = perform Fixture::call x in x) [1] in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let a = run(source, planner);
        let expr = call_expr(&a, source, "List::map", 2);
        let Expression::Apply(callee, syntax_args) = expr.kind() else {
            panic!()
        };
        let expected_args: Vec<_> = syntax_args.iter().collect();
        let stages: Vec<_> = a
            .stages(expr)
            .unwrap()
            .map(|(_, application)| application)
            .collect();
        let call = a.collection(expr).unwrap();
        assert_eq!(call.expr.index(), expr.index());
        assert_eq!(call.span, expr.span());
        assert_eq!(call.declaration.kind, PinnedKind::ListMap);
        assert_eq!(call.declaration.id, a.pinneds().next().unwrap().id);
        assert_eq!(call.declaration.origin, a.pinneds().next().unwrap().origin);
        assert_eq!(call.prefix, a.effect(expr).unwrap());
        assert_eq!(call.arguments.len(), 2);
        assert!(call.arguments.get(usize::MAX).is_none());
        let collected: Vec<_> = call.arguments.clone().collect();
        assert_eq!(collected.len(), 2);
        let mut backwards = call.arguments.clone();
        assert_eq!(
            backwards.next_back().unwrap().expression.index(),
            expected_args[1].index()
        );
        assert_eq!(backwards.len(), 1);
        for (index, argument) in collected.iter().enumerate() {
            assert_eq!(argument.expression.index(), expected_args[index].index());
            assert_eq!(argument.span, expected_args[index].span());
            assert_eq!(
                argument.judgment,
                a.fact(expected_args[index]).unwrap().judgment
            );
            assert_eq!(argument.effect, a.effect(expected_args[index]).unwrap());
            assert!(std::ptr::eq(argument.application, stages[index]));
            assert_eq!(argument.prefix, stages[index].effect);
            assert_eq!(argument.application.argument, argument.judgment);
            assert_eq!(
                argument.application.result.evaluation,
                argument.application.effect.row()
            );
            let JoinSource::Join { index: outer, .. } = argument.application.effect.source() else {
                panic!()
            };
            let outer = &a.graph().joins()[outer as usize];
            assert_eq!(outer.result, argument.prefix);
            assert_eq!(outer.origin.span, argument.application.span);
            assert_eq!(outer.right.row(), argument.application.latent);
            let JoinSource::Join { index: inner, .. } = outer.left.source() else {
                panic!()
            };
            let inner = &a.graph().joins()[inner as usize];
            assert_eq!(inner.result, outer.left);
            assert_eq!(inner.origin, outer.origin);
            let expected_left = if index == 0 {
                a.fact(callee).unwrap().effect
            } else {
                collected[index - 1].prefix
            };
            assert_eq!(inner.left, expected_left);
            assert_eq!(inner.right, argument.effect);
        }
        assert_eq!(collected[0].prefix, stages[0].effect);
        assert_eq!(collected[1].prefix, call.prefix);
        assert_eq!(
            collected[1].application.result,
            a.fact(expr).unwrap().judgment
        );

        let invocation = call.invocation.unwrap();
        assert!(std::ptr::eq(invocation.application, stages[1]));
        let JoinSource::Join { index, .. } = invocation.application.effect.source() else {
            panic!()
        };
        assert!(std::ptr::eq(
            invocation.join,
            &a.graph().joins()[index as usize]
        ));
        assert_eq!(invocation.join.result, invocation.prefix);
        assert_eq!(invocation.prefix, call.prefix);
        assert_eq!(invocation.join.result, a.effect(expr).unwrap());
        assert_eq!(invocation.latent_effect, invocation.join.right);
        assert_eq!(
            invocation.latent_effect.row(),
            invocation.application.latent
        );
        let JoinSource::Join { index: inner, .. } = invocation.join.left.source() else {
            panic!()
        };
        let inner = &a.graph().joins()[inner as usize];
        assert_eq!(inner.result, invocation.join.left);
        assert_eq!(inner.origin, invocation.join.origin);
        assert_eq!(inner.left, collected[0].prefix);
        assert_eq!(inner.right, collected[1].effect);

        let callback = call.callback.unwrap();
        assert_eq!(callback.kind, CallbackKind::Map);
        assert_eq!(callback.order, CallbackOrder::ListHeadFirst);
        assert_eq!(callback.count, CallbackCount::ZeroWhenEmpty);
        assert_eq!(callback.stop, CallbackStop::None);
        assert_eq!(callback.expression.index(), expected_args[0].index());
        assert_eq!(callback.span, expected_args[0].span());
        assert_eq!(
            callback.construction.expression.index(),
            expected_args[0].index()
        );
        assert_eq!(callback.construction.judgment, collected[0].judgment);
        assert_eq!(callback.construction.effect, collected[0].effect);
        assert_eq!(callback.construction.prefix, collected[0].prefix);
        assert!(std::ptr::eq(
            callback.construction.application,
            collected[0].application
        ));
        assert_eq!(callback.latent, invocation.latent_effect.row());
        assert_eq!(callback.result.evaluation, callback.latent);
        assert_eq!(callback.parameters.len(), 1);
        let parameter = callback.parameters.get(0).unwrap();
        assert_eq!(parameter.role, CallbackArgumentRole::Item);
        assert!(parameter.formal.is_some());
        let parameter_span = parameter.span.clone().unwrap();
        assert_eq!(&source[parameter_span], "x");
        let Shape::Arrow { argument, .. } = a
            .graph()
            .shape(a.fact(expected_args[0]).unwrap().judgment.ty)
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(parameter.ty, argument);
        let body = match callback.target {
            CallbackTarget::Literal {
                expression,
                span,
                body,
                parameters,
            } => {
                assert_eq!(expression.index(), expected_args[0].index());
                assert_eq!(span, expected_args[0].span());
                assert_eq!(parameters.get(0), Some(parameter.clone()));
                body
            }
            _ => panic!(),
        };
        assert_eq!(
            a.graph().shape(callback.result.ty),
            a.graph().shape(a.fact(body).unwrap().judgment.ty)
        );
        assert_eq!(callback.result.evaluation, callback.latent);

        assert_eq!(callback.sites.len(), 1);
        assert!(callback.sites.get(usize::MAX).is_none());
        let site = callback.sites.get(0).unwrap();
        let perform = a
            .file()
            .expressions()
            .find(|expr| {
                matches!(expr.kind(), Expression::Perform(..))
                    && &source[expr.span()] == "perform Fixture::call x"
            })
            .unwrap();
        assert_eq!(site.expression.index(), perform.index());
        assert_eq!(site.span, perform.span());
        assert_eq!(site.effect, a.effect(perform).unwrap());
        assert_eq!(
            site.operation as *const OperationUse,
            a.performed(perform).unwrap() as *const OperationUse
        );
        assert_eq!(site.prefix, site.effect);
        let JoinSource::Join { index, .. } = site.effect.source() else {
            panic!()
        };
        assert!(std::ptr::eq(site.join, &a.graph().joins()[index as usize]));
        let mut sites = callback.sites.clone();
        assert_eq!(sites.next().unwrap().expression.index(), perform.index());
        assert_eq!(sites.len(), 0);
        let mut sites = callback.sites.clone();
        assert_eq!(
            sites.next_back().unwrap().expression.index(),
            perform.index()
        );
        assert_eq!(sites.len(), 0);
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(origin)) if origin.span == expr.span()
        ));
    }
}

#[test]
fn partial_calls_map_get_and_map_update_callback_boundaries_are_exact() {
    for planner in [Planning::Full, Planning::Guarded] {
        let partial = "let main () = let _ = List::map (func x -> x) in ()";
        let a = run(partial, planner);
        let expr = call_expr(&a, partial, "List::map", 1);
        let call = a.collection(expr).unwrap();
        assert_eq!(call.arguments.len(), 1);
        assert!(call.invocation.is_none());
        assert_eq!(call.prefix, a.effect(expr).unwrap());
        assert_eq!(call.arguments.get(0).unwrap().prefix, call.prefix);
        let callback = call.callback.unwrap();
        assert_eq!(callback.kind, CallbackKind::Map);
        assert!(matches!(callback.target, CallbackTarget::Literal { .. }));
        assert_eq!(callback.sites.len(), 0);
        assert_eq!(callback.result.evaluation, callback.latent);

        let get = "let main () = let _ = Map::get \"k\" {\"k\": 1} in ()";
        let a = run(get, planner);
        let expr = call_expr(&a, get, "Map::get", 2);
        let call = a.collection(expr).unwrap();
        assert_eq!(call.declaration.kind, PinnedKind::MapGet);
        assert_eq!(call.arguments.len(), 2);
        assert!(call.callback.is_none());
        let invocation = call.invocation.unwrap();
        assert_eq!(invocation.latent_effect, invocation.join.right);
        assert_eq!(
            invocation.latent_effect.row(),
            invocation.application.latent
        );
        assert_eq!(invocation.prefix, call.prefix);

        let update_key = "let main () = let _ = Map::update \"k\" in ()";
        let a = run(update_key, planner);
        let expr = call_expr(&a, update_key, "Map::update", 1);
        let call = a.collection(expr).unwrap();
        assert_eq!(call.arguments.len(), 1);
        assert!(call.invocation.is_none());
        assert!(call.callback.is_none());
        assert_eq!(call.arguments.get(0).unwrap().prefix, call.prefix);
        assert_eq!(call.prefix, a.effect(expr).unwrap());

        let change =
            "let change old = match old { case None -> Some 1 case Some n -> Some (n + 1) } \
                      let main () = let _ = Map::update \"k\" change in ()";
        let a = run(change, planner);
        let expr = call_expr(&a, change, "Map::update", 2);
        let call = a.collection(expr).unwrap();
        assert_eq!(call.arguments.len(), 2);
        assert!(call.invocation.is_none());
        assert_eq!(call.arguments.get(1).unwrap().prefix, call.prefix);
        let callback = call.callback.unwrap();
        assert_eq!(callback.kind, CallbackKind::Update);
        assert_eq!(callback.order, CallbackOrder::UpdateOnce);
        assert_eq!(callback.count, CallbackCount::ExactlyOnceIncludingAbsence);
        assert_eq!(callback.stop, CallbackStop::None);
        assert_eq!(
            callback.construction.prefix,
            call.arguments.get(1).unwrap().prefix
        );
        match callback.target {
            CallbackTarget::Named {
                instance,
                binding,
                declaration,
                origin,
                body,
                parameters,
                ..
            } => {
                let instance = a.graph().instance(instance).unwrap();
                assert_eq!(instance.binding, binding);
                assert_eq!(declaration, binding);
                assert_eq!(origin, a.graph().initializer(declaration).unwrap().1);
                assert!(body.is_some());
                assert_eq!(parameters.len(), 1);
                let p = parameters.get(0).unwrap();
                assert_eq!(p.role, CallbackArgumentRole::UpdateOld);
                assert!(p.formal.is_some());
                assert!(p.span.is_some());
            }
            _ => panic!(),
        }
        assert_eq!(callback.sites.len(), 0);

        let saturated = "let change old = let _ = perform Fixture::call 1 in \
                         match old { case None -> Some 1 case Some _ -> None } \
                         let main () = let _ = Map::update \"k\" change {\"k\": 1} in ()";
        let a = run(saturated, planner);
        let expr = call_expr(&a, saturated, "Map::update", 3);
        let call = a.collection(expr).unwrap();
        assert_eq!(call.arguments.len(), 3);
        let invocation = call.invocation.unwrap();
        let callback = call.callback.unwrap();
        assert_eq!(invocation.latent_effect.row(), callback.latent);
        assert_eq!(callback.sites.len(), 1);
        assert!(&saturated[callback.sites.get(0).unwrap().span].contains("Fixture::call"));
    }
}

#[test]
fn stop_fold_named_target_parameters_and_static_sites_are_exact() {
    let source = include_str!("../../tests/fixtures/collections/programs/fold-order.glia");
    for planner in [Planning::Full, Planning::Guarded] {
        let a = run(source, planner);
        let expr = call_expr(&a, source, "List::fold", 3);
        let call = a.collection(expr).unwrap();
        assert_eq!(call.declaration.kind, PinnedKind::ListFold);
        let invocation = call.invocation.unwrap();
        let callback = call.callback.unwrap();
        assert_eq!(callback.kind, CallbackKind::Fold);
        assert_eq!(callback.order, CallbackOrder::ListHeadFirst);
        assert_eq!(callback.count, CallbackCount::ZeroWhenEmpty);
        assert_eq!(callback.stop, CallbackStop::None);
        assert_eq!(invocation.latent_effect.row(), callback.latent);
        assert_eq!(callback.result.evaluation, callback.latent);
        let body = match callback.target {
            CallbackTarget::Named {
                body, parameters, ..
            } => {
                assert_eq!(parameters.len(), 2);
                assert_eq!(
                    parameters.get(0).unwrap().role,
                    CallbackArgumentRole::Accumulator
                );
                assert_eq!(
                    parameters.get(1).unwrap().role,
                    CallbackArgumentRole::Element
                );
                assert!(parameters.get(0).unwrap().formal.is_some());
                assert!(parameters.get(1).unwrap().formal.is_some());
                assert!(parameters.get(0).unwrap().span.is_some());
                assert!(parameters.get(1).unwrap().span.is_some());
                body.unwrap()
            }
            _ => panic!(),
        };
        assert_eq!(callback.sites.len(), 2);
        let first = callback.sites.get(0).unwrap();
        let second = callback.sites.get(1).unwrap();
        assert!(&source[first.span.clone()].contains("Fixture::step"));
        assert!(&source[second.span.clone()].contains("Fixture::call"));
        assert_eq!(first.prefix, first.effect);
        assert_eq!(second.prefix, a.effect(body).unwrap());
        assert_ne!(first.prefix, second.prefix);
        assert_eq!(first.effect, a.effect(first.expression).unwrap());
        assert_eq!(second.effect, a.effect(second.expression).unwrap());
        let JoinSource::Join {
            index: first_join, ..
        } = first.effect.source()
        else {
            panic!()
        };
        let JoinSource::Join {
            index: second_join, ..
        } = second.effect.source()
        else {
            panic!()
        };
        assert!(std::ptr::eq(
            first.join,
            &a.graph().joins()[first_join as usize]
        ));
        assert!(std::ptr::eq(
            second.join,
            &a.graph().joins()[second_join as usize]
        ));
        assert_eq!(first.operation.span, first.span);
        assert_eq!(second.operation.span, second.span);
        let mut sites = callback.sites.clone();
        let collected: Vec<_> = sites.by_ref().collect();
        assert_eq!(collected.len(), 2);
        assert_eq!(sites.len(), 0);
        let mut sites = callback.sites.clone();
        assert_eq!(sites.next_back().unwrap().span, second.span);
        assert_eq!(sites.next_back().unwrap().span, first.span);
        assert!(sites.next_back().is_none());
    }
}

#[test]
fn empty_and_pure_callbacks_retain_static_sites_and_unsupported_targets_keep_evidence() {
    for planner in [Planning::Full, Planning::Guarded] {
        let empty = include_str!("../../tests/fixtures/collections/programs/map-empty.glia");
        let a = run(empty, planner);
        let expr = call_expr(&a, empty, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        assert_eq!(callback.sites.len(), 1);
        assert!(&empty[callback.sites.get(0).unwrap().span].contains("Fixture::call"));

        let pure = "let main () = let _ = List::map (func x -> x) [] in ()";
        let a = run(pure, planner);
        let expr = call_expr(&a, pure, "List::map", 2);
        let call = a.collection(expr).unwrap();
        let callback = call.callback.unwrap();
        assert_eq!(callback.sites.len(), 0);
        assert_eq!(
            call.invocation.unwrap().latent_effect.row(),
            callback.latent
        );

        let pure_saturated = "let main () = let _ = List::map (func x -> x) [1] in ()";
        let a = run(pure_saturated, planner);
        let expr = call_expr(&a, pure_saturated, "List::map", 2);
        let call = a.collection(expr).unwrap();
        let callback = call.callback.unwrap();
        assert_eq!(callback.sites.len(), 0);
        assert_eq!(
            call.invocation.unwrap().latent_effect.row(),
            callback.latent
        );
        assert_eq!(callback.result.evaluation, callback.latent);

        let args = include_str!("../../tests/fixtures/collections/programs/fold-args.glia");
        let a = run(args, planner);
        let expr = call_expr(&a, args, "List::fold", 3);
        let call = a.collection(expr).unwrap();
        let callback = call.callback.unwrap();
        assert!(matches!(
            callback.target,
            CallbackTarget::Unsupported(CallbackTargetIssue::Computed)
        ));
        assert_eq!(
            callback.construction.effect,
            call.arguments.get(0).unwrap().effect
        );
        assert_eq!(
            callback.construction.prefix,
            call.arguments.get(0).unwrap().prefix
        );
        assert_eq!(callback.sites.len(), 1);
        let site = callback.sites.get(0).unwrap();
        assert!(&args[site.span.clone()].contains("Fixture::call"));
        assert_eq!(
            a.operation(site.operation.declaration)
                .unwrap()
                .name
                .member
                .value,
            "call"
        );
        assert_eq!(callback.result.evaluation, callback.latent);
        assert_eq!(
            call.invocation.unwrap().latent_effect.row(),
            callback.latent
        );

        let partial_application =
            "let main () = let _ = List::map (List::map (func x -> x)) [[1]] in ()";
        let a = run(partial_application, planner);
        let expr = call_expr(&a, partial_application, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        assert!(matches!(
            callback.target,
            CallbackTarget::Unsupported(CallbackTargetIssue::PartialApplication)
        ));

        let computed = "let main () = let _ = List::map \
            (if true then func x -> x else func x -> x) [1] in ()";
        let a = run(computed, planner);
        let expr = call_expr(&a, computed, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        assert!(matches!(
            callback.target,
            CallbackTarget::Unsupported(CallbackTargetIssue::Computed)
        ));
        assert_eq!(callback.parameters.len(), 1);
        assert_eq!(
            callback.parameters.get(0).unwrap().role,
            CallbackArgumentRole::Item
        );
        assert!(callback.parameters.get(0).unwrap().formal.is_none());
        assert!(callback.parameters.get(0).unwrap().span.is_none());
        assert_eq!(callback.sites.len(), 0);

        let capture = "let make n = let f = func x -> x + n in \
            let _ = List::map f [1] in () let main () = let _ = make 2 in ()";
        let a = run(capture, planner);
        let expr = call_expr(&a, capture, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        assert!(matches!(
            callback.target,
            CallbackTarget::Unsupported(CallbackTargetIssue::Capture)
        ));
        assert_eq!(callback.parameters.len(), 1);
        assert!(callback.parameters.get(0).unwrap().formal.is_some());
        assert!(callback.parameters.get(0).unwrap().span.is_some());
    }
}

#[test]
fn collection_observation_is_allocation_free_and_rejects_foreign_or_stale_facts() {
    let source =
        "let main () = let _ = List::map (func x -> let _ = perform Fixture::call x in x) [1] in ()";
    let a = run(source, Planning::Guarded);
    let expr = call_expr(&a, source, "List::map", 2);
    TRIAL.set(Some((0, 0)));
    let call = a.collection(expr).unwrap();
    let _ = call.arguments.len();
    let _ = call.arguments.get(1).unwrap();
    let callback = call.callback.unwrap();
    let _ = callback.parameters.get(0).unwrap();
    let _ = callback.sites.get(0).unwrap();
    assert_eq!(TRIAL.take().unwrap().0, 0);

    let foreign = parse_file(source).unwrap();
    let foreign_expr = foreign.expressions().next().unwrap();
    assert!(a.collection(foreign_expr).is_none());
    let noncollection = a
        .file()
        .expressions()
        .find(|expr| matches!(expr.kind(), Expression::List(..)))
        .unwrap();
    assert!(a.collection(noncollection).is_none());

    let mut a = run(source, Planning::Guarded);
    let span = call_expr(&a, source, "List::map", 2).span();
    let index = expr_at(&a, &span).index();
    a.tables.facts[index] = None;
    assert!(a.collection(expr_at(&a, &span)).is_none());

    let mut a = run(source, Planning::Guarded);
    let span = call_expr(&a, source, "List::map", 2).span();
    let first_index = {
        let expr = expr_at(&a, &span);
        let Expression::Apply(_, args) = expr.kind() else {
            panic!()
        };
        args.iter().next().unwrap().index()
    };
    a.tables.facts[first_index].as_mut().unwrap().stage = None;
    assert!(a.collection(expr_at(&a, &span)).is_none());

    let mut a = run(source, Planning::Guarded);
    let span = call_expr(&a, source, "List::map", 2).span();
    a.tables.pinned[0].declaration.origin.source += 1;
    assert!(a.collection(expr_at(&a, &span)).is_none());

    let mut a = run(source, Planning::Guarded);
    let span = call_expr(&a, source, "List::map", 2).span();
    a.tables.pinned.clear();
    assert!(a.collection(expr_at(&a, &span)).is_none());
}

#[test]
fn collection_ir_uses_outer_call_span_and_preserves_missing_fact_errors() {
    for planner in [Planning::Full, Planning::Guarded] {
        for source in [
            "let main () = let _ = List::map (func x -> x) in ()",
            "let main () = let _ = List::map (func x -> x) [1] in ()",
        ] {
            let a = run(source, planner);
            let arity = if source.contains("[1]") { 2 } else { 1 };
            let expr = call_expr(&a, source, "List::map", arity);
            assert_eq!(
                ir::Program::build(&a, &mut 10000).err(),
                Some(ir::Failure::Unsupported(Origin {
                    source: 1,
                    span: expr.span(),
                }))
            );
            let cost = (a.bindings().len() + a.file().expression_count()) as u32;
            assert_eq!(
                ir::Program::build(&a, &mut (cost - 1)).err(),
                Some(ir::Failure::WorkLimit)
            );
        }

        let nested = "let main () = let _ = List::map \
            (func xs -> List::map (func x -> x) xs) [[1]] in ()";
        let a = run(nested, planner);
        let span = a
            .file()
            .expressions()
            .filter_map(|expr| {
                let Expression::Apply(callee, _) = expr.kind() else {
                    return None;
                };
                (&nested[callee.span()] == "List::map")
                    .then(|| (expr.span(), a.collection(expr)))
                    .filter(|(_, observed)| observed.is_some())
                    .map(|(span, _)| span)
            })
            .max_by_key(|span| span.end - span.start)
            .unwrap();
        assert!(&nested[span.clone()].starts_with("List::map (func xs -> List::map"));
        assert_eq!(
            ir::Program::build(&a, &mut 10000).err(),
            Some(ir::Failure::Unsupported(Origin { source: 1, span }))
        );

        let capture = "let make n = let f = func x -> x + n in \
            let _ = List::map f [1] in () let main () = let _ = make 2 in ()";
        let a = run(capture, planner);
        let expr = call_expr(&a, capture, "List::map", 2);
        assert_eq!(
            ir::Program::build(&a, &mut 10000).err(),
            Some(ir::Failure::Unsupported(Origin {
                source: 1,
                span: expr.span(),
            }))
        );

        let mut stale = run(capture, planner);
        let span = call_expr(&stale, capture, "List::map", 2).span();
        stale.tables.pinned[0].declaration.origin.source += 1;
        assert!(matches!(
            ir::Program::build(&stale, &mut 10000),
            Err(ir::Failure::InconsistentAnalysis(_))
        ));
        assert!(stale.collection(expr_at(&stale, &span)).is_none());
    }
}

#[test]
fn all_checked_bandung_collection_probes_expose_observations() {
    let declarations = declarations();
    let mut observed = 0;
    for case in bandung_cases::cases() {
        let _ = case.expected;
        let mut work = LIMIT;
        let Ok(a) = analyze_with_pinned(
            case.source,
            1,
            case.prelude.then_some(Prelude {
                source: bandung_cases::PRELUDE,
                revision: 9,
            }),
            if case.schemes { &declarations } else { &[] },
            &mut work,
            Planning::Full,
            Retention::Conservative,
        ) else {
            continue;
        };
        for expr in a.file().expressions() {
            let Expression::Apply(callee, _) = expr.kind() else {
                continue;
            };
            if matches!(
                &case.source[callee.span()],
                "List::map" | "List::fold" | "Map::get" | "Map::update"
            ) {
                let call = a
                    .collection(expr)
                    .unwrap_or_else(|| panic!("{}: missing collection observation", case.id));
                assert!(call.arguments.len() > 0);
                observed += 1;
            }
        }
    }
    assert!(observed > 0);
    println!("bandung collection observations={observed}");
}
