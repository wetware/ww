#[path = "fixtures/operation_cases.rs"]
mod cases;
#[path = "fixtures/operations.rs"]
mod operations;
use glia_frontend::{
    analysis::{analyze_with_prelude, analyze_with_prelude_and_planning, Failure, Prelude},
    types::{Constructor, Planning, RowExpr},
    Expression,
};

fn prelude(source: &str) -> Prelude<'_> {
    Prelude {
        source,
        revision: 9,
            contracts: &[],
    }
}

#[test]
fn operation_effects_and_provenance_under_both_planners() {
    for (case, source, expected) in cases::cases() {
        for planner in [Planning::Guarded, Planning::Full] {
            println!("{case} {planner:?}");
            let mut work = 1 << 21;
            let verdict = match analyze_with_prelude_and_planning(
                &source,
                1,
                prelude(cases::PRELUDE),
                &mut work,
                planner,
            ) {
                Ok(a) => operations::check(&a, case, &mut work),
                Err(Failure::Unresolved(o)) => {
                    assert_eq!(
                        &source[o.span],
                        if case == "missing" {
                            "Other::read"
                        } else {
                            "double"
                        }
                    );
                    "unresolved"
                }
                Err(Failure::Mismatch {
                    expected: Constructor::I32,
                    actual: Constructor::Unit,
                    site,
                }) => {
                    assert_eq!(&source[site.span], "()");
                    "mismatch"
                }
                Err(Failure::Conflict(proof)) => {
                    assert_eq!(proof.label.name(), "output");
                    assert_eq!(proof.required.source, 1);
                    assert_eq!(&source[proof.required.span], "perform IO::write_i32 9");
                    "conflict"
                }
                Err(f) => panic!("{f:?}"),
            };
            assert_eq!(verdict, expected);
        }
    }
}

#[test]
fn selected_signatures_and_occurrences_have_separate_identities() {
    let src = "let log x = x let main () = let _ = perform log 1 in perform log 2";
    let p = prelude("operation log : i32 -> unit !{trace}");
    let a = analyze_with_prelude(src, 1, p, &mut 4096).unwrap();
    let b = analyze_with_prelude(src, 1, p, &mut 4096).unwrap();
    let main = a.file().definitions().next_back().unwrap().body;
    let Expression::Let(first, last) = main.kind() else {
        panic!()
    };
    let first = a.performed(first.body).unwrap();
    let last_expr = last;
    let last = a.performed(last).unwrap();
    let (id, op) = a.operations().next().unwrap();
    assert_eq!(first.declaration, id);
    assert_eq!(last.declaration, id);
    assert_ne!(first.declared, last.declared);
    assert_ne!(first.effect, last.effect);
    assert_eq!(a.prelude().unwrap().revision, 9);
    assert_eq!(&p.source[op.span.clone()], p.source);
    assert_eq!(a.operation(id), Some(op));
    assert_ne!(id, b.operations().next().unwrap().0);
    assert!(b.operation(id).is_none());
    assert!(b.performed(last_expr).is_none());
    let RowExpr::Fixed(mut labels, _) = a.graph().inspect(first.declared, &mut 32).unwrap() else {
        panic!()
    };
    assert_eq!(labels.next().unwrap().name(), "trace");
    assert!(matches!(
        analyze_with_prelude(src, 1, prelude(""), &mut 4096),
        Err(Failure::Unresolved(_))
    ));
    assert!(matches!(
        analyze_with_prelude(
            src,
            1,
            prelude("operation log : unit -> unit !{}"),
            &mut 4096
        ),
        Err(Failure::Mismatch { .. })
    ));
}

#[test]
fn invalid_preludes_report_the_prelude_revision_even_if_unused() {
    let check = |p: &str| {
        analyze_with_prelude("let main () = ()", 1, prelude(p), &mut 4096)
            .err()
            .unwrap()
    };
    assert!(matches!(
        check("operation X"),
        Failure::Parse { revision: 9, .. }
    ));
    let p = "operation X : unit -> T !{}";
    let Failure::Unsupported(o) = check(p) else {
        panic!()
    };
    assert_eq!(o.source, 9);
    assert_eq!(&p[o.span], "T");
    let p = "operation A::x : unit -> unit !{} operation A :: x : i32 -> unit !{}";
    let Failure::DuplicateOperation(o) = check(p) else {
        panic!()
    };
    assert_eq!(o.source, 9);
    assert_eq!(&p[o.span], "A :: x");
}
