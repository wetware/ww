//! Installed effective-FHS directory enumeration probe for qualification only.
use glia_frontend::{
    analysis::{analyze_sources_with_graph, Retention, SourceAnalysis, SourceSelection},
    lookup::MODULE_LIMITS,
    source::{resolve_modules, FhsLibrary, SourceTable, LIBRARY_ENV},
    types::Planning,
};

wit_bindgen::generate!({
    inline: r#"
        package wasi:cli@0.3.0;
        interface run { run: async func() -> result; }
        world stdlib-probe { export run; }
    "#,
    generate_all,
});

struct Probe;

// Exercise command discovery independently of completion. Check the producer
// binding and its source without executing any definition.
fn check_import(library: &FhsLibrary, name: &str, member: &str, present: bool) {
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let command = sources
        .push(format!("let main () = let _ = {name}::{member} in ()"))
        .unwrap();
    let graph = resolve_modules(&mut sources, &[command], |n, limit| {
        library.load_within(n, limit)
    })
    .unwrap();
    assert_eq!(graph.module(name).is_some(), present);
    if !present {
        return;
    }
    let mut work = 1 << 20;
    let root = analyze_sources_with_graph(
        &sources,
        &graph,
        SourceAnalysis {
            command,
            revision: 1,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            prelude: None,
            selection: SourceSelection::Empty,
        },
        &mut work,
    )
    .unwrap();
    let import = root.imported(name, member).unwrap();
    let producer = root
        .resolve_import(&root, import.binding, &mut work)
        .unwrap()
        .unwrap();
    let (_, origin, _) = producer
        .analysis
        .graph()
        .initializer(producer.binding)
        .unwrap();
    assert_eq!(producer.analysis.source_text(origin), Some(member));
    assert_eq!(producer.analysis.module_identity(), graph.module(name));
}

impl exports::wasi::cli::run::Guest for Probe {
    async fn run() -> Result<(), ()> {
        let root = std::env::var(LIBRARY_ENV).unwrap();
        let library = FhsLibrary::from_env().unwrap().unwrap();
        let names = library.module_names().unwrap();
        let mut work = 1 << 20;
        let alpha = library.module_exports("alpha", &mut work).unwrap();
        let removed = library.load("removed").unwrap().is_some();
        check_import(&library, "alpha", &alpha.exports[0].name, true);
        check_import(&library, "removed", "removed", removed);
        eprintln!(
            "STDLIB_PROBE env={root} entries={} alpha={} removed={removed}",
            names.join(","),
            alpha.exports[0].name,
        );
        // Stop the compiler pipeline after the observation.
        Err(())
    }
}

export!(Probe);
