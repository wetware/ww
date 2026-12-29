use glia_frontend::analysis::{
    analyze_module, analyze_sources_with_graph, analyze_sources_with_modules, analyze_with_modules,
    ExportKind, Failure, ModuleAnalysisConfig, ModuleInterface, ModuleSelection,
    OrdinaryDeclaration, OrdinaryKind, Retention, SourceAnalysis, SourceSelection,
};
use glia_frontend::source::{
    resolve_module, resolve_modules, Module, ModuleIdentity, ParseOrigin, ResolveError,
    SourceLimits, SourceTable,
};
use glia_frontend::types::{Origin, Planning};

fn limits() -> SourceLimits {
    SourceLimits::new(64, 4096, 32768)
}

fn module(name: &str, path: &str, text: &str) -> Module {
    Module::new(name, path, text).unwrap()
}

fn config(selection: SourceSelection<'_>) -> ModuleAnalysisConfig<'_> {
    ModuleAnalysisConfig {
        revision: 1,
        planning: Planning::Guarded,
        retention: Retention::Conservative,
        prelude: None,
        selection,
    }
}

fn load<'a>(
    modules: &'a [(&'a str, &'a str, &'a str)],
) -> impl FnMut(&str, usize) -> Result<Option<Module>, ()> + 'a {
    move |name, _| {
        Ok(modules
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
            .map(|(name, path, text)| module(name, path, text)))
    }
}

const CONSUMER_LIBRARY: &[(&str, &str, &str)] = &[
    (
        "Consumer",
        "lib/consumer.glia",
        "let main () = Leaf::value\n",
    ),
    (
        "Leaf",
        "lib/leaf.glia",
        "pub let value = Prelude::identity 1\n",
    ),
    ("Prelude", "lib/prelude.glia", "pub let identity x = x\n"),
    ("Unused", "lib/unused.glia", "let unused = 1\n"),
];

#[test]
fn resolves_only_transitive_modules_in_dependency_order() {
    let mut table = SourceTable::new(limits());
    let command = table.push("let main () = Leaf::value\n").unwrap();
    let mut loaded = Vec::new();
    let graph = {
        let mut loader = load(CONSUMER_LIBRARY);
        resolve_modules(&mut table, &[command], |name, limit| {
            loaded.push(name.to_owned());
            loader(name, limit)
        })
        .unwrap()
    };
    assert_eq!(loaded, ["Leaf", "Prelude"]);
    let names: Vec<_> = graph.modules().map(ModuleIdentity::name).collect();
    assert_eq!(names, ["Prelude", "Leaf"]);
    assert!(graph.module("Unused").is_none());
    assert_eq!(graph.root_dependencies(command).unwrap(), ["Leaf"]);
    assert_eq!(graph.dependencies("Leaf"), ["Prelude"]);
    assert_eq!(graph.dependencies("Prelude").len(), 0);
    assert_eq!(graph.module("Leaf").unwrap().path(), "lib/leaf.glia");

    let mut module_table = SourceTable::new(limits());
    let mut loaded = Vec::new();
    let module_graph = {
        let mut loader = load(CONSUMER_LIBRARY);
        resolve_module(&mut module_table, "Consumer", |name, limit| {
            loaded.push(name.to_owned());
            loader(name, limit)
        })
        .unwrap()
    };
    assert_eq!(loaded, ["Consumer", "Leaf", "Prelude"]);
    let names: Vec<_> = module_graph.modules().map(ModuleIdentity::name).collect();
    assert_eq!(names, ["Prelude", "Leaf", "Consumer"]);

    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &module_table,
        &module_graph,
        ModuleSelection {
            entry: "Consumer",
            config: config(SourceSelection::Empty),
        },
        &mut work,
    )
    .unwrap();
    let names: Vec<_> = set
        .modules()
        .iter()
        .map(|analysis| analysis.module_identity().unwrap().name())
        .collect();
    assert_eq!(names, ["Prelude", "Leaf", "Consumer"]);
    let entry = set.entry();
    let imported = entry.imported("Leaf", "value").unwrap();
    assert_eq!(imported.module, "Leaf");
    assert_eq!(entry.linked_modules().collect::<Vec<_>>(), ["Leaf"]);
    assert_eq!(entry.source_text(imported.origin), Some("value"));
    let module_source = entry.source_ref(imported.origin).unwrap();
    assert_eq!(module_source.module, Some("Leaf"));
    assert_eq!(module_source.path, Some("lib/leaf.glia"));
    assert_eq!(entry.definitions().count(), 1);
    let leaf = set.module("Leaf").unwrap();
    let mut work = 1 << 16;
    let exports = leaf.module_exports(&mut work).unwrap();
    assert_eq!(exports.len(), 1);
    assert_eq!(exports.get(0).unwrap().name, "value");
    assert_eq!(exports.get(0).unwrap().kind, ExportKind::Value);
}

