#![allow(
    clippy::result_large_err,
    reason = "exercise Session::prepare with inline rejection evidence"
)]
use super::*;
use crate::{analysis::session::Session, parse_phrase, Operator};

#[test]
fn owns_postfix_operands_after_admission() {
    let mut session = Session::<()>::default();
    let plan = {
        let text = String::from("21 * 2");
        let parsed = parse_phrase(&text).unwrap();
        let mut budget = 10000;
        let prepared = session
            .prepare(&parsed, 17, &mut budget, |checked, work| {
                plan(checked, work, Limits::default())
            })
            .unwrap();
        let (owned, _) = prepared.begin_evaluation();
        owned
    };
    let [left, right, multiply] = plan.operations() else {
        panic!()
    };
    let (
        Kind::I32(x),
        Kind::I32(y),
        Kind::Arithmetic(ArithmeticOperator::Infix(Operator::Multiply)),
    ) = (left.kind, right.kind, multiply.kind)
    else {
        panic!()
    };
    assert_eq!((x, y, x.wrapping_mul(y)), (21, 2, 42));
    assert_eq!(
        multiply.origin,
        Origin {
            source: 17,
            span: 0..6
        }
    );
    assert_eq!(multiply.arithmetic, Some((plan.effect(), 3..4)));
    assert_eq!(multiply.result, plan.judgment());
    assert!(plan.retained_bytes() >= size_of_val(plan.operations()));
    assert!(plan.retained_bytes() < plan.requested_bytes());
}

#[test]
fn exact_costs_and_allocation_failures_leave_the_same_checked_input_reusable() {
    let mut session = Session::<()>::default();
    exact(&mut session, 1, "21 * 2");
    exact(&mut session, 2, "21 * (2 - -3)");
    exact(&mut session, 3, "()");
    submit(&mut session, 4, "let x = 21");
    exact(&mut session, 5, "let double n = n * 2");
    submit(&mut session, 6, "let add n = x + n");
    submit(&mut session, 7, "let alias = add");
    exact(&mut session, 8, "alias (add x)");
    exact(&mut session, 9, "let nested n = alias n + add n");
}

fn exact(session: &mut Session<()>, revision: u32, text: &str) {
    use crate::faults::{REQUESTED, TRIAL};
    let parsed = parse_phrase(text).unwrap();
    let mut allowance = 100000;
    let _cancel = session
        .prepare(&parsed, revision, &mut allowance, |checked, work| {
            let limits = Limits::default();
            let initial = *work;
            REQUESTED.set(0);
            TRIAL.set(Some((0, usize::MAX)));
            let good = plan(checked, work, limits);
            let requests = TRIAL.take().unwrap().0;
            let good = good?;
            let cost = initial - *work;
            let bytes = good.requested_bytes();
            assert_eq!(REQUESTED.get(), bytes);
            eprintln!(
                "{text}: work={cost} requested={bytes} retained={} allocations={requests}",
                good.retained_bytes()
            );
            assert_ne!(requests, 0);
            let attempt = |allowed, limits| plan(checked, &mut { allowed }, limits);
            assert_eq!(attempt(cost - 1, limits).unwrap_err(), Failure::WorkLimit);
            for (limit, reason) in [
                (
                    Limits {
                        bytes: bytes - 1,
                        ..limits
                    },
                    Failure::StorageLimit,
                ),
                (
                    Limits {
                        pending: 0,
                        ..limits
                    },
                    Failure::PendingLimit,
                ),
                (
                    Limits {
                        operations: 0,
                        ..limits
                    },
                    Failure::OperationLimit,
                ),
            ] {
                assert_eq!(attempt(cost, limit).unwrap_err(), reason);
            }
            let exact = Limits { bytes, ..limits };
            for request in 1..=requests {
                TRIAL.set(Some((0, request)));
                let failed = attempt(cost, exact);
                TRIAL.set(None);
                assert_eq!(failed.unwrap_err(), Failure::Allocation);
                let retry = attempt(cost, exact)?;
                assert_eq!(retry.operations(), good.operations());
                assert_eq!(retry.calls(), good.calls());
                assert_eq!(retry.controls(), good.controls());
                assert_eq!(retry.members().len(), good.members().len());
                for (left, right) in retry.members().iter().zip(good.members()) {
                    assert_eq!(left.operations, right.operations);
                    assert_eq!(left.calls, right.calls);
                    assert_eq!(left.declaration.binding, right.declaration.binding);
                    assert_eq!(left.declaration.origin, right.declaration.origin);
                    assert_eq!(left.declaration.parameter, right.declaration.parameter);
                }
                assert_eq!(retry.dependencies(), good.dependencies());
            }
            Ok::<_, Failure>(())
        })
        .unwrap();
}

