//! Check observations from the source fixtures in the guest. The caller
//! supplies source bytes, including for rejected programs.
use glia_frontend::{
    analysis::{
        analyze, analyze_with_ordinary, analyze_with_pinned, analyze_with_planning,
        analyze_with_prelude, analyze_with_prelude_and_planning, analyze_with_projections,
        analyze_with_retention, Analysis, Failure, PipeOperand, Prelude, Retention,
    },
    types::{Graph, Planning, RowExpr, SchemeStats, Shape, Ty},
    Expression,
};

#[path = "../../../../glia/frontend/tests/fixtures/arithmetic_checks.rs"]
mod arithmetic_checks;
#[path = "../../../../glia/frontend/tests/fixtures/collections_checks.rs"]
mod collections_checks;
#[path = "../../../../glia/frontend/tests/fixtures/merged_call.rs"]
mod merged_call;
#[path = "../../../../glia/frontend/tests/fixtures/operations.rs"]
mod operations;
#[path = "../../../../glia/frontend/tests/fixtures/ordinary_checks.rs"]
mod ordinary_checks;
#[path = "../../../../glia/frontend/tests/fixtures/pair_checks.rs"]
mod pair_checks;
#[path = "../../../../glia/frontend/tests/fixtures/projection_checks.rs"]
mod projection_checks;
#[path = "../../../../glia/frontend/tests/fixtures/purity_checks.rs"]
mod purity_checks;
#[path = "../../../../glia/frontend/tests/fixtures/staged.rs"]
mod staged;

pub struct Sample {
    pub verdict: &'static str,
    pub work: u32,
    pub stats: Option<SchemeStats>,
    pub stages: usize,
}

