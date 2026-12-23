use super::*;
use crate::{
    faults::TRIAL,
    ir, parse_phrase_with_status,
    types::{JoinSource, Shape},
    PatternKind as P,
};

const CRAWLER: &str = include_str!("../../tests/fixtures/bump.glia");
const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

fn check(source: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_prelude_and_planning(
        source,
        17,
        Prelude {
            source: "operation emit : i32 -> unit !{output}",
            revision: 29,
        },
        &mut (1 << 21),
        planner,
    )
}

#[test]
fn crawler_binders_and_independent_instantiations() {
    for planner in PLANNERS {
        let a = check(CRAWLER, planner).unwrap();
        let graph = a.graph();
        let shape = |ty| graph.resolve(ty, &mut 1000).unwrap().1;
        let mut defs = a.definitions();
        let (bump, b) = defs.next().unwrap();
        let Shape::Arrow {
            argument, result, ..
        } = shape(graph.initializer(b.id).unwrap().0.ty)
        else {
            panic!()
        };
        for t in [argument, result] {
            let Shape::Option(inner) = shape(t) else {
                panic!()
            };
            assert_eq!(shape(inner), Shape::I32);
        }
        let Expression::Match(_, arms) = bump.body.kind() else {
            panic!()
        };
        let (some, body) = arms.iter().nth(1).unwrap();
        let P::Some(payload) = some.kind() else {
            panic!()
        };
        let Expression::OptionSome(group) = body.kind() else {
            panic!()
        };
        let Expression::Group(sum) = group.kind() else {
            panic!()
        };
        let Expression::Infix(n, _) = sum.kind() else {
            panic!()
        };
        let reference = |x| {
            graph
                .instance(a.fact(x).unwrap().reference.unwrap())
                .unwrap()
                .binding
        };
        assert_eq!(a.pattern(payload).unwrap().binding, Some(reference(n)));
        let (repeated, b) = defs.next().unwrap();
        let Expression::Destructure(pair, _, body) = repeated.body.kind() else {
            panic!()
        };
        let P::Pair(x, y) = pair.kind() else { panic!() };
        let Expression::Compare(n, _, _) = body.kind() else {
            panic!()
        };
        assert_eq!(a.pattern(y).unwrap().binding, Some(reference(n)));
        assert_eq!(shape(a.pattern(y).unwrap().ty), Shape::I32);
        assert!(a.pattern(x).unwrap().binding.is_none());
        assert_eq!(shape(a.pattern(x).unwrap().ty), Shape::Variable);
        let Shape::Arrow { result, .. } = shape(graph.initializer(b.id).unwrap().0.ty) else {
            panic!()
        };
        assert_eq!(shape(result), Shape::Bool);
        let bad = CRAWLER.replace("(true, 1)", "(true, false)");
        assert!(matches!(
            check(&bad, planner),
            Err(Failure::Mismatch { .. })
        ));
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(_))
        ));
    }
}

#[test]
fn closed_domains_include_nested_and_correlated_cases() {
    for planner in PLANNERS {
        for arms in [
            "case Some n -> n",
            "case None -> 0",
            "case None -> 0 case None -> 1",
            "case None -> 0 case Some None -> 1",
            "case (None, _) -> 0 case (_, Some _) -> 1",
            "case Some (true, _) -> 1 case None -> 0",
        ] {
            let src = format!("let f x = match x {{ {arms} }} let main () = ()");
            let Err(Failure::NonExhaustive(o)) = check(&src, planner) else {
                panic!("{arms}")
            };
            assert_eq!(o.source, 17);
            assert_eq!(&src[o.span], format!("match x {{ {arms} }}"));
        }
        for arms in [
            "case None -> 0 case Some None -> 1 case Some (Some n) -> n",
            "case (None, _) -> 0 case (_, Some _) -> 1 case (Some _, None) -> 2",
            "case Some (true, _) -> 1 case None -> 0 case Some (false, _) -> 2",
            "case Some _ -> 1 case _ -> 0",
            "case value -> value",
        ] {
            check(
                &format!("let f x = match x {{ {arms} }} let main () = ()"),
                planner,
            )
            .unwrap();
        }
    }
}