#[test]
fn unsupported_evidence_survives_rejection() {
    use crate::analysis::session::Rejected;
    let mut session = Session::<()>::default();
    let parsed = parse_phrase("true").unwrap();
    assert!(
        matches!(session.prepare(&parsed, 3, &mut 10000, |checked, work| plan(checked, work, Limits::default())),
        Err(Rejected::Admission(Failure::Unsupported(Origin {source:3, span}))) if span == (0..4))
    );
}

fn submit(session: &mut Session<()>, revision: u32, text: &str) -> Plan {
    let parsed = parse_phrase(text).unwrap();
    let mut budget = 100000;
    let prepared = session
        .prepare(&parsed, revision, &mut budget, |v, w| {
            plan(v, w, Limits::default())
        })
        .unwrap();
    let (owned, evaluation) = prepared.begin_evaluation();
    let target = evaluation.target();
    if text.starts_with("let _ =") {
        assert_eq!(target, None);
        assert_eq!(evaluation.publish(()), Err(()));
    } else {
        assert_eq!(evaluation.publish(()).ok(), target);
    }
    owned
}

#[test]
fn retained_operands_distinguish_formal_from_earlier_value() {
    let mut s = Session::default();
    let x = submit(&mut s, 1, "let x = 21");
    let double = submit(&mut s, 2, "let double x = x * 2");
    let answer = submit(&mut s, 3, "double x");
    let x_id = x.definition().unwrap().binding;
    let function = double.definition().unwrap();
    assert_ne!(function.parameter, Some(x_id));
    assert!(double.dependencies().is_empty());
    let [load, two, mul] = double.operations() else {
        panic!()
    };
    let Kind::Load(formal) = load.kind else {
        panic!()
    };
    assert_eq!(Some(formal.binding), function.parameter);
    let [arg, apply] = answer.operations() else {
        panic!()
    };
    let (Kind::Load(value), Kind::Call(call)) = (arg.kind, apply.kind) else {
        panic!()
    };
    assert_eq!(value.binding, x_id);
    assert_eq!(call.original, function.binding);
    assert_eq!(answer.dependencies().len(), 2);
    let site = &answer.calls()[0];
    assert_eq!(site.operation, 1);
    assert_eq!(site.effect, answer.effect());
    assert_eq!(
        site.reference_origin,
        Origin {
            source: 3,
            span: 0..6
        }
    );
    assert_eq!(
        site.latent.source(),
        crate::types::JoinSource::Call(call.instance)
    );
    let (
        Kind::I32(n),
        Kind::I32(k),
        Kind::Arithmetic(ArithmeticOperator::Infix(Operator::Multiply)),
    ) = (x.operations()[0].kind, two.kind, mul.kind)
    else {
        panic!()
    };
    assert_eq!(n.wrapping_mul(k), 42);
}

