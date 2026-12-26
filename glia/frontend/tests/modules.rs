use glia_frontend::analysis::{
    analyze_module, analyze_registered_with_modules, analyze_with_modules, ExportKind, Failure,
    ModuleAnalysisConfig, ModuleInterface, ModuleSelection, OrdinaryDeclaration, OrdinaryKind,
    RegisteredAnalysis, RegisteredSelection, Retention,
};
use glia_frontend::source::{
    Dependency, Digest, NonModuleKind, NonModuleSource, RegisteredSource, ResolvedGraph, Snapshot,
    SnapshotIdentity, SourceFile, SourceRegistrationLimits, SourceRegistry, SourceSite,
};
use glia_frontend::types::{Origin, Planning};
use sha2::{Digest as _, Sha256};

fn limits() -> SourceRegistrationLimits {
    SourceRegistrationLimits::new(64, 4096, 32768, 256)
}

fn source_file(path: &str, source: &str) -> SourceFile {
    SourceFile::new(
        path,
        Digest::sha256(Sha256::digest(source.as_bytes()).into()),
        source.as_bytes().to_vec(),
    )
}

fn identity(root: &str) -> SnapshotIdentity {
    SnapshotIdentity {
        root: root.into(),
        descriptor: format!("descriptor-{root}"),
        inventory: format!("inventory-{root}"),
        profile: "synthetic-v1".into(),
    }
}

const PRELUDE: &str = "let identity x = x\n";
const LEAF: &str = "let value = Prelude::identity 1\n";
const CONSUMER: &str = "let main () = Leaf::value\n";
const CORE: &str = "let one = 1\n";
const SAMPLE: &str = "let sample x = x\n";

fn snapshot(root: &str) -> Snapshot {
    Snapshot::new(
        identity(root),
        "Prelude",
        vec![
            (
                "Consumer".into(),
                vec![source_file("lib/consumer.glia", CONSUMER)],
            ),
            ("Core".into(), vec![source_file("lib/core.glia", CORE)]),
            ("Leaf".into(), vec![source_file("lib/leaf.glia", LEAF)]),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", PRELUDE)],
            ),
            (
                "Sample".into(),
                vec![source_file("lib/sample.glia", SAMPLE)],
            ),
        ],
    )
    .unwrap()
}

fn resolved(snapshot: &Snapshot) -> ResolvedGraph<'_> {
    let leaf_site = LEAF.find("Prelude").unwrap();
    let consumer_site = CONSUMER.find("Leaf").unwrap();
    snapshot
        .resolve(
            "synthetic-v1",
            &[
                Dependency::new(
                    "Leaf",
                    "Prelude",
                    Some(SourceSite::new(
                        "lib/leaf.glia",
                        leaf_site..leaf_site + "Prelude".len(),
                    )),
                ),
                Dependency::new(
                    "Consumer",
                    "Leaf",
                    Some(SourceSite::new(
                        "lib/consumer.glia",
                        consumer_site..consumer_site + "Leaf".len(),
                    )),
                ),
            ],
        )
        .unwrap()
}

