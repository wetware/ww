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
