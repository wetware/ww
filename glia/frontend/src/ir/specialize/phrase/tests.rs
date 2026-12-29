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
    use crate::faults::{REQUESTED, TRIAL};
    let mut session = Session::<()>::default();
    let parsed = parse_phrase("21 * (2 - -3)").unwrap();
    let mut allowance = 100000;
    let _cancel = session
        .prepare(&parsed, 1, &mut allowance, |checked, work| {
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
            eprintln!("phrase work={cost} requested={bytes} allocations={requests}");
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
                assert_eq!(attempt(cost, exact)?.operations(), good.operations());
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
    assert_eq!(evaluation.publish(()).ok(), target);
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
