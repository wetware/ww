use super::*;
use crate::{
    analysis::{ModuleAnalysisConfig, Retention, SourceSelection},
    lookup::MODULE_LIMITS,
    source::{resolve_phrase, Module, SourceTable},
    types::Planning,
};

const DIAMOND: &[(&str, &str)] = &[
    (
        "Base",
        include_str!("../../../../../tests/fixtures/imports/Base.glia"),
    ),
    (
        "Left",
        include_str!("../../../../../tests/fixtures/imports/Left.glia"),
    ),
    (
        "Right",
        include_str!("../../../../../tests/fixtures/imports/Right.glia"),
    ),
];

fn prepare(
    session: &mut Session<()>,
    revision: u32,
    text: &str,
    modules: &[(&str, &str)],
    planning: Planning,
    admit: impl FnOnce(&Checked<'_, ()>, &mut u32) -> Result<Plan, Failure>,
) -> Plan {
    let parsed = parse_phrase(text).unwrap();
    let mut table = SourceTable::new(MODULE_LIMITS);
    let linked = resolve_phrase(&mut table, &parsed, |name, _| {
        Ok::<_, ()>(
            modules
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, source)| Module::new(name, format!("{name}.glia"), *source).unwrap()),
        )
    })
    .unwrap();
    let config = ModuleAnalysisConfig {
        revision,
        planning,
        retention: Retention::Conservative,
        prelude: None,
        selection: SourceSelection::Empty,
    };
    let mut work = 1 << 22;
    let prepared = session
        .prepare_with_imports(&table, &linked, config, &[], &mut work, admit)
        .unwrap();
    let (plan, eval) = prepared.begin_evaluation();
    for producer in plan.producers() {
        assert_eq!(producer.table, table.identity());
        assert!(table.resolve(&producer.declaration.origin).is_some());
        for op in &producer.body.operations {
            assert_eq!(op.origin.source, producer.declaration.origin.source);
            assert!(table.resolve(&op.origin).is_some());
        }
    }
    if eval.target().is_some() {
        eval.publish_group((), vec![(); plan.members().len().saturating_sub(1)])
            .unwrap();
    }
    plan
}

fn admit(v: &Checked<'_, ()>, w: &mut u32) -> Result<Plan, Failure> {
    plan(v, w, Limits::default())
}

fn target(op: &Operation) -> usize {
    match op.kind {
        Kind::ImportCall { producer, .. } | Kind::ImportLoad { producer, .. } => producer,
        _ => panic!("{op:?}"),
    }
}

#[test]
fn diamond_shares_one_checked_body_and_keeps_each_invocation() {
    for planning in [Planning::Full, Planning::Guarded] {
        let plan = prepare(
            &mut Session::default(),
            42,
            "Left::step (Right::step 40)",
            DIAMOND,
            planning,
            admit,
        );
        let [arg, right, left] = plan.operations() else {
            panic!()
        };
        assert_eq!(arg.kind, Kind::I32(40));
        let p = plan.producers();
        assert_eq!(p.len(), 6);
        let body = |i: usize| &p[i].body.operations;
        let right = target(right);
        let left = target(left);
        assert_ne!(
            p[right].declaration.origin.source,
            p[left].declaration.origin.source
        );
        let add = target(&body(right)[1]);
        let alias = target(&body(left)[1]);
        assert_eq!(target(&body(alias)[0]), add);
        let helper = target(&body(add)[1]);
        let offset = target(&body(helper)[1]);
        assert_eq!(body(offset)[0].kind, Kind::I32(1));
        assert_eq!(
            body(helper)[2].kind,
            Kind::Arithmetic(ArithmeticOperator::Infix(Operator::Add))
        );
        assert_eq!(plan.initializers(), [offset, alias]);
        for id in [left, right, add] {
            let [call] = p[id].body.calls.as_slice() else {
                panic!()
            };
            assert!(call.tail);
            assert_eq!(call.operation, 1);
        }
        assert_eq!(plan.calls().len(), 2);
        assert!(plan.dependencies().is_empty());
    }
}