#[test]
fn private_bindings_stay_local_while_public_functions_can_use_them() {
    let library = [(
        "Math",
        "lib/math.glia",
        "let step x = x + 1\npub let twice x = step (step x)\n",
    )];
    let mut table = SourceTable::new(limits());
    let graph = resolve_module(&mut table, "Math", load(&library)).unwrap();
    let mut work = 1 << 20;
    let analysis = analyze_module(
        &table,
        graph.module("Math").unwrap(),
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let exports = analysis.module_exports(&mut work).unwrap();
    assert_eq!(exports.initializers().len(), 2);
    assert_eq!(exports.len(), 1);
    assert_eq!(exports.get(0).unwrap().name, "twice");

    for member in ["twice", "step"] {
        let mut table = SourceTable::new(limits());
        let program = format!("let main () = let _ = Math::{member} 1 in ()\n");
        let command = table.push(&program).unwrap();
        let graph = resolve_modules(&mut table, &[command], load(&library)).unwrap();
        let result = analyze_sources_with_graph(
            &table,
            &graph,
            SourceAnalysis {
                command,
                prelude: None,
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                selection: SourceSelection::Empty,
            },
            &mut work,
        );
        if member == "twice" {
            let client = result.unwrap();
            assert!(client.imported("Math", "twice").is_some());
            assert!(client.imported("Math", "step").is_none());
        } else {
            let Failure::Unsupported(origin) = result.err().unwrap() else {
                panic!("unexpected diagnostic for a private member")
            };
            assert_eq!(table.resolve(&origin), Some("Math::step"));
        }
    }
}

#[test]
fn module_resolution_rejects_cycles_missing_and_mismatched_modules() {
    let cycle = [
        ("A", "lib/a.glia", "pub let a = B::b\n"),
        ("B", "lib/b.glia", "pub let b = A::a\n"),
    ];
    let mut table = SourceTable::new(limits());
    let error = resolve_module(&mut table, "A", load(&cycle)).unwrap_err();
    match error {
        ResolveError::Cycle(path) => assert_eq!(path, ["A", "B", "A"]),
        other => panic!("expected cycle, got {other:?}"),
    }

    let mut table = SourceTable::new(limits());
    let error = resolve_module(&mut table, "Missing", load(&[])).unwrap_err();
    assert!(matches!(error, ResolveError::MissingModule(name) if name == "Missing"));

    let mut table = SourceTable::new(limits());
    let error = resolve_modules(&mut table, &[99], |_, _| Ok::<_, ()>(None)).unwrap_err();
    assert!(matches!(error, ResolveError::MissingRoot(99)));

    let mut table = SourceTable::new(limits());
    let error = resolve_module(&mut table, "Expected", |_, _| {
        Ok::<_, ()>(Some(module("Other", "lib/other.glia", "let x = 1\n")))
    })
    .unwrap_err();
    assert!(matches!(
        error,
        ResolveError::IdentityMismatch { requested, loaded }
            if requested == "Expected" && loaded == "Other"
    ));
}

#[test]
fn equal_offset_modules_remain_distinct_sources() {
    let library = [
        (
            "Main",
            "lib/main.glia",
            "let main () = let _ = Alpha::value in Beta::value\n",
        ),
        ("Alpha", "lib/a.glia", "pub let value = 1\n"),
        ("Beta", "lib/b.glia", "pub let value = 1\n"),
    ];
    let mut table = SourceTable::new(limits());
    let graph = resolve_module(&mut table, "Main", load(&library)).unwrap();
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &table,
        &graph,
        ModuleSelection {
            entry: "Main",
            config: config(SourceSelection::Empty),
        },
        &mut work,
    )
    .unwrap();
    let alpha = set.module("Alpha").unwrap();
    let beta = set.module("Beta").unwrap();
    let mut work = 1 << 16;
    let ae = alpha.module_exports(&mut work).unwrap();
    let mut work = 1 << 16;
    let be = beta.module_exports(&mut work).unwrap();
    let a = ae.get(0).unwrap();
    let b = be.get(0).unwrap();
    assert_eq!(a.origin.span, b.origin.span);
    assert_ne!(a.origin.source, b.origin.source);
    assert_eq!(alpha.source_text(&a.origin), Some("value"));
    assert_eq!(beta.source_text(&b.origin), Some("value"));
    assert_eq!(alpha.source_ref(&a.origin).unwrap().module, Some("Alpha"));
    assert_eq!(beta.source_ref(&b.origin).unwrap().module, Some("Beta"));
}

#[test]
fn imported_effectful_initializer_fails_with_exact_source_origin() {
    for (bad_source, entry_source) in [
        ("pub let x = perform emit 1\n", "let main () = Bad::x\n"),
        (
            "let x = perform emit 1\npub let value = ()\n",
            "let main () = Bad::value\n",
        ),
    ] {
        let library = [
            ("Bad", "lib/bad.glia", bad_source),
            ("Entry", "lib/entry.glia", entry_source),
        ];
        let mut table = SourceTable::new(limits());
        let prelude = table
            .push("operation emit : i32 -> unit !{output}")
            .unwrap();
        let graph = resolve_module(&mut table, "Entry", load(&library)).unwrap();
        let bad = graph.module("Bad").unwrap().slot();
        let mut work = 1 << 20;
        let failure = analyze_with_modules(
            &table,
            &graph,
            ModuleSelection {
                entry: "Entry",
                config: ModuleAnalysisConfig {
                    revision: 1,
                    planning: Planning::Guarded,
                    retention: Retention::Conservative,
                    prelude: Some(prelude),
                    selection: SourceSelection::Empty,
                },
            },
            &mut work,
        )
        .err()
        .unwrap();
        let Failure::Unsupported(origin) = failure else {
            panic!("expected Unsupported, got {failure:?}");
        };
        assert_eq!(origin.source, bad);
        assert_eq!(&bad_source[origin.span.clone()], "x");
        let source = table.get(origin.source).unwrap();
        assert_eq!(source.module, Some("Bad"));
        assert_eq!(source.path, Some("lib/bad.glia"));
    }
}

