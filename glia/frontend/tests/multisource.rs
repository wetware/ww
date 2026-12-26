use glia_frontend::analysis::{
    analyze, analyze_registered, analyze_with_ordinary, Failure, OrdinaryDeclaration, OrdinaryKind,
    PinnedDeclaration, PinnedKind, Prelude, RegisteredAnalysis, RegisteredSelection, Retention,
};
use glia_frontend::source::{evidence_record, SnapshotIdentity, SourceTable, SourceTableLimits};
use glia_frontend::types::{Origin, Planning};
use glia_frontend::Expression;

fn identity(root: &str) -> SnapshotIdentity {
    SnapshotIdentity {
        root: root.into(),
        descriptor: format!("descriptor-{root}"),
        inventory: format!("inventory-{root}"),
        profile: "synthetic-v1".into(),
    }
}

fn limits() -> SourceTableLimits {
    SourceTableLimits::new(16, 4096, 16384)
}

const PRELUDE: &str = "operation emit : i32 -> unit !{output}";
const SCHEMES: &str = "Pair::first\nPair::second\nByte::of_i32\nByte::to_i32\nOption::fold\n";
const PINNED_SCHEMES: &str = "List::map\nList::fold\nMap::get\nMap::update\n";

#[test]
fn registered_sources_preserve_exact_spans_and_provenance() {
    let id = identity("root-sources");
    let command = "let main () = let _ = perform emit 1 in ()";
    let command = evidence_record(&id, "Command", "command.glia", command).unwrap();
    let prelude = evidence_record(&id, "Prelude", "prelude.glia", PRELUDE).unwrap();
    let schemes = evidence_record(&id, "Scheme", "schemes.glia", SCHEMES).unwrap();
    let pinned = evidence_record(&id, "Pinned", "pinned.glia", PINNED_SCHEMES).unwrap();
    let table = SourceTable::new(
        [(1, command), (2, prelude), (3, schemes), (4, pinned)],
        limits(),
    )
    .unwrap();

    let ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: 3,
            span: SCHEMES.find("Option::fold").unwrap()
                ..SCHEMES.find("Option::fold").unwrap() + "Option::fold".len(),
        },
    }];
    let mut work = 1 << 16;
    let analysis = analyze_registered(
        &table,
        RegisteredAnalysis {
            command: 1,
            prelude: Some(2),
            revision: 7,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Ordinary(&ordinary),
        },
        &mut work,
    )
    .unwrap();
    assert_eq!(analysis.revision(), 7);
    assert_eq!(analysis.origin_source(), 1);
    assert!(analysis.table().is_some());

    // Command evidence spans are exact and distinct from the prelude slot.
    let (entry, origin, _) = analysis.graph().initializer(analysis.entry()).unwrap();
    assert_eq!(origin.source, 1);
    let decl = analysis.file().definitions().next_back().unwrap();
    assert_eq!(origin.span, decl.binder.span);
    assert_eq!(analysis.source_text(origin), Some("main"));
    let ev = analysis.source_evidence(origin).unwrap();
    assert_eq!(ev.identity, &id);
    assert_eq!(ev.module, "Command");
    assert_eq!(ev.path, "command.glia");
    assert_eq!(analysis.evidence_origin(origin).unwrap().module, "Command");
    assert_eq!(
        analysis.record(origin).unwrap().encode_canonical().unwrap(),
        analysis
            .table()
            .unwrap()
            .record(analysis.table().unwrap().id(1).unwrap())
            .unwrap()
            .encode_canonical()
            .unwrap()
    );

    // Prelude operation spans retain the prelude slot and evidence.
    let main = analysis.file().definitions().next_back().unwrap();
    let Expression::Let(local, _) = main.body.kind() else {
        panic!("expected let")
    };
    let performed = analysis.performed(local.body).unwrap();
    assert_eq!(
        performed.declaration,
        analysis.operations().next().unwrap().0
    );
    let prelude_decl = analysis.operations().next().unwrap().1;
    assert_eq!(analysis.prelude().unwrap().revision, 2);
    let prelude_origin = Origin {
        source: 2,
        span: prelude_decl.span.clone(),
    };
    assert_eq!(analysis.source_text(&prelude_origin), Some(PRELUDE));
    assert_eq!(
        analysis.evidence_origin(&prelude_origin).unwrap().module,
        "Prelude"
    );
    let _ = entry;

    // Ordinary declaration keeps its scheme evidence slot and spelling.
    let item = analysis.ordinaries().next().unwrap();
    assert_eq!(item.kind, OrdinaryKind::OptionFold);
    assert_eq!(item.origin.source, 3);
    assert_eq!(analysis.record(item.origin).unwrap().module(), "Scheme");
    assert_eq!(analysis.source_text(item.origin), Some("Option::fold"));
}

