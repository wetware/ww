use super::*;
use crate::{
    faults::TRIAL,
    ir, parse_phrase_with_status,
    types::{JoinSource, Shape, Slot},
    PatternKind,
};

const LINKS: &str = include_str!("../../tests/fixtures/list-links.glia");
const PLANNERS: [Planning; 2] = [Planning::Full, Planning::Guarded];

fn check(source: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_prelude_and_planning(
        source,
        17,
        Prelude {
            source: "operation emit : i32 -> i32 !{output}",
            revision: 23,
        },
        &mut (1 << 21),
        planner,
    )
}

#[test]
fn crawler_and_reference_examples_share_one_polymorphic_checker() {
    for planner in PLANNERS {
        let a = check(LINKS, planner).unwrap();
        let graph = a.graph();
        let shape = |ty| graph.resolve(ty, &mut 1000).unwrap().1;
        let mut defs = a.definitions();
        let (links, entry) = defs.next().unwrap();
        let Shape::Arrow {
            argument, result, ..
        } = shape(graph.initializer(entry.id).unwrap().0.ty)
        else {
            panic!()
        };
        let Shape::List(inner) = shape(result) else {
            panic!()
        };
        assert_eq!(
            (shape(argument), shape(inner)),
            (Shape::String, Shape::String)
        );
        let mut body = links.body;
        for len in [5, 2, 1] {
            let Expression::If(_, yes, no) = body.kind() else {
                panic!()
            };
            assert_eq!(a.list(yes).unwrap().len(), len);
            body = no;
        }
        assert_eq!(a.list(body).unwrap().len(), 0);
        let (prepend, _) = defs.next().unwrap();
        assert_eq!(
            a.list(prepend.body)
                .unwrap()
                .map(|x| x.is_tail)
                .collect::<Vec<_>>(),
            [false, true]
        );
        let (first, _) = defs.next().unwrap();
        let Expression::Match(subject, arms) = first.body.kind() else {
            panic!()
        };
        let (root, some) = arms.iter().next_back().unwrap();
        let PatternKind::Cons(head, tail) = root.kind() else {
            panic!()
        };
        let Expression::OptionSome(value) = some.kind() else {
            panic!()
        };
        assert_eq!(
            a.pattern(head).unwrap().binding,
            Some(
                graph
                    .instance(a.fact(value).unwrap().reference.unwrap())
                    .unwrap()
                    .binding
            )
        );
        assert_eq!(
            a.pattern(tail).unwrap().ty,
            a.fact(subject).unwrap().judgment.ty
        );
        assert_eq!(&LINKS[tail.span()], "tail");
        let mut elements = Vec::new();
        for e in a.file().expressions() {
            if let Expression::Apply(f, _) = e.kind() {
                if &LINKS[f.span()] == "first" {
                    let Shape::Option(t) = shape(a.fact(e).unwrap().judgment.ty) else {
                        panic!()
                    };
                    elements.push(shape(t));
                }
            }
        }
        assert_eq!(elements, [Shape::String, Shape::String, Shape::I32]);
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(_))
        ));
    }
}

#[test]
fn left_to_right_spread_and_equal_rows_keep_prefix_occurrences() {
    let source = "let visit f = [f 1, f 2, ..[f 3, f 4]] let main () = ()";
    let other = parse_file(source).unwrap();
    for planner in PLANNERS {
        let a = check(source, planner).unwrap();
        let root = a.definitions().next().unwrap().0.body;
        TRIAL.set(Some((0, 0)));
        assert!(a.list(other.definitions().next().unwrap().body).is_none());
        let mut items = a.list(root).unwrap();
        assert_eq!(items.len(), 3);
        let first = items.next().unwrap();
        let second = items.next().unwrap();
        let tail = items.next().unwrap();
        assert_eq!(items.len(), 0);
        assert_eq!(first.prefix, first.effect);
        assert_ne!(first.effect, second.effect);
        assert_eq!(first.effect.row(), second.effect.row());
        assert_eq!(a.effect(root), Some(tail.prefix));
        assert!(tail.is_tail);
        assert_eq!(a.list(tail.expression).unwrap().len(), 2);
        let middle = second.prefix;
        for (prior, item) in [(first.prefix, second), (middle, tail)] {
            let JoinSource::Join { index, .. } = item.prefix.source() else {
                panic!()
            };
            let join = &a.graph().joins()[index as usize];
            assert_eq!(
                (join.left, join.right, join.result),
                (prior, item.effect, item.prefix)
            );
            assert_eq!(a.fact(item.expression).unwrap().judgment, item.judgment);
            assert_eq!(
                join.origin.span.end,
                if item.is_tail {
                    root.span().end
                } else {
                    item.expression.span().end
                }
            );
        }
        assert_eq!(TRIAL.take().unwrap().0, 0);
        let calls: Vec<_> = a
            .tables
            .stages
            .iter()
            .map(|s| &source[s.span.clone()])
            .collect();
        assert_eq!(calls, ["f 1", "f 2", "f 3", "f 4"]);
    }
}