#[test]
fn failed_module_resolution_rolls_back_slots_and_can_retry() {
    let mut table = SourceTable::new(limits());
    let command = table.push("let main () = A::x\n").unwrap();
    let before = table.len();
    let malformed = [
        ("A", "lib/a.glia", "pub let x = B::y\n"),
        ("B", "lib/b.glia", "let y = "),
    ];
    let cycle = [
        ("A", "lib/a.glia", "pub let x = B::y\n"),
        ("B", "lib/b.glia", "pub let y = A::x\n"),
    ];
    for (library, parse) in [(&malformed[..], true), (&cycle[..], false)] {
        let error = resolve_modules(&mut table, &[command], |name, limit| {
            load(library)(name, limit)
        })
        .unwrap_err();
        if parse {
            assert!(matches!(
                error,
                ResolveError::Parse {
                    origin: ParseOrigin::Module { name, .. },
                    ..
                } if name.as_ref() == "B"
            ));
        } else {
            assert!(matches!(error, ResolveError::Cycle(_)));
        }
        assert_eq!(table.len(), before);
        assert!(table.get(before as u32).is_none());
    }

    let valid = [
        ("A", "lib/a.glia", "pub let x = B::y\n"),
        ("B", "lib/b.glia", "pub let y = 1\n"),
    ];
    let graph = resolve_modules(&mut table, &[command], |name, limit| {
        load(&valid)(name, limit)
    })
    .unwrap();
    assert_eq!(
        graph
            .modules()
            .map(|module| module.name())
            .collect::<Vec<_>>(),
        ["B", "A"]
    );
    assert_eq!(table.len(), before + 2);
}

#[test]
fn latent_effect_functions_are_pure_initializers_and_entry_effects_remain() {
    let library = [
        (
            "Latent",
            "lib/latent.glia",
            "pub let emit x = perform emit x\n",
        ),
        (
            "Entry",
            "lib/entry.glia",
            "let main () = let _ = Latent::emit 1 in ()\n",
        ),
    ];
    let mut table = SourceTable::new(limits());
    let prelude = table
        .push("operation emit : i32 -> unit !{output}")
        .unwrap();
    let graph = resolve_module(&mut table, "Entry", load(&library)).unwrap();
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &table,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: ModuleAnalysisConfig {
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                prelude: Some(prelude),
                selection: SourceSelection::Empty,
            },
        },
        &mut work,
    )
    .unwrap();
    let latent = set.module("Latent").unwrap();
    let mut work = 1 << 16;
    let exports = latent.module_exports(&mut work).unwrap();
    let emit = exports.get(0).unwrap();
    assert_eq!(emit.name, "emit");
    assert_eq!(emit.kind, ExportKind::Function);
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    assert!(interface.purity_violation().is_none());
    assert_eq!(
        set.entry().imported("Latent", "emit").unwrap().member,
        "emit"
    );
}