fn registry_for(graph: &ResolvedGraph<'_>) -> SourceRegistry {
    SourceRegistry::new(graph, [], limits()).unwrap()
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

fn config(selection: RegisteredSelection<'_>) -> ModuleAnalysisConfig<'_> {
    ModuleAnalysisConfig {
        revision: 1,
        planning: Planning::Guarded,
        retention: Retention::Conservative,
        prelude: None,
        selection,
    }
}

#[test]
fn dependency_order_links_modules_and_retains_unused_provenance() {
    let snapshot = snapshot("root-modules");
    let graph = resolved(&snapshot);
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Consumer",
            config: config(RegisteredSelection::Empty),
        },
        &mut work,
    )
    .unwrap();
    let names: Vec<_> = set
        .modules()
        .iter()
        .map(|analysis| analysis.module_identity().unwrap().name())
        .collect();
    assert_eq!(names, ["Core", "Prelude", "Leaf", "Consumer", "Sample"]);
    let closure: Vec<_> = set
        .selected_closure()
        .map(|analysis| analysis.module_identity().unwrap().name())
        .collect();
    assert_eq!(closure, ["Prelude", "Leaf", "Consumer"]);
    let unused: Vec<_> = set
        .unused()
        .map(|analysis| analysis.module_identity().unwrap().name())
        .collect();
    assert_eq!(unused, ["Core", "Sample"]);
    let entry = set.entry();
    assert_eq!(entry.module_identity().unwrap().name(), "Consumer");
    let imported = entry.imported("Leaf", "value").unwrap();
    assert_eq!(imported.module, "Leaf");
    assert_eq!(entry.linked_modules().collect::<Vec<_>>(), ["Leaf"]);
    let (_, origin, _) = entry.graph().initializer(imported.binding).unwrap();
    assert_eq!(origin.source, imported.origin.source);
    assert_eq!(entry.evidence_origin(origin).unwrap().module, "Leaf");
    assert_eq!(entry.evidence_origin(origin).unwrap().path, "lib/leaf.glia");
    assert_eq!(entry.source_text(imported.origin), Some("value"));
    // Entry roots are only the entry module's own definitions.
    assert_eq!(entry.definitions().count(), 1);

    // Each module exports exact per-source provenance and scheme judgment.
    let prelude = set.module("Prelude").unwrap();
    let mut work = 1 << 16;
    let exports = prelude.module_exports(&mut work).unwrap();
    assert_eq!(exports.len(), 1);
    let export = exports.get(0).unwrap();
    assert_eq!(export.name, "identity");
    assert_eq!(export.kind, ExportKind::Function);
    assert_eq!(prelude.source_text(&export.origin), Some("identity"));
    assert_eq!(
        prelude.evidence_origin(&export.origin).unwrap().module,
        "Prelude"
    );
    let leaf = set.module("Leaf").unwrap();
    let mut work = 1 << 16;
    let leaf_exports = leaf.module_exports(&mut work).unwrap();
    assert_eq!(leaf_exports.len(), 1);
    assert_eq!(leaf_exports.get(0).unwrap().name, "value");
    assert_eq!(leaf_exports.get(0).unwrap().kind, ExportKind::Value);
    // Unused modules still retain exact evidence.
    let core = set.module("Core").unwrap();
    let mut work = 1 << 16;
    let core_exports = core.module_exports(&mut work).unwrap();
    assert_eq!(core_exports.get(0).unwrap().name, "one");
    assert_eq!(
        core.evidence_origin(&core_exports.get(0).unwrap().origin)
            .unwrap()
            .module,
        "Core"
    );
}

