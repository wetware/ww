use glia_frontend::{
    analysis::{Analysis, Failure, OrdinaryDeclaration, OrdinaryKind, ProjectionField},
    types::Origin,
};

// A fixed stack array keeps the measurement envelope independent of selection.
pub fn inventory(profile: &str) -> ([OrdinaryDeclaration; 5], usize) {
    use OrdinaryKind::*;
    let [first, second, of, to, fold] = [
        (Projection(ProjectionField::First), 0..11),
        (Projection(ProjectionField::Second), 12..24),
        (ByteOfI32, 25..37),
        (ByteToI32, 38..50),
        (OptionFold, 51..63),
    ]
    .map(|(kind, span)| OrdinaryDeclaration {
        kind,
        origin: Origin { source: 2, span },
    });
    match profile {
        "-" => ([first, second, of, to, fold], 0),
        "First+Second" => ([first, second, of, to, fold], 2),
        "Of" => ([of, to, fold, first, second], 1),
        "To" => ([to, of, fold, first, second], 1),
        "Fold" => ([fold, of, to, first, second], 1),
        "Of+To" => ([of, to, fold, first, second], 2),
        "Of+Fold" => ([of, fold, to, first, second], 2),
        "To+First" => ([to, first, of, second, fold], 2),
        "Of+To+Fold" => ([of, to, fold, first, second], 3),
        "All" => ([to, second, fold, first, of], 5),
        _ => panic!("unknown profile"),
    }
}

pub fn success(a: &Analysis<'_>, profile: &str) {
    let (items, n) = inventory(profile);
    assert_eq!(a.ordinaries().len(), n);
    for (item, d) in a.ordinaries().zip(items) {
        assert_eq!((item.kind, item.origin), (d.kind, &d.origin));
        assert_eq!(a.ordinary(item.id), Some(item));
        assert_eq!(a.graph().initializer(item.id).unwrap().1, item.origin);
        assert!(a.binding(item.id).is_none());
    }
    for b in a.bindings() {
        assert_eq!(a.binding(b.id).unwrap().id, b.id);
        assert!(a.ordinary(b.id).is_none());
    }
}

pub fn rejection(f: &Failure) -> &'static str {
    use glia_frontend::diagnostic::{Class, Detail, Stage};
    // Keep the independent failure verdict. Check its borrowed view in
    // both the native fixtures and the ordinary P3 guest.
    let view = f.observation();
    let (stage, class, primary, verdict) = match f {
        Failure::Unsupported(o) => (Stage::Check, Class::Unsupported, o.clone(), "Unsupported"),
        Failure::Mismatch {
            site,
            expected,
            actual,
        } => {
            assert_eq!(
                view.detail,
                Detail::Mismatch {
                    expected: *expected,
                    actual: *actual
                }
            );
            (Stage::Check, Class::SourceError, site.clone(), "Mismatch")
        }
        Failure::Unresolved(o) => (Stage::Check, Class::SourceError, o.clone(), "Unresolved"),
        Failure::Conflict(c) => {
            let Detail::Conflict(effect) = view.detail else {
                panic!("missing conflict")
            };
            assert_eq!(effect.label, &c.label);
            assert_eq!(effect.required, &c.required);
            assert_eq!(effect.pin, c.pin());
            assert_eq!(effect.steps, c.absence);
            assert_eq!(effect.truncated, c.truncated);
            (
                Stage::Check,
                Class::SourceError,
                c.primary.clone(),
                "Conflict",
            )
        }
        Failure::NotCallable { site, actual } => {
            assert_eq!(*actual, glia_frontend::types::Constructor::I32);
            assert_eq!(view.detail, Detail::NotCallable { actual: *actual });
            (
                Stage::Check,
                Class::SourceError,
                site.clone(),
                "NotCallable",
            )
        }
        Failure::IntegerRange { site, kind } => {
            assert_eq!(*kind, glia_frontend::numeric::IntegerKind::I32);
            assert_eq!(site.span, 35..45);
            assert_eq!(view.detail, Detail::IntegerRange(*kind));
            (
                Stage::Check,
                Class::SourceError,
                site.clone(),
                "IntegerRange",
            )
        }
        Failure::Parse {
            revision,
            diagnostic,
        } => {
            assert_eq!(view.detail, Detail::Parse(diagnostic));
            let origin = Origin {
                source: *revision,
                span: diagnostic.span.clone(),
            };
            (Stage::Parse, Class::SourceError, origin, "Parse")
        }
        _ => panic!("unexpected failure {f:?}"),
    };
    assert_eq!(view.stage, stage);
    assert_eq!(view.class, class);
    assert_eq!(view.primary, Some(primary));
    verdict
}
