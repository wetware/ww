use super::*;
use crate::faults::TRIAL;

const EMIT: &str = "operation emit : i32 -> unit !{output}";
const CHAIN: &str = "let id x = x let wrap x = id x ";

#[test]
fn post_parse_faults_and_exact_retry() {
    let mut allocations = 0;
    let mut cutoffs = 0;
    let mut truncated = 0;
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
    for (tail, folds, conflict) in cases {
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
                        Some((2, ops)),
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
    println!("retention allocations={allocations} cutoffs={cutoffs} truncated={truncated}");
}
