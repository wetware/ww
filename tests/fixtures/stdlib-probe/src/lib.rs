//! Installed effective-FHS directory enumeration probe for qualification only.
use glia_frontend::source::{FhsLibrary, LIBRARY_ENV};

wit_bindgen::generate!({
    inline: r#"
        package wasi:cli@0.3.0;
        interface run { run: async func() -> result; }
        world stdlib-probe { export run; }
    "#,
    generate_all,
});

struct Probe;

impl exports::wasi::cli::run::Guest for Probe {
    async fn run() -> Result<(), ()> {
        let root = std::env::var(LIBRARY_ENV).unwrap();
        let library = FhsLibrary::from_env().unwrap().unwrap();
        let names = library.module_names().unwrap();
        let mut work = 1 << 20;
        let alpha = library.module_exports("alpha", &mut work).unwrap();
        let removed = library.load("removed").unwrap().is_some();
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
