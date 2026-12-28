use glia_frontend::analysis::{
    analyze_sources, analyze_with_ordinary, Failure, OrdinaryDeclaration, OrdinaryKind,
    PinnedDeclaration, PinnedKind, Retention, SourceAnalysis, SourceSelection,
};
use glia_frontend::source::{
    resolve_modules, FhsLibrary, Module, SourceError, SourceLimits, SourceTable,
};
use glia_frontend::types::{Origin, Planning};

fn limits() -> SourceLimits {
    SourceLimits::new(32, 4096, 16384)
}

const PRELUDE: &str = "operation emit : i32 -> unit !{output}";
const SCHEMES: &str = "Option::fold\n";
const PINNED: &str = "List::map\nList::fold\nMap::get\nMap::update\n";

#[test]
fn source_analysis_preserves_spans_and_module_provenance() {
    let mut sources = SourceTable::new(limits());
    let command_text = "let main () = let _ = perform emit 1 in ()";
    let command = sources.push(command_text).unwrap();
    let prelude = sources.push(PRELUDE).unwrap();
    let schemes = sources.push(SCHEMES).unwrap();
    let module = Module::new("Prelude", "lib/prelude.glia", "let identity x = x\n").unwrap();
    let module_slot = sources.push_module(&module).unwrap();
    let fold = SCHEMES.find("Option::fold").unwrap();
    let ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: schemes,
            span: fold..fold + "Option::fold".len(),
        },
    }];
    let mut work = 1 << 16;
    let analysis = analyze_sources(
        &sources,
        SourceAnalysis {
            command,
            prelude: Some(prelude),
            revision: 7,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Ordinary(&ordinary),
        },
        &mut work,
    )
    .unwrap();
    assert_eq!(analysis.revision(), 7);
    assert_eq!(analysis.origin_source(), command);
    assert!(analysis.sources().is_some());
    assert_eq!(
        analysis.source_text(&Origin {
            source: command,
            span: 4..8
        }),
        Some("main")
    );
    assert_eq!(
        analysis.source_text(&Origin {
            source: schemes,
            span: fold..fold + 12
        }),
        Some("Option::fold")
    );
    let module_text = "let identity";
    let module_origin = Origin {
        source: module_slot,
        span: 0..module_text.len(),
    };
    assert_eq!(analysis.source_text(&module_origin), Some(module_text));
    let entry = analysis.source_ref(&module_origin).unwrap();
    assert_eq!(entry.module, Some("Prelude"));
    assert_eq!(entry.path, Some("lib/prelude.glia"));
    // Invalid spans and absent slots do not resolve.
    assert!(analysis
        .source_text(&Origin {
            source: command,
            span: 0..command_text.len() + 1
        })
        .is_none());
    assert!(analysis
        .source_text(&Origin {
            source: 99,
            span: 0..0
        })
        .is_none());
    // Prelude operation declarations resolve in the prelude source slot.
    let prelude_decl = analysis.operations().next().unwrap().1;
    let prelude_origin = Origin {
        source: prelude,
        span: prelude_decl.name.member.span.clone(),
    };
    assert_eq!(analysis.source_text(&prelude_origin), Some("emit"));
    // Ordinary declarations keep their caller-supplied origin.
    let item = analysis.ordinaries().next().unwrap();
    assert_eq!(item.kind, OrdinaryKind::OptionFold);
    assert_eq!(item.origin.source, schemes);
    assert_eq!(analysis.source_text(item.origin), Some("Option::fold"));
}

#[test]
fn pinned_declarations_resolve_through_source_table() {
    let mut sources = SourceTable::new(limits());
    let command = sources.push("let main () = ()").unwrap();
    let schemes = sources.push(PINNED).unwrap();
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
        let start = PINNED.find(name).unwrap();
        PinnedDeclaration {
            kind,
            origin: Origin {
                source: schemes,
                span: start..start + name.len(),
            },
        }
    });
    let mut work = 1 << 16;
    let analysis = analyze_sources(
        &sources,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Pinned(&declarations),
        },
        &mut work,
    )
    .unwrap();
    let origins: Vec<_> = analysis
        .pinneds()
        .map(|item| (item.kind, item.origin.clone()))
        .collect();
    assert_eq!(origins.len(), 4);
    for (item, expected) in analysis.pinneds().zip(&declarations) {
        assert_eq!(item.kind, expected.kind);
        assert_eq!(item.origin, &expected.origin);
        assert_eq!(
            analysis.source_text(item.origin),
            PINNED.get(expected.origin.span.clone())
        );
    }
}

#[test]
fn source_validation_rejects_missing_slots_invalid_spans_and_wrong_spelling() {
    let mut sources = SourceTable::new(limits());
    let command = sources.push("let main () = ()").unwrap();
    let schemes = sources.push("Option::wrong\n").unwrap();
    let wrong = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: schemes,
            span: 0.."Option::wrong".len(),
        },
    }];
    let mut work = 1 << 16;
    let rejected = analyze_sources(
        &sources,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Ordinary(&wrong),
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert_eq!(rejected, Failure::InvalidHandle);

    let bad_span = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: schemes,
            span: 0.."Option::wrong".len() + 1,
        },
    }];
    let mut work = 1 << 16;
    assert_eq!(
        analyze_sources(
            &sources,
            SourceAnalysis {
                command,
                prelude: None,
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                selection: SourceSelection::Ordinary(&bad_span),
            },
            &mut work,
        )
        .err(),
        Some(Failure::InvalidHandle)
    );

    let mut work = 1 << 16;
    assert_eq!(
        analyze_sources(
            &sources,
            SourceAnalysis {
                command: 99,
                prelude: None,
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                selection: SourceSelection::Empty,
            },
            &mut work,
        )
        .err(),
        Some(Failure::InvalidHandle)
    );

    let mut work = 1 << 16;
    assert_eq!(
        analyze_sources(
            &sources,
            SourceAnalysis {
                command,
                prelude: Some(99),
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                selection: SourceSelection::Empty,
            },
            &mut work,
        )
        .err(),
        Some(Failure::InvalidHandle)
    );
}

