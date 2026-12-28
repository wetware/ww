use glia_frontend::analysis::{
    analyze, analyze_registered, analyze_with_ordinary, Failure, OrdinaryDeclaration, OrdinaryKind,
    PinnedDeclaration, PinnedKind, Prelude, RegisteredAnalysis, RegisteredSelection, Retention,
};
use glia_frontend::source::{
    resolve_source, Digest, NonModuleKind, NonModuleSource, RegisteredSource, Snapshot,
    SnapshotIdentity, SourceFile, SourceOrigin, SourceRegistrationLimits, SourceRegistry,
};
use glia_frontend::types::{Origin, Planning};
use glia_frontend::Expression;
use sha2::{Digest as _, Sha256};

fn identity(root: &str) -> SnapshotIdentity {
    SnapshotIdentity {
        root: root.into(),
        descriptor: format!("descriptor-{root}"),
        inventory: format!("inventory-{root}"),
        profile: "synthetic-v1".into(),
    }
}

fn limits() -> SourceRegistrationLimits {
    SourceRegistrationLimits::new(32, 4096, 16384, 256)
}

fn source_file(path: &str, source: &str) -> SourceFile {
    SourceFile::new(
        path,
        Digest::sha256(Sha256::digest(source.as_bytes()).into()),
        source.as_bytes().to_vec(),
    )
}

fn registry_with(
    id: &SnapshotIdentity,
    non_modules: impl IntoIterator<Item = NonModuleSource>,
) -> SourceRegistry {
    let snapshot = Snapshot::new(
        id.clone(),
        "Prelude",
        vec![(
            "Prelude".into(),
            vec![source_file("lib/prelude.glia", "let identity x = x\n")],
        )],
    )
    .unwrap();
    let graph = snapshot.resolve("synthetic-v1", &[]).unwrap();
    SourceRegistry::new(&graph, non_modules, limits()).unwrap()
}

fn non_module_slot(registry: &SourceRegistry, kind: NonModuleKind, key: &str) -> u32 {
    registry
        .iter()
        .find_map(|(id, source)| match source {
            RegisteredSource::NonModule(source) if source.kind() == kind && source.key() == key => {
                Some(id.get())
            }
            _ => None,
        })
        .unwrap()
}

fn snapshot_slot(registry: &SourceRegistry, module: &str, path: &str) -> u32 {
    registry
        .iter()
        .find_map(|(id, source)| match source {
            RegisteredSource::Snapshot(record)
                if record.module() == module && record.path() == path =>
            {
                Some(id.get())
            }
            _ => None,
        })
        .unwrap()
}

const PRELUDE: &str = "operation emit : i32 -> unit !{output}";
const SCHEMES: &str = "Pair::first\nPair::second\nByte::of_i32\nByte::to_i32\nOption::fold\n";
const PINNED_SCHEMES: &str = "List::map\nList::fold\nMap::get\nMap::update\n";