pub fn run(src: &str, mode: u8) -> Sample {
    const WORK: u32 = 1 << 21;
    let mut work = WORK;
    let full = matches!(mode, b'R' | b'K' | b'X');
    let mut case = None;
    let result = if matches!(mode, b'K' | b'L' | b'X' | b'Y') {
        let (name, inputs) = src.split_once('\0').unwrap();
        let (source, command) = inputs.split_once('\0').unwrap();
        case = Some(name);
        let prelude = Prelude {
            source,
            revision: 9,
            contracts: &[],
        };
        let planning = if full {
            Planning::Full
        } else {
            Planning::Guarded
        };
        let retention = if matches!(mode, b'X' | b'Y') {
            Retention::ClosedFirstOrder
        } else {
            Retention::Conservative
        };
        if let Some(key) = name.strip_prefix("pinned-") {
            let (profile, id) = key.split_once('-').unwrap();
            assert!(matches!(profile, "S" | "N"));
            assert!(!id.is_empty());
            let declarations = collections_checks::declarations();
            let pinned = if profile == "S" {
                &declarations[..]
            } else {
                &[]
            };
            analyze_with_pinned(
                command,
                1,
                Some(prelude),
                pinned,
                &mut work,
                planning,
                retention,
            )
        } else if let Some(key) = name.strip_prefix("ordinary-") {
            let (items, n) = ordinary_checks::inventory(key.trim_end());
            analyze_with_ordinary(
                command,
                1,
                Some(prelude),
                &items[..n],
                &mut work,
                planning,
                retention,
            )
        } else if let Some(key) = name.strip_prefix("proj-") {
            let selected = projection_checks::inventory();
            analyze_with_projections(
                command,
                1,
                Some(prelude),
                projection_checks::select(key.trim_end(), &selected),
                &mut work,
                planning,
                retention,
            )
        } else if retention == Retention::ClosedFirstOrder {
            analyze_with_retention(command, 1, Some(prelude), &mut work, planning, retention)
        } else if full {
            analyze_with_prelude_and_planning(command, 1, prelude, &mut work, Planning::Full)
        } else {
            analyze_with_prelude(command, 1, prelude, &mut work)
        }
    } else if full {
        analyze_with_planning(src, 1, &mut work, Planning::Full)
    } else {
        analyze(src, 1, &mut work)
    };
    // Report analysis work separately from the cost of checking the result.
    let spent = WORK - work;
    let mut stats = None;
    let mut stages = 0;
    let verdict = match result {
        Ok(analysis) => {
            let verdict = match case {
                Some("short") => {
                    let graph = analysis.graph();
                    let main = analysis.file().definitions().next_back().unwrap().body;
                    let Expression::Let(local, _) = main.kind() else {
                        panic!()
                    };
                    let Expression::Pipe(first, links) = local.body.kind() else {
                        panic!()
                    };
                    assert!(matches!(first.kind(), Expression::ShortCircuit(..)));
                    assert_eq!(links.len(), 1);
                    let step = analysis.pipe(local.body).unwrap().next().unwrap();
                    assert_eq!(
                        step.application.argument,
                        analysis.fact(first).unwrap().judgment
                    );
                    assert_eq!(
                        graph
                            .resolve(step.application.result.ty, &mut work)
                            .unwrap()
                            .1,
                        Shape::I32
                    );
                    "checked"
                }
                Some("map") => {
                    let graph = analysis.graph();
                    let table = analysis
                        .definitions()
                        .find(|(d, _)| d.binder.value.as_deref() == Some("table"))
                        .unwrap()
                        .0
                        .body;
                    let Expression::Map(entries) = table.kind() else {
                        panic!()
                    };
                    assert_eq!(entries.len(), 2);
                    let mut items = analysis.map(table).unwrap();
                    let first = items.next().unwrap();
                    let second = items.next().unwrap();
                    assert!(items.next().is_none());
                    assert_eq!(first.key_text.unwrap().as_bytes(), &[0xc3, 0xa9]);
                    assert_eq!(second.key_text.unwrap().as_bytes(), &[0x65, 0xcc, 0x81]);
                    assert_eq!(
                        graph.resolve(first.key_judgment.ty, &mut work).unwrap().1,
                        Shape::String
                    );
                    assert_eq!(
                        graph.resolve(first.judgment.ty, &mut work).unwrap().1,
                        Shape::I32
                    );
                    "checked"
                }
                Some("pipe") => {
                    let graph = analysis.graph();
                    let run = analysis
                        .definitions()
                        .find(|(d, _)| d.binder.value.as_deref() == Some("run"))
                        .unwrap()
                        .0;
                    let Expression::Pipe(first, links) = run.body.kind() else {
                        panic!()
                    };
                    assert_eq!(links.len(), 2);
                    let mut steps = analysis.pipe(run.body).unwrap();
                    assert_eq!(steps.len(), 2);
                    let first_step = steps.next().unwrap();
                    assert!(matches!(
                        first_step.input,
                        PipeOperand::Expression(input) if input.span() == first.span()
                    ));
                    let second = steps.next().unwrap();
                    assert_eq!(second.application.argument, first_step.application.result);
                    assert_eq!(
                        second.application.result,
                        analysis.fact(run.body).unwrap().judgment
                    );
                    assert_eq!(
                        graph
                            .resolve(second.application.result.ty, &mut work)
                            .unwrap()
                            .1,
                        Shape::I32
                    );
                    "checked"
                }
                Some("lists") => {
                    let graph = analysis.graph();
                    let mut defs = analysis.definitions();
                    let (links, binding) = defs.next().unwrap();
                    let ty = graph.initializer(binding.id).unwrap().0.ty;
                    let (input, output) = pure_arrow(graph, ty, &mut work);
                    let Shape::List(element) = graph.resolve(output, &mut work).unwrap().1 else {
                        panic!()
                    };
                    assert_eq!(graph.resolve(input, &mut work).unwrap().1, Shape::String);
                    assert_eq!(graph.resolve(element, &mut work).unwrap().1, Shape::String);
                    let Expression::If(_, home, _) = links.body.kind() else {
                        panic!()
                    };
                    let mut items = analysis.list(home).unwrap();
                    assert_eq!(items.len(), 5);
                    assert_eq!(
                        Some(items.next_back().unwrap().prefix),
                        analysis.effect(home)
                    );
                    let prepend = defs.next().unwrap().0;
                    let tail = analysis.list(prepend.body).unwrap().next_back().unwrap();
                    assert!(tail.is_tail);
                    assert_eq!(Some(tail.prefix), analysis.effect(prepend.body));
                    let first = defs.next().unwrap().0;
                    let Expression::Match(subject, arms) = first.body.kind() else {
                        panic!()
                    };
                    let (case, _) = arms.iter().next_back().unwrap();
                    let glia_frontend::PatternKind::Cons(_, tail) = case.kind() else {
                        panic!()
                    };
                    assert_eq!(
                        analysis.pattern(tail).unwrap().ty,
                        analysis.fact(subject).unwrap().judgment.ty
                    );
                    "checked"
                }
                Some("bump") => {
                    let graph = analysis.graph();
                    let (bump, binding) = analysis.definitions().next().unwrap();
                    let ty = graph.initializer(binding.id).unwrap().0.ty;
                    let (input, output) = pure_arrow(graph, ty, &mut work);
                    for t in [input, output] {
                        let Shape::Option(child) = graph.resolve(t, &mut work).unwrap().1 else {
                            panic!()
                        };
                        assert_eq!(graph.resolve(child, &mut work).unwrap().1, Shape::I32);
                    }
                    let Expression::Match(_, arms) = bump.body.kind() else {
                        panic!()
                    };
                    let (last, _) = arms.iter().next_back().unwrap();
                    assert_eq!(
                        analysis.pattern(last).unwrap().arm_effect,
                        analysis.effect(bump.body)
                    );
                    "checked"
                }
                Some("links") => {
                    let graph = analysis.graph();
                    let (links, binding) = analysis.definitions().next().unwrap();
                    let ty = graph.initializer(binding.id).unwrap().0.ty;
                    let (input, output) = pure_arrow(graph, ty, &mut work);
                    assert_eq!(graph.resolve(input, &mut work).unwrap().1, Shape::String);
                    assert_eq!(graph.resolve(output, &mut work).unwrap().1, Shape::I32);
                    let mut expr = links.body;
                    for _ in 0..3 {
                        let Expression::If(test, _, next) = expr.kind() else {
                            panic!()
                        };
                        let ty = analysis.fact(test).unwrap().judgment.ty;
                        assert_eq!(graph.resolve(ty, &mut work).unwrap().1, Shape::Bool);
                        expr = next;
                    }
                    assert!(matches!(expr.kind(), Expression::Integer(0)));
                    "checked"
                }
                Some(name) if name.starts_with("pinned-") => {
                    collections_checks::success(&analysis, name.starts_with("pinned-S-"));
                    "checked"
                }
                Some(name) if name.starts_with("ordinary-") => {
                    ordinary_checks::success(&analysis, name[9..].trim_end());
                    "checked"
                }
                Some(name) if name.starts_with("proj-") => {
                    projection_checks::success(name[5..].trim_end(), &analysis, &mut work);
                    "checked"
                }
                Some(name) if name.starts_with("pair-") => {
                    pair_checks::success(&name[5..], &analysis, &mut work);
                    "checked"
                }
                Some(name) if name.starts_with("arith-") => {
                    arithmetic_checks::success(&name[6..], &analysis, &mut work);
                    "checked"
                }
                Some(name) if name.starts_with("pure-") => {
                    purity_checks::success(&name[5..], &analysis, &mut work);
                    "ok"
                }
                Some(name) => operations::check(&analysis, name, &mut work),
                None => check(&analysis, &mut work),
            };
            stages = analysis.stage_count();
            let planning = analysis.stats();
            assert_eq!(planning.guard_attempts > 0, !full);
            if case.is_none() {
                assert_eq!(
                    planning.guard_fallbacks > 0,
                    mode == b'S' && matches!(verdict, "capture" | "merged_call" | "apply")
                );
            }
            stats = Some(planning);
            verdict
        }
        Err(failure) if case.is_some_and(|s| s.starts_with("pinned-")) => {
            collections_checks::rejection(&failure)
        }
        Err(failure) if case.is_some_and(|s| s.starts_with("ordinary-")) => {
            ordinary_checks::rejection(&failure)
        }
        Err(failure) if case.is_some_and(|s| s.starts_with("proj-")) => {
            projection_checks::rejection(
                case.unwrap()[5..].trim_end(),
                src.rsplit_once('\0').unwrap().1,
                failure,
            )
        }
        Err(failure) if case.is_some_and(|s| s.starts_with("pair-")) => pair_checks::rejection(
            &case.unwrap()[5..],
            src.rsplit_once('\0').unwrap().1,
            failure,
        ),
        Err(failure) if case.is_some_and(|s| s.starts_with("arith-")) => {
            arithmetic_checks::rejection(
                &case.unwrap()[6..],
                src.rsplit_once('\0').unwrap().1,
                failure,
            )
        }
        Err(failure) if case.is_some_and(|s| s.starts_with("pure-")) => purity_checks::rejection(
            &case.unwrap()[5..],
            src.rsplit_once('\0').unwrap().1,
            failure,
        ),
        Err(failure) => match failure {
            Failure::Conflict(proof) if case == Some("conflict") => {
                let cmd = src.rsplit_once('\0').unwrap().1;
                assert_eq!(proof.required.source, 1);
                assert_eq!(&cmd[proof.required.span], "perform IO::write_i32 9");
                "conflict"
            }
            Failure::Conflict(proof) if case == Some("short-conflict") => {
                let cmd = src.rsplit_once('\0').unwrap().1;
                assert_eq!(proof.required.source, 1);
                assert_eq!(&cmd[proof.required.span.clone()], "perform Test::left ()");
                assert_eq!(&cmd[proof.pin().unwrap().origin.span.clone()], "!pure");
                "conflict"
            }
            Failure::NonExhaustive(_) => "incomplete",
            Failure::Parse { .. } if case == Some("index") => "index",
            Failure::Parse { .. } if case == Some("refutable") => "refutable",
            Failure::Conflict(c) if case == Some("arm") => {
                let cmd = src.rsplit_once('\0').unwrap().1;
                assert_eq!(&cmd[c.required.span.clone()], "perform emit 7");
                assert_eq!(&cmd[c.pin().unwrap().origin.span.clone()], "!pure");
                "conflict"
            }
            Failure::Unresolved(_) => "unresolved",
            Failure::NotCallable { .. } => "not_callable",
            Failure::Mismatch { .. } => "mismatch",
            Failure::InfiniteType(_) => "infinite",
            Failure::Unsupported(_) => "unsupported",
            _ => panic!("unexpected source failure"),
        },
    };
    Sample {
        verdict,
        work: spent,
        stats,
        stages,
    }
}