#[test]
fn closure_and_alias_keep_original_capture_through_shadowing() {
    let mut s = Session::default();
    let old = submit(&mut s, 1, "let x = 21");
    let add = submit(&mut s, 2, "let add n = x + n");
    let alias = submit(&mut s, 3, "let alias = add");
    let again = submit(&mut s, 4, "let again = alias");
    let new = submit(&mut s, 5, "let x = 99");
    let answer = submit(&mut s, 6, "add 21");
    let via_alias = submit(&mut s, 7, "again 21");
    let [dep] = add.dependencies() else { panic!() };
    assert_eq!(dep.binding, old.definition().unwrap().binding);
    assert_eq!(dep.origin, old.definition().unwrap().origin);
    assert_ne!(dep.binding, new.definition().unwrap().binding);
    let [capture, formal, plus] = add.operations() else {
        panic!()
    };
    assert!(matches!(capture.kind,Kind::Load(r) if r.binding == dep.binding));
    assert!(
        matches!(formal.kind,Kind::Load(r) if Some(r.binding) == add.definition().unwrap().parameter)
    );
    let decl = add.definition().unwrap().binding;
    assert_eq!(alias.definition().unwrap().alias, Some(decl));
    assert_eq!(
        again.definition().unwrap().alias,
        Some(alias.definition().unwrap().binding)
    );
    assert_eq!(via_alias.dependencies().len(), 3);
    for result in [&answer, &via_alias] {
        let [arg, apply] = result.operations() else {
            panic!()
        };
        assert!(matches!(apply.kind,Kind::Call(r) if r.original == decl));
        let (
            Kind::I32(x),
            Kind::I32(n),
            Kind::Arithmetic(ArithmeticOperator::Infix(Operator::Add)),
        ) = (old.operations()[0].kind, arg.kind, plus.kind)
        else {
            panic!()
        };
        assert_eq!(x.wrapping_add(n), 42);
    }
}

#[test]
fn unit_values_keep_load_identity_and_discards_do_not_publish() {
    let mut s = Session::default();
    assert_eq!(submit(&mut s, 1, "()").operations()[0].kind, Kind::Unit);
    let value = submit(&mut s, 2, "let x = ()");
    let id = value.definition().unwrap().binding;
    assert_eq!(value.operations()[0].kind, Kind::Unit);
    let saved = submit(&mut s, 3, "let saved = x");
    assert_eq!(saved.definition().unwrap().alias, Some(id));
    let use_site = submit(&mut s, 4, "saved");
    assert!(
        matches!(use_site.operations()[0].kind, Kind::Load(r) if r.binding == saved.definition().unwrap().binding && r.original == id)
    );
    let discard = submit(&mut s, 5, "let _ = saved");
    assert_eq!(discard.dependencies(), use_site.dependencies());
    assert_eq!(
        submit(&mut s, 6, "let _ = ()").operations()[0].kind,
        Kind::Unit
    );
}

#[test]
fn failed_shadow_and_cancelled_preparation_preserve_the_published_value() {
    use crate::analysis::session::Rejected;
    let mut s = Session::default();
    let x = submit(&mut s, 1, "let x = 21")
        .definition()
        .unwrap()
        .binding;
    let parsed = parse_phrase("let x = 99").unwrap();
    let prepare = |v: &Checked<'_, ()>, w: &mut u32| plan(v, w, Limits::default());
    let mut allowance = 100000;
    let mut tentative = None;
    drop(
        s.prepare(&parsed, 2, &mut allowance, |v, w| {
            tentative = v.target;
            prepare(v, w)
        })
        .unwrap(),
    );
    assert!(matches!(
        s.prepare(&parsed, 3, &mut allowance, |v, w| {
            assert!(v.graph.initializer(tentative.unwrap()).is_err());
            assert_ne!(tentative, v.target);
            plan(
                v,
                w,
                Limits {
                    bytes: 0,
                    ..Limits::default()
                },
            )
        }),
        Err(Rejected::Admission(Failure::StorageLimit))
    ));
    let (plan, evaluation) = s
        .prepare(&parsed, 4, &mut allowance, prepare)
        .unwrap()
        .begin_evaluation();
    let failed = plan.definition().unwrap().binding;
    assert_eq!(evaluation.target(), Some(failed));
    drop(evaluation);
    let parsed = parse_phrase("x").unwrap();
    let ready = s
        .prepare(&parsed, 5, &mut allowance, |v, w| {
            assert!(v.graph.initializer(failed).is_ok());
            assert!(v.published(failed, w).unwrap().is_none());
            prepare(v, w)
        })
        .unwrap();
    let (plan, _) = ready.begin_evaluation();
    assert!(matches!(plan.operations()[0].kind,Kind::Load(r) if r.binding == x));
}

