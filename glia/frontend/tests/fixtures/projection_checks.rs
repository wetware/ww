use glia_frontend::{
    analysis::{Analysis, Failure, ProjectionDeclaration, ProjectionField},
    types::Origin,
};
pub fn inventory() -> [ProjectionDeclaration; 2] {
    [ProjectionField::First, ProjectionField::Second].map(|field| ProjectionDeclaration {
        field,
        origin: Origin {
            source: 2,
            span: match field {
                ProjectionField::First => 0..11,
                ProjectionField::Second => 12..24,
            },
        },
    })
}
pub fn select<'a>(
    name: &str,
    items: &'a [ProjectionDeclaration; 2],
) -> &'a [ProjectionDeclaration] {
    match name {
        "empty" | "unselected" => &[],
        "unused-first" => &items[..1],
        "unused-second" => &items[1..],
        _ => items,
    }
}
pub fn success(name: &str, a: &Analysis<'_>, work: &mut u32) {
    use glia_frontend::types::{JoinSource, RowExpr};
    let items = inventory();
    let selected = select(name, &items);
    assert_eq!(a.projections().len(), selected.len());
    for (p, d) in a.projections().zip(selected) {
        assert_eq!((p.field, p.origin), (d.field, &d.origin));
        assert_eq!(a.graph().initializer(p.id).unwrap().1, p.origin);
        assert!(a.binding(p.id).is_none());
    }
    let g = a.graph();
    for b in a.bindings() {
        assert_eq!(a.binding(b.id).unwrap().span, b.span);
        assert!(a.projection(b.id).is_none());
    }
    let mut calls = 0;
    for join in g.joins() {
        let JoinSource::Call(id) = join.right.source() else {
            continue;
        };
        let declaration = g.correspondence(id, work).unwrap().declaration();
        if let Some(projection) = a.projection(declaration) {
            calls += 1;
            let RowExpr::Fixed(labels, _) = g.inspect(join.right.row(), work).unwrap() else {
                panic!()
            };
            assert_eq!(labels.count(), 0);
            let usage = g.instance(id).unwrap();
            assert!(join.origin.span.contains(&usage.origin.span.start));
            if name == "alias" {
                assert_eq!(projection.field, ProjectionField::Second);
                assert_ne!(usage.binding, declaration);
            }
        }
    }
    assert_eq!(
        calls,
        match name {
            "higher" | "empty" | "unused-first" | "unused-second" | "unused-both" => 0,
            "nested" | "nested-mixed" | "polymorphic" | "alias" | "stored-distinct"
            | "stored-generalized" | "factory" | "bimap" | "project-capture" => 2,
            "m1-map" | "m1-map-output" => 4,
            _ => 1,
        },
        "{name}"
    );
}
pub fn rejection(name: &str, src: &str, e: Failure) -> &'static str {
    use glia_frontend::types::{Constructor, Constructor::*};
    match e {
        Failure::Conflict(c) => {
            assert_eq!(c.label.name(), "output");
            assert_eq!((c.primary.source, c.required.source), (1, 1));
            let writer = &src[c.required.span.clone()];
            if name == "m1-reject-transitive-output" {
                assert_eq!(writer, "perform IO::write_i32 x");
                assert_eq!(c.required.span, 153..176);
                assert_eq!(c.primary.span, 196..201);
            } else {
                assert_eq!(writer, "perform IO::write_i32 n");
            }
            if name == "prior" {
                assert!(c.pin().is_none());
                assert_eq!(&src[c.primary.span], "(mark, mark)");
            } else {
                let pin = c.pin().unwrap();
                assert_eq!(&src[pin.origin.span.clone()], "!pure");
                assert!(!pin.multiple);
                if name == "competing" {
                    assert_eq!(&src[c.primary.span.clone()], "other");
                    assert_eq!(c.required.span.start, src.rfind(writer).unwrap());
                    assert_eq!(&src[pin.replay.as_ref().unwrap().usage.span.clone()], "two");
                } else {
                    assert_eq!(c.primary, pin.origin);
                }
            }
            "Conflict"
        }
        Failure::Mismatch {
            expected,
            actual,
            site,
        } => {
            let target = match name {
                "bad" => (Pair, Constructor::I32, "1"),
                "capture" => (Unit, Constructor::I32, "(Pair::second (both ()))"),
                "select-wrong" => (Constructor::I32, Unit, "Pair::second (1, ())"),
                "map-mixed" => (Constructor::I32, Unit, "(1, ())"),
                "computed-weak" | "shared-weak" | "projected-weak" => {
                    (Constructor::I32, Unit, "()")
                }
                _ => panic!(),
            };
            assert_eq!((expected, actual, &src[site.span]), target);
            "Mismatch"
        }
        Failure::Unresolved(o) => {
            assert_eq!(&src[o.span], "Pair::first");
            "Unresolved"
        }
        Failure::Unsupported(o) => {
            assert_eq!(
                &src[o.span],
                if name == "other" {
                    "Pair::third"
                } else {
                    "Pair::first"
                }
            );
            "Unsupported"
        }
        e => panic!("{e:?}"),
    }
}