#[test]
fn registered_sources_preserve_exact_spans_and_provenance() {
    let id = identity("root-sources");
    let command_text = "let main () = let _ = perform emit 1 in ()";
    let collection_text = "collection scheme evidence\n";
    let registry = registry_with(
        &id,
        [
            NonModuleSource::new(NonModuleKind::Entry, "main", command_text).unwrap(),
            NonModuleSource::new(NonModuleKind::Prelude, "ops", PRELUDE).unwrap(),
            NonModuleSource::new(NonModuleKind::OrdinaryBootstrap, "ordinary", SCHEMES).unwrap(),
            NonModuleSource::new(NonModuleKind::PinnedScheme, "pinned", PINNED_SCHEMES).unwrap(),
            NonModuleSource::new(
                NonModuleKind::CollectionScheme,
                "collections",
                collection_text,
            )
            .unwrap(),
        ],
    );
    let command = non_module_slot(&registry, NonModuleKind::Entry, "main");
    let prelude = non_module_slot(&registry, NonModuleKind::Prelude, "ops");
    let schemes = non_module_slot(&registry, NonModuleKind::OrdinaryBootstrap, "ordinary");
    let collections = non_module_slot(&registry, NonModuleKind::CollectionScheme, "collections");
    let prelude_file = snapshot_slot(&registry, "Prelude", "lib/prelude.glia");
    let fold = SCHEMES.find("Option::fold").unwrap();
    let ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: schemes,
            span: fold..fold + "Option::fold".len(),
        },
    }];
    let mut work = 1 << 16;
    let analysis = analyze_registered(
        &registry,
        RegisteredAnalysis {
            command,
            prelude: Some(prelude),
            revision: 7,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Ordinary(&ordinary),
        },
        &mut work,
    )
    .unwrap();
    assert_eq!(analysis.revision(), 7);
    assert_eq!(analysis.origin_source(), command);
    assert!(analysis.registry().is_some());

    // Command evidence spans are exact and resolve as non-module Entry evidence.
    let (_, origin, _) = analysis.graph().initializer(analysis.entry()).unwrap();
    assert_eq!(origin.source, command);
    let decl = analysis.file().definitions().next_back().unwrap();
    assert_eq!(origin.span, decl.binder.span);
    assert_eq!(analysis.source_text(origin), Some("main"));
    let SourceOrigin::NonModule(evidence) = analysis.source_origin(origin).unwrap() else {
        panic!("expected non-module command evidence")
    };
    assert_eq!(evidence.kind, NonModuleKind::Entry);
    assert_eq!(evidence.key, "main");
    assert_eq!(evidence.length, command_text.len());
    assert_eq!(
        analysis.registered_source(origin).unwrap().bytes(),
        command_text.as_bytes()
    );
    assert_eq!(analysis.non_module(origin).unwrap().key(), "main");
    assert!(analysis.source_evidence(origin).is_none());
    assert!(analysis.evidence_origin(origin).is_none());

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
    assert_eq!(analysis.prelude().unwrap().revision, prelude);
    let prelude_origin = Origin {
        source: prelude,
        span: prelude_decl.span.clone(),
    };
    assert_eq!(analysis.source_text(&prelude_origin), Some(PRELUDE));
    assert!(matches!(
        analysis.source_origin(&prelude_origin).unwrap(),
        SourceOrigin::NonModule(evidence) if evidence.kind == NonModuleKind::Prelude && evidence.key == "ops"
    ));

    // Ordinary declaration keeps its bootstrap scheme evidence slot and spelling.
    let item = analysis.ordinaries().next().unwrap();
    assert_eq!(item.kind, OrdinaryKind::OptionFold);
    assert_eq!(item.origin.source, schemes);
    assert_eq!(analysis.source_text(item.origin), Some("Option::fold"));
    assert!(matches!(
        analysis.source_origin(item.origin).unwrap(),
        SourceOrigin::NonModule(evidence)
            if evidence.kind == NonModuleKind::OrdinaryBootstrap && evidence.key == "ordinary"
    ));

    // Registered collection scheme evidence is also consumable unchanged.
    let collection_origin = Origin {
        source: collections,
        span: 0..collection_text.len(),
    };
    assert_eq!(
        analysis.source_text(&collection_origin),
        Some(collection_text)
    );
    assert!(matches!(
        analysis.source_origin(&collection_origin).unwrap(),
        SourceOrigin::NonModule(evidence)
            if evidence.kind == NonModuleKind::CollectionScheme && evidence.key == "collections"
    ));

    // Snapshot module evidence retains its exact snapshot identity and path.
    let module_origin = Origin {
        source: prelude_file,
        span: 0.."let identity".len(),
    };
    let SourceOrigin::Snapshot(evidence) = analysis.source_origin(&module_origin).unwrap() else {
        panic!("expected snapshot evidence")
    };
    assert_eq!(evidence.identity, id);
    assert_eq!(evidence.module, "Prelude");
    assert_eq!(evidence.path, "lib/prelude.glia");
    assert_eq!(analysis.source_text(&module_origin), Some("let identity"));
    assert_eq!(analysis.record(&module_origin).unwrap().module(), "Prelude");
    assert_eq!(
        analysis.evidence_origin(&module_origin).unwrap().path,
        "lib/prelude.glia"
    );
    assert!(analysis
        .source_evidence(&module_origin)
        .unwrap()
        .bytes
        .starts_with(b"let identity"));
    assert!(analysis.non_module(&module_origin).is_none());
}

#[test]
fn registered_pinned_and_all_declaration_origins_resolve() {
    let id = identity("root-pinned");
    let registry = registry_with(
        &id,
        [
            NonModuleSource::new(NonModuleKind::Entry, "main", "let main () = ()").unwrap(),
            NonModuleSource::new(NonModuleKind::PinnedScheme, "pinned", PINNED_SCHEMES).unwrap(),
        ],
    );
    let command = non_module_slot(&registry, NonModuleKind::Entry, "main");
    let schemes = non_module_slot(&registry, NonModuleKind::PinnedScheme, "pinned");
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
                source: schemes,
                span: start..start + name.len(),
            },
        }
    });
    let mut work = 1 << 16;
    let analysis = analyze_registered(
        &registry,
        RegisteredAnalysis {
            command,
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
        assert!(matches!(
            analysis.source_origin(item.origin).unwrap(),
            SourceOrigin::NonModule(evidence)
                if evidence.kind == NonModuleKind::PinnedScheme && evidence.key == "pinned"
        ));
    }
}