#[test]
fn call_and_deferred_body_limits_are_independent() {
    use crate::analysis::session::Rejected;
    let mut s = Session::default();
    let f = parse_phrase("let f n = n + 1").unwrap();
    assert!(matches!(
        s.prepare(&f, 1, &mut 100000, |v, w| plan(
            v,
            w,
            Limits {
                bodies: 0,
                ..Limits::default()
            }
        )),
        Err(Rejected::Admission(Failure::BodyLimit))
    ));
    submit(&mut s, 2, "let f n = n + 1");
    let nested = parse_phrase("f (f 40)").unwrap();
    assert!(matches!(
        s.prepare(&nested, 3, &mut 100000, |v, w| plan(
            v,
            w,
            Limits {
                calls: 1,
                ..Limits::default()
            }
        )),
        Err(Rejected::Admission(Failure::CallLimit))
    ));
    let mut work = 100000;
    let (ready, _) = s
        .prepare(&nested, 4, &mut work, |v, w| {
            plan(
                v,
                w,
                Limits {
                    calls: 2,
                    bodies: 0,
                    ..Limits::default()
                },
            )
        })
        .unwrap()
        .begin_evaluation();
    let [inner, outer] = ready.calls() else {
        panic!()
    };
    assert_eq!((inner.operation, outer.operation), (1, 2));
    assert_ne!(inner.latent, outer.latent);
    assert_eq!(outer.effect, ready.effect());
}

#[test]
fn repeated_uses_retain_each_alias_edge_once() {
    let mut session = Session::default();
    submit(&mut session, 1, "let x = 21");
    for revision in 2..=64 {
        submit(&mut session, revision, "let x = x");
    }
    let text = vec!["x"; 64].join(" + ");
    let parsed = parse_phrase(&text).unwrap();
    let mut work = 1_000_000;
    let (result, _) = session
        .prepare(&parsed, 65, &mut work, |v, w| {
            let start = *w;
            let result = plan(v, w, Limits::default())?;
            eprintln!(
                "work={} requested={} retained={} slots={}",
                start - *w,
                result.requested_bytes(),
                result.retained_bytes(),
                result.dependencies.capacity()
            );
            Ok::<_, Failure>(result)
        })
        .unwrap()
        .begin_evaluation();
    assert_eq!(result.dependencies().len(), 64);
    assert_eq!(result.dependencies.capacity(), 64);
}

