use super::*;
use crate::faults::TRIAL;

const EMIT: &str = "operation emit : i32 -> unit !{output}";
const CHAIN: &str = "let id x = x let wrap x = id x ";

#[test]
fn not_callable_survives_rollback_and_exact_retry() {
    let source = "let pair x !pure = (x, ()) let main () = pair 7 ()";
    let file = parse_file(source).unwrap();
    let start = source.find("pair 7").unwrap();
    let expected = Failure::NotCallable {
        site: Origin {
            source: 19,
            span: start..start + "pair 7".len(),
        },
        actual: Constructor::Pair,
    };
    let mut allocations = 0;
    let mut cutoffs = 0;
    for planner in [Planning::Full, Planning::Guarded] {
        for retention in [Retention::Conservative, Retention::ClosedFirstOrder] {
            for policy in [
                Graph::reference,
                Graph::factoring,
                Graph::summarizing,
                Graph::covering,
                Graph::endpoints,
            ] {
                let run = |graph: &mut Graph, fail, budget| {
                    let mut work = budget;
                    let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
                    let mut span = 0..source.len();
                    TRIAL.set(Some((0, fail)));
                    let problem = check::command(
                        &mut tx,
                        &file,
                        source,
                        19,
                        &mut span,
                        check::Declarations::default(),
                        retention,
                    )
                    .err()
                    .unwrap();
                    drop(tx);
                    let failure = problem.at(Origin { source: 19, span });
                    let requests = TRIAL.take().unwrap().0;
                    assert!(graph.joins().is_empty() && graph.constraints().is_empty());
                    (failure, requests, budget - work)
                };
                let (original, requests, cost) = run(&mut policy(), 0, 1 << 21);
                assert_eq!(original, expected);
                allocations += requests;
                cutoffs += cost;
                for (fail, budget) in (1..=requests)
                    .map(|i| (i, cost))
                    .chain((0..cost).map(|w| (0, w)))
                {
                    let mut graph = policy();
                    let (failure, _, used) = run(&mut graph, fail, budget);
                    if fail == 0 {
                        assert_eq!(failure, Failure::Resource(Error::WorkLimit));
                        assert_eq!(used, budget);
                    } else {
                        assert_eq!(failure, Failure::Resource(Error::Allocation));
                    }
                    let (retry, _, used) = run(&mut graph, 0, cost);
                    assert_eq!(used, cost);
                    assert_eq!(retry, original);
                }
            }
        }
    }
    println!("not callable allocations={allocations} cutoffs={cutoffs}");
}

#[test]
fn post_parse_faults_and_exact_retry() {
    let cases = [
        ("let main () !pure = wrap ()", true, false),
        ("let a = wrap let main () !pure = a ()", false, false),
        (
            "let p () f !pure = f () let a = p let q = a ()
             let writer () = perform emit 7 let main () = q writer",
            true,
            true,
        ),
    ];
    sweep("retention", &cases);
}

#[test]
fn retained_callback_evidence_after_optional_allocation_failure() {
    sweep(
        "q h",
        &[(
            "let w () = perform emit 7 let h () = w () let p () f !pure = f ()
         let q = p () let main () = q h",
            true,
            true,
        )],
    );
}

#[test]
fn arithmetic_faults_and_exact_retry() {
    let cases = [
        (
            "let calc x !pure = - -(x + 2 * x - (x - 3))
             let main () = let _ = calc 7 in ()",
            true,
            false,
        ),
        (
            "let writer x = let _ = perform emit 7 in x
             let calc f !pure = 1 + -(f 7 * 2)
             let main () = let _ = calc writer in ()",
            true,
            true,
        ),
    ];
    sweep("arithmetic", &cases);
}

fn sweep(label: &str, cases: &[(&str, bool, bool)]) {
    sweep_with(label, cases, Selection::Empty);
}

#[test]
fn projection_faults_and_exact_retry() {
    let cases = [
        (
            "let pick = Pair::second let p = ((), (func x -> x)) let main () !pure = pick p ()",
            true,
            false,
        ),
        (
            concat!(
                "let writer x = let _ = perform emit 7 in x ",
                "let both f !pure = Pair::first (f 1, f 2) let main () = let _ = both writer in ()"
            ),
            true,
            true,
        ),
    ];
    sweep_with(
        "projections",
        &cases,
        Selection::Projections(&projection_tests::declarations()),
    );
}