#[test]
fn duplicate_exports_and_foreign_interfaces_reject_deterministically() {
    let duplicate = "pub let x = 1\npub let x = 2\n";
    let library = [("Duplicate", "lib/dup.glia", duplicate)];
    let mut table = SourceTable::new(limits());
    let graph = resolve_module(&mut table, "Duplicate", load(&library)).unwrap();
    let mut work = 1 << 20;
    let failure = analyze_with_modules(
        &table,
        &graph,
        ModuleSelection {
            entry: "Duplicate",
            config: config(SourceSelection::Empty),
        },
        &mut work,
    )
    .err()
    .unwrap();
    let Failure::DuplicateBinder(origin) = &failure else {
        panic!("expected DuplicateBinder, got {failure:?}");
    };
    assert_eq!(&duplicate[origin.span.clone()], "x");
    assert_eq!(origin.span.start, duplicate.rfind('x').unwrap());

    let mut source_table = SourceTable::new(limits());
    let empty_graph = resolve_module(
        &mut source_table,
        "Empty",
        load(&[("Empty", "lib/empty.glia", "let _ = 1\n")]),
    )
    .unwrap();
    let empty = empty_graph.module("Empty").unwrap();
    let mut work = 1 << 20;
    let empty_analysis = analyze_module(
        &source_table,
        empty,
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = empty_analysis.module_exports(&mut work).unwrap();
    assert!(exports.is_empty());
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();

    let mut consumer_table = SourceTable::new(limits());
    let consumer_graph = resolve_module(
        &mut consumer_table,
        "Entry",
        load(&[("Entry", "lib/entry.glia", "let main () = ()\n")]),
    )
    .unwrap();
    let entry = consumer_graph.module("Entry").unwrap();
    let mut work = 1 << 20;
    let failure = analyze_module(
        &consumer_table,
        entry,
        &[interface],
        config(SourceSelection::Empty),
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(
        failure,
        Failure::InvalidHandle | Failure::InconsistentAnalysis(_)
    ));
}

#[test]
fn imported_schemes_preserve_polymorphism_and_arrow_structure() {
    let library = [
        (
            "Prelude",
            "lib/prelude.glia",
            "pub let identity x = x\n",
        ),
        (
            "Entry",
            "lib/entry.glia",
            "let main () = let _ = Prelude::identity 1 in let _ = Prelude::identity () in ()\n",
        ),
        (
            "Helpers",
            "lib/helpers.glia",
            "pub let apply f x = f x\npub let twice x = apply (func n -> n + 1) x\n",
        ),
        (
            "ApplyEntry",
            "lib/apply-entry.glia",
            "let main () = let _ = Helpers::apply (func n -> n + 1) 1 in let _ = Helpers::twice 2 in ()\n",
        ),
    ];
    for entry in ["Entry", "ApplyEntry"] {
        let mut table = SourceTable::new(limits());
        let graph = resolve_module(&mut table, entry, load(&library)).unwrap();
        let mut work = 1 << 20;
        let set = analyze_with_modules(
            &table,
            &graph,
            ModuleSelection {
                entry,
                config: config(SourceSelection::Empty),
            },
            &mut work,
        )
        .unwrap();
        let analysis = set.entry();
        if entry == "Entry" {
            assert_eq!(
                analysis.imported("Prelude", "identity").unwrap().member,
                "identity"
            );
        } else {
            assert!(analysis.imported("Helpers", "apply").is_some());
            assert!(analysis.imported("Helpers", "twice").is_some());
        }
    }
}

#[test]
fn command_entry_links_modules_without_extending_ordinary_prefix() {
    let prelude_source = "pub let identity x = x\n";
    let command_text =
        "let main () = let _ = Prelude::identity 1 in let _ = Prelude::identity () in ()\n";
    let mut table = SourceTable::new(limits());
    let command = table.push(command_text).unwrap();
    let schemes = table.push("Option::fold\n").unwrap();
    let graph = resolve_modules(&mut table, &[command], |name, _| {
        if name == "Prelude" {
            Ok::<_, ()>(Some(module("Prelude", "lib/prelude.glia", prelude_source)))
        } else {
            Ok(None)
        }
    })
    .unwrap();
    let prelude_module = graph.module("Prelude").unwrap().clone();
    let mut work = 1 << 20;
    let prelude_analysis = analyze_module(
        &table,
        &prelude_module,
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = prelude_analysis.module_exports(&mut work).unwrap();
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    let ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: schemes,
            span: 0..12,
        },
    }];
    let mut work = 1 << 20;
    let analysis = analyze_sources_with_modules(
        &table,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 9,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Ordinary(&ordinary),
        },
        &[interface],
        &mut work,
    )
    .unwrap();
    assert_eq!(analysis.revision(), 9);
    assert_eq!(analysis.origin_source(), command);
    let ordinary_item = analysis.ordinaries().next().unwrap();
    assert_eq!(analysis.ordinaries().len(), 1);
    assert!(analysis.ordinary(ordinary_item.id).is_some());
    assert_eq!(ordinary_item.origin, &ordinary[0].origin);
    let imported = analysis.imported("Prelude", "identity").unwrap();
    assert_ne!(ordinary_item.id, imported.binding);
    assert!(analysis.ordinary(imported.binding).is_none());
    assert!(analysis.binding(imported.binding).is_none());
    let (_, origin, _) = analysis.graph().initializer(imported.binding).unwrap();
    assert_eq!(origin.source, prelude_module.slot());
    assert_eq!(analysis.source_ref(origin).unwrap().module, Some("Prelude"));
    let main = analysis.file().definitions().next_back().unwrap();
    let (_, main_origin, _) = analysis.graph().initializer(analysis.entry()).unwrap();
    assert_eq!(main_origin.source, command);
    assert_eq!(main_origin.span, main.binder.span);
}

#[test]
fn entry_effectful_roots_are_allowed_and_keep_definition_order() {
    let entry_source = "pub let root = perform emit 1\npub let main () = root\n";
    let mut table = SourceTable::new(limits());
    let prelude = table
        .push("operation emit : i32 -> unit !{output}")
        .unwrap();
    let graph = resolve_module(
        &mut table,
        "Entry",
        load(&[("Entry", "lib/entry.glia", entry_source)]),
    )
    .unwrap();
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &table,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: ModuleAnalysisConfig {
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                prelude: Some(prelude),
                selection: SourceSelection::Empty,
            },
        },
        &mut work,
    )
    .unwrap();
    let entry = set.entry();
    let names: Vec<_> = entry
        .definitions()
        .map(|(def, _)| def.binder.value.as_deref().unwrap())
        .collect();
    assert_eq!(names, ["root", "main"]);
    let mut work = 1 << 16;
    let exports = entry.module_exports(&mut work).unwrap();
    assert_eq!(exports.len(), 2);
    assert_eq!(exports.get(0).unwrap().name, "root");
    assert_eq!(exports.get(1).unwrap().name, "main");
}

#[test]
fn reserved_names_are_ordinary_source_modules() {
    for namespace in ["Pair", "Byte", "Option", "List", "Map"] {
        let mut table = SourceTable::new(limits());
        let command_text = format!("let main () = let _ = {namespace}::value in ()\n");
        let command = table.push(command_text).unwrap();
        let source = module(
            namespace,
            &format!("lib/{namespace}.glia"),
            "pub let value = 1\n",
        );
        let graph = resolve_modules(&mut table, &[command], |name, _| {
            if name == namespace {
                Ok::<_, ()>(Some(source.clone()))
            } else {
                Ok(None)
            }
        })
        .unwrap();
        let identity = graph.module(namespace).unwrap().clone();
        let mut work = 1 << 20;
        let analysis = analyze_module(
            &table,
            &identity,
            &[],
            config(SourceSelection::Empty),
            &mut work,
        )
        .unwrap();
        let exports = analysis.module_exports(&mut work).unwrap();
        let interface = ModuleInterface::new(&exports, &mut work).unwrap();
        let mut work = 1 << 20;
        let command_analysis = analyze_sources_with_modules(
            &table,
            SourceAnalysis {
                command,
                prelude: None,
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                selection: SourceSelection::Empty,
            },
            &[interface],
            &mut work,
        )
        .unwrap();
        let imported = command_analysis.imported(namespace, "value").unwrap();
        assert_eq!(imported.origin.source, identity.slot());
    }
}