#[test]
fn recursive_group_admits_and_publishes_all_or_none() {
    use crate::analysis::session::Rejected;
    let mut session = Session::<()>::default();
    let text = "let rec even n = if n == 0 then 1 else odd (n - 1) and odd n = if n == 0 then 0 else even (n - 1)";
    let parsed = parse_phrase(text).unwrap();
    for (revision, (limits, reason)) in (1..).zip([
        (
            Limits {
                bodies: 1,
                ..Limits::default()
            },
            Failure::BodyLimit,
        ),
        (
            Limits {
                calls: 1,
                ..Limits::default()
            },
            Failure::CallLimit,
        ),
        (
            Limits {
                operations: 13,
                ..Limits::default()
            },
            Failure::OperationLimit,
        ),
    ]) {
        assert!(
            matches!(session.prepare(&parsed,revision,&mut 100000,|v,w|plan(v,w,limits)),Err(Rejected::Admission(error)) if error==reason)
        );
    }
    exact(&mut session, 4, text);
    for (revision, name) in [(5, "even"), (6, "odd")] {
        assert!(matches!(
            session.prepare(
                &parse_phrase(name).unwrap(),
                revision,
                &mut 100000,
                |v, w| plan(v, w, Limits::default())
            ),
            Err(Rejected::Check(_))
        ));
    }
    let mut work = 100000;
    let (p, e) = session
        .prepare(&parsed, 7, &mut work, |v, w| plan(v, w, Limits::default()))
        .unwrap()
        .begin_evaluation();
    assert!(p.definition().is_none() && p.dependencies().is_empty());
    assert_eq!(p.members().len(), 2);
    for (i, m) in p.members().iter().enumerate() {
        let start = 10 * i;
        assert_eq!(m.operations, start..start + 10);
        assert_eq!(m.calls, i..i + 1);
        let ops = &p.operations()[m.operations.clone()];
        assert_eq!(ops[2].kind, Kind::Compare(Comparison::Equal));
        assert_eq!(ops[3].kind, Kind::BranchFalse(start + 6));
        assert_eq!(ops[5].kind, Kind::Jump(start + 10));
        assert!(matches!(ops[0].kind,Kind::Load(r) if Some(r.binding)==m.declaration.parameter));
        assert!(
            matches!(ops[9].kind,Kind::PeerCall{reference,member} if member==1-i && reference.binding==p.members()[member].declaration.binding)
        );
        assert_eq!(p.calls()[i].operation, start + 9);
        assert!(p.calls()[i].tail);
        assert!(p.controls()[2 * i + 1].prefix.is_some());
        assert_eq!(&text[p.controls()[2 * i].operator.clone().unwrap()], "==");
    }
    assert_eq!(
        e.publish_group((), vec![()]).unwrap(),
        p.members()[0].declaration.binding
    );
    assert!(
        matches!(submit(&mut session,8,"odd 5").operations()[1].kind,Kind::Call(r) if r.binding==p.members()[1].declaration.binding)
    );
}

#[test]
fn self_recursion_keeps_captures_and_nested_destinations() {
    let mut session = Session::default();
    let prior = submit(&mut session, 1, "let seed = 41");
    let text = "let rec sum n = if n < 0 then seed else if n == 0 then 0 else n + sum (n - 1)";
    exact(&mut session, 2, text);
    let p = submit(&mut session, 3, text);
    assert_eq!(p.members().len(), 1);
    assert_eq!(
        p.dependencies()[0].binding,
        prior.definition().unwrap().binding
    );
    assert!(!p.calls()[0].tail);
    assert!(matches!(
        p.operations()[p.calls()[0].operation].kind,
        Kind::PeerCall { member: 0, .. }
    ));
    assert_eq!(p.operations()[5].kind, Kind::Jump(p.operations().len()));
    assert_eq!(p.operations()[11].kind, Kind::Jump(p.operations().len()));
}

#[test]
fn only_the_returned_call_is_in_tail_position() {
    let mut session = Session::default();
    submit(&mut session, 1, "let next n = n + 1");
    let body = submit(&mut session, 2, "let twice n = next (next n)");
    assert_eq!(
        body.calls()
            .iter()
            .map(|call| call.tail)
            .collect::<Vec<_>>(),
        [false, true]
    );
    let value = submit(&mut session, 3, "let answer = twice 40");
    assert!(!value.calls()[0].tail);
    assert!(!submit(&mut session, 4, "twice 40").calls()[0].tail);
}

#[test]
fn boolean_results_remain_transient_in_every_group_member() {
    use crate::analysis::session::Rejected;
    for text in [
        "((1 == 2))",
        "let rec first n = n + 1 and second n = n == 0",
    ] {
        let mut session = Session::<()>::default();
        let parsed = parse_phrase(text).unwrap();
        assert!(matches!(
            session.prepare(&parsed, 1, &mut 100000, |v, w| plan(
                v,
                w,
                Limits::default()
            )),
            Err(Rejected::Admission(Failure::Unsupported(_)))
        ));
    }
}

mod linked;

