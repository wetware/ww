use super::*;
use Scalar::Text as T;

pub(in crate::ir::specialize) const REUSE: &str = r#"
    let id x = x
    let alias = id
    let keep x = let saved = alias x in saved
    let root () = "/"
    let main () =
      let _ = id 42 in
      let _ = alias "/about" in
      let _ = keep (root ()) in
      let _ = keep "λ" in
      let _ = id "/about" in
      id ()
"#;

#[test]
fn shared_code_keeps_distinct_calls_instantiations_and_results() {
    let mut baseline = None;
    for planner in PLANNERS {
        for revision in [1, 2] {
            let mut work = 100_000;
            let a = analyze_with_planning(REUSE, revision, &mut work, planner).unwrap();
            let ir = Program::build(&a, &mut work).unwrap();
            let before = work;
            let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
            let keys: Vec<_> = plan
                .bodies
                .iter()
                .map(|b| {
                    check_sites(&plan, b.def, &plan.ops[b.ops.clone()]);
                    let root = ir
                        .roots()
                        .iter()
                        .position(|d| d.binding == b.key.declaration)
                        .unwrap();
                    (root, b.key.argument, b.key.result)
                })
                .collect();
            assert_eq!(
                keys,
                [
                    (4, U, U),
                    (0, I, I),
                    (0, T, T),
                    (3, U, T),
                    (2, T, T),
                    (0, U, U)
                ]
            );
            let calls: Vec<_> = plan
                .ops
                .iter()
                .filter_map(|op| match op {
                    Action::Call {
                        target, instance, ..
                    } => Some((*target, instance.id)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                calls.iter().map(|c| c.0).collect::<Vec<_>>(),
                [1, 2, 3, 4, 4, 2, 5, 2]
            );
            for (i, (_, id)) in calls.iter().enumerate() {
                assert!(calls[..i].iter().all(|other| other.1 != *id));
            }
            // The common site checks validate the original alias target,
            // instance and latent effect occurrence against the graph.
            let trace = events(&plan);
            if let Some(expected) = &baseline {
                assert_eq!(expected, &trace);
            } else {
                baseline = Some(trace);
            }
            eprintln!("strings {planner:?} bodies={} calls={} actions={} requested={} plan_work={} pending={}",plan.bodies.len(),plan.usage.calls,plan.ops.len(),plan.usage.requested,before-work,plan.usage.peak_pending);
        }
    }
}

#[test]
fn string_results_do_not_admit_captures_or_string_pairs() {
    for source in [
        r#"let hidden = "x" let get () = hidden let main () = let _ = get () in ()"#,
        r#"let f x = (x, ()) let main () = let _ = f "x" in ()"#,
        r#"let main () = let p = ("x", 1) in ()"#,
    ] {
        for planner in PLANNERS {
            let a = analyze_with_planning(source, 1, &mut 4096, planner).unwrap();
            let ir = Program::build(&a, &mut 4096).unwrap();
            assert!(matches!(
                Plan::build(&ir, &mut 4096, Limits::default()),
                Err(Failure::Unsupported(_))
            ));
        }
    }
}
