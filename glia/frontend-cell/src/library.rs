//! Ordinary FHS standard-library source loading for one command compilation.
use crate::prelude::{ordinary_declarations, OPERATIONS, ORDINARY_SOURCE};
use glia_frontend::analysis::{
    analyze_sources_with_graph, Failure, Retention, SourceAnalysis, SourceSelection,
};
use glia_frontend::command;
use glia_frontend::source::{resolve_modules, FhsLibrary, ResolveError, SourceLimits, SourceTable};
use glia_frontend::types::Planning;

const LIMITS: SourceLimits = SourceLimits::new(64, 64 * 1024, 256 * 1024);

fn resolve_error(error: ResolveError<String>, command: u32, revision: u32) -> Vec<u8> {
    match error {
        ResolveError::Parse { slot, diagnostic } => super::diagnostic::check(Failure::Parse {
            revision: if slot == command { revision } else { slot },
            diagnostic,
        }),
        other => super::diagnostic::source(other),
    }
}

pub(super) fn compile(
    library: &FhsLibrary,
    source: &str,
    revision: u32,
    work: &mut u32,
    plan: command::SpecializationLimits,
    emit: command::Limits,
) -> Result<String, Vec<u8>> {
    let mut sources = SourceTable::new(LIMITS);
    let command = sources.push(source).map_err(super::diagnostic::source)?;
    let prelude = sources
        .push(OPERATIONS.source)
        .map_err(super::diagnostic::source)?;
    let ordinary = sources
        .push(ORDINARY_SOURCE)
        .map_err(super::diagnostic::source)?;
    let declarations = ordinary_declarations(ordinary);
    let graph = resolve_modules(&mut sources, &[command], |name| library.load(name))
        .map_err(|error| resolve_error(error, command, revision))?;
    let analysis = analyze_sources_with_graph(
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
        work,
    )
    .map_err(super::diagnostic::check)?;
    command::core_wat(&analysis, work, plan, emit).map_err(super::diagnostic::lower)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{EMIT, PLAN, WORK};

    const ECHO: &str = include_str!("../../../tests/glia/conformance/m1/echo-byte.glia");

    #[test]
    fn fhs_library_path_preserves_bootstrap_entries_and_reports_lowering_boundary() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("Leaf.glia"), "let value = 1\n").unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();

        for source in [
            "let main () = ()",
            "let main () = let _ = Byte::of_i32 65 in ()",
            ECHO,
        ] {
            let mut work = WORK;
            let compiled = compile(&library, source, 1, &mut work, PLAN, EMIT).unwrap();
            assert!(compiled.contains("(module"), "{compiled}");
        }

        let mut work = WORK;
        let diagnostic = compile(
            &library,
            "let main () = let _ = Leaf::value in ()",
            1,
            &mut work,
            PLAN,
            EMIT,
        )
        .unwrap_err();
        let diagnostic = String::from_utf8(diagnostic).unwrap();
        assert!(
            diagnostic.contains("IR") && diagnostic.contains("InconsistentAnalysis"),
            "{diagnostic}"
        );
    }

    #[test]
    fn fhs_library_reports_missing_malformed_and_source_owned_names() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("Broken.glia"), "let value = ").unwrap();
        std::fs::write(directory.path().join("Option.glia"), "let fold x = x\n").unwrap();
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
        .unwrap_err();
        let program = String::from_utf8(program).unwrap();
        assert!(
            program.contains("InconsistentAnalysis") && !program.contains("IR Unsupported"),
            "{program}"
        );
        std::fs::write(directory.path().join("Option.glia"), "let other x = x\n").unwrap();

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
}