#[test]
fn session_alias_outlives_the_import_and_keeps_the_consumer_scheme() {
    let mut session = Session::default();
    let first = prepare(
        &mut session,
        1,
        "let saved = (Left::step)",
        DIAMOND,
        Planning::Guarded,
        admit,
    );
    let Kind::ImportLoad {
        reference,
        producer,
    } = first.operations()[0].kind
    else {
        panic!()
    };
    assert_eq!(first.definition().unwrap().alias, Some(reference.binding));
    let next = submit(&mut session, 2, "let again = saved");
    let other = prepare(
        &mut session,
        3,
        "let saved = Left::step",
        DIAMOND,
        Planning::Guarded,
        admit,
    );
    assert_ne!(
        first.producers()[producer].table,
        other.producers()[target(&other.operations()[0])].table
    );
    let later = submit(&mut session, 4, "again 40");
    assert_eq!(later.dependencies().len(), 2);
    assert_eq!(
        later.dependencies()[0].binding,
        first.definition().unwrap().binding
    );
    assert_eq!(
        later.dependencies()[1].binding,
        next.definition().unwrap().binding
    );
    let Kind::Call(callee) = later.operations()[1].kind else {
        panic!()
    };
    assert_eq!(callee.original, reference.binding);
    assert!(later.producers().is_empty());
}

