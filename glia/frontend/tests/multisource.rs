use glia_frontend::analysis::{
    analyze_sources, analyze_with_ordinary, Failure, OrdinaryDeclaration, OrdinaryKind,
    PinnedDeclaration, PinnedKind, Retention, SourceAnalysis, SourceSelection,
};
use glia_frontend::source::{
    resolve_module, resolve_modules, FhsLibrary, Module, ResolveError, SourceError, SourceLimits,
    SourceTable,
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
    let graph = resolve_modules(&mut table, &[command], |name, limit| {
        library.load_within(name, limit)
    })
    .unwrap();
    assert_eq!(graph.root_dependencies(command).unwrap(), ["Leaf"]);
    let modules: Vec<_> = graph.modules().map(|module| module.name()).collect();
    assert_eq!(modules, ["Leaf"]);
    assert_eq!(
        table.text(graph.module("Leaf").unwrap().slot()),
        Some("let value = 1\n")
    );
}

#[test]
fn source_budgets_separate_command_and_modules_and_bound_reads() {
    let mut table = SourceTable::new(SourceLimits::new(1, 4, 4));
    assert_eq!(table.push_command("123456").unwrap(), 0);
    assert_eq!(table.push_auxiliary("abcdef").unwrap(), 1);
    assert_eq!(table.push("1234").unwrap(), 2);
    assert_eq!(
        table.push("1").unwrap_err(),
        SourceError::LimitExceeded {
            field: "entries",
            limit: 1,
            observed: 2,
        }
    );

    let mut command = SourceTable::new(SourceLimits::new(0, 0, 0));
    let limit = glia_frontend::SOURCE_BYTES;
    assert_eq!(command.push_command("x".repeat(limit)).unwrap(), 0);
    assert_eq!(
        command.push_command("x".repeat(limit + 1)).unwrap_err(),
        SourceError::LimitExceeded {
            field: "source bytes",
            limit,
            observed: limit + 1,
        }
    );

    let directory = tempfile::tempdir().unwrap();
    let text = "let value = 1\n";
    std::fs::write(directory.path().join("Leaf.glia"), text).unwrap();
    let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
    assert_eq!(
        library
            .load_within("Leaf", text.len())
            .unwrap()
            .unwrap()
            .text(),
        text
    );
    let error = library.load_within("Leaf", text.len() - 1).unwrap_err();
    assert!(error.contains("exceeds remaining allowance"), "{error}");
    assert!(library
        .load_within("Missing", text.len() - 1)
        .unwrap()
        .is_none());

    let entry_dir = tempfile::tempdir().unwrap();
    std::fs::write(entry_dir.path().join("Leaf.glia"), "let value = 1\n").unwrap();
    std::fs::write(entry_dir.path().join("Other.glia"), "let value = 2\n").unwrap();
    let entry_library = FhsLibrary::new(entry_dir.path().to_str().unwrap()).unwrap();
    let mut entries = SourceTable::new(SourceLimits::new(1, 1000, 1000));
    resolve_module(&mut entries, "Leaf", |name, limit| {
        entry_library.load_within(name, limit)
    })
    .unwrap();
    let error = resolve_module(&mut entries, "Other", |name, limit| {
        entry_library.load_within(name, limit)
    })
    .unwrap_err();
    assert!(matches!(
        error,
        ResolveError::Source(SourceError::LimitExceeded {
            field: "entries",
            limit: 1,
            observed: 2,
        })
    ));

    let module = Module::new("Leaf", "lib/glia/stdlib/Leaf.glia", text).unwrap();
    let entry_bytes = module.text().len() + module.name().len() + module.path().len();
    let mut exact = SourceTable::new(SourceLimits::new(1, entry_bytes, entry_bytes));
    let graph = resolve_module(&mut exact, "Leaf", |name, limit| {
        library.load_within(name, limit)
    })
    .unwrap();
    assert_eq!(graph.modules().len(), 1);

    let mut over = SourceTable::new(SourceLimits::new(1, entry_bytes - 1, entry_bytes));
    let error = resolve_module(&mut over, "Leaf", |name, limit| {
        library.load_within(name, limit)
    })
    .unwrap_err();
    match error {
        ResolveError::Source(SourceError::LimitExceeded {
            field: "source bytes",
            limit,
            observed,
        }) => {
            assert_eq!(limit, entry_bytes - 1);
            assert_eq!(observed, entry_bytes);
        }
        other => panic!("expected bounded module limit, got {other:?}"),
    }
}

#[test]
fn perform_operation_names_do_not_trigger_imports_or_false_cycles() {
    let module = |name: &str, text: &str| Module::new(name, format!("lib/{name}.glia"), text);
    let io = module("IO", "let print x = perform IO::write_string x\n").unwrap();

    let mut table = SourceTable::new(limits());
    let command = table
        .push("let main () = perform IO::write_string \"hi\"")
        .unwrap();
    let mut loaded = Vec::new();
    let graph = resolve_modules(&mut table, &[command], |name, limit| {
        loaded.push((name.to_owned(), limit));
        Ok::<_, ()>(if name == "IO" { Some(io.clone()) } else { None })
    })
    .unwrap();
    assert!(
        loaded.is_empty(),
        "operation name loaded a module: {loaded:?}"
    );
    assert_eq!(graph.modules().len(), 0);

    let wrapper = table.push("let main () = IO::print \"hi\"").unwrap();
    loaded.clear();
    let graph = resolve_modules(&mut table, &[wrapper], |name, limit| {
        loaded.push((name.to_owned(), limit));
        Ok::<_, ()>(if name == "IO" { Some(io.clone()) } else { None })
    })
    .unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].0, "IO");
    assert_eq!(graph.root_dependencies(wrapper).unwrap(), ["IO"]);
    assert!(graph.dependencies("IO").is_empty());

    let leaf = module("Leaf", "let value = 1\n").unwrap();
    let argument = table
        .push("let main () = let _ = perform emit Leaf::value in ()")
        .unwrap();
    loaded.clear();
    let graph = resolve_modules(&mut table, &[argument], |name, limit| {
        loaded.push((name.to_owned(), limit));
        Ok::<_, ()>(if name == "Leaf" {
            Some(leaf.clone())
        } else {
            None
        })
    })
    .unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].0, "Leaf");
    assert_eq!(graph.root_dependencies(argument).unwrap(), ["Leaf"]);
}