fn sweep_with(label: &str, cases: &[(&str, bool, bool)], selection: Selection<'_>) {
    let mut allocations = 0;
    let mut cutoffs = 0;
    let mut truncated = 0;
    for &(tail, folds, conflict) in cases {
        let source = format!("{CHAIN}{tail}");
        let file = parse_file(&source).unwrap();
        for planner in [Planning::Guarded, Planning::Full] {
            for policy in [
                Graph::reference,
                Graph::factoring,
                Graph::summarizing,
                Graph::covering,
                Graph::endpoints,
            ] {
                let run = |graph: &mut Graph, fail, budget| {
                    let mut work = budget;
                    let ops = crate::parse_prelude(EMIT).unwrap();
                    let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
                    TRIAL.set(Some((0, fail)));
                    let built = check::command(
                        &mut tx,
                        &file,
                        &source,
                        1,
                        &mut (0..source.len()),
                        check::Declarations {
                            operations: Some((2, ops)),
                            selection,
                            contracts: &[],
                        },
                        Retention::ClosedFirstOrder,
                    );
                    let mut tentative = None;
                    let verdict = match built {
                        Ok((id, tables)) => {
                            assert!(tables.retention_work > 0);
                            assert_eq!(tx.scheme_stats().empty_left > 0, folds);
                            tentative = Some(id);
                            tx.commit()
                        }
                        Err(Problem::Solver(e)) => {
                            drop(tx);
                            Err(e)
                        }
                        Err(_) => panic!("unexpected source failure"),
                    };
                    let requests = TRIAL.take().unwrap().0;
                    (verdict, tentative, requests, budget - work)
                };
                let (expected, _, requests, cost) = run(&mut policy(), 0, 1 << 21);
                assert_eq!(expected.is_ok(), !conflict);
                if let Err(Error::Conflict(c)) = &expected {
                    assert_eq!(&source[c.required.span.clone()], "perform emit 7");
                    assert_eq!(&source[c.pin().unwrap().origin.span.clone()], "!pure");
                }
                allocations += requests;
                cutoffs += cost;
                for (fail, budget) in (1..=requests)
                    .map(|i| (i, cost))
                    .chain((0..cost).map(|w| (0, w)))
                {
                    let mut graph = policy();
                    let (result, stale, _, used) = run(&mut graph, fail, budget);
                    match (&expected, result) {
                        (_, Err(Error::Allocation)) if fail != 0 => (),
                        (_, Err(Error::WorkLimit)) if fail == 0 => assert_eq!(used, budget),
                        (Err(Error::Conflict(full)), Err(Error::Conflict(c))) if c.truncated => {
                            purity_tests::compare(full, &c);
                            TRIAL.set(Some((0, 1)));
                            let view = c.evidence();
                            assert_eq!(view.steps, c.absence);
                            assert_eq!(view.label, &full.label);
                            assert_eq!(view.required, &full.required);
                            assert_eq!(view.pin.unwrap().origin, full.pin().unwrap().origin);
                            assert!(view.truncated);
                            assert_eq!(TRIAL.take().unwrap().0, 0);
                            truncated += 1;
                        }
                        (_, other) => panic!("unexpected fault result {other:?}"),
                    }
                    assert!(graph.joins().is_empty() && graph.constraints().is_empty());
                    let (retry, _, _, used) = run(&mut graph, 0, cost);
                    assert_eq!(used, cost);
                    match (&expected, retry) {
                        (Ok(()), Ok(())) => (),
                        (Err(Error::Conflict(full)), Err(Error::Conflict(c))) => {
                            purity_tests::compare(full, &c);
                            assert!(!c.truncated);
                        }
                        (_, other) => panic!("unexpected retry {other:?}"),
                    }
                    if let Some(id) = stale {
                        assert_eq!(graph.initializer(id), Err(Error::InvalidHandle));
                    }
                }
            }
        }
    }
    assert!(truncated > 0);
    println!("{label} allocations={allocations} cutoffs={cutoffs} truncated={truncated}");
}