#[test]
fn exhaustive_lengths_and_nested_correlations() {
    for planner in PLANNERS {
        for cases in [
            "case [] -> 0",
            "case [x, ..xs] -> 1",
            "case [] -> 0 case [x] -> 1",
            "case [] -> 0 case [x,y, .._] -> 2",
            "case [] -> 0 case [Some _, .._] -> 1 case [None] -> 2",
            "case ([], _) -> 0 case (_, []) -> 1",
        ] {
            let s = format!("let size xs = match xs {{ {cases} }} let main () = ()");
            assert!(
                matches!(check(&s, planner), Err(Failure::NonExhaustive(_))),
                "{cases}"
            );
        }
        for cases in [
            "case [] -> 0 case [x] -> 1 case [_, _, .._] -> 2",
            "case [] -> 0 case [Some _, .._] -> 1 case [None, .._] -> 2",
            "case ([], _) -> 0 case (_, []) -> 1 case ([_, .._], [_, .._]) -> 2",
            "case [] -> 0 case [[] , .._] -> 1 case [[_, .._], .._] -> 2",
            "case [(_,true), .._] -> 1 case _ -> 0",
        ] {
            check(
                &format!("let f xs = match xs {{ {cases} }} let main () = ()"),
                planner,
            )
            .unwrap();
        }
    }
}

#[test]
fn list_type_errors_occurs_and_element_order() {
    for planner in PLANNERS {
        for (rhs, bad) in [
            ("[1,true,missing]", "true"),
            ("[1,..2]", "2"),
            ("[1,..[false]]", "[false]"),
            ("[[],1]", "1"),
        ] {
            let src = format!("let x = {rhs} let main () = ()");
            let Err(Failure::Mismatch { site, .. }) = check(&src, planner) else {
                panic!("{rhs}")
            };
            assert_eq!(&src[site.span], bad);
            assert_eq!(site.source, 17);
        }
        for argument in ["[x, ..x]", "if true then x else [x]"] {
            let source = format!("let f x = {argument} let main () = ()");
            assert!(matches!(
                check(&source, planner),
                Err(Failure::InfiniteType(_))
            ));
        }
        assert!(matches!(
            check(
                "let f x = match x { case [] -> () case [x, ..x] -> () } let main () = ()",
                planner
            ),
            Err(Failure::DuplicateBinder(_))
        ));
        assert!(matches!(
            check(
                "let f x = match x {case [] -> tail case [_, ..tail] -> tail} let main () = ()",
                planner
            ),
            Err(Failure::Unresolved(_))
        ));
    }
}

#[test]
fn list_instances_preserve_weak_handles_and_freshen_only_local_variables() {
    let src="let id x = x let weak = id None let original = [weak] let alias = original let main () = let _ = (alias, alias) in ()";
    for planner in PLANNERS {
        let a = check(src, planner).unwrap();
        let graph = a.graph();
        let find = |name: &str| {
            a.bindings()
                .iter()
                .find(|b| &src[b.span.clone()] == name)
                .unwrap()
                .id
        };
        let weak = graph.initializer(find("weak")).unwrap().0.ty;
        let list = graph.initializer(find("original")).unwrap().0.ty;
        let mut seen = Vec::new();
        for e in a.file().expressions().filter(|e| &src[e.span()] == "alias") {
            let id = a.fact(e).unwrap().reference.unwrap();
            let ins = graph.instance(id).unwrap();
            assert_eq!(ins.binding, find("alias"));
            let mut work = 10000;
            let mut view = graph.correspondence(id, &mut work).unwrap();
            assert_eq!(view.declaration(), find("original"));
            assert_eq!(view.type_slot(weak).unwrap(), Some(Slot::Captured));
            assert_eq!(view.type_slot(list).unwrap(), Some(Slot::Fresh(ins.ty)));
            seen.push(ins.ty);
        }
        assert_eq!(seen.len(), 2);
        assert_ne!(seen[0], seen[1]);
        let use_twice = "let f x fs = match fs {case [] -> x case [g, .._] -> g x}
                         let main () = let _ = f 1 xs in f () xs";
        check(&format!("let xs = [func x -> x] {use_twice}"), planner).unwrap();
        let expansive = format!("let id x = x let xs = [func x -> x, ..id []] {use_twice}");
        assert!(matches!(
            check(&expansive, planner),
            Err(Failure::Mismatch { .. })
        ));
    }
}