#[test]
fn equal_offset_modules_remain_distinct_sources() {
    let snapshot = Snapshot::new(
        identity("root-equal"),
        "Prelude",
        vec![
            (
                "Alpha".into(),
                vec![source_file("lib/a.glia", "let value = 1\n")],
            ),
            (
                "Beta".into(),
                vec![source_file("lib/b.glia", "let value = 1\n")],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/p.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let graph = snapshot.resolve("synthetic-v1", &[]).unwrap();
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Alpha",
            config: config(RegisteredSelection::Empty),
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
    assert_ne!(a.evidence, b.evidence);
    assert_eq!(alpha.source_text(&a.origin), Some("value"));
    assert_eq!(beta.source_text(&b.origin), Some("value"));
    assert_eq!(alpha.evidence_origin(&a.origin).unwrap().module, "Alpha");
    assert_eq!(beta.evidence_origin(&b.origin).unwrap().module, "Beta");
    assert_eq!(
        alpha.source_evidence(&a.origin).unwrap().bytes,
        b"let value = 1\n"
    );
    assert_eq!(
        beta.source_evidence(&b.origin).unwrap().identity,
        &identity("root-equal")
    );
}

#[test]
fn imported_effectful_initializer_fails_with_exact_source_origin() {
    let bad_source = "let x = perform emit 1\n";
    let entry_source = "let main () = Bad::x\n";
    let snapshot = Snapshot::new(
        identity("root-purity"),
        "Prelude",
        vec![
            ("Bad".into(), vec![source_file("lib/bad.glia", bad_source)]),
            (
                "Entry".into(),
                vec![source_file("lib/entry.glia", entry_source)],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let entry_site = entry_source.find("Bad").unwrap();
    let graph = snapshot
        .resolve(
            "synthetic-v1",
            &[Dependency::new(
                "Entry",
                "Bad",
                Some(SourceSite::new(
                    "lib/entry.glia",
                    entry_site..entry_site + 3,
                )),
            )],
        )
        .unwrap();
    let prelude_record = NonModuleSource::new(
        NonModuleKind::Prelude,
        "ops",
        "operation emit : i32 -> unit !{output}",
    )
    .unwrap();
    let registry = SourceRegistry::new(&graph, [prelude_record], limits()).unwrap();
    let prelude_slot = non_module_slot(&registry, NonModuleKind::Prelude, "ops");
    let bad_slot = snapshot_slot(&registry, "Bad", "lib/bad.glia");
    let mut work = 1 << 20;
    let failure = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: ModuleAnalysisConfig {
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                prelude: Some(prelude_slot),
                selection: RegisteredSelection::Empty,
            },
        },
        &mut work,
    )
    .err()
    .unwrap();
    let Failure::Unsupported(origin) = failure else {
        panic!("expected Unsupported, got {failure:?}");
    };
    assert_eq!(origin.source, bad_slot);
    assert_eq!(&bad_source[origin.span.clone()], "x");
    let RegisteredSource::Snapshot(source_origin) = registry.get_slot(origin.source).unwrap()
    else {
        panic!("expected snapshot evidence")
    };
    assert_eq!(source_origin.module(), "Bad");
    assert_eq!(source_origin.path(), "lib/bad.glia");
}

#[test]
fn latent_effect_functions_are_pure_initializers_and_entry_effects_remain() {
    let latent = "let emit x = perform emit x\n";
    let entry_source = "let main () = let _ = Latent::emit 1 in ()\n";
    let snapshot = Snapshot::new(
        identity("root-latent"),
        "Prelude",
        vec![
            (
                "Latent".into(),
                vec![source_file("lib/latent.glia", latent)],
            ),
            (
                "Entry".into(),
                vec![source_file("lib/entry.glia", entry_source)],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let site = entry_source.find("Latent").unwrap();
    let graph = snapshot
        .resolve(
            "synthetic-v1",
            &[Dependency::new(
                "Entry",
                "Latent",
                Some(SourceSite::new("lib/entry.glia", site..site + 6)),
            )],
        )
        .unwrap();
    let prelude_record = NonModuleSource::new(
        NonModuleKind::Prelude,
        "ops",
        "operation emit : i32 -> unit !{output}",
    )
    .unwrap();
    let registry = SourceRegistry::new(&graph, [prelude_record], limits()).unwrap();
    let prelude_slot = non_module_slot(&registry, NonModuleKind::Prelude, "ops");
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: ModuleAnalysisConfig {
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                prelude: Some(prelude_slot),
                selection: RegisteredSelection::Empty,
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
    let entry = set.entry();
    assert_eq!(entry.imported("Latent", "emit").unwrap().member, "emit");
}

#[test]
fn duplicate_exports_and_foreign_interfaces_reject_deterministically() {
    let duplicate = "let x = 1\nlet x = 2\n";
    let snapshot = Snapshot::new(
        identity("root-duplicate"),
        "Prelude",
        vec![
            (
                "Duplicate".into(),
                vec![source_file("lib/dup.glia", duplicate)],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let graph = snapshot.resolve("synthetic-v1", &[]).unwrap();
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Duplicate",
            config: config(RegisteredSelection::Empty),
        },
        &mut work,
    )
    .unwrap();
    let analysis = set.module("Duplicate").unwrap();
    let mut work = 1 << 16;
    let failure = analysis.module_exports(&mut work).err().unwrap();
    let view = failure.observation();
    assert_eq!(
        view.class,
        glia_frontend::diagnostic::Class::InconsistentAnalysis
    );
    let Failure::InconsistentAnalysis(origin) = &failure else {
        panic!("expected InconsistentAnalysis, got {failure:?}");
    };
    assert_eq!(view.primary.as_ref(), Some(origin));
    assert_eq!(&duplicate[origin.span.clone()], "x");

    // A/B identical bytes under distinct snapshot identity stay distinct and
    // an interface from A cannot be linked into B.
    let make = |root: &str| {
        Snapshot::new(
            identity(root),
            "Prelude",
            vec![
                (
                    "Leaf".into(),
                    vec![source_file("lib/leaf.glia", "let value = 1\n")],
                ),
                (
                    "Prelude".into(),
                    vec![source_file("lib/prelude.glia", "let id x = x\n")],
                ),
            ],
        )
        .unwrap()
    };
    let snap_a = make("root-a");
    let graph_a = snap_a.resolve("synthetic-v1", &[]).unwrap();
    let registry_a = registry_for(&graph_a);
    let snap_b = make("root-b");
    let graph_b = snap_b.resolve("synthetic-v1", &[]).unwrap();
    let registry_b = registry_for(&graph_b);
    let leaf_a = graph_a.module("Leaf").unwrap();
    let mut work = 1 << 20;
    let analysis_a = analyze_module(
        &registry_a,
        leaf_a,
        &[],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports_a = analysis_a.module_exports(&mut work).unwrap();
    let interface_a = ModuleInterface::new(&exports_a, &mut work).unwrap();
    let leaf_b = graph_b.module("Leaf").unwrap();
    let mut work = 1 << 20;
    let failure = analyze_module(
        &registry_b,
        leaf_b,
        &[interface_a],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InconsistentAnalysis(_)));
    assert_eq!(
        failure.observation().class,
        glia_frontend::diagnostic::Class::InconsistentAnalysis
    );
    assert_eq!(snap_a.identity().root, "root-a");
    assert_eq!(snap_b.identity().root, "root-b");
}

#[test]
fn imported_polymorphic_scheme_is_freshened_per_use() {
    let prelude = "let identity x = x\n";
    let entry = "let main () = let _ = Prelude::identity 1 in let _ = Prelude::identity () in ()\n";
    let snapshot = Snapshot::new(
        identity("root-poly"),
        "Prelude",
        vec![
            ("Entry".into(), vec![source_file("lib/entry.glia", entry)]),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", prelude)],
            ),
        ],
    )
    .unwrap();
    let site = entry.find("Prelude").unwrap();
    let graph = snapshot
        .resolve(
            "synthetic-v1",
            &[Dependency::new(
                "Entry",
                "Prelude",
                Some(SourceSite::new("lib/entry.glia", site..site + 7)),
            )],
        )
        .unwrap();
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: config(RegisteredSelection::Empty),
        },
        &mut work,
    )
    .unwrap();
    let entry_analysis = set.entry();
    assert_eq!(
        entry_analysis
            .imported("Prelude", "identity")
            .unwrap()
            .member,
        "identity"
    );
}

#[test]
fn command_entry_links_modules_without_extending_ordinary_prefix() {
    let prelude = "let identity x = x\n";
    let schemes = "Option::fold\n";
    let command =
        "let main () = let _ = Prelude::identity 1 in let _ = Prelude::identity () in ()\n";
    let snapshot = Snapshot::new(
        identity("root-command-link"),
        "Prelude",
        vec![(
            "Prelude".into(),
            vec![source_file("lib/prelude.glia", prelude)],
        )],
    )
    .unwrap();
    let graph = snapshot.resolve("synthetic-v1", &[]).unwrap();
    let registry = SourceRegistry::new(
        &graph,
        [
            NonModuleSource::new(NonModuleKind::Entry, "main", command).unwrap(),
            NonModuleSource::new(NonModuleKind::OrdinaryBootstrap, "schemes", schemes).unwrap(),
        ],
        limits(),
    )
    .unwrap();
    let command_slot = non_module_slot(&registry, NonModuleKind::Entry, "main");
    let scheme_slot = non_module_slot(&registry, NonModuleKind::OrdinaryBootstrap, "schemes");
    let prelude_slot = snapshot_slot(&registry, "Prelude", "lib/prelude.glia");
    let prelude_module = graph.module("Prelude").unwrap();
    let mut work = 1 << 20;
    let prelude_analysis = analyze_module(
        &registry,
        prelude_module,
        &[],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = prelude_analysis.module_exports(&mut work).unwrap();
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    let ordinary = [OrdinaryDeclaration {
        kind: OrdinaryKind::OptionFold,
        origin: Origin {
            source: scheme_slot,
            span: 0..12,
        },
    }];
    let mut work = 1 << 20;
    let analysis = analyze_registered_with_modules(
        &registry,
        RegisteredAnalysis {
            command: command_slot,
            prelude: None,
            revision: 9,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: RegisteredSelection::Ordinary(&ordinary),
        },
        &[interface],
        &mut work,
    )
    .unwrap();
    assert_eq!(analysis.revision(), 9);
    assert_eq!(analysis.origin_source(), command_slot);
    let ordinary_item = analysis.ordinaries().next().unwrap();
    assert_eq!(analysis.ordinaries().len(), 1);
    assert!(analysis.ordinary(ordinary_item.id).is_some());
    assert_eq!(ordinary_item.origin, &ordinary[0].origin);
    let imported = analysis.imported("Prelude", "identity").unwrap();
    assert_ne!(ordinary_item.id, imported.binding);
    assert!(analysis.ordinary(imported.binding).is_none());
    assert!(analysis.binding(imported.binding).is_none());
    let (_, origin, _) = analysis.graph().initializer(imported.binding).unwrap();
    assert_eq!(origin.source, prelude_slot);
    let main = analysis.file().definitions().next_back().unwrap();
    let (_, main_origin, _) = analysis.graph().initializer(analysis.entry()).unwrap();
    assert_eq!(main_origin.source, command_slot);
    assert_eq!(main_origin.span, main.binder.span);
}

#[test]
fn imported_apply_scheme_copies_arrow_and_effect_structure() {
    let helpers = "let apply f x = f x\nlet twice x = apply (func n -> n + 1) x\n";
    let entry = "let main () = let _ = Helpers::apply (func n -> n + 1) 1 in let _ = Helpers::twice 2 in ()\n";
    let snapshot = Snapshot::new(
        identity("root-apply"),
        "Prelude",
        vec![
            (
                "Helpers".into(),
                vec![source_file("lib/helpers.glia", helpers)],
            ),
            ("Entry".into(), vec![source_file("lib/entry.glia", entry)]),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let site = entry.find("Helpers").unwrap();
    let graph = snapshot
        .resolve(
            "synthetic-v1",
            &[Dependency::new(
                "Entry",
                "Helpers",
                Some(SourceSite::new("lib/entry.glia", site..site + 7)),
            )],
        )
        .unwrap();
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: config(RegisteredSelection::Empty),
        },
        &mut work,
    )
    .unwrap();
    assert!(set.entry().imported("Helpers", "apply").is_some());
    assert!(set.entry().imported("Helpers", "twice").is_some());
}

#[test]
fn entry_effectful_roots_are_allowed_and_keep_definition_order() {
    let entry_source = "let root = perform emit 1\nlet main () = root\n";
    let snapshot = Snapshot::new(
        identity("root-entry-effect"),
        "Prelude",
        vec![
            (
                "Entry".into(),
                vec![source_file("lib/entry.glia", entry_source)],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let graph = snapshot.resolve("synthetic-v1", &[]).unwrap();
    let prelude_record = NonModuleSource::new(
        NonModuleKind::Prelude,
        "ops",
        "operation emit : i32 -> unit !{output}",
    )
    .unwrap();
    let registry = SourceRegistry::new(&graph, [prelude_record], limits()).unwrap();
    let prelude_slot = non_module_slot(&registry, NonModuleKind::Prelude, "ops");
    let mut work = 1 << 20;
    let set = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: ModuleAnalysisConfig {
                revision: 1,
                planning: Planning::Guarded,
                retention: Retention::Conservative,
                prelude: Some(prelude_slot),
                selection: RegisteredSelection::Empty,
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
fn module_exports_and_interface_work_cutoffs_retry_exactly() {
    let snapshot = snapshot("root-cutoff");
    let graph = resolved(&snapshot);
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let analysis = analyze_module(
        &registry,
        graph.module("Prelude").unwrap(),
        &[],
        config(RegisteredSelection::Empty),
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

    // ModuleInterface revalidation has its own exact work cutoff and retry.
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

#[test]
#[allow(clippy::result_large_err)]
fn module_analysis_work_cutoff_and_retry_are_exact() {
    let snapshot = snapshot("root-analyze-cutoff");
    let graph = resolved(&snapshot);
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let prelude_analysis = analyze_module(
        &registry,
        graph.module("Prelude").unwrap(),
        &[],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = prelude_analysis.module_exports(&mut work).unwrap();
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    let leaf = graph.module("Leaf").unwrap();
    let check = |budget: u32| {
        let mut work = budget;
        analyze_module(
            &registry,
            leaf,
            std::slice::from_ref(&interface),
            config(RegisteredSelection::Empty),
            &mut work,
        )
    };
    let mut probe = 1u32;
    while probe < 1 << 20 && check(probe).is_err() {
        probe *= 2;
    }
    let mut low = probe / 2;
    let mut high = probe;
    while low + 1 < high {
        let mid = low + (high - low) / 2;
        if check(mid).is_ok() {
            high = mid;
        } else {
            low = mid;
        }
    }
    assert_eq!(
        check(low).err(),
        Some(Failure::Resource(glia_frontend::types::Error::WorkLimit))
    );
    let first = check(high).unwrap();
    let second = check(high).unwrap();
    let mut work = 1 << 16;
    let a = first.module_exports(&mut work).unwrap();
    let b = second.module_exports(&mut work).unwrap();
    assert_eq!(a.module(), b.module());
    assert_eq!(a.files(), b.files());
    assert_eq!(a.len(), b.len());
    for (left, right) in a.exports().iter().zip(b.exports()) {
        assert_eq!(left.name, right.name);
        assert_eq!(left.kind, right.kind);
        assert_eq!(left.origin, right.origin);
        assert_eq!(left.declaration, right.declaration);
        assert_eq!(left.evidence, right.evidence);
    }

    // Duplicate explicit interfaces reject deterministically.
    let mut work = 1 << 20;
    let exports_a = prelude_analysis.module_exports(&mut work).unwrap();
    let interface_a = ModuleInterface::new(&exports_a, &mut work).unwrap();
    let exports_b = prelude_analysis.module_exports(&mut work).unwrap();
    let interface_b = ModuleInterface::new(&exports_b, &mut work).unwrap();
    let duplicate = analyze_module(
        &registry,
        leaf,
        &[interface_a, interface_b],
        config(RegisteredSelection::Empty),
        &mut work,
    );
    assert_eq!(duplicate.err(), Some(Failure::InvalidHandle));
}

#[test]
fn cross_snapshot_interface_and_zero_export_evidence_reject() {
    // A and B registries keep distinct snapshot identities; a B consumer
    // cannot link an A interface even with identical source bytes.
    let make = |root: &str| {
        Snapshot::new(
            identity(root),
            "Prelude",
            vec![
                (
                    "Empty".into(),
                    vec![source_file("lib/empty.glia", "let _ = 1\n")],
                ),
                (
                    "Entry".into(),
                    vec![source_file("lib/entry.glia", "let main () = ()\n")],
                ),
                (
                    "Prelude".into(),
                    vec![source_file("lib/prelude.glia", "let id x = x\n")],
                ),
            ],
        )
        .unwrap()
    };
    let snap_a = make("root-zero-a");
    let graph_a = snap_a.resolve("synthetic-v1", &[]).unwrap();
    let registry_a = registry_for(&graph_a);
    let snap_b = make("root-zero-b");
    let graph_b = snap_b.resolve("synthetic-v1", &[]).unwrap();
    let registry_b = registry_for(&graph_b);
    let mut work = 1 << 20;
    let empty_analysis = analyze_module(
        &registry_a,
        graph_a.module("Empty").unwrap(),
        &[],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = empty_analysis.module_exports(&mut work).unwrap();
    assert!(exports.is_empty());
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    let mut work = 1 << 20;
    let failure = analyze_module(
        &registry_b,
        graph_b.module("Entry").unwrap(),
        &[interface],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InconsistentAnalysis(_)));

    // Same snapshot identity but missing producer evidence: an empty export
    // interface still validates its module file evidence.
    let producer_snapshot = Snapshot::new(
        identity("root-zero-missing"),
        "Prelude",
        vec![
            (
                "Empty".into(),
                vec![source_file("lib/empty.glia", "let _ = 1\n")],
            ),
            (
                "Entry".into(),
                vec![source_file("lib/entry.glia", "let main () = ()\n")],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let producer_graph = producer_snapshot.resolve("synthetic-v1", &[]).unwrap();
    let producer = registry_for(&producer_graph);
    let missing_snapshot = Snapshot::new(
        identity("root-zero-missing"),
        "Prelude",
        vec![
            (
                "Entry".into(),
                vec![source_file("lib/entry.glia", "let main () = ()\n")],
            ),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let missing_graph = missing_snapshot.resolve("synthetic-v1", &[]).unwrap();
    let missing = registry_for(&missing_graph);
    let mut work = 1 << 20;
    let empty_analysis = analyze_module(
        &producer,
        producer_graph.module("Empty").unwrap(),
        &[],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .unwrap();
    let mut work = 1 << 16;
    let exports = empty_analysis.module_exports(&mut work).unwrap();
    let interface = ModuleInterface::new(&exports, &mut work).unwrap();
    let mut work = 1 << 20;
    let failure = analyze_module(
        &missing,
        missing_graph.module("Entry").unwrap(),
        &[interface],
        config(RegisteredSelection::Empty),
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::InconsistentAnalysis(_)));
}

#[test]
fn imported_weak_exports_share_one_type_handle_across_exports() {
    let helpers = "let keep a x = x\nlet weak = keep 0\nlet read = weak\n";
    let entry = "let main () = let _ = Helpers::weak 1 in let _ = Helpers::read () in ()\n";
    let snapshot = Snapshot::new(
        identity("root-weak-share"),
        "Prelude",
        vec![
            (
                "Helpers".into(),
                vec![source_file("lib/helpers.glia", helpers)],
            ),
            ("Entry".into(), vec![source_file("lib/entry.glia", entry)]),
            (
                "Prelude".into(),
                vec![source_file("lib/prelude.glia", "let id x = x\n")],
            ),
        ],
    )
    .unwrap();
    let site = entry.find("Helpers").unwrap();
    let graph = snapshot
        .resolve(
            "synthetic-v1",
            &[Dependency::new(
                "Entry",
                "Helpers",
                Some(SourceSite::new("lib/entry.glia", site..site + 7)),
            )],
        )
        .unwrap();
    let registry = registry_for(&graph);
    let mut work = 1 << 20;
    let failure = analyze_with_modules(
        &registry,
        &graph,
        ModuleSelection {
            entry: "Entry",
            config: config(RegisteredSelection::Empty),
        },
        &mut work,
    )
    .err()
    .unwrap();
    assert!(matches!(failure, Failure::Mismatch { .. }), "{failure:?}");
}