#[test]
fn map_literal_faults_and_exact_retry() {
    let cases = [
        (
            "let store k v !pure = {k: v}
             let main () = let _ = store (1, true) id in ()",
            false,
            false,
        ),
        (
            "let writer x = let _ = perform emit 7 in x
             let calc x !pure = let _ = {x: 1, writer 2: 3} in ()
             let main () = let _ = calc 1 in ()",
            true,
            true,
        ),
        (
            "let calc x !pure = let _ = {\"a\": x, \"b\": 1} in ()
             let main () = let _ = calc 7 in ()",
            true,
            false,
        ),
        (
            "let writer x = let _ = perform emit 7 in x
             let calc x !pure = let _ = {\"a\": x, \"b\": writer 1} in ()
             let main () = let _ = calc 2 in ()",
            true,
            true,
        ),
    ];
    sweep("maps", &cases);
}

#[test]
fn pipe_faults_and_exact_retry() {
    let cases = [
        (
            "let calc x !pure = x | id | id let main () = let _ = calc 7 in ()",
            false,
            false,
        ),
        (
            "let writer x = let _ = perform emit 7 in x
             let calc f !pure = 1 | f let main () = let _ = calc writer in ()",
            true,
            true,
        ),
    ];
    sweep("pipes", &cases);
}

#[test]
fn pair_faults_and_exact_retry() {
    sweep(
        "pairs",
        &[
            (
                "let keep x y = y let g = keep () let p = ((func x -> x), (g, ())) let q = p
          let main () !pure = let _ = (p, q) in ()",
                true,
                false,
            ),
            (
                "let writer x = let _ = perform emit 7 in x let both f !pure = (f 1, f 2)
          let main () = let _ = both writer in ()",
                true,
                true,
            ),
        ],
    );
}

#[test]
fn ordinary_faults_and_exact_retry() {
    let (inventory, _) = ordinary_tests::checks::inventory("All");
    let cases = [
        ("let main () !pure = let _ = Option::fold 0 Byte::to_i32 (Byte::of_i32 255) in ()", true, false),
        ("let fold d k o !pure = Option::fold d k o let main () = fold () (func b -> perform emit 7) (Byte::of_i32 256)",true,true),
    ];
    sweep_with("ordinary", &cases, Selection::Ordinary(&inventory));
}

#[test]
fn branching_faults_and_exact_retry() {
    sweep(
        "branching",
        &[
            (
                r#"let links p !pure = if p == "/" then 5 else if p == "/docs" then 1 else 0
            let main () = let _ = links "/" > 1 in ()"#,
                true,
                false,
            ),
            (
                "let writer x = let _ = perform emit 7 in x
          let choose f !pure = if true then 0 else f 1
          let main () = let _ = choose writer in ()",
                true,
                true,
            ),
        ],
    );
}

#[test]
fn patterns_faults_and_exact_retry() {
    sweep(
        "patterns",
        &[
            (
                "let check entry !pure = let (pass, x) = (func i -> i, entry) in
          match x { case Some (true, _) -> pass () case Some (_, _) -> () case None -> () }
          let main () = check (Some (false, 1))",
                true,
                false,
            ),
            (
                "let writer x = perform emit 7
          let choose f !pure = match None { case Some n -> f n case None -> () }
          let main () = choose writer",
                true,
                true,
            ),
        ],
    );
}

#[test]
fn list_faults_and_exact_retry() {
    sweep(
        "lists",
        &[
            (
                "let inspect xs !pure = match xs {
          case [] -> [] case [None, .._] -> [1]
          case [Some x, ..rest] -> [x, 2, ..[3]] }
          let main () = let _ = inspect [Some 4, None] in ()",
                true,
                false,
            ),
            (
                "let writer x = perform emit 7
          let choose fs !pure = match fs {case [] -> () case [f, .._] -> f 1}
          let main () = choose [writer]",
                true,
                true,
            ),
        ],
    );
}

#[test]
fn pinned_faults_and_exact_retry() {
    let inventory = pinned_tests::declarations();
    let cases = [
        (
            "let calc xs !pure = List::map (func x -> x) xs let main () = let _ = calc [1] in ()",
            true,
            false,
        ),
        (
            "let writer x = let _ = perform emit 7 in x
             let calc f !pure = List::map f [1] let main () = let _ = calc writer in ()",
            true,
            true,
        ),
        (
            "let calc m !pure = Map::update \"k\" (func old -> old) m
             let main () = let _ = calc {\"k\": 1} in ()",
            true,
            false,
        ),
        (
            "let writer acc x = let _ = perform emit 7 in acc
             let calc f !pure = List::fold f 0 [1] let main () = let _ = calc writer in ()",
            true,
            true,
        ),
    ];
    sweep_with("pinned", &cases, Selection::Pinned(&inventory));
}

#[test]
fn short_circuit_faults_and_exact_retry() {
    let cases = [
        (
            "let calc x !pure = x || false let main () = let _ = calc true in ()",
            true,
            false,
        ),
        (
            "let writer () = let _ = perform emit 7 in true
             let calc f !pure = (true || false) && f ()
             let main () = let _ = calc writer in ()",
            true,
            true,
        ),
    ];
    sweep("short-circuit", &cases);
}

#[test]
fn adt_faults_and_exact_retry() {
    sweep(
        "adt",
        &[
            (
                "type tree<'a> { End Node ('a,tree<'a>,tree<'a>) }
          let same x = x == x
          let inspect t !pure = match t {case End -> true case Node (x,_,_) -> same x}
          let main () = let _ = inspect (Node (1,End,End)) in ()",
                true,
                false,
            ),
            (
                "type box<'a> { Box 'a }
          let writer x = perform emit 7
          let visit b !pure = match b {case Box f -> f ()}
          let main () = visit (Box writer)",
                true,
                true,
            ),
        ],
    );
}
