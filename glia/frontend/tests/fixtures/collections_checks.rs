use glia_frontend::{
    analysis::{Analysis, Failure, PinnedDeclaration, PinnedKind},
    diagnostic::{Class, Detail, Stage},
    types::{Constructor, Origin},
};

const SCHEMES: &str = include_str!("collections/preludes/collections.schemes.tsv");

pub fn declarations() -> [PinnedDeclaration; 4] {
    [
        (PinnedKind::ListMap, "List::map"),
        (PinnedKind::ListFold, "List::fold"),
        (PinnedKind::MapGet, "Map::get"),
        (PinnedKind::MapUpdate, "Map::update"),
    ]
    .map(|(kind, name)| {
        let start = SCHEMES.find(name).unwrap();
        PinnedDeclaration {
            kind,
            origin: Origin {
                source: 7,
                span: start..start + name.len(),
            },
        }
    })
}

pub fn success(a: &Analysis<'_>, selected: bool) {
    let expected = declarations();
    let expected = if selected { &expected[..] } else { &[] };
    assert_eq!(a.pinneds().len(), expected.len());
    for (index, item) in a.pinneds().enumerate() {
        let declaration = &expected[index];
        assert_eq!(item.kind, declaration.kind);
        assert_eq!(item.origin, &declaration.origin);
        assert_eq!(a.pinned(item.id), Some(item));
        assert!(a.binding(item.id).is_none());
        assert_eq!(
            &SCHEMES[item.origin.span.clone()],
            match item.kind {
                PinnedKind::ListMap => "List::map",
                PinnedKind::ListFold => "List::fold",
                PinnedKind::MapGet => "Map::get",
                PinnedKind::MapUpdate => "Map::update",
            }
        );
    }
}

pub fn rejection(f: &Failure) -> &'static str {
    let view = f.observation();
    let (stage, class, primary, verdict) = match f {
        Failure::Mismatch {
            site,
            expected,
            actual,
        } => {
            assert_eq!(
                view.detail,
                Detail::Mismatch {
                    expected: *expected,
                    actual: *actual,
                }
            );
            (Stage::Check, Class::SourceError, site.clone(), "Mismatch")
        }
        Failure::Conflict(conflict) => {
            let Detail::Conflict(effect) = view.detail else {
                panic!("missing conflict")
            };
            assert_eq!(effect.label, &conflict.label);
            assert_eq!(effect.required, &conflict.required);
            assert_eq!(effect.pin, conflict.pin());
            assert_eq!(effect.steps, conflict.absence);
            assert_eq!(effect.truncated, conflict.truncated);
            assert_eq!(conflict.label.name(), "call");
            assert!(conflict.pin().is_some());
            (
                Stage::Check,
                Class::SourceError,
                conflict.primary.clone(),
                "Conflict",
            )
        }
        Failure::NotCallable { site, actual } => {
            assert_eq!(*actual, Constructor::I32);
            assert_eq!(view.detail, Detail::NotCallable { actual: *actual });
            (
                Stage::Check,
                Class::SourceError,
                site.clone(),
                "NotCallable",
            )
        }
        other => panic!("unexpected failure {other:?}"),
    };
    assert_eq!(view.stage, stage);
    assert_eq!(view.class, class);
    assert_eq!(view.primary, Some(primary));
    verdict
}