#[test]
fn source_module_owns_namespace_and_never_falls_back_to_a_primitive() {
    let command_text = "let main () = let _ = Option::fold 1 in ()\n";
    let mut table = SourceTable::new(limits());
    let command = table.push(command_text).unwrap();
    let schemes = table.push("Option::fold\n").unwrap();
    let option = module("Option", "lib/Option.glia", "pub let fold x = x\n");
    let graph = resolve_modules(&mut table, &[command], |name, _| {
        if name == "Option" {
            Ok::<_, ()>(Some(option.clone()))
        } else {
            Ok(None)
        }
    })
    .unwrap();
    let identity = graph.module("Option").unwrap().clone();
    let mut work = 1 << 20;
    let analysis = analyze_module(
        &table,
        &identity,
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let exports = analysis.module_exports(&mut work).unwrap();
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    let ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: schemes,
            span: 0..12,
        },
    }];
    let mut work = 1 << 20;
    let analysis = analyze_sources_with_modules(
        &table,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Ordinary(&ordinary),
        },
        &[interface],
        &mut work,
    )
    .unwrap();
    let imported = analysis.imported("Option", "fold").unwrap();
    assert_eq!(imported.origin.source, identity.slot());
    assert_eq!(analysis.source_text(imported.origin), Some("fold"));
    // The caller-selected compiler primitive remains a distinct declaration
    // identity; it was not silently substituted for the source module.
    assert_eq!(analysis.ordinaries().len(), 1);
    assert_ne!(analysis.ordinaries().next().unwrap().id, imported.binding);

    let mut missing_table = SourceTable::new(limits());
    let missing_command = missing_table.push(command_text).unwrap();
    let missing_schemes = missing_table.push("Option::fold\n").unwrap();
    let other = module("Option", "lib/Option.glia", "pub let other x = x\n");
    let missing_graph = resolve_modules(&mut missing_table, &[missing_command], |name, _| {
        if name == "Option" {
            Ok::<_, ()>(Some(other.clone()))
        } else {
            Ok(None)
        }
    })
    .unwrap();
    let missing_identity = missing_graph.module("Option").unwrap().clone();
    let mut work = 1 << 20;
    let missing_analysis = analyze_module(
        &missing_table,
        &missing_identity,
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let missing_exports = missing_analysis.module_exports(&mut work).unwrap();
    let missing_interface = ModuleInterface::new(&missing_exports, &mut work).unwrap();
    let missing_ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: missing_schemes,
            span: 0..12,
        },
    }];
    let mut work = 1 << 20;
    let failure = analyze_sources_with_modules(
        &missing_table,
        SourceAnalysis {
            command: missing_command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Ordinary(&missing_ordinary),
        },
        &[missing_interface],
        &mut work,
    )
    .err()
    .unwrap();
    let Failure::Unsupported(origin) = failure else {
        panic!("expected Unsupported, got {failure:?}");
    };
    assert_eq!(missing_table.resolve(&origin), Some("Option::fold"));
}

