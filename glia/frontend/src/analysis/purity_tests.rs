use super::*;
use crate::types::ReplayEvidence;

#[path = "../../tests/fixtures/purity_cases.rs"]
mod cases;

#[path = "retention_tests.rs"]
mod retention;

fn run_case(graph: Graph, planner: Planning, source: &str) -> Option<Conflict> {
    let file = parse_file(source).unwrap();
    check_case(graph, planner, source, &file)
}

fn check_case(graph: Graph, planner: Planning, source: &str, file: &File) -> Option<Conflict> {
    trial(graph, planner, source, file, Retention::Conservative).2
}

fn trial(
    graph: Graph,
    planner: Planning,
    source: &str,
    file: &File,
    retention: Retention,
) -> (Graph, Tables, Option<Conflict>) {
    trial_with(
        graph,
        planner,
        source,
        file,
        retention,
        cases::PRELUDE,
        Selection::Empty,
    )
    .unwrap()
}

fn trial_with(
    mut graph: Graph,
    planner: Planning,
    source: &str,
    file: &File,
    retention: Retention,
    prelude: &str,
    selection: Selection<'_>,
) -> Result<(Graph, Tables, Option<Conflict>), Failure> {
    let ops = crate::parse_prelude(prelude).unwrap();
    let mut work = 1 << 21;
    let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
    let mut span = 0..source.len();
    let (_, tables) = check::command(
        &mut tx,
        file,
        source,
        1,
        &mut span,
        check::Declarations {
            operations: Some((9, ops)),
            selection,
        },
        retention,
    )
    .map_err(|e| e.at(Origin { source: 1, span }))?;
    let conflict = match tx.commit() {
        Ok(()) => None,
        Err(Error::Conflict(c)) => Some(c),
        Err(e) => panic!("{e:?}"),
    };
    Ok((graph, tables, conflict))
}

// Transaction births differ. Identify each replay by its source use,
// binding and declaration, including the distinction between alias and target.
fn site(r: &ReplayEvidence) -> (&Origin, &Origin, u32, &Origin, u32, &Origin, bool) {
    (
        &r.original,
        &r.usage,
        r.binding.index,
        &r.binding_origin,
        r.declaration.index,
        &r.declaration_origin,
        r.derivation.is_some(),
    )
}

pub(super) fn compare(expected: &Conflict, actual: &Conflict) {
    assert_eq!(expected.label, actual.label);
    assert_eq!(expected.primary, actual.primary);
    assert_eq!(expected.required, actual.required);
    let [a, b] = [expected, actual].map(|c| &c.absence[0]);
    assert_eq!(
        (a.reason, &a.origin, a.derived),
        (b.reason, &b.origin, b.derived)
    );
    assert_eq!(a.replay.as_ref().map(site), b.replay.as_ref().map(site));
    let [left, right] = [a, b].map(|s| {
        s.pin.as_ref().map(|p| {
            let same = p
                .replay
                .as_ref()
                .zip(s.replay.as_ref())
                .map(|(x, y)| x.instance == y.instance);
            (&p.origin, p.multiple, p.replay.as_ref().map(site), same)
        })
    });
    assert_eq!(left, right);
}

fn compare_policies(src: &str) -> Option<Conflict> {
    let expected = run_case(Graph::reference(), Planning::Full, src);
    for planner in [Planning::Guarded, Planning::Full] {
        for graph in [
            Graph::reference,
            Graph::factoring,
            Graph::summarizing,
            Graph::covering,
            Graph::endpoints,
        ] {
            let result = retention::compare_construction(graph, planner, src);
            assert_eq!(result.is_some(), expected.is_some(), "{src}");
            if let Some(c) = &expected {
                compare(c, result.as_ref().unwrap());
            }
        }
    }
    expected
}

#[test]
fn purity_matches_full_binary_replay() {
    for (name, src, verdict) in cases::cases() {
        assert_eq!(compare_policies(&src).is_none(), verdict == "ok", "{name}");
    }
}