#[test]
fn reject_bad_shapes_leaks_and_refutable_bindings() {
    for planner in PLANNERS {
        assert!(matches!(
            check(
                "let main () = match None {case Some n -> () case Nnoe -> ()}",
                planner
            ),
            Err(Failure::Unresolved(_))
        ));
        for tail in [
            "match None { case Some _ -> 0 case None -> () }",
            "match true { case None -> 0 case Some _ -> 1 }",
            "let (x, y) = 1 in x",
            "match Some 1 { case Some n -> n case None -> true }",
            "match None { case _ -> 0 case Some n -> true }",
        ] {
            let src = format!("let bad () = {tail} let main () = ()");
            assert!(
                matches!(check(&src, planner), Err(Failure::Mismatch { .. })),
                "{tail}"
            );
        }
        assert!(matches!(
            check(
                "let main () = let (x, (x, _)) = (1,(true,())) in ()",
                planner
            ),
            Err(Failure::DuplicateBinder(_))
        ));
        assert!(matches!(
            check("let main () = let (Some x, _) = (Some (),1) in x", planner),
            Err(Failure::RefutablePattern(_))
        ));
        assert!(matches!(
            check(
                "let main () = match None {case Some x -> x case None -> x}",
                planner
            ),
            Err(Failure::Unresolved(_))
        ));
        assert!(matches!(
            check("let main () = let Some x = Some () in x", planner),
            Err(Failure::Parse { .. })
        ));
    }
}

#[test]
fn nonexpansive_components_generalize_without_freshening_captures() {
    for planner in PLANNERS {
        for src in [
            "let main () = let (id, (k, _)) = (func x -> x, (func x -> x, true)) in \
             let _ = (id 1, k false) in id (k ())",
            "let empty = None \
             let alias = empty \
             let main () = \
             let _ = if true then empty else Some 1 in \
             let _ = if false then alias else Some true in ()",
            "let box = Some (func x -> x) \
             let main () = \
             let _ = match box {case None -> 0 case Some f -> f 1} \
             in match box {case None -> () case Some f -> f ()}",
            "let n = 1 let main () = let (n, _) = ((),n) in n",
        ] {
            check(src, planner).unwrap();
        }
        for src in [
            "let id x = x let weak = id id \
             let main () = let (f, _) = (weak, ()) in \
             let _ = f 1 in weak ()",
            "let mk x = x \
             let main () = let (id, _) = (func x -> x, mk ()) in \
             let _ = id 1 in id ()",
            "let f p = let (x, y) = p in let _ = x 1 in x () let main () = ()",
            "let main () = match Some (func x -> x) { case None -> () case Some f -> \
             let _ = f 1 in f () }",
        ] {
            assert!(
                matches!(check(src, planner), Err(Failure::Mismatch { .. })),
                "{src}"
            );
        }
        let (profile, n) = ordinary_tests::checks::inventory("Of+To+Fold");
        analyze_with_ordinary(
            "let main () = \
             let _ = Option::fold 0 Byte::to_i32 (Byte::of_i32 255) in \
             let _ = Option::fold true (func n -> n > 0) (Some 1) \
             in Option::fold () (func x -> ()) None",
            17,
            None,
            &profile[..n],
            &mut (1 << 21),
            planner,
            Retention::Conservative,
        )
        .unwrap();
    }
}

#[test]
fn ordered_static_joins_retain_even_equal_row_occurrences() {
    let source = "let visit f = match Some (f ()) { case None -> f () case Some x -> f () } \
             let main () = ()";
    let foreign = parse_file(source).unwrap();
    let Expression::Match(_, other) = foreign.definitions().next().unwrap().body.kind() else {
        panic!()
    };
    for planner in PLANNERS {
        let a = check(source, planner).unwrap();
        let expr = a.definitions().next().unwrap().0.body;
        let Expression::Match(value, arms) = expr.kind() else {
            panic!()
        };
        let Expression::OptionSome(child) = value.kind() else {
            panic!()
        };
        TRIAL.set(Some((0, 0)));
        assert_eq!(a.effect(value), a.effect(child));
        assert!(a.pattern(other.iter().next().unwrap().0).is_none());
        let mut prior = a.effect(value).unwrap();
        let mut previous = None;
        for (root, body) in arms.iter() {
            let effect = a.pattern(root).unwrap().arm_effect.unwrap();
            let JoinSource::Join { index, .. } = effect.source() else {
                panic!()
            };
            let join = &a.graph().joins()[index as usize];
            assert_eq!(
                (join.left, join.right, join.result),
                (prior, a.effect(body).unwrap(), effect)
            );
            if let Some(first) = previous {
                assert_ne!(first, join.right);
            }
            assert_eq!(join.right.row(), a.effect(value).unwrap().row());
            previous = Some(join.right);
            prior = effect;
        }
        assert_eq!(Some(prior), a.effect(expr));
        assert_eq!(TRIAL.take().unwrap().0, 0);
    }
}

