//! Ordinary FHS standard-library source loading for one command compilation.
use crate::prelude::{ordinary_declarations, OPERATIONS, ORDINARY_SOURCE};
use glia_frontend::analysis::{
    analyze_sources_with_graph, Failure, Retention, SourceAnalysis, SourceSelection,
};
use glia_frontend::command;
use glia_frontend::source::{resolve_modules, FhsLibrary, ResolveError, SourceLimits, SourceTable};
use glia_frontend::types::Planning;

const LIMITS: SourceLimits = SourceLimits::new(64, 64 * 1024, 256 * 1024);

fn resolve_error(error: ResolveError<String>) -> Vec<u8> {
    match error {
        ResolveError::Parse { slot, diagnostic } => super::diagnostic::check(Failure::Parse {
            revision: slot,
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
        .map_err(resolve_error)?;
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

    #[test]
    fn fhs_library_path_resolves_modules_and_reports_lowering_boundary() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("Leaf.glia"), "let value = 1\n").unwrap();
        let library = FhsLibrary::new(directory.path().to_str().unwrap()).unwrap();

        let mut work = WORK;
        let compiled = compile(&library, "let main () = ()", 1, &mut work, PLAN, EMIT).unwrap();
        assert!(compiled.contains("(module"), "{compiled}");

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
}