#[test]
fn registered_pinned_and_all_declaration_origins_resolve() {
    let id = identity("root-pinned");
    let command = evidence_record(&id, "Command", "command.glia", "let main () = ()").unwrap();
    let schemes = evidence_record(&id, "Scheme", "schemes.glia", PINNED_SCHEMES).unwrap();
    let table = SourceTable::new([(1, command), (7, schemes)], limits()).unwrap();
    let declarations = [
        PinnedKind::ListMap,
        PinnedKind::ListFold,
        PinnedKind::MapGet,
        PinnedKind::MapUpdate,
    ]
    .map(|kind| {
        let name = match kind {
            PinnedKind::ListMap => "List::map",
            PinnedKind::ListFold => "List::fold",
            PinnedKind::MapGet => "Map::get",
            PinnedKind::MapUpdate => "Map::update",
        };
        let start = PINNED_SCHEMES.find(name).unwrap();
        PinnedDeclaration {
            kind,
            origin: Origin {
                source: 7,
                span: start..start + name.len(),
            },
        }
    });
    let mut work = 1 << 16;
    let analysis = analyze_registered(
        &table,
        RegisteredAnalysis {
            command: 1,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Pinned(&declarations),
        },
        &mut work,
    )
    .unwrap();
    assert_eq!(analysis.pinneds().len(), 4);
    for (item, decl) in analysis.pinneds().zip(&declarations) {
        assert_eq!(item.kind, decl.kind);
        assert_eq!(item.origin, &decl.origin);
        assert_eq!(
            analysis.evidence_origin(item.origin).unwrap().module,
            "Scheme"
        );
    }
}

#[test]
fn registered_validation_rejects_missing_slots_and_wrong_scheme_spans() {
    let id = identity("root-reject");
    let command = evidence_record(&id, "Command", "command.glia", "let main () = ()").unwrap();
    let schemes = evidence_record(&id, "Scheme", "schemes.glia", SCHEMES).unwrap();
    let table = SourceTable::new([(1, command), (3, schemes)], limits()).unwrap();
    let valid = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: 3,
            span: SCHEMES.find("Byte::of_i32").unwrap()
                ..SCHEMES.find("Byte::of_i32").unwrap() + "Byte::of_i32".len(),
        },
    };
    let wrong_name = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteToI32,
        origin: valid.origin.clone(),
    };
    let missing_slot = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: 99,
            span: valid.origin.span.clone(),
        },
    };
    let reversed = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: 3,
            span: std::ops::Range { start: 5, end: 4 },
        },
    };
    let out_of_bounds = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: 3,
            span: 0..999,
        },
    };
    for bad in [wrong_name, missing_slot, reversed, out_of_bounds] {
        let mut work = 1 << 16;
        let result = analyze_registered(
            &table,
            RegisteredAnalysis {
                command: 1,
                prelude: None,
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                selection: RegisteredSelection::Ordinary(&[bad]),
            },
            &mut work,
        );
        assert!(matches!(result, Err(Failure::InvalidHandle)));
    }
    let mut work = 1 << 16;
    let missing_command = analyze_registered(
        &table,
        RegisteredAnalysis {
            command: 42,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Empty,
        },
        &mut work,
    );
    assert!(matches!(missing_command, Err(Failure::InvalidHandle)));

    // valid still succeeds
    let mut work = 1 << 16;
    analyze_registered(
        &table,
        RegisteredAnalysis {
            command: 1,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Ordinary(&[valid]),
        },
        &mut work,
    )
    .unwrap();
}

#[test]
fn legacy_mixed_opaque_origins_are_preserved_without_a_table() {
    let src = "let main () = ()";
    let ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: 2,
            span: 25..37,
        },
    }];
    let mut work = 1 << 16;
    let a = analyze_with_ordinary(
        src,
        1,
        Some(Prelude {
            source: PRELUDE,
            revision: 9,
        }),
        &ordinary,
        &mut work,
        Planning::Guarded,
        Retention::Conservative,
    )
    .unwrap();
    assert_eq!(a.revision(), 1);
    assert_eq!(a.origin_source(), 1);
    assert!(a.table().is_none());
    let (_, origin, _) = a.graph().initializer(a.entry()).unwrap();
    assert_eq!(origin.source, 1);
    assert!(a.source_evidence(origin).is_none());
    assert!(a.evidence_origin(origin).is_none());
    assert!(a.record(origin).is_none());
    assert!(a.source_text(origin).is_none());
    let item = a.ordinaries().next().unwrap();
    assert_eq!(item.origin.source, 2);
    assert!(a.source_evidence(item.origin).is_none());
    assert!(a.evidence_origin(item.origin).is_none());
    assert_eq!(a.prelude().unwrap().revision, 9);
    // Legacy analyze remains opaque and unchanged.
    let mut work = 1 << 16;
    let b = analyze(src, 1, &mut work).unwrap();
    assert!(b.table().is_none());
}

#[test]
fn registered_parse_failures_report_the_registered_source_slot() {
    let id = identity("root-parse-registered");
    let bad = "let main () = ";
    let command = evidence_record(&id, "Command", "command.glia", bad).unwrap();
    let table = SourceTable::new([(5, command)], limits()).unwrap();
    let mut work = 1 << 16;
    let failure = analyze_registered(
        &table,
        RegisteredAnalysis {
            command: 5,
            prelude: None,
            revision: 9,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Empty,
        },
        &mut work,
    )
    .err()
    .unwrap();
    let observation = failure.observation();
    assert_eq!(observation.stage, glia_frontend::diagnostic::Stage::Parse);
    let origin = observation.primary.unwrap();
    assert_eq!(origin.source, 5);
    let evidence = glia_frontend::source::resolve_origin(&table, &origin).unwrap();
    assert_eq!(evidence.module, "Command");
    assert_eq!(evidence.bytes, bad.as_bytes());
}
