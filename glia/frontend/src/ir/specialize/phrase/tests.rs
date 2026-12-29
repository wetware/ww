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
}