#[test]
fn purity_checks_both_arms_and_callback_invocation() {
    for planner in PLANNERS {
        for body in [
            "match None {case None -> () case Some n -> perform emit 7}",
            "match Some 1 {case None -> perform emit 7 case Some _ -> ()}",
            "match Some (perform emit 7) {case None -> () case Some _ -> ()}",
            "let (_, x) = (perform emit 7, ()) in x",
            "let writer n = perform emit 7 in \
             let visit f x = match x { case None -> () case Some n -> f n } \
             in visit writer None",
        ] {
            let src = format!("let main () !pure = {body}");
            let Err(Failure::Conflict(c)) = check(&src, planner) else {
                panic!("{src}")
            };
            assert_eq!(&src[c.required.span.clone()], "perform emit 7");
            assert_eq!(&src[c.pin().unwrap().origin.span.clone()], "!pure");
        }
        check(
            "let get x !pure = match x {case Some f -> f case None -> func n -> perform emit 7} \
             let main () = \
             let _ = get None in ()",
            planner,
        )
        .unwrap();
    }
}

#[test]
fn syntax_and_interactive_boundaries() {
    for src in [
        "Some",
        "match None {",
        "match x {case Some",
        "match x { case None -> 0",
        "let (x,y) = p",
    ] {
        assert!(
            parse_phrase_with_status(src).unwrap_err().unexpected_eof,
            "{src}"
        );
    }
    for src in [
        "let record = 1",
        "match x {}",
        "let (a,b,c) = p in a",
        "let Some n = x in n",
        "match x { case -> 1 }",
    ] {
        assert!(
            !parse_phrase_with_status(src).unwrap_err().unexpected_eof,
            "{src}"
        );
    }
    for src in [
        "A::record",
        "Test::case",
        "Test::Some",
        "match Some None { case Some None -> () case _ -> () }",
    ] {
        parse_phrase_with_status(src).unwrap();
    }
}

#[test]
fn coverage_agrees_with_enumerated_option_pairs() {
    // All nonempty subsets of these overlapping rows, compared with
    // concrete inhabitants. A per-column coverage check would miss gaps.
    let patterns = [
        ("(None, _)", 0b0011),
        ("(Some _, _)", 0b1100),
        ("(_, None)", 0b0101),
        ("(_, Some _)", 0b1010),
        ("(None, None)", 0b0001),
        ("(None, Some _)", 0b0010),
        ("(Some _, None)", 0b0100),
        ("(Some _, Some _)", 0b1000),
    ];
    for subset in 1..(1 << patterns.len()) {
        let mut source = String::from("let classify p = match p {");
        let mut covered = 0;
        for (i, (pattern, mask)) in patterns.iter().enumerate() {
            if subset & (1 << i) != 0 {
                source.push_str(&format!(" case {pattern} -> ()"));
                covered |= mask;
            }
        }
        source.push_str(" } let main () = ()");
        for planner in PLANNERS {
            match check(&source, planner) {
                Ok(_) => assert_eq!(covered, 0b1111, "{source}"),
                Err(Failure::NonExhaustive(_)) => assert_ne!(covered, 0b1111, "{source}"),
                Err(other) => panic!("{source}: {other:?}"),
            }
        }
    }
}

#[test]
fn deep_patterns_and_constructors_use_flat_storage() {
    let repeated = "Some ".repeat(4096);
    let source =
        format!("let main () = match {repeated}() {{ case {repeated}x -> x case _ -> () }}");
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            for planner in PLANNERS {
                check(&source, planner).unwrap();
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
