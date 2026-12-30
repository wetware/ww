//! Shared frontend acceptance cases. These tests do not execute the programs.
use glia_frontend::{
    analysis::{
        analyze_with_planning,
        session::{Rejected, Session},
        Failure,
    },
    parse_phrase,
    types::{Constructor, Planning, Shape},
};

fn check(src: &str) -> Option<Failure> {
    let run = |planning| analyze_with_planning(src, 42, &mut 1_000_000, planning).err();
    let result = run(Planning::Full);
    assert_eq!(result, run(Planning::Guarded), "{src}");
    result
}

#[test]
fn recursive_families_and_patterns() {
    for src in [
        "type wrapper { Wrap i32 } let main () = let Wrap x = Wrap 1 in let _ = x + 1 in ()",
        "type one { Only } let main () = let Only = Only in ()",
        "let f a b = b let main () = f Some () type t { Some }",
        include_str!("fixtures/adt/tree.glia"),
        include_str!("fixtures/adt/plan.glia"),
        "let sample = Block (Next (Block Done)) type block<'a> { Block expr<'a> } type expr<'b> { Done Next block<'b> } let main () = ()",
        "type item<'x,'y,'z> { Item ('x,'y,'z,'x) } let main () = let (Item (a,b,c,d)) = Item (1,true,(),2) in let _ = a + d in c",
        "type answer<'a,'b> { Some 'a None Other 'b } let read x = match x { case Some n -> n case None -> 0 case Other true -> 1 case Other false -> 2 } let main () = let _ = read (Some 4) in ()",
        "type flip { Some None i32 } let main () = match None 2 { case Some -> () case None _ -> () }",
        "let test x = match x {case (true,_,_) -> 1 case (_,false,_) -> 2 case (false,true,_) -> 3} let main () = ()",
        "let eq x y = x == y let main () = let _ = eq (1,true,()) (2,false,()) in let _ = eq [Some 1] [None] in ()",
    ] {
        assert_eq!(check(src), None, "{src}");
    }
}

#[test]
fn no_shape_or_coverage_shortcuts() {
    for src in [
        "type t { A B bool C } let f x = match x {case A -> 0 case B true -> 1 case C -> 2}",
        "let f x = match x {case (true,_,_) -> 1 case (_,false,_) -> 2}",
    ] {
        assert!(
            matches!(
                check(&format!("{src} let main () = ()")),
                Some(Failure::NonExhaustive(_))
            ),
            "{src}"
        )
    }
    let reject =
        |src: &str| check(&format!("{src} let main () = ()")).expect("accepted invalid program");
    for src in [
        "type t { A B } let f x = let A = x in ()",
        "type t { A B } let f x = let A = B in ()",
    ] {
        assert!(matches!(reject(src), Failure::RefutablePattern(_)), "{src}");
    }
    for src in [
        "type a { A } type b { B } let f x = match A {case B -> ()}",
        "type t<'a> { A ('a,'a) } let x = A (1,true)",
        "let x = if true then (1,2,3) else (1,(2,3))",
    ] {
        assert!(matches!(reject(src), Failure::Mismatch { .. }), "{src}");
    }
    for src in [
        "type t<'a> { End Next t<list<'a>> }",
        "type t { A x<i32> } type x { X }",
        "type t<'a> { A 'a } let eq x = x == x let bad = eq (A (func x -> x))",
        "let f x = x == x let bad = f (1,2,(func n -> n))",
    ] {
        assert!(matches!(reject(src), Failure::Unsupported(_)), "{src}");
    }
    assert!(matches!(
        reject("type t { A } type u { A }"),
        Failure::DuplicateBinder(_)
    ));
    assert!(matches!(reject("type t { A 'b }"), Failure::Unresolved(_)));
}

#[test]
fn triple_is_one_product() {
    let a = analyze_with_planning(
        "let three = (1,true,()) let main () = ()",
        1,
        &mut 10000,
        Planning::Full,
    )
    .unwrap();
    let (definition, _) = a.definitions().next().unwrap();
    let (_, Shape::Tuple(args)) = a
        .graph()
        .resolve(a.fact(definition.body).unwrap().judgment.ty, &mut 100)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(a.graph().arguments(args).unwrap().len(), 3);
}

