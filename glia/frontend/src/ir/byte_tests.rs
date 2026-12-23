use super::*;
use crate::analysis::{analyze_with_ordinary, Analysis, Retention};
use crate::types::{JoinSource, Planning, RowExpr, Shape};
use crate::Expression;
use std::ptr;

const ECHO: &str = include_str!("../../../../tests/glia/conformance/m1/echo-byte.glia");
const GREETING: &str = include_str!("../../tests/fixtures/emission/greeting.glia");
const PLANNERS: [Planning; 2] = [Planning::Full, Planning::Guarded];

fn check<'a>(src: &'a str, planner: Planning, work: &mut u32) -> Analysis<'a> {
    analyze_with_ordinary(
        src,
        1,
        Some(sites::OPERATIONS),
        &sites::declarations(),
        work,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn join(ir: &Program<'_>, op: JoinOperand) -> JoinOperand {
    let JoinSource::Join { index, .. } = op.source() else {
        panic!()
    };
    let event = &ir.graph.joins()[index as usize];
    assert_eq!(event.result, op);
    event.right
}

fn bare(ir: &Program<'_>, mut id: Id) -> Id {
    while let Op::Group(next) = ir.node(id).op {
        id = next;
    }
    id
}

// Compare the retained nodes with immutable checker observations, including
// the interleaved calls in the option argument. Never infer a call from a span.
fn compare(a: &Analysis<'_>, ir: &Program<'_>) {
    let mut count = 0;
    for expr in a.file().expressions() {
        let node = ir.node(Id(expr.index()));
        assert_eq!(node.judgment, a.fact(expr).unwrap().judgment);
        match node.op {
            Op::Ordinary {
                instance,
                declaration,
            } => {
                assert_eq!(a.ordinary(instance.binding), Some(declaration));
                assert_eq!(a.fact(expr).unwrap().reference, Some(instance.id));
                assert_eq!(declaration.origin.source, sites::ORDINARY_REVISION);
                assert_eq!(
                    ir.graph.initializer(declaration.id).unwrap().1,
                    declaration.origin
                );
            }
            Op::Perform {
                argument,
                occurrence,
                signature,
                revision,
                operation,
            } => {
                let Expression::Perform(_, arg) = expr.kind() else {
                    panic!()
                };
                assert_eq!(argument, Id(arg.index()));
                assert!(ptr::eq(a.performed(expr).unwrap(), occurrence));
                assert!(ptr::eq(
                    a.operation(occurrence.declaration).unwrap(),
                    signature
                ));
                assert_eq!(revision, sites::OPERATIONS.revision);
                assert_eq!(occurrence.span, node.span);
                assert_eq!(occurrence.argument, ir.node(argument).judgment);
                assert_eq!(occurrence.result, node.judgment);
                assert_eq!(join(ir, occurrence.effect), occurrence.declared.into());
                let (direction, error) = match operation {
                    ByteOperation::Read => ("input", "ReadError"),
                    ByteOperation::Write | ByteOperation::WriteString => ("output", "WriteError"),
                };
                let RowExpr::Fixed(labels, at) =
                    ir.graph.inspect(occurrence.declared, &mut 32).unwrap()
                else {
                    panic!()
                };
                assert_eq!(at.source, ir.revision);
                assert_eq!(at.span, node.span);
                let mut labels: Vec<_> = labels.map(|l| (l.name(), l.argument())).collect();
                labels.sort();
                assert_eq!(
                    labels,
                    [("fail", Some(error)), (direction, None), ("suspend", None)]
                );
                assert!(
                    signature
                        .effects
                        .value
                        .iter()
                        .any(|e| e.name.value == "fail"
                            && e.argument.as_ref().unwrap().value == error)
                );
            }
            Op::Callback { formal, span, body } => {
                let Expression::Func(_, child) = expr.kind() else {
                    panic!()
                };
                assert_eq!(body, Id(child.index()));
                assert!(ptr::eq(formal, &a.literal_parameters(expr).unwrap()[0]));
                if let Some(id) = formal.binding {
                    assert_eq!(&a.binding(id).unwrap().span, span);
                }
                let Shape::Arrow {
                    argument,
                    latent,
                    result,
                } = ir.graph.resolve(node.judgment.ty, &mut 32).unwrap().1
                else {
                    panic!()
                };
                // The callback arrow may lose a merge to the parameter
                // of Option::fold. Retain the original formal and body
                // judgments, even when the representative has other handles.
                let root = |ty| ir.graph.resolve(ty, &mut 32).unwrap().0;
                let original = ir.node(body).judgment;
                assert_eq!(root(argument), root(formal.ty));
                assert_eq!(root(result), root(original.ty));
                assert!(
                    latent == original.evaluation
                        || ir
                            .graph
                            .constraints()
                            .iter()
                            .any(|eq| eq.left == latent && eq.right == original.evaluation)
                );
            }
            Op::Fold {
                callee,
                declaration,
                stages,
            } => {
                assert_eq!(stages, count);
                count += 1;
                let Expression::Apply(f, _) = expr.kind() else {
                    panic!()
                };
                assert_eq!(callee, Id(f.index()));
                assert_eq!(
                    a.ordinary(declaration).unwrap().kind,
                    OrdinaryKind::OptionFold
                );
                let calls = ir.folds[stages];
                let instance = a.fact(f).unwrap().reference.unwrap();
                assert_eq!(
                    ir.graph
                        .correspondence(instance, &mut 1)
                        .unwrap()
                        .declaration(),
                    declaration
                );
                let checked = a.stages(expr).unwrap();
                assert_eq!(checked.len(), 3);
                let mut prior = ir.node(callee).judgment;
                for (i, ((arg, expected), stage)) in checked.zip(calls).enumerate() {
                    let call = stage.call;
                    assert!(ptr::eq(call, expected));
                    assert_eq!(stage.argument, Id(arg.index()));
                    assert_eq!(call.argument, ir.node(stage.argument).judgment);
                    assert_eq!(call.callee, prior);
                    assert_eq!(call.span, node.span.start..arg.span().end);
                    let invoke = join(ir, call.effect);
                    assert_eq!(invoke.row(), call.latent);
                    assert_eq!(
                        invoke.source(),
                        if i == 0 {
                            JoinSource::Call(instance)
                        } else {
                            JoinSource::Row
                        }
                    );
                    prior = call.result;
                }
                assert_eq!(prior, node.judgment);
            }
            _ => {}
        }
    }
    assert_eq!(count, ir.folds.len());
}

#[test]
fn echo_keeps_read_argument_and_delayed_write_distinct() {
    for planner in PLANNERS {
        let a = check(ECHO, planner, &mut 4096);
        let ir = Program::build(&a, &mut 4096).unwrap();
        compare(&a, &ir);
        let [fallback, callback, option] = ir.folds[0];
        assert!(matches!(ir.node(fallback.argument).op, Op::Unit));
        let Op::Callback { formal, body, .. } = ir.node(bare(&ir, callback.argument)).op else {
            panic!()
        };
        let Op::Perform {
            occurrence: read,
            operation: ByteOperation::Read,
            ..
        } = ir.node(bare(&ir, option.argument)).op
        else {
            panic!()
        };
        let Op::Perform {
            argument,
            occurrence: write,
            operation: ByteOperation::Write,
            ..
        } = ir.node(body).op
        else {
            panic!()
        };
        let Op::Reference(b) = ir.node(argument).op else {
            panic!()
        };
        assert_eq!(formal.binding, Some(b.binding));
        assert_ne!(read.declaration, write.declaration);
        assert_ne!(read.effect, write.effect);
        assert_ne!(fallback.call.effect, callback.call.effect);
        assert_eq!(
            fallback.call.result.evaluation,
            callback.call.result.evaluation
        );
        assert_eq!(option.call.argument, read.result);
        assert!(matches!(
            ir.graph.inspect(option.call.latent, &mut 32),
            Ok(RowExpr::Unknown)
        ));
        assert!(ir.graph.constraints().iter().any(|eq| {
            eq.origin.span == ir.node(callback.argument).span
                && eq.left == option.call.latent
                && eq.right == write.result.evaluation
        }));
        let JoinSource::Join { index, .. } = option.call.effect.source() else {
            panic!()
        };
        let invoke = &ir.graph.joins()[index as usize];
        assert_eq!(join(&ir, invoke.left), read.effect);
        assert_eq!(invoke.right.row(), option.call.latent);
    }
}

#[test]
fn greeting_keeps_discarded_calls_and_independent_occurrences_in_order() {
    for planner in PLANNERS {
        let a = check(GREETING, planner, &mut 4096);
        let ir = Program::build(&a, &mut 4096).unwrap();
        compare(&a, &ir);
        let mut tail = ir.roots()[0].body;
        let mut writes = vec![];
        let mut uses = vec![];
        for value in [72, 105, 10] {
            let id = match ir.node(tail).op {
                Op::Let(local, next) => {
                    let d = ir.local(local);
                    assert!(d.discard);
                    tail = next;
                    d.body
                }
                _ => tail,
            };
            let Op::Fold { stages, callee, .. } = ir.node(id).op else {
                panic!()
            };
            let Op::Ordinary { instance, .. } = ir.node(callee).op else {
                panic!()
            };
            assert!(!uses.contains(&instance.id));
            uses.push(instance.id);
            let [_, cb, opt] = ir.folds[stages];
            let Op::Callback { body, .. } = ir.node(bare(&ir, cb.argument)).op else {
                panic!()
            };
            let Op::Perform { occurrence, .. } = ir.node(body).op else {
                panic!()
            };
            assert!(!writes.contains(&occurrence.effect));
            writes.push(occurrence.effect);
            let Op::Apply {
                argument, effect, ..
            } = ir.node(bare(&ir, opt.argument)).op
            else {
                panic!()
            };
            assert!(matches!(ir.node(argument).op,Op::Integer(n) if n==value));
            assert_ne!(effect, &opt.call.effect);
        }
        assert_eq!(writes.len(), 3);
        assert_eq!(ir.folds.len(), 3);
    }
}

#[test]
fn aliases_and_nested_argument_calls_keep_original_identity() {
    let src = "let f = (Option::fold) let g = f let of = Byte::of_i32 let n = Byte::to_i32
        let main () = (g) (let _ = perform IO::read_byte () in ())
        ((func b -> let _ = n b in perform IO::write_byte b)) (of 42)";
    for planner in PLANNERS {
        let a = check(src, planner, &mut 8192);
        let ir = Program::build(&a, &mut 4096).unwrap();
        compare(&a, &ir);
        let [f, g, _, _, main] = ir.roots() else {
            panic!()
        };
        let Op::Fold {
            callee,
            declaration,
            ..
        } = ir.node(main.body).op
        else {
            panic!()
        };
        let Op::Reference(instance) = ir.node(bare(&ir, callee)).op else {
            panic!()
        };
        assert_eq!(instance.binding, g.binding);
        assert!(matches!(g.kind, Initializer::Alias(id) if id == f.binding));
        assert!(matches!(f.kind, Initializer::Alias(id) if id == declaration));
    }
}

#[test]
fn profiles_are_distinct_even_with_identical_source_spelling() {
    for planner in PLANNERS {
        for src in [
            "let f = (Option::fold) let main () = ()",
            "let main () = let _ = Byte::of_i32 1 in ()",
        ] {
            let mut other = sites::declarations();
            for site in &mut other {
                site.origin.source += 1;
            }
            let a = analyze_with_ordinary(
                src,
                1,
                Some(sites::OPERATIONS),
                &other,
                &mut 4096,
                planner,
                Retention::Conservative,
            )
            .unwrap();
            assert!(matches!(
                Program::build(&a, &mut 4096),
                Err(Failure::Unsupported(_))
            ));
        }
        let changed = sites::OPERATIONS.source.replace("ReadError", "FakeError");
        for prelude in [
            Prelude {
                revision: 5,
                ..sites::OPERATIONS
            },
            Prelude {
                source: &changed,
                ..sites::OPERATIONS
            },
        ] {
            let a = analyze_with_ordinary(
                ECHO,
                1,
                Some(prelude),
                &sites::declarations(),
                &mut 4096,
                planner,
                Retention::Conservative,
            )
            .unwrap();
            assert!(matches!(
                Program::build(&a, &mut 4096),
                Err(Failure::Unsupported(_))
            ));
        }
        // A dormant read requires no executable body or input authority.
        let dormant = "let unused () = perform IO::read_byte () let main () = ()";
        let a = check(dormant, planner, &mut 4096);
        let ir = Program::build(&a, &mut 4096).unwrap();
        specialize::Plan::build(&ir, &mut 4096, specialize::Limits::default()).unwrap();

        // Reverse conversion remains unsupported even through an unused alias.
        {
            let src = "let f = Byte::to_i32 let g = f let main () = ()";
            let rejected = "Byte::to_i32";
            let a = check(src, planner, &mut 4096);
            let ir = Program::build(&a, &mut 4096).unwrap();
            let build = |mut work| {
                specialize::Plan::build(&ir, &mut work, specialize::Limits::default()).err()
            };
            assert_eq!(build(0), Some(specialize::Failure::WorkLimit));
            let start = src.find(rejected).unwrap();
            assert_eq!(
                build(4096),
                Some(specialize::Failure::Unsupported(Origin {
                    source: 1,
                    span: start..start + rejected.len(),
                }))
            );
        }
    }
}

#[test]
fn unrelated_stages_and_literals_stay_outside_the_subset() {
    for planner in PLANNERS {
        for src in [
            "let main () = (func x -> x) ()",
            "let main () = let f = Option::fold () (func b -> perform IO::write_byte b) in ()",
            "let id x = x let main () = id id id ()",
            "let put b = perform IO::write_byte b let main () = Option::fold () put (Byte::of_i32 7)",
        ] {
            let a = check(src, planner, &mut 4096);
            let result = Program::build(&a, &mut 4096);
            assert!(matches!(result, Err(Failure::Unsupported(_))), "{src}");
        }
    }
}

fn nested(n: usize) -> String {
    let open = "Option::fold (Byte::of_i32 0) (func b -> Byte::of_i32 (Byte::to_i32 b)) (";
    format!(
        "let main () = let _ = {}perform IO::read_byte (){} in ()",
        open.repeat(n),
        ")".repeat(n)
    )
}

fn measure(
    a: &Analysis<'_>,
    limit: u32,
    fail: usize,
) -> (Result<(), Failure>, u32, usize, isize, isize) {
    use faults::{DELTA, PEAK, TRIAL};
    let mut work = limit;
    DELTA.set(0);
    PEAK.set(0);
    TRIAL.set(Some((0, fail)));
    let mut retained = 0;
    let result = Program::build(a, &mut work).map(|p| {
        retained = DELTA.get();
        let size = p.definitions.capacity() * size_of::<Definition>()
            + p.nodes.capacity() * size_of::<Node>()
            + p.steps.capacity() * size_of::<Step>()
            + p.folds.capacity() * size_of::<[Stage; 3]>();
        assert_eq!(retained as usize, size);
    });
    let requests = TRIAL.take().unwrap().0;
    assert_eq!(DELTA.get(), 0);
    (result, limit - work, requests, retained, PEAK.get())
}

#[test]
fn admission_failure_is_atomic_and_retries_with_the_exact_budget() {
    for planner in PLANNERS {
        let text = format!(r#"let _ = perform IO::write_string ("λ") {ECHO}"#);
        for src in [ECHO, GREETING, &nested(9), &text] {
            let mut work = u32::MAX;
            let a = check(src, planner, &mut work);
            let (out, cost, count, bytes, peak) = measure(&a, u32::MAX, 0);
            out.unwrap();
            assert!(count >= 4);
            for limit in 0..cost {
                let (out, spent, ..) = measure(&a, limit, 0);
                assert_eq!(out, Err(Failure::WorkLimit));
                assert_eq!(spent, limit);
            }
            for fail in 1..=count {
                assert_eq!(measure(&a, cost, fail).0, Err(Failure::Allocation));
                assert_eq!(measure(&a, cost, 0), (Ok(()), cost, count, bytes, peak));
            }
            let ir = Program::build(&a, &mut { cost }).unwrap();
            compare(&a, &ir);
            eprintln!(
                "byte retry {planner:?} source={} cost={cost} requests={count} retained={bytes} peak={peak}",
                src.len()
            );
        }
    }
}

#[test]
fn iterative_nested_folds_and_repeated_writes() {
    const WRITE: &str =
        "let _ = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 72) in ";
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            for planner in PLANNERS {
                for n in [1, 8, 32, 128, 512] {
                    let wide = format!("let main () = {}()", WRITE.repeat(n));
                    for (mode, src) in [("wide", wide), ("nested", nested(n))] {
                        scale(planner, mode, &src, n);
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn scale(planner: Planning, mode: &str, src: &str, n: usize) {
    let mut work = u32::MAX;
    let a = check(src, planner, &mut work);
    let (result, cost, count, bytes, peak) = measure(&a, work, 0);
    result.unwrap();
    let p = Program::build(&a, &mut { cost }).unwrap();
    assert_eq!(p.folds.len(), n);
    assert!(p.folds.capacity() <= n.max(4) * 2);
    assert_eq!(p.nodes.len(), a.file().expression_count());
    eprintln!(
        "byte scale {planner:?} {mode} n={n} nodes={} check={} work={cost} requests={count} \
         retained={bytes} peak={peak} program={} node={} stage={}",
        p.nodes.len(),
        u32::MAX - work,
        size_of::<Program>(),
        size_of::<Node>(),
        size_of::<Stage>()
    );
}

#[test]
fn string_occurrences_keep_exact_sites_and_effects() {
    let source =
        r#"let _ = perform IO::write_string "λ" let main () = perform IO::write_string ("λ")"#;
    for planner in PLANNERS {
        let a = check(source, planner, &mut 4096);
        let ir = Program::build(&a, &mut 4096).unwrap();
        compare(&a, &ir);
        let sites: Vec<_> = ir
            .nodes
            .iter()
            .filter_map(|n| {
                let Op::Perform {
                    operation: ByteOperation::WriteString,
                    argument,
                    occurrence,
                    ..
                } = n.op
                else {
                    return None;
                };
                let text = ir.node(bare(&ir, argument));
                assert_eq!(&source[text.span.clone()], r#""λ""#);
                assert!(matches!(text.op, Op::String("λ")));
                assert_eq!(
                    ir.graph.resolve(text.judgment.ty, &mut 16).unwrap().1,
                    Shape::String
                );
                Some((text.span.clone(), occurrence))
            })
            .collect();
        assert_eq!(sites.len(), 2);
        assert_ne!(sites[0].0, sites[1].0);
        assert_eq!(sites[0].1.declaration, sites[1].1.declaration);
        assert_ne!(sites[0].1.effect, sites[1].1.effect);
        let wrong_revision = crate::analysis::Prelude {
            revision: sites::BYTE_OPERATIONS.revision,
            ..sites::OPERATIONS
        };
        let stale = analyze_with_ordinary(
            source,
            1,
            Some(wrong_revision),
            &sites::declarations(),
            &mut 4096,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        assert!(matches!(
            Program::build(&stale, &mut 4096),
            Err(Failure::Unsupported(_))
        ));
    }
}
