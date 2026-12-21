//! Shared native and ordinary P3 observations.
use glia_frontend::{
    analysis::{Analysis, Failure},
    types::{Constructor, JoinSource, Shape},
    Expression,
};

pub fn rejection(name: &str, src: &str, error: Failure) -> &'static str {
    match error {
        Failure::Mismatch {
            site,
            expected,
            actual,
        } => {
            assert_eq!(site.source, 1);
            assert_eq!((expected, actual), (Constructor::I32, Constructor::Unit));
            let bad = &src[site.span];
            match name {
                "priority" | "weak" | "prior-failure" => assert_eq!(bad, "()"),
                "mismatch-first" | "mismatch-second" => assert_eq!(bad, "((), ())"),
                "partial-rollback" => assert_eq!(bad, "(1, ())"),
                _ => assert!(src.ends_with(bad) && bad.contains("func () -> ()")),
            }
            "Mismatch"
        }
        Failure::Conflict(c) => {
            let pin = c.pin().unwrap();
            assert_eq!(c.label.name(), "output");
            assert_eq!(&src[c.required.span.clone()], "perform IO::write_i32 n");
            assert_eq!(&src[pin.origin.span.clone()], "!pure");
            assert!(!pin.multiple);
            if matches!(name, "pin" | "capture-pin") {
                assert_eq!(&src[c.primary.span.clone()], "mark");
                let target = if name == "pin" { "both" } else { "outer" };
                assert_eq!(
                    &src[pin.replay.as_ref().unwrap().usage.span.clone()],
                    target
                );
            } else {
                assert_eq!(c.primary, pin.origin);
            }
            "Conflict"
        }
        Failure::InfiniteType(site) => {
            let bad = if name == "occurs-left" {
                "(x, ())"
            } else {
                "((), x)"
            };
            assert_eq!(&src[site.span], bad);
            "InfiniteType"
        }
        e => panic!("{name}: {e:?}"),
    }
}

pub fn success(name: &str, a: &Analysis<'_>, work: &mut u32) {
    // Follow the top-level initializer in main and its right spine without
    // recursive traversal or a temporary traversal stack in the Cell.
    let main = a.definitions().last().unwrap().0;
    let Expression::Let(def, _) = main.body.kind() else {
        return;
    };
    let mut expr = def.body;
    let mut depth = 0;
    while let Some(pair) = a.pair(expr) {
        let JoinSource::Join { index, .. } = pair.effect.source() else {
            panic!()
        };
        let join = &a.graph().joins()[index as usize];
        assert_eq!(join.origin.span, pair.span);
        assert_eq!(
            (join.left, join.right, join.result),
            (pair.left.effect, pair.right.effect, pair.effect)
        );
        assert_eq!(pair.judgment, a.fact(expr).unwrap().judgment);
        for field in [pair.left, pair.right] {
            assert_eq!(field.judgment, a.fact(field.expr).unwrap().judgment);
            assert_eq!(field.effect.row(), field.judgment.evaluation);
        }
        let (root, shape) = a.graph().resolve(pair.judgment.ty, work).unwrap();
        if root == pair.judgment.ty {
            assert_eq!(
                shape,
                Shape::Pair(pair.left.judgment.ty, pair.right.judgment.ty)
            );
        }
        assert!(pair.left.expr.span().end <= pair.right.expr.span().start);
        expr = pair.right.expr;
        depth += 1;
    }
    if let Some(size) = name.strip_prefix("deep") {
        assert_eq!(depth, size.parse::<usize>().unwrap());
    }
}