#[test]
fn publication_is_atomic_and_redefinition_preserves_identity() {
    let mut session = Session::<()>::default();
    let mut n = 0;
    let mut submit = |src: &str, publish: bool| {
        n += 1;
        let parsed = parse_phrase(src).unwrap();
        let mut work = 100000;
        let ticket = match session.prepare(&parsed, n, &mut work, |view, _| {
            Ok::<_, ()>(!view.type_declarations().is_empty())
        }) {
            Ok(ticket) => ticket,
            Err(error) => return Some(error),
        };
        let (types, evaluation) = ticket.begin_evaluation();
        if publish {
            if types {
                assert!(evaluation.publish_types())
            } else {
                let _ = evaluation.publish(());
            }
        }
        None
    };
    assert!(submit("type alt { Some }", true).is_none());
    assert!(submit("let f a b = b", true).is_none());
    assert!(submit("f Some ()", true).is_none());
    assert!(submit("type t { Wrap i32 }", true).is_none());
    assert!(submit("let old = Wrap 1", true).is_none());
    assert!(submit("let read x = match x {case Wrap n -> n}", true).is_none());
    assert!(matches!(
        submit("type a { Escape } type b { Broken missing }", true),
        Some(Rejected::Check(Failure::Unresolved(_)))
    ));
    assert!(matches!(
        submit("Escape", true),
        Some(Rejected::Check(Failure::Unresolved(_)))
    ));
    assert!(submit("type t { Wrap bool }", false).is_none());
    assert!(submit("read (Wrap 2)", true).is_none());
    assert!(submit("type t { Wrap bool }", true).is_none());
    assert!(submit("read old", true).is_none());
    assert!(matches!(
        submit("read (Wrap true)", true),
        Some(Rejected::Check(Failure::Mismatch {
            expected: Constructor::Nominal(_),
            actual: Constructor::Nominal(_),
            ..
        }))
    ));
}

#[test]
fn uppercase_function_without_a_constructor_remains_a_definition() {
    assert_eq!(
        check("let main () = let Identity x = x in Identity ()"),
        None
    );
}

#[test]
fn admission_resolves_the_original_constructor_after_redefinition() {
    use glia_frontend::{types::TypeTemplateKind, Expression, Phrase};

    let mut session = Session::<()>::default();
    let mut publish = |source, revision| {
        let parsed = parse_phrase(source).unwrap();
        let mut work = 100_000;
        let prepared = session
            .prepare(&parsed, revision, &mut work, |view, _| {
                let declaration = &view.type_declarations()[0];
                let id = declaration.constructor("Tag").unwrap().id;
                assert_eq!(view.declaration(id.declaration()), Some(declaration));
                Ok::<_, ()>(id)
            })
            .unwrap();
        let (id, evaluation) = prepared.begin_evaluation();
        assert!(evaluation.publish_types());
        id
    };
    let old = publish("type packet { Empty Tag i32 }", 1);
    let current = publish("type packet { Tag bool Empty }", 2);
    assert_ne!(old.declaration(), current.declaration());
    assert_ne!(old.ordinal(), current.ordinal());

    let parsed = parse_phrase("match Tag true { case Empty -> false case Tag b -> b }").unwrap();
    let mut work = 100_000;
    let prepared = session
        .prepare(&parsed, 3, &mut work, |view, _| {
            let Phrase::Expression(expr) = view.parsed.root() else {
                panic!()
            };
            let Expression::Match(subject, arms) = expr.kind() else {
                panic!()
            };
            assert_eq!(view.fact(subject).unwrap().constructor, Some(current));
            let (pattern, _) = arms.iter().next_back().unwrap();
            assert_eq!(view.pattern(pattern).unwrap().constructor, Some(current));
            for (id, other, expected) in [
                (
                    old,
                    current,
                    TypeTemplateKind::Integer(glia_frontend::numeric::IntegerKind::I32),
                ),
                (current, old, TypeTemplateKind::Bool),
            ] {
                let family = view.declaration(id.declaration()).unwrap();
                assert!(family.constructor_by_id(other).is_none());
                let ctor = family.constructor_by_id(id).unwrap();
                let payload = ctor.payload.as_ref().unwrap();
                assert_eq!(payload.nodes().last().unwrap().1, expected);
            }
            Ok::<_, ()>(())
        })
        .unwrap();
    drop(prepared);
}

