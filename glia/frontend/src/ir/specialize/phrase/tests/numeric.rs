use super::*;
use crate::numeric::{ArithmeticError, ArithmeticOp, Integer, IntegerKind, OverflowMode};
use Integer::{I32, U32};

#[test]
fn postfix_inputs_preserve_checked_arithmetic_and_wrapping() {
    for (source, expected) in [
        ("2147483647 + 1", i32::MIN),
        ("-2147483648 - 1", i32::MAX),
        ("-(-2147483648)", i32::MIN),
        ("65536 * 65536", 0),
        ("18 - 6 - 4", 8),
        ("9 - 2 * 3", 3),
    ] {
        let p = submit(&mut Session::default(), 9, source);
        let mut stack = Vec::new();
        for op in p.operations() {
            let instruction = op.kind.numeric().unwrap();
            let base = stack.len() - instruction.arity();
            let NumericResult::Integer(value) = instruction.eval(&stack[base..]).unwrap() else {
                panic!()
            };
            stack.truncate(base);
            stack.push(value);
        }
        assert_eq!(stack, [I32(expected)], "{source}");
        let last = p.operations().last().unwrap();
        assert_eq!(last.result, p.judgment());
        assert_eq!(last.arithmetic.as_ref().unwrap().0, p.effect());
    }
}

#[test]
fn same_operator_evidence_as_checker() {
    let source = "let diff n = n - 3 + 2";
    let parsed = parse_phrase(source).unwrap();
    let mut session = Session::<()>::default();
    let mut allowance = 100000;
    let prepared = session
        .prepare(&parsed, 11, &mut allowance, |checked, work| {
            let p = plan_algebraic(checked, work, Limits::default())?;
            let Phrase::Definition(def) = parsed.root() else {
                panic!()
            };
            let mut steps = checked.arithmetic(def.body).unwrap();
            for op in p.operations().iter().filter(|op| op.arithmetic.is_some()) {
                let step = steps.next().unwrap();
                let (kind, operator) = step.integer_operation(checked.graph, work).unwrap();
                assert_eq!(
                    op.origin,
                    Origin {
                        source: 11,
                        span: step.span
                    }
                );
                assert_eq!(op.result, step.result);
                assert_eq!(op.arithmetic, Some((step.effect, step.operator_span)));
                assert_eq!(
                    op.kind.numeric(),
                    Some(NumericOp::Arithmetic {
                        kind,
                        operator,
                        overflow: OverflowMode::Wrap
                    })
                );
            }
            assert_eq!(steps.len(), 0);
            Ok::<_, Rejection>(p)
        })
        .unwrap();
    let (p, _) = prepared.begin_evaluation();
    assert!(p.operations()[0].kind.numeric().is_none());
    assert_eq!(
        p.operations()[2]
            .kind
            .numeric()
            .unwrap()
            .eval(&[I32(1), I32(3)]),
        Ok(NumericResult::Integer(I32(-2)))
    );
}

#[test]
fn signed_comparisons_keep_control_sites_and_exclude_structural_equality() {
    for (operator, expected) in [
        ("==", false),
        ("!=", true),
        ("<", true),
        ("<=", true),
        (">", false),
        (">=", false),
    ] {
        let source = format!("if -1 {operator} 0 then 1 else 2");
        let p = submit(&mut Session::default(), 1, &source);
        let control = &p.controls()[0];
        let op = &p.operations()[control.operation];
        assert_eq!(&source[control.operator.clone().unwrap()], operator);
        let instruction = op.kind.numeric().unwrap();
        assert_eq!(instruction.arity(), 2);
        assert_eq!(
            instruction.eval(&[I32(-1), I32(0)]),
            Ok(NumericResult::Bool(expected))
        );
        assert_eq!(
            instruction.eval(&[U32(u32::MAX), U32(0)]),
            Err(ArithmeticError::InvalidOperands)
        );
        assert_eq!(
            instruction.eval(&[I32(0), U32(0)]),
            Err(ArithmeticError::InvalidOperands)
        );
    }
    assert!(Kind::Bool(false).numeric().is_none());
    assert!(Kind::Unit.numeric().is_none());
    let parsed = parse_phrase("(1,2) == (1,2)").unwrap();
    let mut session = Session::<()>::default();
    let mut allowance = 100000;
    let prepared = session
        .prepare(&parsed, 1, &mut allowance, |v, w| {
            plan_algebraic(v, w, Limits::default())
        })
        .unwrap();
    let (p, _) = prepared.begin_evaluation();
    let equality = p.operations().last().unwrap().kind;
    assert!(matches!(equality, Kind::Equal { .. }));
    assert!(equality.numeric().is_none());
}

#[test]
fn reject_wrong_kinds_and_arity_before_evaluation() {
    let sub = Kind::Arithmetic(ArithmeticOperator::Infix(Operator::Subtract))
        .numeric()
        .unwrap();
    assert_eq!(
        sub,
        NumericOp::Arithmetic {
            kind: IntegerKind::I32,
            operator: ArithmeticOp::Sub,
            overflow: OverflowMode::Wrap
        }
    );
    for bad in [
        &[][..],
        &[I32(1)],
        &[I32(1), I32(2), I32(3)],
        &[U32(1), U32(2)],
        &[I32(1), U32(2)],
    ] {
        assert_eq!(sub.eval(bad), Err(ArithmeticError::InvalidOperands));
    }
    assert_eq!(
        Kind::I32(1).numeric().unwrap().eval(&[I32(1)]),
        Err(ArithmeticError::InvalidOperands)
    );
    assert_eq!(
        Kind::Arithmetic(ArithmeticOperator::Negate)
            .numeric()
            .unwrap()
            .eval(&[I32(1), I32(1)]),
        Err(ArithmeticError::InvalidOperands)
    );
}
