use super::*;
use crate::analysis::{analyze_with_ordinary, Analysis, Retention};
use crate::ir::sites;
use crate::types::Planning;
use ByteAction::*;

const BINDINGS: &str = include_str!("../../../tests/fixtures/emission/string-bindings.glia");
const ECHO: &str = include_str!("../../../../../tests/glia/conformance/m1/echo-byte.glia");
const GREETING: &str = include_str!("../../../tests/fixtures/emission/greeting.glia");
const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];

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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Value<'a> {
    Unit,
    Text(&'a Span),
    I32(i32),
    Byte(u8),
    OptionByte(Option<u8>),
}

#[derive(Clone, PartialEq, Debug)]
enum Event {
    Default,
    Literal,
    Convert(i32, Option<u8>),
    Enter(u8),
    Read(Option<u8>),
    ReadError(Span),
    Write(u8),
    StringRange(Span),
    Invoke(Span),
    WriteError(Span),
    Return,
}

use Event::*;

// Test model only. Follow action boundaries, not source syntax. Failure
// stops at the attempted write even if an earlier byte already succeeded.
fn trace(plan: &Plan<'_>, fail: usize) -> Vec<Event> {
    with_input(plan, fail, Ok(None))
}

type ResultInput = std::result::Result<Option<u8>, ()>;

fn with_input(plan: &Plan<'_>, fail: usize, input: ResultInput) -> Vec<Event> {
    let ir = plan.program;
    let mut values = Vec::new();
    let mut events = Vec::new();
    let mut top = None;
    let mut writes = 0;
    let mut skip = None;
    let mut active = Vec::new();
    let mut frames = vec![
        (plan.bodies[plan.entry].ops.clone(), 0),
        (plan.init.clone(), 0),
    ];
    while let Some((actions, base)) = frames.last_mut() {
        let Some(i) = actions.next() else {
            values.truncate(*base);
            frames.pop();
            continue;
        };
        let op = plan.ops[i];
        if let Some(id) = skip {
            if matches!(op, Action::Byte(End(f)) if f == id) {
                skip = None;
                top = Some(Value::Unit);
            }
            continue;
        }
        match op {
            Action::Declare(_) => {}
            Action::Call { target, site, .. } => {
                let body = &plan.bodies[target];
                let argument = top.take().unwrap();
                events.push(Invoke(site.span.clone()));
                assert!(frames.len() <= plan.bodies.len());
                frames.push((body.ops.clone(), values.len()));
                let Initializer::Function { parameter, .. } = body.def.kind else {
                    panic!()
                };
                if let Some(id) = parameter {
                    values.push((id, argument));
                }
            }
            Action::Value(node, _) => {
                let v = match node.op {
                    Op::Unit => Value::Unit,
                    Op::String(_) => Value::Text(&node.span),
                    Op::Integer(i) => Value::I32(i),
                    Op::Reference(instance) => values
                        .iter()
                        .find_map(|&(id, v)| (id == instance.binding).then_some(v))
                        .unwrap(),
                    _ => panic!(),
                };
                assert!(top.replace(v).is_none());
            }
            Action::Bind(def, _) => {
                let value = top.take().unwrap();
                if !def.discard {
                    values.push((def.binding, value));
                }
            }
            Action::Byte(Fallback(_)) => {
                assert_eq!(top.take(), Some(Value::Unit));
                events.push(Default);
            }
            Action::Byte(Callback(_)) => {
                assert_eq!(top, None);
                events.push(Literal);
            }
            Action::Byte(OfI32 { .. }) => {
                let Some(Value::I32(n)) = top.take() else {
                    panic!()
                };
                let result = u8::try_from(n).ok();
                events.push(Convert(n, result));
                top = Some(Value::OptionByte(result));
            }
            Action::Byte(IfSome { fold, callback }) => {
                let Some(Value::OptionByte(value)) = top.take() else {
                    panic!()
                };
                if let Some(byte) = value {
                    let Op::Callback { formal, .. } = ir.node(callback).op else {
                        panic!()
                    };
                    values.push((formal.binding.unwrap(), Value::Byte(byte)));
                    active.push(fold);
                    events.push(Enter(byte));
                } else {
                    skip = Some(fold);
                }
            }
            Action::Byte(ReadOrFail(site)) => {
                assert_eq!(top.take(), Some(Value::Unit));
                let Ok(byte) = input else {
                    events.push(ReadError(ir.node(site).span.clone()));
                    return events;
                };
                events.push(Read(byte));
                top = Some(Value::OptionByte(byte));
            }
            Action::Byte(WriteStringOrFail(site)) => {
                let Some(Value::Text(span)) = top.take() else {
                    panic!()
                };
                events.push(StringRange(span.clone()));
                writes += 1;
                if writes == fail {
                    events.push(WriteError(ir.node(site).span.clone()));
                    return events;
                }
                top = Some(Value::Unit);
            }
            Action::Byte(WriteOrFail(site)) => {
                let Some(Value::Byte(byte)) = top.take() else {
                    panic!()
                };
                writes += 1;
                events.push(Write(byte));
                if writes == fail {
                    events.push(WriteError(ir.node(site).span.clone()));
                    return events;
                }
                top = Some(Value::Unit);
            }
            Action::Byte(End(fold)) => {
                assert_eq!(active.pop(), Some(fold));
                assert_eq!(top, Some(Value::Unit));
                events.push(Return);
            }
            _ => panic!("unexpected action in byte fixture"),
        }
    }
    assert!(active.is_empty() && skip.is_none());
    assert_eq!(top, Some(Value::Unit));
    events
}