#[test]
fn arithmetic_matches_binary_replay() {
    let source = "let id x = x let wrap x = id x
        let mark n = let _ = perform Trace::emit n in n
        let apply f x !pure = -(f x * 2 - x)
        let main () = let _ = apply wrap 3 in let _ = apply";
    assert!(compare_policies(&format!("{source} id 4 in ()")).is_none());
    let bad = format!("{source} mark 4 in ()");
    let conflict = compare_policies(&bad).unwrap();
    assert_eq!(
        &bad[conflict.required.span.clone()],
        "perform Trace::emit n"
    );
    assert_eq!(&bad[conflict.primary.span.clone()], "mark");
    let replay = conflict.pin().unwrap().replay.as_ref().unwrap();
    assert_eq!(replay.usage.span.start, bad.rfind("apply").unwrap());

    let src = "let p x !pure = -x let q x !pure = x + 1
        let writer x = let _ = perform Trace::emit x in x
        let both k = let _ = k p in let _ = k q in k writer let main () = ()";
    let c = compare_policies(src).unwrap();
    let replay = c.pin().unwrap().replay.as_ref().unwrap();
    assert_eq!(&src[replay.usage.span.clone()], "q");
}

#[test]
fn annotated_functions_are_outside_unary_ir() {
    use crate::ir::{Failure as IrFailure, Program};
    for planner in [Planning::Full, Planning::Guarded] {
        for src in [
            "let f x !pure = x let main () = f ()",
            "let id x = x let g x = id x let f x !pure = x let main () = g ()",
            "let main () = let f x !pure = x in f ()",
        ] {
            for policy in [Retention::Conservative, Retention::ClosedFirstOrder] {
                let mut work = 4096;
                let analysis =
                    analyze_with_retention(src, 1, None, &mut work, planner, policy).unwrap();
                let start = src.find("let f").unwrap();
                for _ in 0..2 {
                    let Err(IrFailure::Unsupported(site)) = Program::build(&analysis, &mut work)
                    else {
                        panic!()
                    };
                    assert_eq!(site.source, 1);
                    assert_eq!(site.span, start..start + "let f x !pure = x".len());
                }
            }
        }
    }
}

#[test]
fn folding_an_earlier_writer_changes_the_mandatory_absence_step() {
    use crate::types::Reason;
    let src = "let writer () = perform Trace::emit 7 let noop () !pure = ()
        let a = noop let both k = let _ = k a in k writer let main () = ()";
    let mut file = parse_file(src).unwrap();
    let run = |file: &File| check_case(Graph::reference(), Planning::Full, src, file).unwrap();
    let binary = compare_policies(src).unwrap();
    assert_eq!(binary.absence[0].reason, Reason::AbsentResult);
    // Negative control. The leaf keeps its endpoint. The only other
    // effect on a matched arrow is the unannotated writer's perform.
    file.arena.has_pure = false;
    let folded = run(&file);
    assert_eq!(folded.absence[0].reason, Reason::Equality);
    assert_eq!(binary.required, folded.required);
    assert_eq!(binary.pin().unwrap().origin, folded.pin().unwrap().origin);
}

#[test]
fn captured_callbacks_jointly_explain_the_conflict() {
    let source = "let writer () = perform Trace::emit 7
        let both f g =
          let x () !pure = f () in
          let y () !pure = g () in
          let run () = let _ = f () in g () in run
        let bad f g k = let _ = k (both f g) in k writer
        let main () = ()";
    let c = compare_policies(source).unwrap();
    let pin = c.pin().unwrap();
    assert!(pin.multiple);
    assert_eq!(pin.origin.span.start, source.rfind("!pure").unwrap());
    assert_eq!(
        &source[pin.replay.as_ref().unwrap().usage.span.clone()],
        "both"
    );
    assert_eq!(&source[c.required.span], "perform Trace::emit 7");
    for name in ["x", "y"] {
        let released = source.replace(&format!("let {name} () !pure"), &format!("let {name} ()"));
        assert!(compare_policies(&released).is_none());
    }
    // Both branches now use the same constrained callback. The pin
    // on g is disconnected, and two paths to x still count only once.
    let repeated = source.replace("in g () in run", "in f () in run");
    let c = compare_policies(&repeated).unwrap();
    assert!(!c.pin().unwrap().multiple);
    assert_eq!(
        c.pin().unwrap().origin.span.start,
        repeated.find("!pure").unwrap()
    );
}

#[test]
fn only_the_instance_supplied_a_writer_conflicts() {
    let defs = "let id x = x let writer () = perform Trace::emit 7
        let apply f x = f x let checked f x !pure = apply f x";
    for (first, last) in [("writer ()", "id 0"), ("id 0", "writer ()")] {
        let src =
            format!("{defs} let main () = let _ = checked {first} in let _ = checked {last} in ()");
        let c = compare_policies(&src).unwrap();
        let replay = c.pin().unwrap().replay.as_ref().unwrap();
        assert_eq!(replay.usage.span.start, src.find("checked writer").unwrap());
        assert_eq!(&src[c.primary.span], "writer");
        assert!(compare_policies(&src.replace(" !pure", "")).is_none());
    }
}
