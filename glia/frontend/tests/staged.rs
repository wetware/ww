use glia_frontend::{
    analysis::{analyze_with_planning, Failure},
    types::{Constructor, Planning, RowExpr, Shape},
    Expression,
};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

#[test]
fn literal_and_eta_expansion_generalize_but_a_bound_partial_does_not() {
    for planner in PLANNERS {
        for src in [
            "let id = (func x -> x) let f = id let main () = let _ = f 1 in f ()",
            include_str!("fixtures/eta.glia"),
        ] {
            analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        }
        assert!(matches!(
            analyze_with_planning(include_str!("fixtures/weak.glia"), 7, &mut 4096, planner),
            Err(Failure::Mismatch { .. })
        ));
    }
}

#[path = "fixtures/staged.rs"]
mod staged;

#[test]
fn application_stages_and_callback_constraints() {
    for planner in PLANNERS {
        let a = analyze_with_planning(include_str!("fixtures/apply.glia"), 7, &mut 4096, planner)
            .unwrap();
        staged::check(&a, &mut 4096);
    }
}

#[test]
fn nested_calls_finish_each_stage_before_the_next_argument() {
    for planner in PLANNERS {
        let a = analyze_with_planning(include_str!("fixtures/nested.glia"), 7, &mut 4096, planner)
            .unwrap();
        staged::nested(&a, &mut 4096);
    }
}

#[test]
fn literal_parameters_shadow_in_order_and_capture_outer_bindings() {
    let src = "let make x = func x () _ x -> x
               let outer x = let get = (func y -> x) in let _ = get 42 in get ()
               let main () = make 1 2 () 3 (outer ())";
    for planner in PLANNERS {
        let a = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        let mut defs = a.definitions();
        let (make, binding) = defs.next().unwrap();
        let outer_x = a.parameters(binding.id).unwrap()[0].binding;
        let [first, unit, discard, last] = a.literal_parameters(make.body).unwrap() else {
            panic!()
        };
        assert_eq!(a.binding(first.binding.unwrap()).unwrap().parent, outer_x);
        assert!(unit.binding.is_none());
        assert_eq!(
            a.binding(discard.binding.unwrap()).unwrap().parent,
            first.binding
        );
        assert_eq!(
            a.binding(last.binding.unwrap()).unwrap().parent,
            first.binding
        );
        let Expression::Func(_, value) = make.body.kind() else {
            panic!()
        };
        let use_of = |e| {
            a.graph()
                .instance(a.fact(e).unwrap().reference.unwrap())
                .unwrap()
        };
        assert_eq!(Some(use_of(value).binding), last.binding);
        let (outer, binding) = defs.next().unwrap();
        let captured = a.parameters(binding.id).unwrap()[0];
        let Expression::Let(get, _) = outer.body.kind() else {
            panic!()
        };
        let Expression::Group(literal) = get.body.kind() else {
            panic!()
        };
        let Expression::Func(_, name) = literal.kind() else {
            panic!()
        };
        assert_eq!(Some(use_of(name).binding), captured.binding);
        assert_eq!(use_of(name).ty, captured.ty);
        let other = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        assert!(other.parameters(binding.id).is_none());
        assert!(other.literal_parameters(literal).is_none());
        assert!(other.stages(defs.next().unwrap().0.body).is_none());
    }
}

#[test]
fn callback_rows_follow_the_value_restriction() {
    let src = "let both = func f g -> let _ = f () in g ()
               let twice f = let _ = f () in f ()
               let main () = ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(src, 7, &mut 4096, planner).unwrap();
        let graph = a.graph();
        let mut defs = a.definitions();
        let (literal, both) = defs.next().unwrap();
        let (_, twice) = defs.next().unwrap();
        let arrow = |ty| {
            let Shape::Arrow {
                argument,
                latent,
                result,
            } = graph.resolve(ty, &mut 32).unwrap().1
            else {
                panic!()
            };
            (argument, latent, result)
        };
        let (f, early, partial) = arrow(graph.initializer(both.id).unwrap().0.ty);
        let (g, body, _) = arrow(partial);
        assert_eq!(early, a.fact(literal.body).unwrap().judgment.evaluation);
        let RowExpr::Fixed(mut labels, _) = graph.inspect(early, &mut 1).unwrap() else {
            panic!()
        };
        assert!(labels.next().is_none());
        let left = arrow(f).1;
        let right = arrow(g).1;
        assert_ne!(left, right);
        assert!(
            matches!(graph.inspect(body, &mut 1), Ok(RowExpr::Union(l, r, _)) if (l, r) == (left, right))
        );
        let (shared, body, _) = arrow(graph.initializer(twice.id).unwrap().0.ty);
        assert_eq!(body, arrow(shared).1);
        assert!(matches!(graph.inspect(body, &mut 1), Ok(RowExpr::Unknown)));
    }
}

#[test]
fn stage_errors_stop_before_later_arguments() {
    for planner in PLANNERS {
        let reject = |src: &str| {
            analyze_with_planning(src, 7, &mut 4096, planner)
                .err()
                .unwrap()
        };
        let src = "let k () = () let main () = k () 1 missing";
        assert!(
            matches!(reject(src), Failure::NotCallable { site, actual: Constructor::Unit } if &src[site.span.clone()] == "k ()")
        );
        let src = "let k () x = x let main () = k 1 missing";
        assert!(
            matches!(reject(src), Failure::Mismatch { site, .. } if &src[site.span.clone()] == "1")
        );
        let src = "let main () = missing other ()";
        assert!(
            matches!(reject(src), Failure::Unresolved(at) if &src[at.span.clone()] == "missing")
        );
        assert!(matches!(
            reject("let bad = func f -> f f let main () = ()"),
            Failure::InfiniteType(_)
        ));
        for src in [
            "let bad = func f -> let _ = f 1 in f () let main () = ()",
            "let bad f = let g = func x -> f x in let _ = g 1 in g () let main () = ()",
            "let keep a b = b let weak = keep () let alias = weak let main () = let _ = alias 1 in weak ()",
        ] {
            assert!(matches!(reject(src), Failure::Mismatch { .. }), "{src}");
        }
    }
}

#[test]
fn wide_application_and_deep_literals_keep_the_native_stack_bounded() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let args = "() ".repeat(2048);
            for function in [
                format!("func {args}-> ()"),
                format!("{}()", "func () -> ".repeat(2048)),
            ] {
                let src = format!("let main () = ({function}) {args}");
                for planner in PLANNERS {
                    let a = analyze_with_planning(&src, 7, &mut 1_000_000, planner).unwrap();
                    let main = a.file().definitions().next().unwrap();
                    assert_eq!(a.stages(main.body).unwrap().len(), 2048);
                    assert_eq!(a.stage_count(), 2048);
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
