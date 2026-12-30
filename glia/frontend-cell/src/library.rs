//! Ordinary FHS standard-library source loading for one command compilation.
use crate::prelude::{operation_declarations, ordinary_declarations, OPERATIONS, ORDINARY_SOURCE};
use glia_frontend::analysis::{
    analyze_sources_with_graph_with_contracts, Retention, SourceAnalysis, SourceSelection,
};
use glia_frontend::command;
use glia_frontend::lookup::MODULE_LIMITS;
use glia_frontend::source::{resolve_modules, FhsLibrary, ResolveError, SourceTable};
use glia_frontend::types::Planning;

pub(super) fn compile(
    library: &FhsLibrary,
    source: &str,
    revision: u32,
    work: &mut u32,
    plan: command::SpecializationLimits,
    emit: command::Limits,
) -> Result<String, Vec<u8>> {
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let command = sources
        .push_command(source)
        .map_err(super::diagnostic::source)?;
    let prelude = sources
        .push_auxiliary(OPERATIONS.source)
        .map_err(super::diagnostic::source)?;
    let ordinary = sources
        .push_auxiliary(ORDINARY_SOURCE)
        .map_err(super::diagnostic::source)?;
    let declarations = ordinary_declarations(ordinary);
    let contracts = operation_declarations(prelude);
    let resolved = resolve_modules(&mut sources, &[command], |name, limit| {
        library.load_within(name, limit)
    });
    let graph = match resolved {
        Ok(graph) => graph,
        Err(error) => {
            let context = super::diagnostic::Context::new(&sources, command, revision);
            return Err(match error {
                ResolveError::Parse { origin, diagnostic } => context.parse(&origin, &diagnostic),
                other => context.source(other),
            });
        }
    };
    let context = super::diagnostic::Context::new(&sources, command, revision);
    let analysis = analyze_sources_with_graph_with_contracts(
        &sources,
        &graph,
        SourceAnalysis {
            command,
            prelude: Some(prelude),
            revision,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            selection: SourceSelection::Ordinary(&declarations),
        },
        &contracts,
        work,
    )
    .map_err(|error| context.check(error))?;
    #[cfg(all(feature = "measure", target_arch = "wasm32"))]
    super::meter::checked(*work);
    command::core_wat(&analysis, work, plan, emit).map_err(|error| context.lower(error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{EMIT, PLAN, WORK};

    const ECHO: &str = include_str!("../../../tests/glia/conformance/m1/echo-byte.glia");

    #[test]
    fn fhs_library_path_lowers_imports_and_preserves_bootstrap_entries() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("Leaf.glia"), "pub let value = 1\n").unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();

        for source in [
            "let main () = ()",
            "let main () = let _ = Byte::of_i32 65 in ()",
            include_str!("../../frontend/tests/fixtures/emission/byte-access.glia"),
            ECHO,
        ] {
            let mut work = WORK;
            let compiled = compile(&library, source, 1, &mut work, PLAN, EMIT).unwrap();
            assert!(compiled.contains("(module"), "{compiled}");
        }

        let mut work = WORK;
        let wat = compile(
            &library,
            "let main () = let _ = Leaf::value in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap();
        assert!(wat.contains("i32.const 1"));
    }

    #[test]
    fn fhs_library_reports_missing_malformed_and_source_owned_names() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("Broken.glia"), "let value = ").unwrap();
        std::fs::write(directory.path().join("Option.glia"), "pub let fold x = x\n").unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();

        let mut work = WORK;
        let program = compile(
            &library,
            "let main () = let _ = Option::fold 1 in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap();
        assert!(program.contains("i32.const 1"));
        std::fs::write(
            directory.path().join("Option.glia"),
            "pub let other x = x\n",
        )
        .unwrap();

        let mut work = WORK;
        let missing = compile(
            &library,
            "let main () = let _ = Missing::value in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap_err();
        assert!(
            String::from_utf8(missing).unwrap().contains("Unsupported"),
            "missing module must not use an embedded replacement"
        );

        let mut work = WORK;
        let malformed = compile(
            &library,
            "let main () = let _ = Broken::value in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap_err();
        assert!(
            String::from_utf8(malformed).unwrap().contains("parse"),
            "malformed module source must fail without fallback"
        );

        // The effective source module owns Option::fold. Its missing member
        // does not silently revive the bootstrap declaration of that spelling.
        let mut work = WORK;
        let shadowed = compile(
            &library,
            "let main () = let _ = Option::fold 1 in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap_err();
        let shadowed = String::from_utf8(shadowed).unwrap();
        assert!(shadowed.contains("Unsupported"), "{shadowed}");
    }

    #[test]
    fn linked_primitive_aliases_require_real_calls_and_keep_producer_diagnostics() {
        let directory = tempfile::tempdir().unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
        let base = directory.path().join("Base.glia");
        std::fs::write(&base, "pub let convert = Byte::of_i32").unwrap();
        std::fs::write(
            directory.path().join("Bridge.glia"),
            "pub let make = Base::convert",
        )
        .unwrap();
        let compile = |source| {
            let mut work = WORK;
            compile(&library, source, 1, &mut work, PLAN, EMIT)
                .map_err(|d| String::from_utf8(d).unwrap())
        };
        let source = "let main () = let _ = Bridge::make 42 in ()";
        compile(source).unwrap();
        let unused =
            compile("let unused = Byte::of_i32 let main () = let _ = Bridge::make 42 in ()")
                .unwrap_err();
        assert!(unused.contains("IR Unsupported"), "{unused}");
        let alias = "let unused = Base::convert let main () = let _ = Bridge::make 42 in ()";
        let unused = compile(alias).unwrap_err();
        assert!(unused.contains("IR Unsupported 13..26"), "{unused}");
        compile("let used = Bridge::make let main () = let _ = used 42 in ()").unwrap();
        std::fs::write(&base, "pub let convert n = let f = Byte::of_i32 in n").unwrap();
        let unused = compile(source).unwrap_err();
        assert!(
            unused.contains("Base.glia") && unused.contains("IR Unsupported"),
            "{unused}"
        );
    }

    fn legacy_compile(source: &str) -> Result<String, Vec<u8>> {
        let mut work = WORK;
        let analysis = crate::prelude::analyze(source, 1, &mut work, Planning::Guarded)
            .map_err(crate::diagnostic::check)?;
        command::core_wat(&analysis, &mut work, PLAN, EMIT).map_err(crate::diagnostic::lower)
    }

    #[test]
    fn command_diagnostics_match_legacy_and_command_allowance_is_independent() {
        let directory = tempfile::tempdir().unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
        for source in [
            "let main () =",
            "let main () = let _ = missing in ()",
            "let main () = perform IO::write_i32 7",
        ] {
            let legacy = legacy_compile(source).unwrap_err();
            let mut work = WORK;
            let current = compile(&library, source, 1, &mut work, PLAN, EMIT).unwrap_err();
            assert_eq!(current, legacy, "{source}");
        }

        let base = "let main () = ()";
        let source = format!("{base}{}", " ".repeat(65_537 - base.len()));
        assert_eq!(source.len(), 65_537);
        let mut work = WORK;
        let compiled = compile(&library, &source, 1, &mut work, PLAN, EMIT).unwrap();
        assert!(compiled.contains("(module"), "{compiled}");
    }

    #[test]
    fn fhs_module_diagnostics_identify_paths_and_spans() {
        let directory = tempfile::tempdir().unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
        std::fs::write(directory.path().join("Broken.glia"), "let value = ").unwrap();
        let mut work = WORK;
        let malformed = compile(
            &library,
            "let main () = let _ = Broken::value in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap_err();
        let malformed = String::from_utf8(malformed).unwrap();
        assert!(
            malformed.contains("frontend module lib/glia/stdlib/Broken.glia parse Syntax 12..12"),
            "{malformed}"
        );
        assert!(!malformed.contains("revision 3"), "{malformed}");

        std::fs::write(directory.path().join("Bad.glia"), "let value = missing\n").unwrap();
        let mut work = WORK;
        let unresolved = compile(
            &library,
            "let main () = let _ = Bad::value in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap_err();
        let unresolved = String::from_utf8(unresolved).unwrap();
        assert!(
            unresolved.contains("frontend module lib/glia/stdlib/Bad.glia check Unresolved 12..19"),
            "{unresolved}"
        );
    }

    #[test]
    fn malformed_or_wrapper_operation_module_does_not_break_perform() {
        let directory = tempfile::tempdir().unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
        let source = "let main () = perform IO::write_string \"hi\"";
        std::fs::write(directory.path().join("IO.glia"), "let bad = ").unwrap();
        let mut work = WORK;
        let compiled = compile(&library, source, 1, &mut work, PLAN, EMIT).unwrap();
        assert!(compiled.contains("(module"), "{compiled}");

        std::fs::write(
            directory.path().join("IO.glia"),
            "pub let print x = perform IO::write_string x\n",
        )
        .unwrap();
        let mut work = WORK;
        let wrapper = compile(
            &library,
            "let main () = IO::print \"hi\"",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap();
        assert!(wrapper.contains("write"));
    }

    #[test]
    fn fhs_module_source_budget_bounds_exact_and_over_limit_files() {
        let directory = tempfile::tempdir().unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();
        let metadata = "Leaf".len() + "lib/glia/stdlib/Leaf.glia".len();
        let exact = 64 * 1024 - metadata;
        let mut text = "pub let value = 1\n".to_string();
        text.push_str(&" ".repeat(exact - text.len()));
        assert_eq!(text.len(), exact);
        std::fs::write(directory.path().join("Leaf.glia"), &text).unwrap();
        let source = "let main () = let _ = Leaf::value in ()";
        let mut work = WORK;
        let accepted = compile(&library, source, 1, &mut work, PLAN, EMIT).unwrap();
        assert!(accepted.contains("i32.const 1"));

        text.push(' ');
        std::fs::write(directory.path().join("Leaf.glia"), &text).unwrap();
        let mut work = WORK;
        let over = compile(&library, source, 1, &mut work, PLAN, EMIT).unwrap_err();
        let over = String::from_utf8(over).unwrap();
        assert!(
            over.contains("source bytes exceeds limit 65536: observed 65537"),
            "{over}"
        );
    }
}