fn pure_arrow(graph: &Graph, ty: Ty, work: &mut u32) -> (Ty, Ty) {
    let Shape::Arrow {
        argument,
        latent,
        result,
    } = graph.resolve(ty, work).unwrap().1
    else {
        panic!("expected function")
    };
    let RowExpr::Fixed(mut labels, _) = graph.inspect(latent, work).unwrap() else {
        panic!("expected a fixed body effect")
    };
    assert!(labels.next().is_none());
    (argument, result)
}

fn check(analysis: &Analysis<'_>, work: &mut u32) -> &'static str {
    let mut defs = analysis.file().definitions();
    let main = defs.next_back().unwrap();
    // The merged-call fixture has a constrained unknown in main's effect.
    if matches!(main.body.kind(), Expression::Let(_, tail) if matches!(tail.kind(), Expression::Let(..)))
    {
        merged_call::check(analysis, work);
        return "merged_call";
    }
    if let Expression::Let(discard, _) = main.body.kind() {
        if analysis.stages(discard.body).is_some_and(|s| s.len() == 2) {
            staged::check(analysis, work);
            return "apply";
        }
    }
    let graph = analysis.graph();
    let entry = graph.initializer(analysis.entry()).unwrap().0;
    let (param, result) = pure_arrow(graph, entry.ty, work);
    for ty in [param, result] {
        assert_eq!(graph.resolve(ty, work).unwrap().1, Shape::Unit);
    }
    if let Some(stages) = analysis.stages(main.body) {
        if defs.len() == 0 {
            assert_eq!(stages.len(), analysis.stage_count());
            let mut last = None;
            for (_, stage) in stages {
                if let Some(prev) = last {
                    assert_eq!(stage.callee, prev);
                }
                last = Some(stage.result);
            }
            assert_eq!(last, Some(analysis.fact(main.body).unwrap().judgment));
            return "wide";
        }
        staged::nested(analysis, work);
        return "nested";
    }
    let Expression::Let(local, body) = main.body.kind() else {
        return if defs.next().is_none() {
            "unit"
        } else {
            "capture"
        };
    };
    if local.binder.value.is_some() {
        let id = analysis.fact(body).unwrap().reference.unwrap();
        let target = graph.instance(id).unwrap().binding;
        assert_eq!(graph.initializer(target).unwrap().1.span, local.binder.span);
        return "shadow";
    }

    // The exported scheme still shares one variable between the argument
    // and result. The two references have distinct instances of that scheme.
    let id = defs.next_back().unwrap();
    let mut first = None;
    for (call, expected) in [(local.body, Shape::I32), (body, Shape::Unit)] {
        let Expression::Apply(callee, _) = call.kind() else {
            panic!("expected call")
        };
        let fact = analysis.fact(call).unwrap();
        assert_eq!(analysis.stages(call).unwrap().len(), 1);
        assert_eq!(graph.resolve(fact.judgment.ty, work).unwrap().1, expected);
        let reference = analysis.fact(callee).unwrap().reference.unwrap();
        let instance = graph.instance(reference).unwrap();
        let (param, result) = pure_arrow(graph, instance.ty, work);
        assert_eq!(graph.resolve(param, work).unwrap().1, expected);
        assert_eq!(graph.resolve(result, work).unwrap().1, expected);
        if let Some((binding, prior)) = first {
            assert_eq!(instance.binding, binding);
            assert_ne!(reference, prior);
        } else {
            first = Some((instance.binding, reference));
            let (original, site, _) = graph.initializer(instance.binding).unwrap();
            assert_eq!(site.span, id.binder.span);
            let (param, result) = pure_arrow(graph, original.ty, work);
            let var = graph.resolve(param, work).unwrap();
            assert_eq!(var.1, Shape::Variable);
            assert_eq!(var, graph.resolve(result, work).unwrap());
        }
    }
    if defs.next().is_some() {
        "eta"
    } else {
        "identity"
    }
}