#[test]
fn groups_call_recursive_producers_and_preserve_unused_values_and_discards() {
    let source="let _ = 10\nlet offset = 2\nlet unused x = true\npub let rec down n = if n == 0 then offset else down (n - 1)\nlet _ = 30";
    let p = prepare(
        &mut Session::default(),
        81,
        "let rec a x = Mod::down x and b y = a (Mod::down y)",
        &[("Mod", source)],
        Planning::Guarded,
        admit,
    );
    assert_eq!(p.members().len(), 2);
    assert_eq!(p.producers().len(), 4);
    let seen: Vec<_> = p
        .initializers()
        .iter()
        .map(|&i| {
            (
                p.producers()[i].discard,
                p.producers()[i].body.operations[0].kind,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (true, Kind::I32(10)),
            (false, Kind::I32(2)),
            (true, Kind::I32(30))
        ]
    );
    let down = target(&p.operations()[1]);
    assert_eq!(p.producers()[down].ordinal, 3);
    assert_eq!(
        p.initializers()
            .iter()
            .map(|&id| p.producers()[id].ordinal)
            .collect::<Vec<_>>(),
        [0, 1, 4]
    );
    assert!(p
        .producers()
        .iter()
        .all(|slot| slot.generation == p.producers()[down].generation));
    let body = &p.producers()[down].body;
    assert_eq!(target(body.operations.last().unwrap()), down);
    assert_eq!(body.controls.len(), 2);
    assert!(body.calls[0].tail);
    assert!(p.calls()[0].tail);
    assert!(!p.calls()[1].tail);
    assert!(matches!(
        p.operations().last().unwrap().kind,
        Kind::PeerCall { member: 0, .. }
    ));
}

#[test]
fn producer_failure_has_a_distinct_owner_even_when_numbers_overlap() {
    for (body, site) in [
        ("pub let bad x = if true then x + 1 else x", "true"),
        ("pub let bad n = let x = 1 in x + n", "x"),
    ] {
        check_producer_rejection(body, site);
    }
}

fn check_producer_rejection(body: &str, site: &str) {
    use crate::analysis::session::{ImportRejected, Rejected};
    let mut session = Session::<()>::default();
    let mut table = SourceTable::new(MODULE_LIMITS);
    let parsed = parse_phrase("Other::bad 3").unwrap();
    let resolved = resolve_phrase(&mut table, &parsed, |name, _| {
        Ok::<_, ()>(Some(Module::new(name, "Other.glia", body).unwrap()))
    })
    .unwrap();
    let config = ModuleAnalysisConfig {
        revision: 0,
        planning: Planning::Guarded,
        retention: Retention::Conservative,
        prelude: None,
        selection: SourceSelection::Empty,
    };
    let mut work = 1 << 20;
    let rejected =
        session.prepare_with_imports(&table, &resolved, config, &[], &mut work, |v, w| {
            let expected = Origin {
                source: 0,
                span: 0..12,
            };
            assert_eq!(
                plan(v, w, Limits::default()).unwrap_err(),
                Failure::Unsupported(expected)
            );
            plan_with_imports(v, w, Limits::default())
        });
    let Err(ImportRejected::Submission(Rejected::Admission(Rejection::UnsupportedProducer {
        table: owner,
        ref origin,
    }))) = rejected
    else {
        panic!()
    };
    assert_eq!(origin.source, 0);
    assert_eq!(owner, table.identity());
    assert_eq!(origin.span.start, body.rfind(site).unwrap());
    assert_eq!(table.resolve(origin), Some(site));
    drop(rejected);
    submit(&mut session, 2, "21 * 2");
}

#[test]
fn cumulative_limits_and_every_allocation_are_retryable() {
    use crate::faults::{REQUESTED, TRIAL};
    let _ = prepare(
        &mut Session::default(),
        5,
        "Left::step (Right::step 40)",
        DIAMOND,
        Planning::Guarded,
        |v, w| {
            let before = *w;
            REQUESTED.set(0);
            TRIAL.set(Some((0, usize::MAX)));
            let good = admit(v, w);
            let count = TRIAL.take().unwrap().0;
            let good = good?;
            let cost = before - *w;
            let bytes = good.requested_bytes();
            assert_eq!(REQUESTED.get(), bytes);
            eprintln!(
                "diamond work={cost} requested={bytes} retained={} allocations={count}",
                good.retained_bytes()
            );
            let limits = Limits {
                bytes,
                bodies: 6,
                calls: 5,
                ..Limits::default()
            };
            let attempt = |fuel, limits| plan(v, &mut { fuel }, limits);
            assert_eq!(attempt(cost - 1, limits).unwrap_err(), Failure::WorkLimit);
            for (limit, error) in [
                (
                    Limits {
                        bodies: 5,
                        ..limits
                    },
                    Failure::BodyLimit,
                ),
                (
                    Limits {
                        bytes: bytes - 1,
                        ..limits
                    },
                    Failure::StorageLimit,
                ),
                (Limits { calls: 4, ..limits }, Failure::CallLimit),
                (
                    Limits {
                        pending: 3,
                        ..limits
                    },
                    Failure::PendingLimit,
                ),
                (
                    Limits {
                        operations: 10,
                        ..limits
                    },
                    Failure::OperationLimit,
                ),
            ] {
                assert_eq!(attempt(cost, limit).unwrap_err(), error);
            }
            for i in 1..=count {
                TRIAL.set(Some((0, i)));
                let failed = attempt(cost, limits);
                TRIAL.set(None);
                assert_eq!(failed.unwrap_err(), Failure::Allocation);
                let retry = attempt(cost, limits)?;
                assert_eq!(retry.operations(), good.operations());
                assert_eq!(retry.initializers(), good.initializers());
                assert_eq!(retry.retained_bytes(), good.retained_bytes());
                assert_eq!(retry.producers().len(), good.producers().len());
                for (a, b) in retry.producers().iter().zip(good.producers()) {
                    assert_eq!(a.table, b.table);
                    assert_eq!(a.declaration.binding, b.declaration.binding);
                    assert_eq!(a.body.operations, b.body.operations);
                    assert_eq!(a.body.calls, b.body.calls);
                    assert_eq!(a.body.controls, b.body.controls);
                }
            }
            Ok(good)
        },
    );
}

#[test]
fn producer_identity_survives_reordering_but_follows_dependency_replacement() {
    let mut session = Session::default();
    let first = prepare(
        &mut session,
        1,
        "Left::step (Right::step 40)",
        DIAMOND,
        Planning::Full,
        admit,
    );
    let next = prepare(
        &mut session,
        2,
        "Right::step (Left::step 40)",
        DIAMOND,
        Planning::Guarded,
        admit,
    );
    let mut modules = DIAMOND.to_vec();
    modules[0].1 = "let offset = 2\nlet helper x = x + offset\npub let add x = helper x";
    let changed = prepare(
        &mut session,
        3,
        "Right::step (Left::step 40)",
        &modules,
        Planning::Guarded,
        admit,
    );
    let fresh = prepare(
        &mut Session::default(),
        1,
        "Left::step (Right::step 40)",
        DIAMOND,
        Planning::Full,
        admit,
    );
    let left = |p: &Plan, i| {
        let index = target(&p.operations()[i]);
        let producer = &p.producers()[index];
        (producer.generation, producer.ordinal)
    };
    assert_eq!(left(&first, 2), left(&next, 1));
    assert_ne!(left(&first, 2).0, left(&next, 2).0);
    assert_ne!(first.producers()[0].table, next.producers()[0].table);
    for p in first.producers() {
        assert_eq!(
            next.producers()
                .iter()
                .filter(|q| (p.generation, p.ordinal) == (q.generation, q.ordinal))
                .count(),
            1
        );
        for other in [&changed, &fresh] {
            assert!(other
                .producers()
                .iter()
                .all(|q| p.generation != q.generation));
        }
    }
}

#[test]
fn conditional_module_call_retains_both_loads_and_a_single_tail_transfer() {
    let source = "let f x = x + 1 let g x = x - 1 pub let choose x = (if x == 41 then f else g) x";
    let p = prepare(
        &mut Session::default(),
        1,
        "Mod::choose 41",
        &[("Mod", source)],
        Planning::Guarded,
        admit,
    );
    let body = &p.producers()[target(&p.operations()[1])].body;
    assert_eq!(p.producers().len(), 3);
    assert!(p.initializers().is_empty());
    assert_ne!(target(&body.operations[4]), target(&body.operations[6]));
    let [call] = body.calls.as_slice() else {
        panic!()
    };
    assert!(call.tail);
    assert_eq!(body.operations[call.operation].kind, Kind::Apply);
}

#[test]
fn selected_module_function_is_initialized_once_before_its_uses() {
    let source = "let f n = n + 1 let g n = n - 1 pub let h = if 1 == 1 then f else g";
    let p = prepare(
        &mut Session::default(),
        1,
        "Mod::h (Mod::h 40)",
        &[("Mod", source)],
        Planning::Guarded,
        admit,
    );
    let &[h] = p.initializers() else { panic!() };
    let selected = &p.producers()[h];
    assert_eq!(selected.ordinal, 2);
    assert!(selected.declaration.parameter.is_none());
    assert!(selected.declaration.alias.is_none());
    assert!(selected.body.calls.is_empty());
    let ops = &selected.body.operations;
    assert_ne!(target(&ops[4]), target(&ops[6]));
    assert_eq!(target(&p.operations()[1]), h);
    assert_eq!(target(&p.operations()[2]), h);
    assert_eq!(p.calls().len(), 2);
}

#[test]
fn imported_constructor_matches_the_consumer_pattern() {
    for planning in [Planning::Full, Planning::Guarded] {
        let p = prepare(
            &mut Session::default(),
            1,
            "match Lib::sample { case Lib::Item (x,_,_) -> x }",
            &[(
                "Lib",
                "pub type item { Item (i32,i32,i32) } pub let sample = Item (42,2,3)",
            )],
            planning,
            |checked, work| Ok(plan_algebraic(checked, work, Limits::default()).unwrap()),
        );
        let producer = &p.producers()[target(&p.operations()[0])];
        let Kind::Construct { id, .. } = producer.body.operations.last().unwrap().kind else {
            panic!()
        };
        assert_eq!(p.patterns()[0].test, Test::Constructor(id));
        assert_eq!(p.patterns()[0].origin.source, 1);
    }
}

#[test]
fn producer_keeps_ordered_arguments_after_source_release() {
    let p = prepare(
        &mut Session::default(),
        1,
        "Lib::items",
        &[(
            "Lib",
            "pub type box<'a> { Box 'a } pub let items = (Box true, Box 1)",
        )],
        Planning::Full,
        |v, w| Ok(plan_algebraic(v, w, Limits::default()).unwrap()),
    );
    let block = &p.producers()[target(&p.operations()[0])].body;
    let mut types = block
        .operations
        .iter()
        .zip(&block.results)
        .filter_map(|(op, ty)| {
            let Kind::Construct { id, .. } = op.kind else {
                return None;
            };
            let TypeKey::Nominal(seq) = block.types.shape(ty.unwrap()).unwrap() else {
                panic!()
            };
            assert_eq!(block.types.declaration(seq), Some(id.declaration()));
            let [arg] = block.types.arguments(seq).unwrap() else {
                panic!()
            };
            block.types.shape(*arg)
        });
    assert_eq!(types.next(), Some(TypeKey::Bool));
    assert_eq!(types.next(), Some(TypeKey::I32));
    assert_eq!(types.next(), None);
}

#[test]
fn descriptors_keep_owner_and_parameter_order_across_blocks() {
    let mut session = Session::default();
    let lib = "pub type item<'a,'b> { Item ('a,'b) } pub let value = Item (1,true)";
    let modules = [("A", lib), ("B", lib)];
    let mut registry = descriptors::Registry::default();
    let mut previous = None;
    for revision in 1..=2 {
        let p = prepare(
            &mut session,
            revision,
            "(A::value, B::value, A::Item (true,1), A::Item (1,true))",
            &modules,
            Planning::Full,
            |v, w| Ok(plan_algebraic(v, w, Limits::default()).unwrap()),
        );
        let staged = registry
            .prepare(&p, &mut 100000, Limits::default())
            .unwrap();
        let ids = p
            .operations()
            .iter()
            .zip(p.results())
            .filter_map(|(op, local)| {
                if !matches!(op.kind, Kind::ImportLoad { .. } | Kind::Construct { .. }) {
                    return None;
                }
                let id = staged.submission.descriptor(local.unwrap()).unwrap();
                if let Kind::ImportLoad { producer, .. } = op.kind {
                    let body = &p.producers()[producer].body;
                    assert_eq!(
                        staged.producers[producer]
                            .descriptor(body.results.last().unwrap().unwrap()),
                        Some(id)
                    );
                }
                Some(id)
            })
            .collect::<Vec<_>>();
        let [a, b, reversed, same] = ids[..] else {
            panic!("{ids:?}")
        };
        assert_eq!(a, same);
        assert_ne!(a, b);
        assert_ne!(a, reversed);
        if let Some(old) = previous {
            assert_eq!(old, ids);
        }
        previous = Some(ids);
        registry = staged.next;
    }
}

#[test]
fn imported_algebraic_calls_retain_payload_and_result_type() {
    let p=prepare(&mut Session::default(),1,"Lib::flip (Lib::Flag true)",
        &[("Lib","pub type flag { Flag bool } pub let flip f = match f { case Flag b -> Flag (if b then false else true) }")],
        Planning::Guarded, |v,w| Ok(plan_algebraic(v,w,Limits::default()).unwrap()));
    let call = p.calls().first().unwrap();
    let producer = target(&p.operations()[call.operation]);
    let body = &p.producers()[producer].body;
    assert!(p.producers()[producer].declaration.parameter.is_some());
    assert!(body.types.retained_bytes() > 0);
    let maps = descriptors::Registry::default()
        .prepare(&p, &mut 100000, Limits::default())
        .unwrap();
    let returned = maps
        .submission
        .descriptor(p.results()[call.operation].unwrap())
        .unwrap();
    let inner = body
        .operations
        .iter()
        .position(|op| matches!(op.kind, Kind::Construct { .. }))
        .unwrap();
    assert_eq!(
        maps.producers[producer].descriptor(body.results[inner].unwrap()),
        Some(returned)
    );
}

#[test]
fn producer_and_submission_use_the_same_numeric_instructions() {
    let p = prepare(
        &mut Session::default(),
        71,
        "M::offset - 4",
        &[("M", "pub let offset = 2 - 7")],
        Planning::Guarded,
        admit,
    );
    let [producer] = p.producers() else { panic!() };
    let sub = &p.operations()[2];
    let earlier = &producer.body.operations[2];
    assert_eq!(earlier.kind.numeric(), sub.kind.numeric());
    assert_eq!(earlier.arithmetic.as_ref().unwrap().1, 19..20);
    assert_eq!(sub.arithmetic.as_ref().unwrap().1, 10..11);
    assert_eq!(
        earlier.kind.numeric().unwrap().eval(&[
            crate::numeric::Integer::I32(2),
            crate::numeric::Integer::I32(7)
        ]),
        Ok(NumericResult::Integer(crate::numeric::Integer::I32(-5)))
    );
}

#[test]
fn resolved_module_owns_registered_bit_name() {
    let mut session = super::bits::registered();
    let p = prepare(
        &mut session,
        16,
        "I32::popcount 7",
        &[("I32", "pub let popcount n = n + 1")],
        Planning::Guarded,
        admit,
    );
    assert!(matches!(
        p.operations().last().unwrap().kind,
        Kind::ImportCall { .. }
    ));
}

#[test]
fn missing_module_with_registered_member_uses_the_checked_primitive() {
    for planning in [Planning::Full, Planning::Guarded] {
        let mut session = super::bits::registered();
        let p = prepare(&mut session, 16, "I32::popcount 7", &[], planning, admit);
        assert!(p.producers().is_empty());
        assert!(matches!(
            p.operations().last().unwrap().kind,
            Kind::I32Bit {
                op: crate::numeric::BitOp::Popcount,
                ..
            }
        ));
    }
}
