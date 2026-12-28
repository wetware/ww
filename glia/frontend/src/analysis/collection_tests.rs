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
                    contracts: &[],
        }),
        &declarations(),
        &mut work,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn run_with<'a>(source: &'a str, prelude: &'a str, planner: Planning) -> Analysis<'a> {
    let mut work = LIMIT;
    analyze_with_pinned(
        source,
        1,
        Some(Prelude {
            source: prelude,
            revision: 9,
                    contracts: &[],
        }),
        &declarations(),
        &mut work,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn join_index(operand: JoinOperand) -> usize {
    let JoinSource::Join { index, .. } = operand.source() else {
        panic!("expected a join occurrence")
    };
    index as usize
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

        assert_eq!(callback.sites.len(), 2);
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
            site.operation.unwrap() as *const OperationUse,
            a.performed(perform).unwrap() as *const OperationUse
        );
        assert_eq!(site.prefix, site.effect);
        let JoinSource::Join { index, .. } = site.effect.source() else {
            panic!()
        };
        assert!(std::ptr::eq(site.join, &a.graph().joins()[index as usize]));
        let second = callback.sites.get(1).unwrap();
        assert_eq!(second.span, body.span());
        assert!(second.operation.is_none());
        assert_eq!(second.prefix, a.effect(body).unwrap());
        let mut sites = callback.sites.clone();
        assert_eq!(sites.next().unwrap().expression.index(), perform.index());
        assert_eq!(sites.len(), 1);
        let mut sites = callback.sites.clone();
        assert_eq!(sites.next_back().unwrap().span, body.span());
        assert_eq!(sites.len(), 1);
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(_))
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
            CallbackTarget::Reference {
                instance,
                binding,
                declaration,
                origin,
                formals,
                body,
                parameters,
                ..
            } => {
                assert!(formals.is_some());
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
        assert_eq!(callback.sites.len(), 2);
        let site = callback.sites.get(0).unwrap();
        assert!(&saturated[site.span].contains("Fixture::call"));
        assert!(site.operation.is_some());
        assert!(callback.sites.get(1).unwrap().operation.is_none());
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
            CallbackTarget::Reference {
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
        assert_eq!(callback.sites.len(), 4);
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
        assert_eq!(first.operation.unwrap().span, first.span);
        assert_eq!(second.operation.unwrap().span, second.span);
        let inner_let = callback.sites.get(2).unwrap();
        let outer_let = callback.sites.get(3).unwrap();
        assert!(inner_let.operation.is_none());
        assert!(outer_let.operation.is_none());
        assert_eq!(outer_let.span, body.span());
        assert_eq!(outer_let.prefix, a.effect(body).unwrap());
        let mut sites = callback.sites.clone();
        let collected: Vec<_> = sites.by_ref().collect();
        assert_eq!(collected.len(), 4);
        assert_eq!(sites.len(), 0);
        let mut sites = callback.sites.clone();
        assert_eq!(sites.next_back().unwrap().span, outer_let.span);
        assert_eq!(sites.next_back().unwrap().span, inner_let.span);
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
        assert_eq!(callback.sites.len(), 2);
        let site = callback.sites.get(0).unwrap();
        assert!(&empty[site.span].contains("Fixture::call"));
        assert!(site.operation.is_some());
        assert!(callback.sites.get(1).unwrap().operation.is_none());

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
        let first_argument = call.arguments.get(0).unwrap();
        let callback = call.callback.unwrap();
        match &callback.target {
            CallbackTarget::Unsupported { expression, reason } => {
                assert_eq!(*reason, CallbackTargetIssue::Computed);
                assert_eq!(expression.index(), first_argument.expression.index());
                assert_eq!(expression.span(), first_argument.span);
            }
            _ => panic!(),
        }
        assert_eq!(
            callback.construction.effect,
            call.arguments.get(0).unwrap().effect
        );
        assert_eq!(
            callback.construction.prefix,
            call.arguments.get(0).unwrap().prefix
        );
        assert_eq!(callback.sites.len(), 2);
        let site = callback.sites.get(0).unwrap();
        assert!(&args[site.span.clone()].contains("Fixture::call"));
        assert_eq!(
            a.operation(site.operation.unwrap().declaration)
                .unwrap()
                .name
                .member
                .value,
            "call"
        );
        assert!(callback.sites.get(1).unwrap().operation.is_none());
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
            CallbackTarget::Unsupported {
                reason: CallbackTargetIssue::PartialApplication,
                ..
            }
        ));

        let computed = "let main () = let _ = List::map \
            (if true then func x -> x else func x -> x) [1] in ()";
        let a = run(computed, planner);
        let expr = call_expr(&a, computed, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        assert!(matches!(
            callback.target,
            CallbackTarget::Unsupported {
                reason: CallbackTargetIssue::Computed,
                ..
            }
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
            CallbackTarget::Unsupported {
                reason: CallbackTargetIssue::Capture,
                ..
            }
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
            let unsupported = !source.contains("[1]");
            let expected_err = || {
                if unsupported {
                    Some(ir::Failure::Unsupported(Origin {
                        source: 1,
                        span: expr.span(),
                    }))
                } else {
                    None
                }
            };
            assert_eq!(
                ir::Program::build(&a, &mut 10000).err(),
                expected_err()
            );
            let mut full = u32::MAX;
            let full_result = ir::Program::build(&a, &mut full).err();
            assert_eq!(full_result, expected_err());
            let cost = u32::MAX - full;
            let mut work = cost;
            assert_eq!(ir::Program::build(&a, &mut work).err(), expected_err());
            assert_eq!(work, 0);
            for cutoff in 0..cost {
                let mut work = cutoff;
                assert_eq!(
                    ir::Program::build(&a, &mut work).err(),
                    Some(ir::Failure::WorkLimit)
                );
                assert_eq!(work, 0);
            }
            let mut work = cost;
            TRIAL.set(Some((0, 0)));
            let _ = ir::Program::build(&a, &mut work);
            let (requests, _) = TRIAL.take().unwrap();
            assert!(requests > 0);
            for fail in 1..=requests {
                let mut work = cost;
                TRIAL.set(Some((0, fail)));
                let result = ir::Program::build(&a, &mut work).err();
                let (attempts, _) = TRIAL.take().unwrap();
                assert_eq!(attempts, fail);
                assert_eq!(result, Some(ir::Failure::Allocation));
                let mut retry = cost;
                assert_eq!(
                    ir::Program::build(&a, &mut retry).err(),
                    expected_err()
                );
                assert_eq!(retry, 0);
            }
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
        assert!(ir::Program::build(&a, &mut 10000).is_ok());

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
fn callback_helper_calls_and_compound_effect_occurrences_are_exact() {
    for planner in [Planning::Full, Planning::Guarded] {
        let named = "let helper x = let _ = perform Fixture::call x in x \
            let visit x = helper x \
            let main () = let _ = List::map visit [1] in ()";
        let a = run(named, planner);
        let expr = call_expr(&a, named, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        let body = match &callback.target {
            CallbackTarget::Reference {
                expression,
                formals,
                body,
                ..
            } => {
                assert_eq!(&named[expression.span()], "visit");
                assert_eq!(formals.unwrap().len(), 1);
                body.unwrap()
            }
            _ => panic!(),
        };
        assert_eq!(&named[body.span()], "helper x");
        assert_eq!(callback.sites.len(), 1);
        let site = callback.sites.get(0).unwrap();
        assert_eq!(site.expression.index(), body.index());
        assert_eq!(site.span, body.span());
        assert!(site.operation.is_none());
        assert_eq!(site.effect, a.effect(body).unwrap());
        assert_eq!(site.prefix, site.effect);
        assert_eq!(site.join.origin.span, body.span());
        assert_eq!(join_index(site.effect), join_index(site.prefix));
        assert!(!named[site.span.clone()].contains("Fixture::call"));

        let literal = "let helper x = let _ = perform Fixture::call x in x \
            let main () = let _ = List::map (func x -> helper x) [1] in ()";
        let a = run(literal, planner);
        let expr = call_expr(&a, literal, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        let body = match callback.target {
            CallbackTarget::Literal { body, .. } => body,
            _ => panic!(),
        };
        assert_eq!(&literal[body.span()], "helper x");
        assert_eq!(callback.sites.len(), 1);
        let site = callback.sites.get(0).unwrap();
        assert_eq!(site.expression.index(), body.index());
        assert!(site.operation.is_none());
        assert_eq!(site.prefix, a.effect(body).unwrap());
    }
}

#[test]
fn callback_sites_exclude_local_function_bodies_and_cover_pipelines() {
    for planner in [Planning::Full, Planning::Guarded] {
        let local = "let main () = let _ = List::map (func x -> \
            let helper y = let _ = perform Fixture::call y in y in \
            helper x) [1] in ()";
        let a = run(local, planner);
        let expr = call_expr(&a, local, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        let body = match callback.target {
            CallbackTarget::Literal { body, .. } => body,
            _ => panic!(),
        };
        assert_eq!(callback.sites.len(), 2);
        let sites: Vec<_> = callback.sites.clone().collect();
        assert!(sites.iter().all(|site| site.operation.is_none()));
        let inner_perform = a
            .file()
            .expressions()
            .find(|expression| matches!(expression.kind(), Expression::Perform(..)))
            .unwrap();
        assert!(sites
            .iter()
            .all(|site| site.expression.index() != inner_perform.index()));
        assert_eq!(&local[sites[0].span.clone()], "helper x");
        assert_eq!(sites[1].span, body.span());
        assert_eq!(sites[1].effect, a.effect(body).unwrap());

        let pipe = "let helper x = let _ = perform Fixture::call x in x \
            let visit x = x | helper \
            let main () = let _ = List::map visit [1] in ()";
        let a = run(pipe, planner);
        let expr = call_expr(&a, pipe, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        let body = match &callback.target {
            CallbackTarget::Reference { body, .. } => body.unwrap(),
            _ => panic!(),
        };
        assert_eq!(callback.sites.len(), 1);
        let site = callback.sites.get(0).unwrap();
        assert_eq!(site.span, body.span());
        assert_eq!(site.effect, a.effect(body).unwrap());
        assert_eq!(site.prefix, site.effect);
        assert!(site.operation.is_none());
        assert!(!pipe[site.span].contains("Fixture::call"));
    }
}

#[test]
fn callback_nonlinear_site_prefixes_follow_exact_checker_join_order() {
    let prelude = format!("{PRELUDE}operation Fixture::truth : i32 -> bool !{{truth}}\n");
    for planner in [Planning::Full, Planning::Guarded] {
        let conditional = "let visit x = \
            if perform Fixture::truth x then \
                let _ = perform Fixture::call x in x \
            else \
                let _ = perform Fixture::mark x in x \
            let main () = let _ = List::map visit [1] in ()";
        let a = run_with(conditional, &prelude, planner);
        let expr = call_expr(&a, conditional, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        let body = match &callback.target {
            CallbackTarget::Reference { body, .. } => body.unwrap(),
            _ => panic!(),
        };
        let Expression::If(condition, yes, no) = body.kind() else {
            panic!()
        };
        assert_eq!(callback.sites.len(), 6);
        let sites: Vec<_> = callback.sites.clone().collect();
        for (index, expected) in [
            (0, "Fixture::truth"),
            (1, "Fixture::call"),
            (3, "Fixture::mark"),
        ] {
            assert!(sites[index].operation.is_some());
            assert!(conditional[sites[index].span.clone()].contains(expected));
        }
        for index in [2, 4, 5] {
            assert!(sites[index].operation.is_none());
        }
        assert_eq!(sites[0].span, condition.span());
        assert_eq!(sites[0].effect, a.effect(condition).unwrap());
        assert_eq!(sites[0].prefix, sites[0].effect);
        assert_eq!(sites[2].span, yes.span());
        assert_eq!(sites[4].span, no.span());
        assert_eq!(sites[5].span, body.span());

        let if_effect = a.effect(body).unwrap();
        let outer = &a.graph().joins()[join_index(if_effect)];
        let prefix = outer.left;
        let prefix_index = join_index(prefix);
        assert!(prefix_index < join_index(if_effect));
        assert_eq!(prefix.row(), outer.left.row());
        assert_eq!(outer.right, a.effect(no).unwrap());
        assert_eq!(sites[1].prefix, prefix);
        assert_eq!(sites[2].prefix, prefix);
        assert_ne!(prefix, if_effect);
        assert_eq!(sites[3].prefix, if_effect);
        assert_eq!(sites[4].prefix, if_effect);
        assert_eq!(sites[5].prefix, if_effect);
        assert_eq!(sites[5].effect, if_effect);
        assert!(std::ptr::eq(sites[5].join, outer));
        let joins: Vec<_> = sites.iter().map(|site| join_index(site.effect)).collect();
        assert!(joins.windows(2).all(|pair| pair[0] < pair[1]));

        let short_circuit = "let visit x = \
            let _ = (perform Fixture::truth x) || \
                    (perform Fixture::truth (x + 1)) in \
            x \
            let main () = let _ = List::map visit [1] in ()";
        let a = run_with(short_circuit, &prelude, planner);
        let expr = call_expr(&a, short_circuit, "List::map", 2);
        let callback = a.collection(expr).unwrap().callback.unwrap();
        let body = match &callback.target {
            CallbackTarget::Reference { body, .. } => body.unwrap(),
            _ => panic!(),
        };
        assert_eq!(callback.sites.len(), 4);
        let sites: Vec<_> = callback.sites.clone().collect();
        assert!(sites[0].operation.is_some());
        assert!(sites[1].operation.is_some());
        assert!(sites[2].operation.is_none());
        assert!(sites[3].operation.is_none());
        let short = a
            .file()
            .expressions()
            .find(|expr| matches!(expr.kind(), Expression::ShortCircuit(..)))
            .unwrap();
        let short_effect = a.effect(short).unwrap();
        assert_eq!(sites[0].prefix, sites[0].effect);
        assert_eq!(sites[1].prefix, short_effect);
        assert_eq!(sites[2].effect, short_effect);
        assert_eq!(sites[2].prefix, short_effect);
        assert_eq!(sites[3].prefix, a.effect(body).unwrap());
        assert_ne!(sites[3].prefix, short_effect);
        assert_eq!(sites[3].span, body.span());
        assert_eq!(sites[3].effect, a.effect(body).unwrap());
    }
}

#[test]
fn callback_sites_are_indexed_and_allocation_free_for_long_bodies() {
    const N: usize = 128;
    let mut body = String::from("1");
    for _ in 0..N {
        body = format!("let _ = perform Fixture::call 1 in {body}");
    }
    let source = format!("let main () = let _ = List::map (func x -> {body}) [1] in ()");
    for planner in [Planning::Full, Planning::Guarded] {
        let a = run(&source, planner);
        let expr = call_expr(&a, &source, "List::map", 2);
        let body_expr = match a.collection(expr).unwrap().callback.unwrap().target {
            CallbackTarget::Literal { body, .. } => body,
            _ => panic!(),
        };
        TRIAL.set(Some((0, 0)));
        let callback = a.collection(expr).unwrap().callback.unwrap();
        let sites = callback.sites.clone();
        assert_eq!(sites.len(), N * 2);
        let mid = N;
        let middle = sites.get(mid).unwrap();
        let last = sites.get(N * 2 - 1).unwrap();
        assert_eq!(last.span, body_expr.span());
        assert_eq!(last.prefix, a.effect(body_expr).unwrap());
        assert!(middle.expression.index() < a.file().expression_count());
        let mut count = 0usize;
        let mut operations = 0usize;
        for site in callback.sites.clone() {
            count += 1;
            operations += usize::from(site.operation.is_some());
        }
        assert_eq!(count, N * 2);
        assert_eq!(operations, N);
        assert_eq!(TRIAL.take().unwrap().0, 0);
        assert!(matches!(
            ir::Program::build(&a, &mut (1 << 20)),
            Err(ir::Failure::Unsupported(_))
        ));

        let mut stale = run(&source, planner);
        let (call_span, site_index) = {
            let expr = call_expr(&stale, &source, "List::map", 2);
            let callback = stale.collection(expr).unwrap().callback.unwrap();
            (
                expr.span(),
                callback.sites.get(N).unwrap().expression.index(),
            )
        };
        stale.tables.facts[site_index] = None;
        let call = stale.collection(expr_at(&stale, &call_span)).unwrap();
        let callback = call.callback.unwrap();
        assert!(callback.sites.get(N).is_none());
        assert!(callback.sites.get(0).is_some());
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
                            contracts: &[],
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

#[test]
fn callback_prefix_join_membership_rejects_corrupt_join_fields() {
    let prelude = format!("{PRELUDE}operation Fixture::truth : i32 -> bool !{{truth}}\n");
    let source = "let visit x = \
        if perform Fixture::truth x then \
            let _ = perform Fixture::call x in x \
        else \
            let _ = perform Fixture::mark x in x \
        let main () = let _ = List::map visit [1] in ()";
    let build = || run_with(source, &prelude, Planning::Guarded);
    let baseline = build();
    let expr = call_expr(&baseline, source, "List::map", 2);
    let call_span = expr.span();
    let setup = {
        let callback = baseline.collection(expr).unwrap().callback.unwrap();
        let site = callback.sites.get(1).unwrap();
        let prefix_join = join_index(site.prefix);
        let effect_join = join_index(site.effect);
        assert_ne!(prefix_join, effect_join);
        let other_result = baseline.graph().joins()[effect_join].result;
        let rank = baseline
            .tables
            .effect_sites
            .iter()
            .position(|candidate| candidate.expression as usize == site.expression.index())
            .unwrap();
        assert_ne!(baseline.tables.effect_sites[rank].prefix_span, site.span);
        (
            rank,
            prefix_join,
            effect_join as u32,
            other_result,
            site.span.clone(),
            site.expression.index(),
        )
    };
    let (rank, prefix_join, effect_join, other_result, site_span, site_expression) = setup;
    let check_site = |a: &Analysis<'_>| {
        let expr = expr_at(a, &call_span);
        let call = a.collection(expr).unwrap();
        call.callback.unwrap().sites.get(1).is_some()
    };
    assert!(check_site(&baseline));

    let mut wrong_source = build();
    wrong_source
        .graph
        .join_mut(prefix_join)
        .unwrap()
        .origin
        .source += 1;
    assert!(!check_site(&wrong_source));

    let mut wrong_span = build();
    wrong_span.graph.join_mut(prefix_join).unwrap().origin.span = site_span;
    assert!(!check_site(&wrong_span));

    let mut wrong_result = build();
    wrong_result.graph.join_mut(prefix_join).unwrap().result = other_result;
    assert!(!check_site(&wrong_result));

    let mut wrong_prefix = build();
    wrong_prefix.tables.effect_sites[rank].prefix = effect_join;
    assert!(!check_site(&wrong_prefix));

    let mut wrong_owner = build();
    let owner = wrong_owner.tables.effect_sites[rank].owner;
    wrong_owner.tables.effect_sites[rank].owner = owner ^ 1;
    assert!(!check_site(&wrong_owner));
    assert_eq!(
        wrong_owner.tables.effect_sites[rank].expression as usize,
        site_expression
    );
}

fn many_callback_source(count: usize) -> String {
    let mut source = String::new();
    for index in 0..count {
        source.push_str(&format!(
            "let visit{index} x = let _ = perform Fixture::call x in x "
        ));
    }
    for index in 0..count {
        source.push_str(&format!(
            "let make{index} n = let f = func x -> x + n in \
             let _ = List::map f [1] in () "
        ));
    }
    source.push_str("let main () = ");
    for index in 0..count {
        source.push_str(&format!("let _ = List::map visit{index} [1] in "));
    }
    for index in 0..count {
        source.push_str(&format!("let _ = make{index} {index} in "));
    }
    source.push_str("()");
    source
}

fn collection_signature(a: &Analysis<'_>) -> Vec<(Span, usize, usize, u8, usize)> {
    let mut calls = Vec::new();
    for expr in a.file().expressions() {
        let Expression::Apply(callee, _) = expr.kind() else {
            continue;
        };
        if !matches!(
            &a.source()[callee.span()],
            "List::map" | "List::fold" | "Map::get" | "Map::update"
        ) {
            continue;
        }
        let Some(call) = a.collection(expr) else {
            continue;
        };
        let (target, sites) = match call.callback {
            Some(callback) => {
                let code = match callback.target {
                    CallbackTarget::Literal { .. } => 0,
                    CallbackTarget::Reference { .. } => 1,
                    CallbackTarget::Unsupported { reason, .. } => match reason {
                        CallbackTargetIssue::PartialApplication => 2,
                        CallbackTargetIssue::Computed => 3,
                        CallbackTargetIssue::Capture => 4,
                        CallbackTargetIssue::Other => 5,
                    },
                };
                (code, callback.sites.len())
            }
            None => (u8::MAX, 0),
        };
        calls.push((
            call.span,
            call.arguments.len(),
            sites,
            target,
            call.invocation.is_some() as usize,
        ));
    }
    calls
}

#[test]
fn many_callback_precompute_work_is_linear_and_observations_stay_exact() {
    let declarations = declarations();
    let check = |count: usize, planner: Planning| {
        let source = many_callback_source(count);
        let mut work = LIMIT;
        let a = analyze_with_pinned(
            &source,
            1,
            Some(Prelude {
                source: PRELUDE,
                revision: 9,
                            contracts: &[],
            }),
            &declarations,
            &mut work,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let cost = LIMIT - work;
        let signature = collection_signature(&a);
        let references = signature.iter().filter(|entry| entry.3 == 1).count();
        let captures = signature.iter().filter(|entry| entry.3 == 4).count();
        assert_eq!(signature.len(), count * 2);
        assert_eq!(references, count);
        assert_eq!(captures, count);
        cost
    };
    for planner in [Planning::Full, Planning::Guarded] {
        let small = check(4, planner);
        let large = check(16, planner);
        assert!(small > 0);
        assert!(
            large <= small.saturating_mul(8),
            "{planner:?}: small={small} large={large}"
        );
        println!("many-callback {planner:?} small={small} large={large}");
    }
}

fn analyze_with_fault<'s>(
    source: &'s str,
    declarations: &[PinnedDeclaration],
    planner: Planning,
    budget: u32,
    fail: Option<usize>,
) -> (Result<(Analysis<'s>, u32), Failure>, usize) {
    let file = parse_file(source).unwrap();
    let operations = crate::parse_prelude(PRELUDE).unwrap();
    let mut graph = Graph::default();
    let mut work = budget;
    let mut tx = match graph.begin_with_planning(&mut work, planner) {
        Ok(tx) => tx,
        Err(error) => return (Err(Failure::Resource(error)), 0),
    };
    TRIAL.set(fail.map(|fail| (0, fail)));
    let mut span = 0..source.len();
    let built = check::command(
        &mut tx,
        &file,
        source,
        1,
        &mut span,
        check::Declarations {
            operations: Some((9, operations)),
            selection: Selection::Pinned(declarations),
                    contracts: &[],
        },
        Retention::Conservative,
    );
    let outcome = match built {
        Ok((entry, tables)) => {
            let stats = tx.scheme_stats();
            match tx.commit() {
                Ok(()) => Ok((entry, tables, stats)),
                Err(error) => Err(Failure::Resource(error)),
            }
        }
        Err(problem) => {
            drop(tx);
            Err(problem.at(Origin { source: 1, span }))
        }
    };
    let attempts = TRIAL.get().map_or(0, |(count, _)| count);
    TRIAL.set(None);
    match outcome {
        Ok((entry, tables, stats)) => (
            Ok((
                Analysis {
                    source,
                    revision: 1,
                    meta: None,
                    prelude: Some(Prelude {
                        source: PRELUDE,
                        revision: 9,
                                            contracts: &[],
                    }),
                    file,
                    graph,
                    entry,
                    tables,
                    stats,
                },
                work,
            )),
            attempts,
        ),
        Err(error) => (Err(error), attempts),
    }
}

#[test]
fn collection_precompute_exact_work_cutoffs_and_allocation_retry() {
    let declarations = declarations();
    let source = many_callback_source(2);
    for planner in [Planning::Full, Planning::Guarded] {
        let (baseline, requests) =
            analyze_with_fault(&source, &declarations, planner, LIMIT, Some(0));
        let (baseline, baseline_work) = baseline.unwrap();
        let cost = LIMIT - baseline_work;
        let signature = collection_signature(&baseline);
        assert_eq!(signature.len(), 4);
        assert!(requests > 0);

        let (short, _) = analyze_with_fault(&source, &declarations, planner, cost - 1, None);
        assert_eq!(short.err(), Some(Failure::Resource(Error::WorkLimit)));
        let (exact, _) = analyze_with_fault(&source, &declarations, planner, cost, None);
        let (exact, used) = exact.unwrap();
        assert_eq!(used, 0);
        assert_eq!(collection_signature(&exact), signature);
        for cutoff in 0..cost {
            let (result, _) = analyze_with_fault(&source, &declarations, planner, cutoff, None);
            assert_eq!(result.err(), Some(Failure::Resource(Error::WorkLimit)));
        }
        let (retry, _) = analyze_with_fault(&source, &declarations, planner, cost, None);
        let (retry, used) = retry.unwrap();
        assert_eq!(used, 0);
        assert_eq!(collection_signature(&retry), signature);

        for fail in 1..=requests {
            let (result, attempts) =
                analyze_with_fault(&source, &declarations, planner, LIMIT, Some(fail));
            assert_eq!(attempts, fail);
            assert_eq!(result.err(), Some(Failure::Resource(Error::Allocation)));
            let (retry, _) = analyze_with_fault(&source, &declarations, planner, cost, None);
            let (retry, used) = retry.unwrap();
            assert_eq!(used, 0);
            assert_eq!(collection_signature(&retry), signature);
        }
        println!("collection precompute {planner:?} cost={cost} requests={requests}");
    }
}

#[test]
fn many_callback_ir_observation_charges_scan_and_retries_deterministically() {
    let declarations = declarations();
    let source = many_callback_source(4);
    for planner in [Planning::Full, Planning::Guarded] {
        let mut analysis_work = LIMIT;
        let a = analyze_with_pinned(
            &source,
            1,
            Some(Prelude {
                source: PRELUDE,
                revision: 9,
                            contracts: &[],
            }),
            &declarations,
            &mut analysis_work,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let mut full = u32::MAX;
        TRIAL.set(Some((0, 0)));
        let expected = ir::Program::build(&a, &mut full).err();
        let (requests, _) = TRIAL.take().unwrap();
        let Some(ir::Failure::Unsupported(expected)) = expected else {
            panic!("expected unsupported fixture operation");
        };
        let cost = u32::MAX - full;
        assert!(requests > 0);
        let mut short = cost - 1;
        assert_eq!(
            ir::Program::build(&a, &mut short).err(),
            Some(ir::Failure::WorkLimit)
        );
        let mut exact = cost;
        assert_eq!(
            ir::Program::build(&a, &mut exact).err(),
            Some(ir::Failure::Unsupported(expected.clone()))
        );
        assert_eq!(exact, 0);
        for fail in 1..=requests {
            let mut work = cost;
            TRIAL.set(Some((0, fail)));
            let result = ir::Program::build(&a, &mut work).err();
            TRIAL.set(None);
            assert_eq!(result, Some(ir::Failure::Allocation));
            let mut retry = cost;
            assert_eq!(
                ir::Program::build(&a, &mut retry).err(),
                Some(ir::Failure::Unsupported(expected.clone()))
            );
            assert_eq!(retry, 0);
        }
    }
}