#[test]
fn recursive_results_discharge_equality_before_group_freeze() {
    let source = "type box<'a> { Box 'a }
        let rec make x = let _ = make x == make x in Box x";
    assert_eq!(
        check(&format!("{source} let main () = let _ = make 1 in ()")),
        None
    );
    assert!(matches!(
        check(&format!(
            "{source} let main () = let _ = make (func n -> n) in ()"
        )),
        Some(Failure::Unsupported(_))
    ));
}

#[test]
fn recursive_tree_search_generalizes_the_element() {
    let source = "type tree<'a> { Empty Leaf 'a Fork (tree<'a>, tree<'a>) }
        let rec contains needle t = match t {
            case Empty -> false
            case Leaf v -> v == needle
            case Fork (l,r) -> contains needle l || contains needle r
        }
        let main () =
            let _ = contains 2 (Fork (Leaf 2, Empty)) in
            let _ = contains true (Leaf true) in ()";
    assert_eq!(check(source), None);
}

#[test]
fn nested_uppercase_let_patterns_resolve_by_constructor() {
    let source = "type inner<'a> { Inner 'a } type outer<'a> { Outer inner<'a> }";
    for body in [
        "let Outer Inner x = Outer (Inner ()) in x",
        "let Outer Inner (x,y) = Outer (Inner ((),1)) in x",
        "let Foo Upper x = x in Foo 1 ()",
    ] {
        assert_eq!(
            check(&format!("{source} let main () = {body}")),
            None,
            "{body}"
        );
    }
    assert_eq!(
        check("type t { Leaf } type u { Node t } let main () = let Node Leaf = Node Leaf in ()"),
        None
    );
    assert!(matches!(
        check(
            "type t { Leaf Empty } type u { Node t } let main () = let Node Leaf = Node Leaf in ()"
        ),
        Some(Failure::RefutablePattern(_))
    ));
}

#[test]
fn wildcard_payload_preserves_bootstrap_and_shadowed_some() {
    assert!(matches!(
        check("let main () = let Some _ = None in ()"),
        Some(Failure::RefutablePattern(_))
    ));
    assert_eq!(
        check("type one { Some i32 } let main () = let Some _ = Some 1 in ()"),
        None
    );
}

#[test]
fn scalar_admission_rejects_the_first_declaration_at_its_original_span() {
    use glia_frontend::phrase::{plan, Failure as Admission, Limits};

    let mut session = Session::<()>::default();
    let limits = Limits {
        bodies: 32,
        pending: 64,
        operations: 256,
        calls: 32,
        bytes: 1 << 16,
    };
    let src = "  type left { L right } type right { R }";
    let parsed = parse_phrase(src).unwrap();
    assert!(matches!(
        session.prepare(&parsed, 17, &mut 100_000, |view, work| plan(view, work, limits)),
        Err(Rejected::Admission(Admission::Unsupported(origin)))
            if origin.source == 17 && &src[origin.span.clone()] == "type left { L right }"
    ));
    for (revision, constructor) in [(18, "L"), (19, "R")] {
        let parsed = parse_phrase(constructor).unwrap();
        let error = session
            .prepare(&parsed, revision, &mut 100_000, |_, _| Ok::<_, ()>(()))
            .err();
        assert!(
            matches!(error, Some(Rejected::Check(Failure::Unresolved(_)))),
            "{constructor}: {error:?}"
        );
    }

    let mut work = 100_000;
    let prepared = session
        .prepare(&parsed, 20, &mut work, |_, _| Ok::<_, ()>(()))
        .unwrap();
    assert!(prepared.begin_evaluation().1.publish_types());
    let name = parse_phrase("  R").unwrap();
    assert!(matches!(
        session.prepare(&name, 21, &mut 100_000, |view, work| plan(view, work, limits)),
        Err(Rejected::Admission(Admission::Unsupported(origin)))
            if origin.source == 21 && origin.span == (2..3)
    ));
}