#[test]
fn conditional_preserves_each_published_function_without_calling_it() {
    let mut s = Session::default();
    let f = submit(&mut s, 1, "let f x = x + 1");
    let g = submit(&mut s, 2, "let g x = x - 1");
    let text = "if 1 == 1 then f else g";
    exact(&mut s, 3, text);
    let p = submit(&mut s, 4, text);
    let [_, _, compare, branch, yes, jump, no] = p.operations() else {
        panic!()
    };
    assert!(matches!(compare.kind, Kind::Compare(_)));
    assert_eq!(branch.kind, Kind::BranchFalse(6));
    assert_eq!(jump.kind, Kind::Jump(7));
    assert_eq!(branch.result, p.judgment());
    assert_eq!(p.controls()[1].effect, p.effect());
    assert!(p.controls()[1].prefix.is_some());
    for (op, def) in [(yes, f), (no, g)] {
        let Kind::Load(r) = op.kind else { panic!() };
        assert_eq!(r.binding, def.definition().unwrap().binding);
        assert_eq!(r.original, r.binding);
    }
    assert!(p.calls().is_empty());
    assert_eq!(p.dependencies().len(), 2);

    let nested = submit(&mut s, 5, "if 1 == 2 then f else (if 2 == 2 then g else f)");
    assert_eq!(nested.operations()[3].kind, Kind::BranchFalse(6));
    assert_eq!(nested.operations()[5].kind, Kind::Jump(13));
    assert_eq!(nested.operations()[9].kind, Kind::BranchFalse(12));
    assert_eq!(nested.operations()[11].kind, Kind::Jump(13));
    assert!(nested.calls().is_empty());
}

#[test]
fn conditional_callee_preserves_the_selected_handle_until_after_the_argument() {
    let mut s = Session::default();
    submit(&mut s, 1, "let f x = x + 1");
    submit(&mut s, 2, "let g x = x - 1");
    let source = "(if 1 == 1 then f else g) 41";
    exact(&mut s, 3, source);
    let p = submit(&mut s, 4, source);
    let [call] = p.calls() else { panic!() };
    assert_eq!(call.operation, 8);
    assert!(!call.tail);
    assert_eq!(call.effect, p.effect());
    assert_eq!(
        &source[call.reference_origin.span.clone()],
        "if 1 == 1 then f else g"
    );
    let ops = p.operations();
    assert_eq!(ops[3].kind, Kind::BranchFalse(6));
    assert_eq!(ops[5].kind, Kind::Jump(7));
    assert_eq!(ops[7].kind, Kind::I32(41));
    assert_eq!(ops[3].result, call.callee);
    assert_eq!(ops[7].result, call.argument);
    assert_eq!(ops[8].kind, Kind::Apply);
    assert_eq!(ops[8].result, p.judgment());
    let definition = submit(&mut s, 5, "let answer = (if 1 == 2 then f else g) 43");
    assert_eq!(definition.operations()[8].kind, Kind::Apply);
    assert!(!definition.calls()[0].tail);
    assert_eq!(
        submit(&mut s, 6, "answer").dependencies()[0].binding,
        definition.definition().unwrap().binding
    );
}

#[test]
fn selected_call_charges_once_and_only_transfers_after_its_argument() {
    use crate::analysis::session::Rejected;
    let mut s = Session::default();
    submit(&mut s, 1, "let f n = n + 1");
    submit(&mut s, 2, "let g n = n - 1");
    let source = "let h n = (if f n == 1 then g else f) (g n)";
    let parsed = parse_phrase(source).unwrap();
    assert!(matches!(
        s.prepare(&parsed, 3, &mut 100000, |v, w| plan(
            v,
            w,
            Limits {
                calls: 2,
                ..Limits::default()
            }
        )),
        Err(Rejected::Admission(Failure::CallLimit))
    ));
    exact(&mut s, 4, source);
    let p = submit(&mut s, 5, source);
    let [condition, argument, apply] = p.calls() else {
        panic!()
    };
    assert!(!condition.tail && !argument.tail && apply.tail);
    let ops = p.operations();
    assert!(condition.operation < p.controls()[1].operation);
    assert!(p.controls()[1].operation < argument.operation);
    assert_eq!(argument.operation + 1, apply.operation);
    assert_eq!(ops[apply.operation].kind, Kind::Apply);
    assert_eq!(&source[ops[argument.operation].origin.span.clone()], "g n");

    let nested = submit(
        &mut s,
        6,
        "(if 1 == 2 then f else g) ((if 0 == 0 then g else f) 42)",
    );
    assert_eq!(nested.calls().len(), 2);
    for call in nested.calls() {
        assert_eq!(nested.operations()[call.operation].kind, Kind::Apply);
        assert!(!call.tail);
    }
    assert_ne!(nested.calls()[0].effect, nested.calls()[1].effect);
}

