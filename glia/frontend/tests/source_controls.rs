//! Exercise lexical scope and the value restriction through the source checker.
use glia_frontend::{
    analysis::{analyze_with_planning, Failure},
    types::{JoinSource, Planning, RowExpr, Shape},
    Expr, Expression,
};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

fn rejected(source: &str, planner: Planning) -> Failure {
    let Err(failure) = analyze_with_planning(source, 7, &mut 4096, planner) else {
        panic!("unexpected acceptance of {source}")
    };
    assert!(!failure.is_resource());
    failure
}

#[test]
fn errors_identify_the_reference_or_callee_even_in_unused_initializers() {
    for planner in PLANNERS {
        let src = "let main () = missing";
        let failure = rejected(src, planner);
        let Failure::Unresolved(site) = failure else {
            panic!("{failure:?}")
        };
        assert_eq!(site.source, 7);
        assert_eq!(&src[site.span], "missing");

        let src = "let main () = let unused = 42 () in ()";
        let failure = rejected(src, planner);
        let Failure::NotCallable {
            site,
            actual: glia_frontend::types::Constructor::I32,
        } = failure
        else {
            panic!("{failure:?}")
        };
        assert_eq!(site.source, 7);
        assert_eq!(&src[site.span], "42");

        let src = "let sink () = () let main () = let unused = sink 1 in ()";
        assert!(matches!(rejected(src, planner), Failure::Mismatch { .. }));
    }
}

#[test]
fn local_name_shadows_only_in_its_body() {
    let src = "let x () = () let main () = let _ = (let x = x () in x) in x ()";
    for planner in PLANNERS {
        let analysis = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        let mut defs = analysis.file().definitions();
        let outer = defs.next().unwrap();
        let main = defs.next().unwrap();
        let Expression::Let(discard, final_call) = main.body.kind() else {
            panic!()
        };
        let Expression::Group(group) = discard.body.kind() else {
            panic!()
        };
        let Expression::Let(local, inner) = group.kind() else {
            panic!()
        };
        let callee = |expr: Expr<'_>| {
            let Expression::Apply(name, _) = expr.kind() else {
                panic!()
            };
            analysis.fact(name).unwrap().reference.unwrap()
        };
        let graph = analysis.graph();
        let first = graph.instance(callee(local.body)).unwrap();
        let last = graph.instance(callee(final_call)).unwrap();
        let fact = analysis.fact(inner).unwrap();
        let middle = graph.instance(fact.reference.unwrap()).unwrap();
        let binding = |id| analysis.binding(id).unwrap();
        assert_eq!(binding(first.binding).span, outer.binder.span);
        assert_eq!(binding(middle.binding).span, local.binder.span);
        assert_ne!(middle.binding, first.binding);
        assert_eq!(analysis.fact(group).unwrap().binding, Some(middle.binding));
        assert_eq!(fact.scope, Some(middle.binding));
        assert_eq!(
            analysis.fact(final_call).unwrap().scope,
            Some(first.binding)
        );
        assert_eq!(
            binding(middle.binding).parent,
            analysis.fact(local.body).unwrap().scope
        );
        assert_eq!(last.binding, first.binding);
        assert_ne!(last.id, first.id);
    }
}

#[test]
fn local_function_freshens_its_argument_and_shares_its_capture() {
    let src = "let outer x = let keep y = x in let _ = keep 42 in keep () let main () = outer ()";
    for planner in PLANNERS {
        let analysis = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        let graph = analysis.graph();
        let mut work = 1024;
        let (_, binding) = analysis.definitions().next().unwrap();
        let ty = graph.initializer(binding.id).unwrap().0.ty;
        let Shape::Arrow {
            argument, result, ..
        } = graph.resolve(ty, &mut work).unwrap().1
        else {
            panic!()
        };
        let x = graph.resolve(argument, &mut work).unwrap();
        assert_eq!(x.1, Shape::Variable);
        assert_eq!(graph.resolve(result, &mut work).unwrap(), x);
    }
}

