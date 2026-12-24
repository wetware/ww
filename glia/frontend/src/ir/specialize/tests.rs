//! Exercise plans without an emitter. Match declarations by source order
//! across graphs, but check exact use and effect identities within each graph.
use super::*;
use crate::analysis::{analyze_with_planning, Failure as CheckFailure};
use crate::ir::{Failure as IrFailure, Initializer, Op, Program};
use crate::types::{JoinSource, Planning};
use Scalar::{Unit as U, I32 as I};

mod arithmetic;
pub(super) mod branching;
mod pairs;
pub(super) mod pipe;
pub(super) mod strings;

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const UNIT: &str = include_str!("../../../../../tests/glia/conformance/m1/unit-main.glia");
const POLY: &str = include_str!("../../../tests/fixtures/identity.glia");

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../tests/fixtures/specialize/",
            $name,
            ".glia"
        ))
    };
}

type Signature = (usize, Scalar, Scalar);
type Value = Option<i32>; // None denotes unit.
type Invocation = (usize, Value);

#[derive(Debug, PartialEq)]
enum Event {
    Declare(usize),
    Bind(usize, ValueKind),
    Value(usize, ValueKind),
    SaveLeft(crate::Span),
    FinishPair(crate::Span, [Scalar; 2]),
    Call(crate::Span, usize, usize),
    BeginRhs(crate::Span),
    Arithmetic(ArithmeticOperator, crate::Span, crate::Span),
    CompareLeft(crate::Span, Scalar),
    Compare(crate::Span, crate::Comparison, Scalar),
    IfBegin(crate::Span, ValueKind),
    IfElse(crate::Span, ValueKind),
    IfEnd(crate::Span, ValueKind),
    ShortCircuitBegin(crate::Span, crate::ShortCircuitOperator),
    ShortCircuitValue(crate::Span, bool),
    ShortCircuitElse(crate::Span),
    ShortCircuitEnd(crate::Span),
    PipeSuspend(crate::Span, ValueKind),
    PipeCall(crate::Span, usize, ValueKind, ValueKind),
    PipeCallbackBegin(crate::Span, ValueKind, ValueKind),
    PipeCallbackEnd(crate::Span, ValueKind),
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Observation {
    Call(usize, Value),
    Result(i32),
    Saved(Value),
    Pair([Value; 2]),
    Read([Value; 2]),
    Store([Value; 2]),
    Discard([Value; 2]),
}

// These positive fixtures have no nested function declarations. Each
// specialized body must retain each of its own source calls exactly once.
fn check_sites(plan: &Plan<'_>, def: &crate::ir::Definition, actions: &[Action<'_>]) {
    let source = plan.program.nodes.iter().filter(|n| {
        def.span.start <= n.span.start
            && n.span.end <= def.span.end
            && matches!(n.op, Op::Apply { .. })
    });
    let calls: Vec<_> = actions
        .iter()
        .filter_map(|a| match a {
            Action::Call { site, .. } => Some(*site),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), source.clone().count());
    for node in source {
        assert!(calls.iter().any(|&site| std::ptr::eq(site, node)));
    }
}