#[test]
fn module_exports_and_interface_work_cutoffs_retry_exactly() {
    let mut table = SourceTable::new(limits());
    let graph = resolve_module(
        &mut table,
        "Prelude",
        load(&[("Prelude", "lib/prelude.glia", "pub let identity x = x\n")]),
    )
    .unwrap();
    let mut work = 1 << 20;
    let analysis = analyze_module(
        &table,
        graph.module("Prelude").unwrap(),
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut probe = 1u32;
    let mut minimal = None;
    while probe < 1 << 20 {
        let mut work = probe;
        if analysis.module_exports(&mut work).is_ok() {
            minimal = Some(probe);
            break;
        }
        probe *= 2;
    }
    let minimal = minimal.unwrap();
    let mut low = minimal / 2;
    let mut high = minimal;
    while low + 1 < high {
        let mid = low + (high - low) / 2;
        let mut work = mid;
        if analysis.module_exports(&mut work).is_ok() {
            high = mid;
        } else {
            low = mid;
        }
    }
    assert_eq!(
        analysis.module_exports(&mut low).err(),
        Some(Failure::Resource(glia_frontend::types::Error::WorkLimit))
    );
    let mut work = high;
    let first = analysis.module_exports(&mut work).unwrap();
    let mut work = high;
    let second = analysis.module_exports(&mut work).unwrap();
    assert_eq!(first.exports(), second.exports());

    let mut export_work = 1 << 16;
    let exports = analysis.module_exports(&mut export_work).unwrap();
    let mut probe = 1u32;
    let mut minimal = None;
    while probe < 1 << 20 {
        let mut work = probe;
        if ModuleInterface::new(&exports, &mut work).is_ok() {
            minimal = Some(probe);
            break;
        }
        probe *= 2;
    }
    let minimal = minimal.unwrap();
    let mut low = minimal / 2;
    let mut high = minimal;
    while low + 1 < high {
        let mid = low + (high - low) / 2;
        let mut work = mid;
        if ModuleInterface::new(&exports, &mut work).is_ok() {
            high = mid;
        } else {
            low = mid;
        }
    }
    assert_eq!(
        ModuleInterface::new(&exports, &mut low)
            .err()
            .map(|failure| failure.is_resource()),
        Some(true)
    );
    let mut work = high;
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    assert_eq!(interface.len(), exports.len());
}

fn minimal_work(mut succeeds: impl FnMut(u32) -> bool) -> u32 {
    let mut probe = 1u32;
    let minimal = loop {
        if succeeds(probe) {
            break probe;
        }
        probe *= 2;
        assert!(probe < 1 << 22, "work search did not converge");
    };
    let mut low = minimal / 2;
    let mut high = minimal;
    while low + 1 < high {
        let mid = low + (high - low) / 2;
        if succeeds(mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    low
}

#[test]
fn graph_level_module_analysis_work_cutoff_retries_exactly() {
    let library = [
        ("Prelude", "lib/prelude.glia", "pub let identity x = x\n"),
        (
            "Entry",
            "lib/entry.glia",
            "pub let main () = let _ = Prelude::identity 1 in ()\n",
        ),
    ];
    let mut table = SourceTable::new(limits());
    let graph = resolve_module(&mut table, "Entry", load(&library)).unwrap();
    let low = minimal_work(|work| {
        let mut work = work;
        analyze_with_modules(
            &table,
            &graph,
            ModuleSelection {
                entry: "Entry",
                config: config(SourceSelection::Empty),
            },
            &mut work,
        )
        .is_ok()
    });
    let mut work = low;
    assert_eq!(
        analyze_with_modules(
            &table,
            &graph,
            ModuleSelection {
                entry: "Entry",
                config: config(SourceSelection::Empty),
            },
            &mut work,
        )
        .err(),
        Some(Failure::Resource(glia_frontend::types::Error::WorkLimit))
    );
    let exact = low + 1;
    let mut first_work = exact;
    let first = analyze_with_modules(
        &table,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: config(SourceSelection::Empty),
        },
        &mut first_work,
    )
    .unwrap();
    let mut second_work = exact;
    let second = analyze_with_modules(
        &table,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: config(SourceSelection::Empty),
        },
        &mut second_work,
    )
    .unwrap();
    assert_eq!(first_work, second_work);
    assert_eq!(first.modules().len(), second.modules().len());
    let mut export_work = 1 << 16;
    let first_exports = first.entry().module_exports(&mut export_work).unwrap();
    let mut export_work = 1 << 16;
    let second_exports = second.entry().module_exports(&mut export_work).unwrap();
    assert_eq!(first_exports.len(), second_exports.len());
    for (left, right) in first_exports.exports().iter().zip(second_exports.exports()) {
        assert_eq!(left.name, right.name);
        assert_eq!(left.origin, right.origin);
        assert_eq!(left.declaration, right.declaration);
        assert_eq!(left.kind, right.kind);
        assert_eq!(left.initializer, right.initializer);
    }

    let command_text = "let main () = let _ = Prelude::identity 1 in ()\n";
    let mut command_table = SourceTable::new(limits());
    let command = command_table.push(command_text).unwrap();
    let command_graph = resolve_modules(&mut command_table, &[command], |name, _| {
        if name == "Prelude" {
            Ok::<_, ()>(Some(module(
                "Prelude",
                "lib/prelude.glia",
                "pub let identity x = x\n",
            )))
        } else {
            Ok(None)
        }
    })
    .unwrap();
    let config = || SourceAnalysis {
        command,
        prelude: None,
        revision: 1,
        planning: Planning::Guarded,
        retention: Retention::Conservative,
        selection: SourceSelection::Empty,
    };
    let low = minimal_work(|work| {
        let mut work = work;
        analyze_sources_with_graph(&command_table, &command_graph, config(), &mut work).is_ok()
    });
    let mut work = low;
    assert_eq!(
        analyze_sources_with_graph(&command_table, &command_graph, config(), &mut work).err(),
        Some(Failure::Resource(glia_frontend::types::Error::WorkLimit))
    );
    let mut first_work = low + 1;
    let first =
        analyze_sources_with_graph(&command_table, &command_graph, config(), &mut first_work)
            .unwrap();
    let mut second_work = low + 1;
    let second =
        analyze_sources_with_graph(&command_table, &command_graph, config(), &mut second_work)
            .unwrap();
    assert_eq!(first_work, second_work);
    assert_eq!(
        first.imported("Prelude", "identity").unwrap().origin,
        second.imported("Prelude", "identity").unwrap().origin
    );
    assert_eq!(first.definitions().count(), second.definitions().count());
}

#[test]
fn weak_or_shared_monomorphic_exports_are_rejected_at_interface_boundary() {
    let helpers = "pub let keep a x = x\npub let weak = keep 0\npub let read = weak\n";
    for (name, library, expected_span) in [
        (
            "single consumer",
            vec![
                ("Helpers", "lib/helpers.glia", helpers),
                (
                    "Entry",
                    "lib/entry.glia",
                    "let main () = let _ = Helpers::weak 1 in let _ = Helpers::read () in ()\n",
                ),
            ],
            "weak",
        ),
        (
            "diamond dependencies",
            vec![
                ("Helpers", "lib/helpers.glia", helpers),
                ("Left", "lib/left.glia", "pub let n = Helpers::weak 1\n"),
                ("Right", "lib/right.glia", "pub let u = Helpers::read ()\n"),
                (
                    "Entry",
                    "lib/entry.glia",
                    "let main () = let _ = Left::n in let _ = Right::u in ()\n",
                ),
            ],
            "weak",
        ),
        (
            "captured by generalized function",
            vec![
                (
                    "Helpers",
                    "lib/helpers.glia",
                    "pub let keep a x = x\npub let weak = keep 0\npub let capture x = weak\n",
                ),
                (
                    "Entry",
                    "lib/entry.glia",
                    "let main () = let _ = Helpers::capture 1 in ()\n",
                ),
            ],
            "weak",
        ),
    ] {
        let mut table = SourceTable::new(limits());
        let graph = resolve_module(&mut table, "Entry", load(&library)).unwrap();
        let mut work = 1 << 20;
        let failure = analyze_with_modules(
            &table,
            &graph,
            ModuleSelection {
                entry: "Entry",
                config: config(SourceSelection::Empty),
            },
            &mut work,
        )
        .err()
        .unwrap_or_else(|| panic!("{name}: weak export was accepted"));
        let Failure::Unsupported(origin) = &failure else {
            panic!("{name}: expected Unsupported, got {failure:?}");
        };
        assert_eq!(
            table.get(origin.source).and_then(|source| source.module),
            Some("Helpers"),
            "{name}"
        );
        assert_eq!(
            table.resolve(origin),
            Some(expected_span),
            "{name}: wrong export origin"
        );
    }
}

#[test]
fn distinct_tables_with_equal_generations_reject_foreign_graphs() {
    let command_text = "let main () = let _ = Leaf::value in ()\n";
    let leaf_text = "pub let value = 1\n";
    let library = [("Leaf", "lib/leaf.glia", leaf_text)];
    let mut original = SourceTable::new(limits());
    let original_command = original.push(command_text).unwrap();
    let graph = resolve_modules(&mut original, &[original_command], |name, limit| {
        load(&library)(name, limit)
    })
    .unwrap();
    assert_eq!(original.len(), 2);

    let mut work = 1 << 20;
    let analysis = analyze_sources_with_graph(
        &original,
        &graph,
        SourceAnalysis {
            command: original_command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &mut work,
    )
    .unwrap();
    assert!(analysis.imported("Leaf", "value").is_some());

    // Same slot layout and generation as `original`, but an independent table.
    let mut foreign = SourceTable::new(limits());
    let foreign_command = foreign.push(command_text).unwrap();
    foreign
        .push_module(&module("Leaf", "lib/leaf.glia", leaf_text))
        .unwrap();
    assert_eq!(foreign.len(), original.len());

    let mut work = 0;
    let failure = analyze_sources_with_graph(
        &foreign,
        &graph,
        SourceAnalysis {
            command: foreign_command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InvalidHandle), "{failure:?}");
    assert_eq!(work, 0);

    let mut work = 0;
    let failure = analyze_with_modules(
        &foreign,
        &graph,
        ModuleSelection {
            entry: "Leaf",
            config: config(SourceSelection::Empty),
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InvalidHandle), "{failure:?}");
    assert_eq!(work, 0);
}

#[test]
fn unresolved_shared_latent_effect_rows_are_rejected_at_interface_boundary() {
    let source = "pub let call h x = h x\npub let apply = call (func x -> x)\npub let force () = apply 1 + 1\n";
    let library = [("Helpers", "lib/helpers.glia", source)];
    let mut table = SourceTable::new(limits());
    let graph = resolve_module(&mut table, "Helpers", load(&library)).unwrap();
    let identity = graph.module("Helpers").unwrap();
    let mut work = 1 << 20;
    let analysis = analyze_module(
        &table,
        identity,
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = analysis.module_exports(&mut work).unwrap();
    let weak = exports
        .exports()
        .iter()
        .find(|export| export.name == "apply")
        .unwrap();
    let (root, shape) = analysis
        .graph()
        .resolve(weak.judgment.ty, &mut work)
        .unwrap();
    assert_ne!(
        analysis.graph().resolve(root, &mut work).unwrap().1,
        glia_frontend::types::Shape::Variable
    );
    let glia_frontend::types::Shape::Arrow {
        argument,
        latent,
        result,
    } = shape
    else {
        panic!("weak export is not an arrow: {shape:?}");
    };
    assert_eq!(
        analysis.graph().resolve(argument, &mut work).unwrap().1,
        glia_frontend::types::Shape::I32
    );
    assert_eq!(
        analysis.graph().resolve(result, &mut work).unwrap().1,
        glia_frontend::types::Shape::I32
    );
    assert!(matches!(
        analysis.graph().inspect(latent, &mut work).unwrap(),
        glia_frontend::types::RowExpr::Unknown
    ));
    let mut work = 1 << 16;
    let failure = ModuleInterface::new(&exports, &mut work).err().unwrap();
    let Failure::Unsupported(origin) = &failure else {
        panic!("expected Unsupported, got {failure:?}");
    };
    assert_eq!(table.resolve(origin), Some("apply"));
}

#[test]
fn shared_export_type_dag_traversal_is_bounded_and_retries_exactly() {
    let mut source = String::from("pub let id x = x\npub let p0 = id (1, 1)\n");
    for index in 1..=24 {
        source.push_str(&format!(
            "pub let p{index} = id (p{}, p{})\n",
            index - 1,
            index - 1
        ));
    }
    let library = [("Dag", "lib/dag.glia", source.as_str())];
    let mut table = SourceTable::new(limits());
    let graph = resolve_module(&mut table, "Dag", load(&library)).unwrap();
    let mut work = 1 << 20;
    let analysis = analyze_module(
        &table,
        graph.module("Dag").unwrap(),
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = analysis.module_exports(&mut work).unwrap();
    let low = minimal_work(|work| {
        let mut work = work;
        ModuleInterface::new(&exports, &mut work).is_ok()
    });
    let mut work = low;
    assert_eq!(
        ModuleInterface::new(&exports, &mut work).err(),
        Some(Failure::Resource(glia_frontend::types::Error::WorkLimit))
    );
    let exact = low + 1;
    assert!(
        exact < 200_000,
        "shared DAG traversal exceeded linear work: {exact}"
    );
    let mut first_work = exact;
    let first = ModuleInterface::new(&exports, &mut first_work).unwrap();
    let mut second_work = exact;
    let second = ModuleInterface::new(&exports, &mut second_work).unwrap();
    assert_eq!(first_work, second_work);
    assert_eq!(first.len(), second.len());
    assert_eq!(first.len(), exports.len());
}

#[test]
fn foreign_module_graph_and_unknown_command_roots_reject_before_analysis() {
    let library = [
        ("Leaf", "lib/leaf.glia", "pub let value = 1\n"),
        ("Entry", "lib/entry.glia", "let main () = Leaf::value\n"),
    ];
    let mut table = SourceTable::new(limits());
    let command = table.push("let main () = Leaf::value\n").unwrap();
    let unrooted = table.push("let main () = ()\n").unwrap();
    let graph = resolve_modules(&mut table, &[command], |name, limit| {
        load(&library)(name, limit)
    })
    .unwrap();
    assert_eq!(graph.root_dependencies(command).unwrap(), ["Leaf"]);

    let mut work = 0;
    let failure = analyze_sources_with_graph(
        &table,
        &graph,
        SourceAnalysis {
            command: unrooted,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InvalidHandle), "{failure:?}");
    assert_eq!(work, 0);

    let mut foreign = SourceTable::new(limits());
    let foreign_command = foreign.push("let main () = Leaf::value\n").unwrap();
    let mut work = 0;
    let failure = analyze_sources_with_graph(
        &foreign,
        &graph,
        SourceAnalysis {
            command: foreign_command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InvalidHandle), "{failure:?}");
    assert_eq!(work, 0);

    let mut work = 0;
    let failure = analyze_with_modules(
        &foreign,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: config(SourceSelection::Empty),
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InvalidHandle), "{failure:?}");
    assert_eq!(work, 0);

    table
        .push("let extra = ()  // table mutation after resolution invalidates graph\n")
        .unwrap();
    let mut work = 0;
    let failure = analyze_with_modules(
        &table,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: config(SourceSelection::Empty),
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InvalidHandle), "{failure:?}");
    assert_eq!(work, 0);
}

#[test]
fn foreign_interface_with_same_metadata_rejects_changed_body_or_zero_exports() {
    let mut source_table = SourceTable::new(limits());
    let source_library = [("Leaf", "Leaf.glia", "pub let value = 1\n")];
    let source_graph = resolve_module(&mut source_table, "Leaf", load(&source_library)).unwrap();
    let mut work = 1 << 20;
    let source_analysis = analyze_module(
        &source_table,
        source_graph.module("Leaf").unwrap(),
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let source_exports = source_analysis.module_exports(&mut work).unwrap();
    let source_interface = ModuleInterface::new(&source_exports, &mut work).unwrap();

    let mut changed_table = SourceTable::new(limits());
    changed_table
        .push_module(&module("Leaf", "Leaf.glia", "pub let value = ()\n"))
        .unwrap();
    let command = changed_table
        .push("let main () = let _ = Leaf::value + 1 in ()\n")
        .unwrap();
    let mut work = 1 << 20;
    let failure = analyze_sources_with_modules(
        &changed_table,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &[source_interface],
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(
        failure,
        Failure::InvalidHandle | Failure::InconsistentAnalysis(_)
    ));

    let mut empty_table = SourceTable::new(limits());
    let empty_graph = resolve_module(
        &mut empty_table,
        "Empty",
        load(&[("Empty", "Empty.glia", "let _ = 1\n")]),
    )
    .unwrap();
    let mut work = 1 << 20;
    let empty_analysis = analyze_module(
        &empty_table,
        empty_graph.module("Empty").unwrap(),
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let empty_exports = empty_analysis.module_exports(&mut work).unwrap();
    assert!(empty_exports.is_empty());
    let empty_interface = ModuleInterface::new(&empty_exports, &mut work).unwrap();
    let mut changed_empty = SourceTable::new(limits());
    changed_empty
        .push_module(&module("Empty", "Empty.glia", "let _ = ()\n"))
        .unwrap();
    let command = changed_empty.push("let main () = ()\n").unwrap();
    let mut work = 1 << 20;
    let failure = analyze_sources_with_modules(
        &changed_empty,
        SourceAnalysis {
            command,
            prelude: None,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Empty,
        },
        &[empty_interface],
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(
        failure,
        Failure::InvalidHandle | Failure::InconsistentAnalysis(_)
    ));
}

#[test]
fn public_type_observations_hide_private_and_opaque_constructors() {
    let source = "type hidden { Secret } pub type opaque port { Port i32 }
                  pub type result<'a> { Ok 'a Failed }";
    let mut table = SourceTable::new(limits());
    let graph =
        resolve_module(&mut table, "Net", load(&[("Net", "lib/net.glia", source)])).unwrap();
    let mut work = 1 << 20;
    let analysis = analyze_module(
        &table,
        graph.module("Net").unwrap(),
        &[],
        config(SourceSelection::Empty),
        &mut work,
    )
    .unwrap();
    let exports = analysis.module_exports(&mut work).unwrap();
    assert!(exports.initializers().is_empty());
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    for types in [exports.types(), interface.types()] {
        let visible = types.public_types().collect::<Vec<_>>();
        assert_eq!(visible.len(), 2);
        assert_eq!((visible[0].0, visible[0].2), ("port", 0));
        assert_eq!((visible[1].0, visible[1].2), ("result", 1));
        assert_eq!(visible[1].1, analysis.type_declarations()[2].id);
        assert_eq!(
            types
                .public_constructors()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["Ok", "Failed"]
        );
    }
}