#[test]
fn registered_validation_rejects_missing_slots_wrong_kinds_and_wrong_spans() {
    let id = identity("root-reject");
    let command_text = "let main () = ()";
    let registry = registry_with(
        &id,
        [
            NonModuleSource::new(NonModuleKind::Entry, "main", command_text).unwrap(),
            NonModuleSource::new(NonModuleKind::Prelude, "ops", PRELUDE).unwrap(),
            NonModuleSource::new(NonModuleKind::OrdinaryBootstrap, "ordinary", SCHEMES).unwrap(),
        ],
    );
    let command = non_module_slot(&registry, NonModuleKind::Entry, "main");
    let prelude = non_module_slot(&registry, NonModuleKind::Prelude, "ops");
    let schemes = non_module_slot(&registry, NonModuleKind::OrdinaryBootstrap, "ordinary");
    let start = SCHEMES.find("Byte::of_i32").unwrap();
    let valid = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: schemes,
            span: start..start + "Byte::of_i32".len(),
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
    let wrong_kind = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: command,
            span: 0..1,
        },
    };
    let reversed = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: schemes,
            span: std::ops::Range { start: 5, end: 4 },
        },
    };
    let out_of_bounds = OrdinaryDeclaration {
        kind: OrdinaryKind::ByteOfI32,
        origin: Origin {
            source: schemes,
            span: 0..999,
        },
    };
    for bad in [
        wrong_name,
        missing_slot,
        wrong_kind,
        reversed,
        out_of_bounds,
    ] {
        let mut work = 1 << 16;
        let result = analyze_registered(
            &registry,
            RegisteredAnalysis {
                command,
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
    for config in [
        RegisteredAnalysis {
            command: 42,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Empty,
        },
        RegisteredAnalysis {
            command: prelude,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Empty,
        },
        RegisteredAnalysis {
            command,
            prelude: Some(command),
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Empty,
        },
        RegisteredAnalysis {
            command,
            prelude: Some(42),
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Empty,
        },
    ] {
        let mut work = 1 << 16;
        assert!(matches!(
            analyze_registered(&registry, config, &mut work),
            Err(Failure::InvalidHandle)
        ));
    }

    let mut work = 1 << 16;
    analyze_registered(
        &registry,
        RegisteredAnalysis {
            command,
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
fn legacy_mixed_opaque_origins_are_preserved_without_a_registry() {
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
                    contracts: &[],
        }),
        &ordinary,
        &mut work,
        Planning::Guarded,
        Retention::Conservative,
    )
    .unwrap();
    assert_eq!(a.revision(), 1);
    assert_eq!(a.origin_source(), 1);
    assert!(a.registry().is_none());
    let (_, origin, _) = a.graph().initializer(a.entry()).unwrap();
    assert_eq!(origin.source, 1);
    assert!(a.registered_source(origin).is_none());
    assert!(a.source_origin(origin).is_none());
    assert!(a.source_evidence(origin).is_none());
    assert!(a.evidence_origin(origin).is_none());
    assert!(a.record(origin).is_none());
    assert!(a.non_module(origin).is_none());
    assert!(a.source_text(origin).is_none());
    let item = a.ordinaries().next().unwrap();
    assert_eq!(item.origin.source, 2);
    assert!(a.source_origin(item.origin).is_none());
    assert!(a.source_evidence(item.origin).is_none());
    assert_eq!(a.prelude().unwrap().revision, 9);
    let mut work = 1 << 16;
    let b = analyze(src, 1, &mut work).unwrap();
    assert!(b.registry().is_none());
}

#[test]
fn registered_parse_failures_report_the_registered_source_slot() {
    let id = identity("root-parse-registered");
    let bad = "let main () = ";
    let registry = registry_with(
        &id,
        [NonModuleSource::new(NonModuleKind::Entry, "main", bad).unwrap()],
    );
    let command = non_module_slot(&registry, NonModuleKind::Entry, "main");
    let mut work = 1 << 16;
    let failure = analyze_registered(
        &registry,
        RegisteredAnalysis {
            command,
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
    assert_eq!(origin.source, command);
    let evidence = resolve_source(&registry, &origin).unwrap();
    assert_eq!(evidence.bytes(), bad.as_bytes());
}