#[test]
fn monomorphic_parameter_stays_shared_even_through_a_local_function() {
    for planner in PLANNERS {
        for src in [
            "let bad f = let _ = f 1 in f () let main () = ()",
            "let bad f = let g = f in let _ = g 1 in f () let main () = ()",
            "let bad f = let use x = f x in let _ = use 1 in use () let main () = ()",
        ] {
            assert!(matches!(rejected(src, planner), Failure::Mismatch { .. }));
        }
        // Checking use refines an older variable to an arrow over a local type.
        let src = "let outer f = let use x = f x in use () let main () = ()";
        let analysis = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        assert_eq!(
            analysis.stats().guard_fallbacks,
            u32::from(planner == Planning::Guarded)
        );
        let (outer, binding) = analysis.definitions().next().unwrap();
        let graph = analysis.graph();
        let ty = graph.initializer(binding.id).unwrap().0.ty;
        let Shape::Arrow {
            argument,
            latent,
            result,
        } = graph.resolve(ty, &mut 32).unwrap().1
        else {
            panic!()
        };
        // The inner use and its enclosing function must retain the same
        // flexible callback effect, even without any operation declarations.
        let Shape::Arrow {
            argument: input,
            latent: callback,
            result: output,
        } = graph.resolve(argument, &mut 32).unwrap().1
        else {
            panic!()
        };
        assert_eq!(graph.resolve(input, &mut 32).unwrap().1, Shape::Unit);
        assert_eq!(
            graph.resolve(result, &mut 32),
            graph.resolve(output, &mut 32)
        );
        assert_eq!(latent, callback);
        assert!(matches!(
            graph.inspect(latent, &mut 1),
            Ok(RowExpr::Unknown)
        ));
        let Expression::Let(inner, call) = outer.body.kind() else {
            panic!()
        };
        for expr in [inner.body, call] {
            let fact = analysis.fact(expr).unwrap();
            assert_eq!(fact.judgment.evaluation, latent);
            assert_eq!(
                analysis.stages(expr).unwrap().next().unwrap().1.latent,
                latent
            );
        }
    }
}

#[test]
fn command_entry_errors_are_distinct_from_unsupported_features() {
    for planner in PLANNERS {
        for src in ["let id x = x", "let main x = ()", "let main x y = ()"] {
            assert!(matches!(rejected(src, planner), Failure::Entry(_)));
        }
        assert!(matches!(
            rejected("let main () = 1", planner),
            Failure::Mismatch { .. }
        ));
        analyze_with_planning("let main () = let _ = 1 + 1 in ()", 7, &mut 4096, planner).unwrap();
        for src in [
            "let main () = perform IO::read_byte ()",
            "let f = func x -> perform IO::read_byte () let main () = ()",
        ] {
            assert!(matches!(rejected(src, planner), Failure::Unsupported(_)));
        }
    }
}

#[path = "fixtures/merged_call.rs"]
mod merged_call;

#[test]
fn merged_arrow_keeps_the_invoked_instance_and_original_latent() {
    for planner in PLANNERS {
        let src = include_str!("fixtures/merged-call.glia");
        let analysis = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        merged_call::check(&analysis, &mut 4096);
    }
}

#[test]
fn variable_merged_into_an_arrow_uses_the_resolved_row() {
    let src = "let apply f = f () let use g = let _ = apply g in g () let main () = ()";
    for planner in PLANNERS {
        let analysis = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        let graph = analysis.graph();
        let body = analysis.file().definitions().nth(1).unwrap().body;
        let Expression::Let(_, call) = body.kind() else {
            panic!()
        };
        let (_, app) = analysis.stages(call).unwrap().next().unwrap();
        let (root, shape) = graph.resolve(app.callee.ty, &mut 32).unwrap();
        assert_ne!(root, app.callee.ty);
        let Shape::Arrow { latent, .. } = shape else {
            panic!()
        };
        assert_eq!(app.latent, latent);
        let applied = graph
            .joins()
            .iter()
            .rev()
            .find(|j| j.origin.span == call.span())
            .unwrap();
        assert_eq!(applied.right.source(), JoinSource::Row);
        assert_eq!(applied.right.row(), latent);
    }
}