#[test]
fn selecting_a_recursive_peer_uses_current_member_identities() {
    let source =
        "let rec a n = if n == 0 then 1 else (if n == 1 then a else b) (n - 1) and b n = a n";
    let mut s = Session::default();
    let old = submit(&mut s, 1, "let b x = x + 1");
    let parsed = parse_phrase(source).unwrap();
    let mut work = 100000;
    let (p, _) = s
        .prepare(&parsed, 2, &mut work, |v, w| plan(v, w, Limits::default()))
        .unwrap()
        .begin_evaluation();
    let [a, b] = p.members() else { panic!() };
    assert!(p.dependencies().is_empty());
    assert_ne!(b.declaration.binding, old.definition().unwrap().binding);
    let peers = p.operations()[a.operations.clone()]
        .iter()
        .filter_map(|op| match op.kind {
            Kind::Load(r) if Some(r.binding) != a.declaration.parameter => Some(r.binding),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(peers, [a.declaration.binding, b.declaration.binding]);
    let [call] = &p.calls()[a.calls.clone()] else {
        panic!()
    };
    assert!(call.tail);
    assert_eq!(p.operations()[call.operation].kind, Kind::Apply);
}

#[test]
fn stored_selection_and_its_alias_load_the_published_value_before_applying() {
    let mut s = Session::default();
    submit(&mut s, 1, "let f n = n + 1");
    submit(&mut s, 2, "let g n = n - 1");
    let source = "let h = if 1 == 1 then f else g";
    exact(&mut s, 3, source);
    let p = submit(&mut s, 4, source);
    let h = p.definition().unwrap();
    assert!(h.parameter.is_none() && h.alias.is_none());
    assert_eq!(p.dependencies().len(), 2);
    assert!(p.calls().is_empty());
    let saved = submit(&mut s, 5, "let saved = h");
    let alias = saved.definition().unwrap();
    assert_eq!(alias.alias, Some(h.binding));
    exact(&mut s, 6, "h 41");
    let call = submit(&mut s, 7, "h 41");
    submit(&mut s, 8, "let h n = n + 100");
    submit(&mut s, 9, "let f = 0");
    let later = submit(&mut s, 10, "saved 41");
    for (p, id) in [(&call, h.binding), (&later, alias.binding)] {
        let [load, arg, apply] = p.operations() else {
            panic!()
        };
        let Kind::Load(reference) = load.kind else {
            panic!()
        };
        assert_eq!(reference.binding, id);
        assert_eq!(reference.original, h.binding);
        assert_eq!(arg.kind, Kind::I32(41));
        assert_eq!(apply.kind, Kind::Apply);
        let [site] = p.calls() else { panic!() };
        assert_eq!(site.reference_origin, load.origin);
        assert_eq!(site.effect, p.effect());
        assert_eq!(site.operation, 2);
    }
    assert_eq!(later.dependencies().len(), 2);
    assert!(matches!(
        submit(&mut s, 11, "h 41").operations()[1].kind,
        Kind::Call(_)
    ));
    let body = submit(&mut s, 12, "let use n = saved n");
    assert!(body.calls()[0].tail);
    assert_eq!(body.operations().last().unwrap().kind, Kind::Apply);
}

mod algebraic;

mod bits;
mod numeric;