#[test]
fn matching_an_older_parameter_captures_the_element_in_the_local_scheme() {
    let src = "let check xs =
                 let f () = match xs { case [] -> None case [x, .._] -> Some x } in
                 let _ = match f () { case Some n -> n + 1 case None -> 0 } in
                 match f () { case Some n -> if n then () else () case None -> () }
               let main () = ()";
    for planner in PLANNERS {
        assert!(matches!(check(src, planner), Err(Failure::Mismatch { .. })));
    }
}

#[test]
fn evaluation_effects_and_delayed_element_invocation() {
    for planner in PLANNERS {
        check(
            "let functions () !pure = [func n -> perform emit n]
             let main () = let _ = functions () in ()",
            planner,
        )
        .unwrap();
        for expr in ["[perform emit 1]", "[0, ..[perform emit 1]]"] {
            let src = format!("let wrapped () !pure = {expr} let main () = ()");
            let Err(Failure::Conflict(c)) = check(&src, planner) else {
                panic!("{expr}")
            };
            assert_eq!(&src[c.required.span.clone()], "perform emit 1");
            assert_eq!(&src[c.pin().unwrap().origin.span.clone()], "!pure");
        }
        for expr in [
            "[perform emit 1]",
            "[0,perform emit 1]",
            "[0,..[perform emit 1]]",
            "match [] {case [] -> [0] case [f,.._] -> [perform emit 1]}",
            "match [func x -> perform emit 1] {case [] -> [0] case [f,.._] -> [f 0]}",
        ] {
            let src = format!("let main () !pure = let _ = {expr} in ()");
            let Err(Failure::Conflict(c)) = check(&src, planner) else {
                panic!("{expr}")
            };
            assert_eq!(&src[c.required.span.clone()], "perform emit 1");
            assert_eq!(&src[c.pin().unwrap().origin.span.clone()], "!pure");
        }
    }
}

#[test]
fn list_application_never_reinterprets_an_index() {
    for ok in [
        "first [1]",
        "first [1, ..xs]",
        "[[-1], [1 + 2]]",
        "[if true then 1 else 2]",
    ] {
        parse_phrase_with_status(ok).unwrap();
    }
    for bad in [
        "first[1]",
        "f x[0]",
        "(f x)[0]",
        "[1][0]",
        "let [head, ..tail] = xs in head",
        "[1, ..xs, 2]",
        "[1, ..xs, ..ys]",
        "[..xs]",
        "[1,]",
    ] {
        assert!(
            !parse_phrase_with_status(bad).unwrap_err().unexpected_eof,
            "{bad}"
        );
    }
    for more in ["[", "[1,", "[1, ..", "match xs { case [h, ..t] ->"] {
        assert!(
            parse_phrase_with_status(more).unwrap_err().unexpected_eof,
            "{more}"
        );
    }
}

#[test]
fn list_coverage_agrees_with_short_boolean_words() {
    // All patterns inspect at most two heads. Every longer word has a
    // representative of length three.
    let patterns = [
        "[]",
        "[true, .._]",
        "[false, .._]",
        "[_]",
        "[_, true, .._]",
        "[_, false, .._]",
    ];
    for subset in 1..(1 << patterns.len()) {
        let mut source = String::from("let classify xs = match xs {");
        for (i, p) in patterns.iter().enumerate() {
            if subset & (1 << i) != 0 {
                source.push_str(&format!(" case {p} -> ()"));
            }
        }
        source.push_str(" } let main () = ()");
        let covers = |word: &[bool]| {
            let selected = |i: usize| subset & (1 << i) != 0;
            match word {
                [] => selected(0),
                [a] => selected(if *a { 1 } else { 2 }) || selected(3),
                [a, b, ..] => selected(if *a { 1 } else { 2 }) || selected(if *b { 4 } else { 5 }),
            }
        };
        let all = (0..=3).all(|n| {
            (0..(1 << n)).all(|bits| {
                let word: Vec<bool> = (0..n).map(|i| bits & (1 << i) != 0).collect();
                covers(&word)
            })
        });
        for planner in PLANNERS {
            match check(&source, planner) {
                Ok(_) => assert!(all, "{source}"),
                Err(Failure::NonExhaustive(_)) => assert!(!all, "{source}"),
                Err(e) => panic!("{source}: {e:?}"),
            }
        }
    }
}

#[test]
fn deep_patterns_and_wide_literals_use_flat_storage() {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let heads = "_, ".repeat(4096);
            let source = format!(
                "let f xs = match xs {{ case [{heads}.._] -> 1 case _ -> 0 }} let main () = ()"
            );
            let wide = format!("let main () = let _ = [{}1] in ()", "1, ".repeat(4095));
            for planner in PLANNERS {
                check(&source, planner).unwrap();
                let a = check(&wide, planner).unwrap();
                let Expression::Let(def, _) = a.definitions().next().unwrap().0.body.kind() else {
                    panic!()
                };
                assert_eq!(a.list(def.body).unwrap().len(), 4096);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
