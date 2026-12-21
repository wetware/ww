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
    match f {
        Failure::Unsupported(_) => "Unsupported",
        Failure::Mismatch { .. } => "Mismatch",
        Failure::Unresolved(_) => "Unresolved",
        Failure::Conflict(_) => "Conflict",
        Failure::NotCallable(_) => "NotCallable",
        Failure::Parse { .. } => "Parse",
        _ => panic!("unexpected failure {f:?}"),
    }
}
