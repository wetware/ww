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

#[test]
fn recursive_group_is_rejected_as_one_submission() {
    use crate::analysis::session::Rejected;
    let mut session = Session::<()>::default();
    let text = "let rec f x = g x and g x = x + 1";
    let parsed = parse_phrase(text).unwrap();
    let Phrase::Group(group) = parsed.root() else {
        panic!()
    };
    assert!(matches!(
        session.prepare(&parsed, 1, &mut 100000, |v,w| plan(v,w,Limits::default())),
        Err(Rejected::Admission(Failure::Unsupported(Origin { source:1, span }))) if span == group.span()
    ));
    for (revision, name) in [(2, "f"), (3, "g")] {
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
}
