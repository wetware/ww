use super::*;

pub(in crate::ir::specialize) const PIPE: &str = r#"
    let inc x = x + 1
    let main () =
      let _ = (1 | inc | (func x -> x * 2)) in
      let _ = 2 | (let _ = 1 in inc) in
      ()
"#;

#[test]
fn pipeline_plans_retain_exact_stages_joins_and_deterministic_actions() {
    let source = "let inc x = x + 1 let main () = let _ = 1 | inc | inc in ()";
    let mut baseline = None;
    for planner in PLANNERS {
        for revision in [1, 1, 7] {
            let mut work = 100_000;
            let a = analyze_with_planning(source, revision, &mut work, planner).unwrap();
            let ir = Program::build(&a, &mut work).unwrap();
            let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
            assert!(plan.pipeline);
            let stages: Vec<_> = plan
                .ops
                .iter()
                .filter_map(|op| match op {
                    Action::PipeSuspend { stage, input } => Some((*stage, *input)),
                    _ => None,
                })
                .collect();
            assert_eq!(stages.len(), 2);
            for (index, (stage, input)) in stages.iter().enumerate() {
                assert!(std::ptr::eq(*stage, &ir.pipes[index]));
                assert_eq!(*input, ValueKind::Scalar(Scalar::I32));
                assert_eq!(stage.outer.origin.span, stage.span);
                assert_eq!(stage.inner.origin.span, stage.span);
                assert_eq!(stage.inner.right.row(), stage.application.callee.evaluation);
                assert_eq!(
                    stage.inner.left.row(),
                    stage.application.argument.evaluation
                );
                assert_eq!(stage.outer.result, stage.application.effect);
                assert_eq!(&source[stage.pipe.clone()], "|");
            }
            let calls: Vec<_> = plan
                .ops
                .iter()
                .filter_map(|op| match op {
                    Action::PipeCall { target, stage, .. } => Some((*target, *stage)),
                    _ => None,
                })
                .collect();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].0, calls[1].0);
            assert!(std::ptr::eq(calls[0].1, &ir.pipes[0]));
            assert!(std::ptr::eq(calls[1].1, &ir.pipes[1]));
            let keys: Vec<_> = plan
                .bodies
                .iter()
                .map(|body| (body.key.argument, body.key.result))
                .collect();
            assert_eq!(keys, [(U, U), (I, I)]);
            let trace = events(&plan);
            if let Some(first) = &baseline {
                assert_eq!(first, &trace);
            } else {
                baseline = Some(trace);
            }
        }
    }
}

#[test]
fn pipeline_callback_stage_is_inline_and_rejects_captures_or_dynamic_targets() {
    let source = "let inc x = x + 1 let main () = let _ = 1 | (func x -> x * 2) in ()";
    for planner in PLANNERS {
        let mut work = 100_000;
        let a = analyze_with_planning(source, 1, &mut work, planner).unwrap();
        let ir = Program::build(&a, &mut work).unwrap();
        let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
        assert!(plan.pipeline);
        assert_eq!(
            plan.ops
                .iter()
                .filter(|op| matches!(op, Action::PipeCallbackBegin { .. }))
                .count(),
            1
        );
        assert_eq!(
            plan.ops
                .iter()
                .filter(|op| matches!(op, Action::PipeCallbackEnd { .. }))
                .count(),
            1
        );
        assert_eq!(plan.bodies.len(), 1);
    }
    for (source, rejected) in [
        (
            "let inc x = x + 1 let k () = inc let main () = let _ = 1 | k () in ()",
            "k ()",
        ),
        (
            "let main () = let x = 2 in let _ = 1 | (func y -> x) in ()",
            "x",
        ),
    ] {
        for planner in PLANNERS {
            let mut work = 100_000;
            let a = analyze_with_planning(source, 1, &mut work, planner).unwrap();
            let ir = Program::build(&a, &mut work).unwrap();
            let Err(Failure::Unsupported(site)) = Plan::build(&ir, &mut work, Limits::default())
            else {
                panic!("expected unsupported pipeline for {source}");
            };
            assert_eq!(&source[site.span], rejected);
        }
    }
}

#[test]
fn deep_pipelines_are_iterative_and_bounded() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let stages = " | inc".repeat(2048);
            let source = format!("let inc x = x + 1 let main () = let _ = 1{stages} in ()");
            for planner in PLANNERS {
                let mut work = 10_000_000;
                let a = analyze_with_planning(&source, 1, &mut work, planner).unwrap();
                let ir = Program::build(&a, &mut work).unwrap();
                let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
                assert!(plan.pipeline);
                assert_eq!(plan.bodies.len(), 2);
                assert_eq!(
                    plan.ops
                        .iter()
                        .filter(|op| matches!(op, Action::PipeSuspend { .. }))
                        .count(),
                    2048
                );
                assert_eq!(
                    plan.ops
                        .iter()
                        .filter(|op| matches!(op, Action::PipeCall { .. }))
                        .count(),
                    2048
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