fn verify(src: &str, inspect: impl Fn(&Plan<'_>)) {
    for planner in PLANNERS {
        let mut work = 10_000_000;
        let a = check(src, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let p = Plan::build(&ir, &mut work, Limits::default()).unwrap();
        inspect(&p);
    }
}

fn one(b: u8) -> [Event; 6] {
    [
        Default,
        Literal,
        Convert(b.into(), Some(b)),
        Enter(b),
        Write(b),
        Return,
    ]
}

#[test]
fn greeting_keeps_three_distinct_folds_and_stops_at_each_failed_write() {
    verify(GREETING, |plan| {
        let expected = [one(72), one(105), one(10)].concat();
        assert_eq!(trace(plan, 0), expected);
        assert_eq!(plan.usage.calls, 18);
        let ir = plan.program;
        let mut effects = Vec::new();
        let mut instances = Vec::new();
        let mut origins = Vec::new();
        for action in &plan.ops {
            match *action {
                Action::Byte(Fallback(id)) => {
                    let Op::Fold {
                        stages,
                        declaration,
                        callee,
                    } = ir.node(id).op
                    else {
                        panic!()
                    };
                    let Op::Ordinary {
                        instance,
                        declaration: selected,
                    } = ir.node(callee).op
                    else {
                        panic!()
                    };
                    assert_eq!(declaration, selected.id);
                    assert!(!instances.contains(&instance.id));
                    instances.push(instance.id);
                    let calls = ir.folds[stages];
                    assert_ne!(calls[0].call.effect, calls[1].call.effect);
                    assert_eq!(
                        calls[0].call.result.evaluation,
                        calls[1].call.result.evaluation
                    );
                    assert_eq!(calls[2].call.result, ir.node(id).judgment);
                }
                Action::Byte(WriteOrFail(id)) => {
                    let Op::Perform { occurrence, .. } = ir.node(id).op else {
                        panic!()
                    };
                    assert!(!effects.contains(&occurrence.effect));
                    effects.push(occurrence.effect);
                    origins.push(occurrence.span.clone());
                }
                _ => {}
            }
        }
        assert_eq!(instances.len(), 3);
        assert_eq!(origins.len(), 3);
        for (i, site) in origins.into_iter().enumerate() {
            assert_eq!(&GREETING[site.clone()], "perform IO::write_byte b");
            let mut prefix = expected[..6 * i + 5].to_vec();
            prefix.push(WriteError(site));
            assert_eq!(trace(plan, i + 1), prefix);
        }
    });
}

fn put(n: i32) -> String {
    format!("Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 ({n}))")
}

#[test]
fn exact_byte_range_and_no_callback_on_none() {
    for n in [i32::MIN, -1, 0, 1, 127, 128, 255, 256, i32::MAX] {
        let src = format!("let main () = {}", put(n));
        verify(&src, |plan| {
            let expected = if (0..=255).contains(&n) {
                one(n as u8).to_vec()
            } else {
                vec![Default, Literal, Convert(n, None)]
            };
            assert_eq!(trace(plan, 0), expected);
        });
    }
}

#[test]
fn strict_fallback_and_option_effects_precede_the_conditional_region() {
    for n in [67, 256] {
        let src = format!(
            "let main () = Option::fold ({}) (func x -> perform IO::write_byte x)
            (let _ = {} in Byte::of_i32 {n})",
            put(65),
            put(66)
        );
        verify(&src, |p| {
            let mut expected = one(65).to_vec();
            expected.extend([Default, Literal]);
            expected.extend(one(66));
            if n == 67 {
                expected.extend_from_slice(&one(67)[2..]);
            } else {
                expected.push(Convert(256, None));
            }
            assert_eq!(trace(p, 0), expected);
            for (fail, len) in [(1, 5), (2, 13)] {
                let got = trace(p, fail);
                assert_eq!(got[..len], expected[..len]);
                assert!(matches!(got[len..], [WriteError(_)]));
            }
        });
    }
}

#[test]
fn nested_callback_restores_the_outer_parameter_and_uses_distinct_sites() {
    let src = format!(
        "let main () = Option::fold () (func b ->
        let _ = {} in perform IO::write_byte b) (Byte::of_i32 1)",
        put(2)
    );
    verify(&src, |p| {
        let mut expected = one(1)[..4].to_vec();
        expected.extend(one(2));
        expected.extend([Write(1), Return]);
        assert_eq!(trace(p, 0), expected);
        let interrupted = trace(p, 1);
        assert!(matches!(interrupted.last(), Some(WriteError(_))));
        assert!(!interrupted.contains(&Write(1)));
    });
}

#[test]
fn aliases_and_bound_options_preserve_identity_and_once_only_evaluation() {
    let src = "let f = Option::fold let g = f let of = (Byte::of_i32) let make = of
             let main () = let x = make 255 in
             let _ = (g) () ((func b -> let copy = b in perform IO::write_byte copy)) x in
             g () (func b -> perform IO::write_byte b) x";
    verify(src, |p| {
        let mut expected = vec![Convert(255, Some(255))];
        for _ in 0..2 {
            expected.extend([Default, Literal, Enter(255), Write(255), Return]);
        }
        assert_eq!(trace(p, 0), expected);
        let ir = p.program;
        let Op::Ordinary {
            declaration: fold, ..
        } = ir.node(ir.roots()[0].body).op
        else {
            panic!()
        };
        for action in &p.ops {
            match *action {
                Action::Byte(Fallback(id)) => {
                    let Op::Fold { declaration, .. } = ir.node(id).op else {
                        panic!()
                    };
                    assert_eq!(declaration, fold.id);
                }
                Action::Byte(OfI32 { declaration, .. }) => {
                    assert!(
                        matches!(ir.roots()[2].kind, Initializer::Alias(id) if id == declaration)
                    );
                }
                _ => {}
            }
        }
    });
}

#[test]
fn write_initializers_precede_main_even_when_discarded_or_unused() {
    let src = format!(
        "let _ = {} let unused = {} let main () = {}",
        put(72),
        put(105),
        put(10)
    );
    verify(&src, |p| {
        assert_eq!(trace(p, 0), [one(72), one(105), one(10)].concat());
        assert!(!trace(p, 2).contains(&Write(10)));
    });
}

#[test]
fn reject_captures_other_results_and_effectful_named_calls() {
    for src in [
        "let main () = let x = 1 in Option::fold () (func b -> let _ = x in perform IO::write_byte b) (Byte::of_i32 1)",
        "let main () = Option::fold () (func b -> Option::fold () (func c -> perform IO::write_byte b) (Byte::of_i32 2)) (Byte::of_i32 1)",
        "let main () = let _ = Option::fold 3 (func b -> 4) (Byte::of_i32 0) in ()",
        "let put b = perform IO::write_byte b let main () = Option::fold () (func b -> put b) (Byte::of_i32 1)",
    ] {
        for planner in PLANNERS {
            let mut work = 10_000;
            let a = check(src, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let out = Plan::build(&ir, &mut work, Limits::default());
            assert!(matches!(out, Err(Failure::Unsupported(_))), "{src}");
        }
    }
}

fn nested(n: usize) -> String {
    format!(
        "let main () = {}(){}",
        "Option::fold () (func b -> ".repeat(n),
        ") (Byte::of_i32 1)".repeat(n)
    )
}

#[test]
fn every_failure_leaves_the_program_reusable_at_exact_limits() {
    use controls::{same_plan, trial};
    let hello = include_str!("../../../tests/fixtures/emission/hello-world.glia");
    for src in [GREETING, ECHO, &nested(6), hello, BINDINGS] {
        for planner in PLANNERS {
            let mut work = u32::MAX;
            let a = check(src, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let before = work;
            let expected = Plan::build(&ir, &mut work, Limits::default()).unwrap();
            let cost = before - work;
            let baseline = trial(&expected, cost, 0);
            let (Ok(retained), requests, spent) = baseline else {
                panic!()
            };
            assert_eq!(spent, cost);
            let exact = Limits {
                bytes: expected.usage.requested,
                operations: expected.ops.len(),
                calls: expected.usage.calls,
                bodies: expected.bodies.len(),
                pending: expected.usage.peak_pending,
            };
            for (limits, failure) in [
                (
                    Limits {
                        operations: exact.operations - 1,
                        ..exact
                    },
                    Failure::OperationLimit,
                ),
                (
                    Limits {
                        pending: exact.pending - 1,
                        ..exact
                    },
                    Failure::PendingLimit,
                ),
                (
                    Limits {
                        bytes: exact.bytes - 1,
                        ..exact
                    },
                    Failure::StorageLimit,
                ),
                (
                    Limits {
                        calls: exact.calls - 1,
                        ..exact
                    },
                    Failure::CallLimit,
                ),
                (
                    Limits {
                        bodies: exact.bodies - 1,
                        ..exact
                    },
                    Failure::BodyLimit,
                ),
            ] {
                assert_eq!(Plan::build(&ir, &mut { cost }, limits).err(), Some(failure));
                same_plan(&expected, &Plan::build(&ir, &mut { cost }, exact).unwrap());
            }
            for cutoff in 0..cost {
                let (out, _, used) = trial(&expected, cutoff, 0);
                assert_eq!((out, used), (Err(Failure::WorkLimit), cutoff));
            }
            for fail in 1..=requests {
                let (out, count, _) = trial(&expected, cost, fail);
                assert_eq!((out, count), (Err(Failure::Allocation), fail));
                assert_eq!(trial(&expected, cost, 0), baseline);
            }
            let mut shared = u32::MAX - work;
            let again = check(src, planner, &mut shared);
            let program = Program::build(&again, &mut shared).unwrap();
            let retry = Plan::build(&program, &mut shared, exact).unwrap();
            assert_eq!(shared, 0);
            assert_eq!(trace(&expected, 0), trace(&retry, 0));
            eprintln!(
                "write retry {planner:?} input={} total={} plan={cost} \
                 retained={retained} requests={requests} {exact:?}",
                src.len(),
                u32::MAX - work,
            );
        }
    }
}

fn scale(name: &str, src: &str, n: usize) {
    let mut previous = None;
    for planner in PLANNERS {
        let mut work = 10_000_000;
        let a = check(src, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let before = work;
        let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
        let cost = before - work;
        let retained =
            plan.ops.capacity() * size_of::<Action>() + plan.bodies.capacity() * size_of::<Body>();
        let result = (
            cost,
            plan.ops.len(),
            plan.usage.calls,
            plan.usage.peak_pending,
            plan.usage.requested,
            retained,
        );
        if let Some(other) = previous {
            assert_eq!(result, other);
        }
        previous = Some(result);
        assert_eq!(plan.usage.calls, if name == "wide" { 6 * n } else { 5 * n });
        assert_eq!(plan.bodies.len(), 1);
        assert_eq!(
            plan.ops.len(),
            if name == "wide" {
                10 * n + 2
            } else {
                7 * n + 2
            }
        );
        // Include all index construction and searches in this regression.
        assert!((cost as usize) < 200 * n);
        eprintln!(
            "write scale {planner:?} {name} n={n} total={} work={cost} actions={} retained={retained} {:?}",
            10_000_000 - work, plan.ops.len(), plan.usage
        );
    }
}

#[test]
fn wide_and_deep_plans_are_iterative() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let write = format!("let _ = {} in ", put(72));
            for n in [1, 8, 32, 128, 512] {
                scale("wide", &format!("let main () = {}()", write.repeat(n)), n);
                scale("nested", &nested(n), n);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn same_spelling_and_an_unrelated_equality_cannot_identify_a_callback() {
    for planner in PLANNERS {
        let a = check(GREETING, planner, &mut 4096);
        let other = check(GREETING, planner, &mut 4096);
        let mut ir = Program::build(&a, &mut 4096).unwrap();
        let foreign = Program::build(&other, &mut 4096).unwrap();
        let site = ir.first_byte.unwrap();
        let original = ir.node(site).op;
        let Op::Ordinary { instance, .. } = original else {
            panic!()
        };
        let Op::Ordinary { declaration, .. } = foreign.node(site).op else {
            panic!()
        };
        ir.nodes[site.0].op = Op::Ordinary {
            instance,
            declaration,
        };
        assert_eq!(
            Plan::build(&ir, &mut 4096, Limits::default()).err(),
            Some(Failure::InconsistentAnalysis)
        );
        ir.nodes[site.0].op = original;

        // A different group at the same revision has its own equality with
        // the same set of labels. It cannot prove the first callback's row.
        let first = ir.folds[0][1].argument;
        let second = ir.folds[1][1].argument;
        ir.nodes[first.0].span = ir.node(second).span.clone();
        assert!(matches!(
            Plan::build(&ir, &mut 4096, Limits::default()),
            Err(Failure::Unsupported(_))
        ));
    }
}

#[test]
fn static_and_dormant_references_do_not_use_external_slots_as_locals() {
    for src in [
        "let f = (Option::fold) let g = f let main () = ()",
        "let unused b = perform IO::write_byte b let main () = ()",
    ] {
        verify(src, |p| {
            assert!(!p.ops.iter().any(|op| matches!(op, Action::Byte(_))));
            assert_eq!(p.bodies.len(), 1);
        });
    }
}

#[test]
fn echo_distinguishes_eof_and_each_typed_failure_site() {
    verify(ECHO, |p| {
        assert_eq!(p.usage.calls, 6);
        for b in [0, 255] {
            let byte = Some(b);
            assert_eq!(
                with_input(p, 0, Ok(byte)),
                [Default, Literal, Read(byte), Enter(b), Write(b), Return]
            );
            let start = ECHO.find("perform IO::write_byte b").unwrap();
            assert_eq!(
                with_input(p, 1, Ok(byte)),
                [
                    Default,
                    Literal,
                    Read(byte),
                    Enter(b),
                    Write(b),
                    WriteError(start..start + "perform IO::write_byte b".len())
                ]
            );
        }
        assert_eq!(with_input(p, 0, Ok(None)), [Default, Literal, Read(None)]);
        assert_eq!(
            with_input(p, 0, Err(())),
            [Default, Literal, ReadError(70..94)]
        );
    });
}

#[test]
fn string_reuse_preserves_the_initializer_and_each_failure_site() {
    verify(BINDINGS, |plan| {
        let span = |token: &str| {
            let start = BINDINGS.find(token).unwrap();
            start..start + token.len()
        };
        let prefix = span(r#""path: ""#);
        let path = span(r#""/about\n""#);
        let values = [
            StringRange(prefix),
            StringRange(path.clone()),
            StringRange(path),
        ];
        assert_eq!(trace(plan, 0), values);
        let sites = BINDINGS.match_indices("perform IO::write_string");
        for (i, (start, _)) in sites.enumerate() {
            let end = BINDINGS[start..]
                .lines()
                .next()
                .unwrap()
                .trim_end_matches(" in")
                .len();
            let mut expected = values[..=i].to_vec();
            expected.push(WriteError(start..start + end));
            assert_eq!(trace(plan, i + 1), expected);
        }
    });
}

#[test]
fn string_calls_evaluate_arguments_before_invocation_and_return_original_values() {
    let source = r#"let id x = x
        let via x = let saved = id x in saved
        let route () = "/docs"
        let main () =
          let a = via (let _ = perform IO::write_string "prefix" in "/about") in
          let b = via (route ()) in
          let _ = perform IO::write_string a in
          perform IO::write_string b"#;
    let span = |token: &str| {
        let start = source.rfind(token).unwrap();
        start..start + token.len()
    };
    verify(source, |plan| {
        let prefix = StringRange(span(r#""prefix""#));
        assert_eq!(
            trace(plan, 0),
            [
                prefix.clone(),
                Invoke(span(
                    r#"via (let _ = perform IO::write_string "prefix" in "/about")"#
                )),
                Invoke(span("id x")),
                Invoke(span("route ()")),
                Invoke(span("via (route ())")),
                Invoke(span("id x")),
                StringRange(span(r#""/about""#)),
                StringRange(span(r#""/docs""#)),
            ]
        );
        assert_eq!(
            trace(plan, 1),
            [
                prefix,
                WriteError(span(r#"perform IO::write_string "prefix""#))
            ]
        );
    });
}
