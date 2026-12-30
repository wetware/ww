//! Source observations shared between native tests and ordinary P3 Cells.
use glia_frontend::{
    analysis::{Analysis, ArithmeticOperator, Failure},
    types::{Constructor, JoinSource, RowExpr, Shape},
    DiagnosticKind, Expression, Operator,
};

pub fn rejection(name: &str, src: &str, error: Failure) -> &'static str {
    match error {
        Failure::IntegerRange { site, kind } => {
            assert_eq!(kind, glia_frontend::numeric::IntegerKind::I32);
            let literal = match name {
                "lower-bound" => "-2147483649",
                "upper-bound" => "2147483648",
                _ => panic!("unexpected integer range error in {name}"),
            };
            assert_eq!(&src[site.span], literal);
            "LiteralOutOfRange"
        }
        Failure::Parse { diagnostic, .. } => match diagnostic.kind {
            DiagnosticKind::Syntax => {
                assert_eq!(&src[diagnostic.span], ")");
                "Syntax"
            }
            _ => panic!("unexpected parse failure"),
        },
        Failure::Mismatch {
            site,
            expected,
            actual,
        } => {
            use Constructor::*;
            let bad = &src[site.span];
            match name {
                "function" => {
                    assert_eq!((bad, expected, actual), ("id", Constructor::I32, Function))
                }
                "main-result" => {
                    assert_eq!((bad, expected, actual), ("1 + 1", Unit, Constructor::I32))
                }
                _ => assert_eq!((bad, expected, actual), ("()", Constructor::I32, Unit)),
            }
            "Mismatch"
        }
        Failure::Conflict(c) => {
            let pin = c.pin().unwrap();
            assert!(!pin.multiple);
            assert_eq!(&src[pin.origin.span.clone()], "!pure");
            if name == "callback-pin" {
                assert_eq!(c.label.name(), "output");
                assert_eq!(&src[c.required.span.clone()], "perform IO::write_i32 n");
                let r = pin.replay.as_ref().unwrap();
                assert_eq!(&src[r.usage.span.clone()], "apply");
                assert_eq!(r.binding, r.declaration);
                assert_eq!(r.original, pin.origin);
                assert_eq!(
                    &src[c.primary.span.clone()],
                    "(func n -> let _ = perform IO::write_i32 n in n)"
                );
            } else {
                assert_eq!(c.label.name(), "input");
                assert_eq!(&src[c.required.span.clone()], "perform IO::read_digit ()");
                assert_eq!(c.primary, pin.origin);
            }
            "Conflict"
        }
        Failure::Unresolved(site) => {
            assert_eq!(&src[site.span], "double");
            "Unresolved"
        }
        Failure::NotCallable { site, actual } => {
            assert_eq!(actual, Constructor::I32);
            assert_eq!(&src[site.span], "n");
            "NotCallable"
        }
        _ => panic!("unexpected arithmetic failure"),
    }
}

pub fn success(name: &str, a: &Analysis<'_>, work: &mut u32) {
    let main = a.definitions().last().unwrap().0;
    let Expression::Let(def, _) = main.body.kind() else {
        return;
    };
    let expr = def.body;
    let Some(steps) = a.arithmetic(expr) else {
        if name == "absorbed" {
            assert!(matches!(expr.kind(), Expression::Integer(i32::MIN)));
        }
        return;
    };
    let graph = a.graph();
    let last = steps.get(steps.len() - 1).unwrap();
    assert_eq!(last.result, a.fact(expr).unwrap().judgment);
    assert_eq!(last.span, expr.span());
    assert_eq!(graph.resolve(last.result.ty, work).unwrap().1, Shape::I32);
    let first = steps.get(0).unwrap();
    match name {
        "precedence" | "ordered" => {
            assert_eq!(steps.len(), 2);
            assert_eq!(
                first.operator,
                ArithmeticOperator::Infix(Operator::Subtract)
            );
            let product = a.arithmetic(first.right.unwrap()).unwrap().get(0).unwrap();
            assert_eq!(
                product.operator,
                ArithmeticOperator::Infix(Operator::Multiply)
            );
            if name == "ordered" {
                assert_eq!(a.stage_count(), 4);
                let JoinSource::Join { index, .. } = first.effect.source() else {
                    panic!()
                };
                assert_eq!(graph.joins()[index as usize].right, product.effect);
            }
        }
        "associativity" => assert_eq!(&a.source()[first.span], "10 - 4"),
        "grouped-subtraction" => {
            assert_eq!(steps.len(), 1);
            assert_eq!(&a.source()[first.right.unwrap().span()], "(4 - 2)");
        }
        "repeated" => {
            let [left, right, sum, _] = graph.joins() else {
                panic!()
            };
            assert_ne!(left.result, right.result);
            assert_eq!((sum.left, sum.right), (left.result, right.result));
            assert_eq!(sum.result, last.effect);
        }
        "operands" => {
            let product = a.arithmetic(first.right.unwrap()).unwrap().get(0).unwrap();
            let [input, fail, suspend, mul, add, _] = graph.joins() else {
                panic!()
            };
            assert_eq!((mul.left, mul.right), (fail.result, suspend.result));
            assert_eq!((add.left, add.right), (input.result, product.effect));
            assert_eq!(mul.result, product.effect);
            for (join, label, arg) in [
                (input, "input", None),
                (fail, "fail", Some("WriteError")),
                (suspend, "suspend", None),
            ] {
                let RowExpr::Fixed(mut labels, _) = graph.inspect(join.right.row(), work).unwrap()
                else {
                    panic!()
                };
                let l = labels.next().unwrap();
                assert_eq!((l.name(), l.argument()), (label, arg));
            }
        }
        "inferred-empty" => {
            assert_eq!(first.effect.row(), last.effect.row());
            assert_ne!(first.effect, last.effect);
        }
        "outside-sign" | "application" => assert_eq!(first.operator, ArithmeticOperator::Negate),
        "sum64" | "sum512" | "sum4096" => {
            assert_eq!(steps.len(), name[3..].parse().unwrap());
            assert_eq!(graph.joins().len(), steps.len() + 1);
        }
        _ => (),
    }
}
