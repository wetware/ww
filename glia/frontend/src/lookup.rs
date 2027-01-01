//! Shared read-only module lookup built on the existing FHS source loader,
//! resolver and checked module exports. No evaluation, initializer execution,
//! session mutation or separate inventory exists here.
use crate::analysis::{
    analyze_with_modules_with_contracts, ExportKind, Failure, ModuleAnalysisConfig,
    ModuleSelection, OperationDeclaration, OrdinaryDeclaration, Retention, SourceSelection,
    Visibility,
};
use crate::ir::{
    library_declarations_at, library_operation_declarations_at, library_operations_source,
    library_ordinary_source,
};
use crate::source::{
    resolve_module, FhsLibrary, ResolveError, SourceError, SourceLimits, SourceTable,
};
use crate::types::{Error, Planning};
use std::fmt;

/// Source bounds used by the command compiler and this shared module lookup.
pub const MODULE_LIMITS: SourceLimits = SourceLimits::new(64, 64 * 1024, 256 * 1024);

/// Bootstrap a bounded module source table for lookup or shell admission.
/// Resolve modules into this table before checking against the paired prelude.
pub fn library_sources() -> Result<(SourceTable, LibraryPrelude), SourceError> {
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let operations = sources.push_auxiliary(library_operations_source())?;
    let ordinary = sources.push_auxiliary(library_ordinary_source())?;
    Ok((
        sources,
        LibraryPrelude {
            operations,
            declarations: library_declarations_at(ordinary),
            contracts: library_operation_declarations_at(operations),
        },
    ))
}

/// Ordinary declarations and operation contracts anchored to the source slots
/// allocated by [`library_sources`].
pub struct LibraryPrelude {
    operations: u32,
    declarations: [OrdinaryDeclaration; crate::ir::SITE_COUNT],
    contracts: [OperationDeclaration; 3],
}

impl LibraryPrelude {
    pub fn config(&self, revision: u32) -> ModuleAnalysisConfig<'_> {
        ModuleAnalysisConfig {
            revision,
            planning: Planning::Guarded,
            retention: Retention::Conservative,
            prelude: Some(self.operations),
            selection: SourceSelection::Ordinary(&self.declarations),
        }
    }

    pub fn contracts(&self) -> &[OperationDeclaration] {
        &self.contracts
    }
}

/// One checked public export. `arity` counts declared parameters for a
/// function and is zero for values, aliases, types and constructors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleExport {
    pub name: String,
    pub kind: ExportKind,
    pub arity: usize,
}

/// Checked visible exports for one named standard-library module in source
/// order. The list is never prefix-truncated: callers must filter their
/// completion prefix before applying response bounds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedModuleExports {
    pub module: String,
    pub exports: Vec<VisibleExport>,
}

/// Existing parse or check failure with the compiler-local source table kept
/// alive so callers can map origin slots to module paths and spans.
#[derive(Debug)]
pub struct ModuleCheckError {
    pub failure: Failure,
    pub sources: SourceTable,
}

/// Failure to resolve or check one module through the shared lookup.
#[derive(Debug)]
pub enum ModuleLookupError {
    Resolve(ResolveError<String>),
    Check(ModuleCheckError),
}

impl ModuleLookupError {
    /// True when an explicit source or checker resource bound stopped lookup,
    /// or a provider I/O or grant failure may have hidden source. Callers can
    /// report an incomplete/truncated answer instead of treating this as a
    /// definitive language rejection. Language, parse and resolution
    /// diagnostics return false.
    pub fn is_incomplete(&self) -> bool {
        match self {
            Self::Resolve(ResolveError::Source(_)) => true,
            Self::Resolve(ResolveError::Parse { diagnostic, .. }) => matches!(
                diagnostic.kind,
                crate::DiagnosticKind::SourceLimit
                    | crate::DiagnosticKind::TokenLimit
                    | crate::DiagnosticKind::AllocationFailure
            ),
            Self::Resolve(ResolveError::Provider(_)) => true,
            Self::Resolve(_) => false,
            Self::Check(error) => error.failure.is_resource(),
        }
    }
}

impl fmt::Display for ModuleLookupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolve(error) => error.fmt(formatter),
            Self::Check(error) => write!(formatter, "module check failed: {:?}", error.failure),
        }
    }
}

impl FhsLibrary {
    /// Resolve one named module and its transitive dependencies, check them
    /// without running initializers, and return the entry module's visible
    /// public exports in source order. Every failure preserves the existing
    /// resolver or checker diagnostic data and module source paths. Callers
    /// must filter their completion prefix before applying response bounds.
    /// A checker resource bound returns an error with
    /// [`ModuleLookupError::is_incomplete`] true.
    #[allow(
        clippy::result_large_err,
        reason = "preserve the existing checker failure and owning source table without boxing diagnostic state"
    )]
    pub fn module_exports(
        &self,
        module: &str,
        work: &mut u32,
    ) -> Result<CheckedModuleExports, ModuleLookupError> {
        let (mut sources, prelude) = library_sources()
            .map_err(|error| ModuleLookupError::Resolve(ResolveError::Source(error)))?;
        let mut resource = None;
        let graph = resolve_module(&mut sources, module, |name, limit| {
            self.load_for_lookup(name, limit, &mut resource)
        })
        .map_err(|error| {
            ModuleLookupError::Resolve(resource.map_or(error, ResolveError::Source))
        })?;
        let result = (|| -> Result<CheckedModuleExports, Failure> {
            let set = analyze_with_modules_with_contracts(
                &sources,
                &graph,
                ModuleSelection {
                    entry: module,
                    config: prelude.config(1),
                },
                prelude.contracts(),
                work,
            )?;
            let entry = set.entry();
            let checked = entry.module_exports(work)?;
            let declarations = entry.type_declarations();
            let public_types = checked.types().public_types().count();
            let constructors = checked.types().public_constructors().count();
            let mut ordered = Vec::new();
            ordered
                .try_reserve_exact(checked.exports().len() + public_types + constructors)
                .map_err(|_| Failure::Resource(Error::Allocation))?;
            for export in checked.exports() {
                if export.visibility != Visibility::Public {
                    continue;
                }
                let arity = entry
                    .parameters(export.binding)
                    .map_or(0, |parameters| parameters.len());
                ordered.push((
                    export.origin.span.start,
                    VisibleExport {
                        name: export.name.clone(),
                        kind: export.kind,
                        arity,
                    },
                ));
            }
            for (name, id, _arity, _visibility) in checked.types().public_types() {
                let start = declarations
                    .iter()
                    .find(|declaration| declaration.id == id)
                    .map_or(0, |declaration| declaration.origin.span.start);
                ordered.push((
                    start,
                    VisibleExport {
                        name: name.to_owned(),
                        kind: ExportKind::Type,
                        arity: 0,
                    },
                ));
            }
            for constructor in checked.types().public_constructors() {
                ordered.push((
                    constructor.origin.span.start,
                    VisibleExport {
                        name: constructor.name.clone(),
                        kind: ExportKind::Constructor,
                        arity: 0,
                    },
                ));
            }
            ordered.sort_by_key(|(start, _)| *start);
            let mut exports = Vec::new();
            exports
                .try_reserve_exact(ordered.len())
                .map_err(|_| Failure::Resource(Error::Allocation))?;
            exports.extend(ordered.into_iter().map(|(_, export)| export));
            Ok(CheckedModuleExports {
                module: module.to_owned(),
                exports,
            })
        })();
        result.map_err(|failure| ModuleLookupError::Check(ModuleCheckError { failure, sources }))
    }
}