fn events(plan: &Plan<'_>) -> Vec<Event> {
    let program = plan.program;
    let graph = program.graph;
    let mut initialized = Vec::new();
    for action in &plan.ops[plan.init.clone()] {
        if let Action::Declare(def) | Action::Bind(def, _) = action {
            initialized.push(def.binding);
        }
    }
    assert!(initialized
        .iter()
        .copied()
        .eq(program.roots().iter().map(|d| d.binding)));
    plan.ops
        .iter()
        .map(|&action| match action {
            Action::Byte(_) => panic!("unexpected byte action"),
            Action::Declare(def) => Event::Declare(def.span.start),
            Action::Bind(def, repr) => Event::Bind(def.span.start, repr),
            Action::Value(node, repr) => Event::Value(node.span.start, repr),
            Action::SaveLeft(node) => Event::SaveLeft(node.span.clone()),
            Action::FinishPair(node, fields) => Event::FinishPair(node.span.clone(), fields),
            Action::BeginRhs(step) => Event::BeginRhs(step.operator_span.clone()),
            Action::Arithmetic(step) => {
                Event::Arithmetic(step.operator, step.operator_span.clone(), step.span.clone())
            }
            Action::CompareLeft(node, kind) => Event::CompareLeft(node.span.clone(), kind),
            Action::Compare(node, kind) => {
                let Op::Compare { comparison, .. } = node.op else {
                    panic!()
                };
                Event::Compare(node.span.clone(), comparison, kind)
            }
            Action::If(IfAction::Begin(node, kind)) => Event::IfBegin(node.span.clone(), kind),
            Action::If(IfAction::Else(node, kind)) => Event::IfElse(node.span.clone(), kind),
            Action::If(IfAction::End(node, kind)) => Event::IfEnd(node.span.clone(), kind),
            Action::ShortCircuit(ShortCircuitAction::Begin(node)) => {
                let Op::ShortCircuit { operator, .. } = node.op else {
                    panic!()
                };
                Event::ShortCircuitBegin(node.span.clone(), operator)
            }
            Action::ShortCircuit(ShortCircuitAction::Value(node, value)) => {
                Event::ShortCircuitValue(node.span.clone(), value)
            }
            Action::ShortCircuit(ShortCircuitAction::Else(node)) => {
                Event::ShortCircuitElse(node.span.clone())
            }
            Action::ShortCircuit(ShortCircuitAction::End(node)) => {
                Event::ShortCircuitEnd(node.span.clone())
            }
            Action::PipeSuspend { stage, input } => Event::PipeSuspend(stage.span.clone(), input),
            Action::PipeCall {
                stage,
                target,
                input,
                result,
                ..
            } => Event::PipeCall(stage.span.clone(), target, input, result),
            Action::PipeCallbackBegin {
                stage,
                input,
                result,
                ..
            } => Event::PipeCallbackBegin(stage.span.clone(), input, result),
            Action::PipeCallbackEnd { stage, result } => {
                Event::PipeCallbackEnd(stage.span.clone(), result)
            }
            Action::Call {
                site,
                instance,
                target,
            } => {
                let Op::Apply {
                    callee,
                    effect,
                    latent,
                    ..
                } = site.op
                else {
                    panic!()
                };
                let mut callee = program.node(callee);
                while let Op::Group(inner) = callee.op {
                    callee = program.node(inner);
                }
                let Op::Reference(reference) = callee.op else {
                    panic!()
                };
                assert!(std::ptr::eq(reference, instance));
                let JoinSource::Join { index, .. } = effect.source() else {
                    panic!()
                };
                let join = &graph.joins()[index as usize];
                assert_eq!(join.result, *effect);
                assert_eq!(join.right.source(), JoinSource::Call(instance.id));
                assert_eq!(join.right.row(), *latent);
                assert_eq!(join.origin.span, site.span);
                assert_eq!(join.origin.source, program.revision);
                let original = graph
                    .correspondence(instance.id, &mut 32)
                    .unwrap()
                    .declaration();
                assert_eq!(plan.bodies[target].key.declaration, original);
                let binder = graph.initializer(instance.binding).unwrap().1;
                assert_eq!(
                    &program.source[binder.span.clone()],
                    &program.source[instance.origin.span.clone()]
                );
                Event::Call(site.span.clone(), binder.span.start, target)
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Datum {
    Scalar(Value),
    Pair([Value; 2]),
}

impl Datum {
    fn kind(self) -> ValueKind {
        match self {
            Self::Scalar(v) => ValueKind::Scalar(repr(v)),
            Self::Pair(fields) => ValueKind::Pair(fields.map(repr)),
        }
    }

    fn scalar(self) -> Value {
        let Self::Scalar(v) = self else {
            panic!("pair in scalar position")
        };
        v
    }
}

enum Saved<'a> {
    Arithmetic(&'a Step, i32),
    Left(&'a Node<'a>, Value),
}

// Only shallow fixtures run here. Every invocation gets fresh bindings.
// A test may interrupt a call at a specific action before its body runs.
fn execute(
    plan: &Plan<'_>,
    frame: Option<Invocation>,
    trace: &mut Vec<Observation>,
    depth: usize,
    interrupt: Option<usize>,
) -> std::result::Result<Option<Value>, &'static str> {
    assert!(depth <= plan.bodies.len(), "cycle in the call plan");
    let mut values = Vec::new();
    let mut top: Option<Datum> = None;
    let mut suspended = Vec::new();
    let range = if let Some((number, input)) = frame {
        trace.push(Observation::Call(number, input));
        let body = &plan.bodies[number];
        assert_eq!(body.key.argument, repr(input));
        if let Initializer::Function {
            parameter: Some(id),
            ..
        } = body.def.kind
        {
            values.push((id, Datum::Scalar(input)));
        }
        body.ops.clone()
    } else {
        plan.init.clone()
    };
    for i in range {
        match plan.ops[i] {
            Action::Byte(_) => panic!("unexpected byte action"),
            Action::Declare(_) => {}
            Action::SaveLeft(node) => {
                let left = top.take().ok_or("missing left")?.scalar();
                trace.push(Observation::Saved(left));
                suspended.push(Saved::Left(node, left));
            }
            Action::FinishPair(node, fields) => {
                let Some(Saved::Left(begin, left)) = suspended.pop() else {
                    return Err("unmatched pair");
                };
                if !std::ptr::eq(begin, node) {
                    return Err("wrong pair");
                }
                let pair = [left, top.take().ok_or("missing right")?.scalar()];
                assert_eq!(pair.map(repr), fields);
                trace.push(Observation::Pair(pair));
                top = Some(Datum::Pair(pair));
            }
            Action::BeginRhs(step) => {
                let left = top.take().unwrap().scalar().unwrap();
                suspended.push(Saved::Arithmetic(step, left));
            }
            Action::Arithmetic(step) => {
                let value = top.take().unwrap().scalar().unwrap();
                let result = match step.operator {
                    ArithmeticOperator::Negate => value.wrapping_neg(),
                    ArithmeticOperator::Infix(op) => {
                        let Some(Saved::Arithmetic(begin, left)) = suspended.pop() else {
                            return Err("unmatched arithmetic");
                        };
                        assert!(std::ptr::eq(begin, step));
                        match op {
                            crate::Operator::Add => left.wrapping_add(value),
                            crate::Operator::Subtract => left.wrapping_sub(value),
                            crate::Operator::Multiply => left.wrapping_mul(value),
                        }
                    }
                };
                trace.push(Observation::Result(result));
                top = Some(Datum::Scalar(Some(result)));
            }
            Action::Value(node, kind) => {
                let v = match node.op {
                    Op::Unit => Datum::Scalar(None),
                    Op::Integer(i) => Datum::Scalar(Some(i)),
                    Op::Bool(_) => panic!("boolean in shallow fixture"),
                    Op::Reference(r) => values.iter().find(|(id, _)| *id == r.binding).unwrap().1,
                    _ => panic!(),
                };
                if let Datum::Pair(pair) = v {
                    trace.push(Observation::Read(pair));
                }
                assert_eq!(v.kind(), kind);
                assert!(top.replace(v).is_none());
            }
            Action::Bind(def, kind) => {
                let v = top.take().unwrap();
                assert_eq!(v.kind(), kind);
                if let Datum::Pair(pair) = v {
                    trace.push(if def.discard {
                        Observation::Discard(pair)
                    } else {
                        Observation::Store(pair)
                    });
                }
                if !def.discard {
                    values.push((def.binding, v));
                }
            }
            Action::CompareLeft(..)
            | Action::Compare(..)
            | Action::If(_)
            | Action::ShortCircuit(_) => panic!("branch in shallow fixture"),
            Action::PipeSuspend { .. }
            | Action::PipeCall { .. }
            | Action::PipeCallbackBegin { .. }
            | Action::PipeCallbackEnd { .. } => panic!("pipe in shallow fixture"),
            Action::Call { target, .. } => {
                let arg = top.take().unwrap().scalar();
                if interrupt == Some(i) {
                    trace.push(Observation::Call(target, arg));
                    return Err("interrupted");
                }
                let result = execute(plan, Some((target, arg)), trace, depth + 1, interrupt)?;
                top = Some(Datum::Scalar(result.unwrap()));
            }
        }
    }
    let result = frame.map(|(number, _)| {
        let v = top.take().unwrap().scalar();
        assert_eq!(repr(v), plan.bodies[number].key.result);
        v
    });
    assert!(top.is_none());
    assert!(suspended.is_empty());
    Ok(result)
}

fn repr(value: Value) -> Scalar {
    if value.is_some() {
        I
    } else {
        U
    }
}

fn accept(source: &str, expected: &[Signature]) -> Vec<Invocation> {
    observe(source, expected)
        .into_iter()
        .map(|event| match event {
            Observation::Call(target, input) => (target, input),
            _ => panic!("expected calls only"),
        })
        .collect()
}

fn observe(source: &str, expected: &[Signature]) -> Vec<Observation> {
    let mut baseline = None;
    let mut trace = Vec::new();
    for planner in PLANNERS {
        for revision in [1, 1, 7] {
            let mut work = 1_000_000;
            let analysis = analyze_with_planning(source, revision, &mut work, planner).unwrap();
            let ir = Program::build(&analysis, &mut work).unwrap();
            for _ in 0..3 {
                let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
                assert_eq!(plan.bodies[plan.entry].def.binding, ir.entry);
                assert_eq!(plan.bodies.len(), expected.len());
                assert_eq!(
                    plan.usage.calls,
                    plan.ops
                        .iter()
                        .filter(|op| matches!(op, Action::Call { .. }))
                        .count()
                );
                for (body, &(root, arg, result)) in plan.bodies.iter().zip(expected) {
                    assert_eq!(body.key.declaration, ir.roots()[root].binding);
                    assert_eq!(body.key.declaration, body.def.binding);
                    assert_eq!((body.key.argument, body.key.result), (arg, result));
                    check_sites(&plan, body.def, &plan.ops[body.ops.clone()]);
                }
                let ranges: Vec<_> = plan.bodies.iter().map(|b| b.ops.clone()).collect();
                trace.clear();
                assert_eq!(execute(&plan, None, &mut trace, 0, None), Ok(None));
                assert_eq!(
                    execute(&plan, Some((plan.entry, None)), &mut trace, 1, None),
                    Ok(Some(None))
                );
                let normalized = (
                    plan.entry,
                    plan.init.clone(),
                    ranges,
                    events(&plan),
                    trace.clone(),
                );
                if let Some(first) = &baseline {
                    assert_eq!(first, &normalized);
                } else {
                    baseline = Some(normalized);
                }
            }
        }
    }
    trace
}

#[test]
fn matching_names_at_the_same_revision_do_not_share_a_cache() {
    for planner in PLANNERS {
        let mut work = 4096;
        let a = analyze_with_planning(POLY, 1, &mut work, planner).unwrap();
        let b = analyze_with_planning(fixture!("share"), 1, &mut work, planner).unwrap();
        let a = Program::build(&a, &mut work).unwrap();
        let b = Program::build(&b, &mut work).unwrap();
        let first = Plan::build(&a, &mut work, Limits::default()).unwrap();
        let other = Plan::build(&b, &mut work, Limits::default()).unwrap();
        let retry = Plan::build(&a, &mut work, Limits::default()).unwrap();
        assert_eq!(other.bodies.len(), 2);
        assert_eq!(first.bodies.len(), 3);
        assert_ne!(
            other.bodies[1].key.declaration,
            first.bodies[1].key.declaration
        );
        assert_eq!(events(&first), events(&retry));
    }
}

#[test]
fn scalar_instances_share_code_but_never_results() {
    assert_eq!(accept(UNIT, &[(0, U, U)]), [(0, None)]);
    assert_eq!(
        accept(POLY, &[(1, U, U), (0, I, I), (0, U, U)]),
        [(0, None), (1, Some(42)), (2, None)]
    );
    assert_eq!(
        accept(fixture!("constant"), &[(1, U, U), (0, U, I), (0, I, I)]),
        [(0, None), (1, None), (2, Some(2))]
    );
    for (src, last) in [(fixture!("share"), 20), (fixture!("duplicate"), 10)] {
        assert_eq!(
            accept(src, &[(1, U, U), (0, I, I)]),
            [(0, None), (1, Some(10)), (1, Some(last))]
        );
    }
}

#[test]
fn aliases_follow_original_bindings_even_after_shadowing() {
    assert_eq!(
        accept(
            "let id x = x let main () = let a = id in let n = 7 in let m = n in let _ = (a) m in ()",
            &[(1, U, U), (0, I, I)]
        ),
        [(0, None), (1, Some(7))]
    );
    assert_eq!(
        accept(fixture!("aliases"), &[(3, U, U), (0, I, I), (0, U, U)]),
        [(0, None), (1, Some(1)), (1, Some(2)), (2, None)]
    );
    assert_eq!(
        accept(fixture!("shadow"), &[(3, U, U), (2, I, I), (0, I, I)]),
        [(0, None), (1, Some(1)), (2, Some(2))]
    );
}

#[test]
fn initializers_run_before_entry_and_unused_bodies_stay_delayed() {
    assert_eq!(
        accept(fixture!("initialize"), &[(0, I, I), (3, U, U)]),
        [
            (0, Some(11)),
            (0, Some(22)),
            (0, Some(44)),
            (1, None),
            (0, Some(33)),
            (0, Some(33)),
            (0, Some(33))
        ]
    );
    assert_eq!(accept(fixture!("unused-body"), &[(2, U, U)]), [(0, None)]);
}

#[test]
fn discovery_order_is_distinct_from_execution_order() {
    assert_eq!(
        accept(
            fixture!("order"),
            &[(3, U, U), (1, I, I), (2, I, I), (0, I, I)]
        ),
        [(0, None), (1, Some(3)), (3, Some(3)), (2, Some(4))]
    );
    assert_eq!(
        accept(
            fixture!("nested"),
            &[(2, U, U), (1, I, I), (1, U, U), (0, I, I), (0, U, U)]
        ),
        [
            (0, None),
            (1, Some(7)),
            (3, Some(7)),
            (3, Some(7)),
            (2, None),
            (4, None),
            (4, None)
        ]
    );
}

pub(super) use crate::ir::family::doubling;

#[test]
fn doubling_shares_each_predecessor() {
    for depth in [0, 1, 2, 4, 8, 12] {
        let source = doubling(depth);
        let mut expected = vec![(depth + 1, U, U)];
        expected.extend((0..=depth).rev().map(|i| (i, I, I)));
        let trace = accept(&source, &expected);
        assert_eq!(trace.len(), 1 << (depth + 1));
        assert_eq!(
            trace
                .iter()
                .filter(|&&event| event == (depth + 1, Some(7)))
                .count(),
            1 << depth
        );
    }
}

#[test]
fn unsupported_targets_are_distinct_from_ir_and_source_failures() {
    for planner in PLANNERS {
        let analyze = |src: &'static str| analyze_with_planning(src, 19, &mut 4096, planner);
        assert!(matches!(
            analyze(fixture!("bad-source")),
            Err(CheckFailure::NotCallable { .. })
        ));
        assert!(matches!(
            analyze(fixture!("weak-error")),
            Err(CheckFailure::Mismatch { .. })
        ));
        let staged = analyze(fixture!("staged")).unwrap();
        assert!(matches!(
            Program::build(&staged, &mut 4096),
            Err(IrFailure::Unsupported(_))
        ));
        for (source, rejected) in [
            (fixture!("callback"), "invoke done"),
            (fixture!("capture"), "x"),
            ("let n = 42 let main () = let _ = n in ()", "n"),
            (
                "let ignore f = () let id x = x let main () = ignore id",
                "id",
            ),
            (fixture!("computed"), "id id"),
        ] {
            let analysis = analyze(source).unwrap();
            let ir = Program::build(&analysis, &mut 4096).unwrap();
            let Err(Failure::Unsupported(site)) = Plan::build(&ir, &mut 4096, Limits::default())
            else {
                panic!("expected unsupported specialization of {source}");
            };
            assert_eq!(site.source, 19);
            assert_eq!(&source[site.span], rejected);
        }
    }
}

#[test]
fn registration_requires_the_exact_declaration_even_at_an_occupied_slot() {
    for planner in PLANNERS {
        let a = analyze_with_planning(UNIT, 1, &mut 4096, planner).unwrap();
        let mut ir = Program::build(&a, &mut 4096).unwrap();
        for other in [UNIT, POLY] {
            let foreign = analyze_with_planning(other, 1, &mut 4096, planner).unwrap();
            ir.entry = foreign.entry();
            assert_ne!(ir.entry, a.entry());
            assert_eq!(
                Plan::build(&ir, &mut 4096, Limits::default()).err(),
                Some(Failure::InconsistentAnalysis)
            );
        }
    }
}