#[test]
fn source_parse_failures_report_source_slot() {
    let mut sources = SourceTable::new(limits());
    let command = sources.push("let main () = ").unwrap();
    let mut work = 1 << 16;
    let failure = analyze_sources(
        &sources,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 9,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &mut work,
    )
    .err()
    .unwrap();
    let Failure::Parse {
        revision,
        diagnostic,
    } = failure
    else {
        panic!("expected parse failure, got {failure:?}");
    };
    assert_eq!(revision, command);
    assert_eq!(diagnostic.span, 14..14);
}

#[test]
fn legacy_mixed_opaque_origins_are_preserved_without_sources() {
    let sources = "let main () = ()";
    let schemes = "Option::fold\n";
    let fold = schemes.find("Option::fold").unwrap();
    let declaration = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: 7,
            span: fold..fold + 12,
        },
    }];
    let mut work = 1 << 16;
    let analysis = analyze_with_ordinary(
        sources,
        3,
        None,
        &declaration,
        &mut work,
        Planning::Guarded,
        Retention::Conservative,
    )
    .unwrap();
    assert_eq!(analysis.origin_source(), 3);
    assert!(analysis.sources().is_none());
    let item = analysis.ordinaries().next().unwrap();
    assert_eq!(item.origin.source, 7);
    assert!(analysis.source_text(item.origin).is_none());
    assert!(analysis
        .source_text(&Origin {
            source: 3,
            span: 0..3
        })
        .is_none());
}

#[test]
fn source_table_bounds_and_module_identity_validation_are_explicit() {
    let mut sources = SourceTable::new(SourceLimits::new(2, 8, 12));
    assert_eq!(
        sources.push("123456789").unwrap_err(),
        SourceError::LimitExceeded {
            field: "source bytes",
            limit: 8,
            observed: 9
        }
    );
    assert_eq!(sources.push("12345678").unwrap(), 0);
    assert_eq!(
        sources.push("12345").unwrap_err(),
        SourceError::LimitExceeded {
            field: "total source bytes",
            limit: 12,
            observed: 13
        }
    );
    assert_eq!(sources.push("1234").unwrap(), 1);
    assert_eq!(
        sources.push("x").unwrap_err(),
        SourceError::LimitExceeded {
            field: "entries",
            limit: 2,
            observed: 3
        }
    );
    assert!(sources.get(2).is_none());
    assert!(sources
        .resolve(&Origin {
            source: 0,
            span: 0..9
        })
        .is_none());
    assert!(sources
        .resolve(&Origin {
            source: 1,
            span: 3..5
        })
        .is_none());

    for name in [
        "", "1Bad", "_Bad", "let", "Bad-Name", "Bad/Name", "Bad Name", "é",
    ] {
        assert!(Module::new(name, "lib/ok.glia", "let x = 1\n").is_err());
    }
    for path in [
        "",
        "/absolute.glia",
        "../escape.glia",
        "lib/../x.glia",
        "lib//x.glia",
        "lib\\x.glia",
        "lib/x.glia\0",
    ] {
        assert!(Module::new("Ok", path, "let x = 1\n").is_err());
    }
    let module = Module::new("Option", "lib/Option.glia", "let fold x = x\n").unwrap();
    assert_eq!(module.name(), "Option");
    assert_eq!(module.path(), "lib/Option.glia");
    assert_eq!(module.text(), "let fold x = x\n");
}

#[test]
fn fhs_library_loads_validated_modules_lazily_from_directory() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("Leaf.glia"), "let value = 1\n").unwrap();
    for root in [
        "",
        "/",
        "relative",
        "/ipfs/../x",
        "/a/./b",
        "/a//b",
        "/a\\b",
    ] {
        assert!(FhsLibrary::new(root).is_err(), "{root:?}");
    }
    let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
    let leaf = library.load("Leaf").unwrap().unwrap();
    assert_eq!(leaf.name(), "Leaf");
    assert_eq!(leaf.path(), "lib/glia/stdlib/Leaf.glia");
    assert_eq!(leaf.text(), "let value = 1\n");
    assert!(library.load("Missing").unwrap().is_none());
    for name in ["../Leaf", "Leaf/Other", "Leaf.glia", ""] {
        assert!(library.load(name).is_err());
    }

    let mut table = SourceTable::new(limits());
    let command = table.push("let main () = Leaf::value\n").unwrap();
    let graph = resolve_modules(&mut table, &[command], |name| library.load(name)).unwrap();
    assert_eq!(graph.root_dependencies(command), ["Leaf"]);
    let modules: Vec<_> = graph.modules().map(|module| module.name()).collect();
    assert_eq!(modules, ["Leaf"]);
    assert_eq!(
        table.text(graph.module("Leaf").unwrap().slot()),
        Some("let value = 1\n")
    );
}
