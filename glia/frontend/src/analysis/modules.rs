//! Per-module checking over shared compiler source storage and explicit
//! validated interface linking. No global cross-module inference graph exists:
//! each module analysis owns its graph and imports only copied interface schemes.
use super::{
    analyze_sources_with_modules_with_contracts, check, validate_source_observation,
    validate_source_selection, Analysis, AnalysisMeta, BindingKind, Failure, OperationDeclaration,
    Problem, Retention, SourceAnalysis, SourceSelection,
};
use crate::source::{span_in_bounds, ModuleGraph, ModuleIdentity, SourceTable};
use crate::types::{self, BindingId, Error, Graph, Initializer, Judgment, Origin, Planning};
use crate::{Definition, Expr, Expression, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Public,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Function,
    Value,
    Alias,
    /// A public type name, including an opaque type whose constructors stay private.
    Type,
    /// A public constructor of a non-opaque public type.
    Constructor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleFile {
    pub slot: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleExport {
    pub name: String,
    pub binding: BindingId,
    pub origin: Origin,
    pub declaration: Span,
    pub kind: ExportKind,
    pub visibility: Visibility,
    pub initializer: Initializer,
    pub judgment: Judgment,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleInitializer {
    pub name: Option<String>,
    pub binding: BindingId,
    pub origin: Origin,
    pub declaration: Span,
    pub judgment: Judgment,
}

/// A module exposes names only from its own public declarations.
/// Dependencies supply identity and equality through re-exported values.
#[derive(Clone)]
pub struct ModuleTypes {
    pub(super) direct: Option<super::Families>,
    dependencies: Option<std::sync::Arc<Vec<super::Families>>>,
}

impl ModuleTypes {
    pub(super) fn groups(&self) -> impl Iterator<Item = &super::Families> {
        self.direct
            .iter()
            .chain(self.dependencies.iter().flat_map(|groups| groups.iter()))
    }

    /// Importers can name opaque types, but cannot inspect their constructors.
    pub fn public_types(
        &self,
    ) -> impl Iterator<Item = (&str, types::DeclarationId, usize, types::TypeVisibility)> {
        self.direct
            .iter()
            .flat_map(|g| g.iter())
            .filter(|d| d.visibility != types::TypeVisibility::Private)
            .map(|d| (d.name.as_str(), d.id, d.arity(), d.visibility))
    }

    pub fn public_constructors(&self) -> impl Iterator<Item = &types::ConstructorDeclaration> {
        self.direct
            .iter()
            .flat_map(|g| g.iter())
            .filter(|d| d.visibility == types::TypeVisibility::Public)
            .flat_map(|d| d.constructors.iter())
    }
}

/// Ordered, bounded indexed export observation for one checked module.
pub struct ModuleExports<'a> {
    pub(super) types: ModuleTypes,
    module: ModuleIdentity,
    sources: &'a SourceTable,
    source: &'a Graph,
    files: Vec<ModuleFile>,
    exports: Vec<ModuleExport>,
    initializers: Vec<ModuleInitializer>,
}

impl<'a> ModuleExports<'a> {
    pub fn module(&self) -> &ModuleIdentity {
        &self.module
    }

    pub fn files(&self) -> &[ModuleFile] {
        &self.files
    }

    pub fn len(&self) -> usize {
        self.exports.len()
    }

    pub fn is_empty(&self) -> bool {
        self.exports.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&ModuleExport> {
        self.exports.get(index)
    }

    pub fn types(&self) -> &ModuleTypes {
        &self.types
    }

    pub fn exports(&self) -> &[ModuleExport] {
        &self.exports
    }

    pub fn initializers(&self) -> &[ModuleInitializer] {
        &self.initializers
    }
}

/// Validated explicit module interface used for linking imports.
pub struct ModuleInterface<'a> {
    pub(super) types: ModuleTypes,
    module: ModuleIdentity,
    sources: &'a SourceTable,
    source: &'a Graph,
    files: Vec<ModuleFile>,
    exports: Vec<ModuleExport>,
    impure: Option<Origin>,
}

impl<'a> ModuleInterface<'a> {
    pub fn module(&self) -> &ModuleIdentity {
        &self.module
    }

    pub fn files(&self) -> &[ModuleFile] {
        &self.files
    }

    pub fn types(&self) -> &ModuleTypes {
        &self.types
    }

    pub fn exports(&self) -> &[ModuleExport] {
        &self.exports
    }

    pub fn len(&self) -> usize {
        self.exports.len()
    }

    pub fn is_empty(&self) -> bool {
        self.exports.is_empty()
    }

    /// First top-level initializer whose evaluation row is not proved empty.
    pub fn purity_violation(&self) -> Option<&Origin> {
        self.impure.as_ref()
    }
}

pub(crate) struct LinkedExport {
    // The exported binding before scheme transfer. Keep aliases intact.
    pub(super) producer: BindingId,
    pub(super) name: String,
    pub(super) binding: BindingId,
    pub(super) origin: Origin,
}

pub(crate) struct LinkedModule {
    pub(super) types: ModuleTypes,
    pub(super) module: String,
    pub(super) exports: Vec<LinkedExport>,
}

pub(super) struct LinkedExportSpec {
    pub(super) name: String,
    pub(super) binding: BindingId,
    pub(super) origin: Origin,
}

pub(super) struct LinkedModuleSpec<'g> {
    pub(super) types: ModuleTypes,
    pub(super) module: String,
    pub(super) source: &'g Graph,
    pub(super) session_sites: Option<(u32, &'g std::collections::BTreeMap<String, Span>)>,
    pub(super) exports: Vec<LinkedExportSpec>,
}

fn charge(work: &mut u32, cost: usize) -> Result<(), Failure> {
    types::charge(work, cost).map_err(Failure::Resource)
}

fn copy_string(value: &str) -> Result<String, Failure> {
    let mut out = String::new();
    out.try_reserve_exact(value.len())
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    out.push_str(value);
    Ok(out)
}

fn validate_unique_exports(exports: &[ModuleExport], work: &mut u32) -> Result<(), Failure> {
    if exports.len() < 2 {
        return Ok(());
    }
    let bits = usize::BITS as usize - (exports.len() - 1).leading_zeros() as usize;
    charge(work, exports.len().saturating_mul(bits))?;
    let mut order = reserve(exports.len())?;
    for index in 0..exports.len() {
        order.push(index);
    }
    order.sort_unstable_by(|&left, &right| {
        exports[left]
            .name
            .cmp(&exports[right].name)
            .then_with(|| left.cmp(&right))
    });
    for pair in order.windows(2) {
        if exports[pair[0]].name == exports[pair[1]].name {
            return Err(Failure::DuplicateBinder(exports[pair[1]].origin.clone()));
        }
    }
    Ok(())
}

fn reserve<T>(count: usize) -> Result<Vec<T>, Failure> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    Ok(values)
}

fn classified_kind(def: &Definition<'_>, named: bool) -> ExportKind {
    if !def.parameters.is_empty() {
        return ExportKind::Function;
    }
    let mut body: Expr<'_> = def.body;
    while let Expression::Group(child) = body.kind() {
        body = child;
    }
    match body.kind() {
        Expression::Func(..) => ExportKind::Function,
        Expression::Name(_) if named => ExportKind::Alias,
        _ => ExportKind::Value,
    }
}

fn binding_kind(kind: BindingKind) -> ExportKind {
    match kind {
        BindingKind::Function { .. } => ExportKind::Function,
        BindingKind::Alias(_) => ExportKind::Alias,
        BindingKind::Value | BindingKind::Parameter => ExportKind::Value,
    }
}

fn binding_initializer(kind: BindingKind) -> Initializer {
    match kind {
        BindingKind::Function { .. } => Initializer::Function,
        BindingKind::Alias(_) | BindingKind::Value | BindingKind::Parameter => Initializer::Other,
    }
}

impl<'s> Analysis<'s> {
    /// Build a bounded, validated, source-ordered export observation for one
    /// module analysis.
    pub fn module_exports(&self, work: &mut u32) -> Result<ModuleExports<'_>, Failure> {
        let meta = self.meta.as_ref().ok_or(Failure::InvalidHandle)?;
        let module = meta.module.as_ref().ok_or(Failure::InvalidHandle)?;
        let sources = meta.sources.ok_or(Failure::InvalidHandle)?;
        if self.origin_source() != module.slot() {
            return Err(Failure::InvalidHandle);
        }
        let source = self.source();
        let slot = module.slot();
        let defs = self.file.definitions();
        let count = defs.len();
        let mut name_bytes = 0usize;
        for def in self.file.definitions() {
            if let Some(name) = &def.binder.value {
                name_bytes = name_bytes.saturating_add(name.len());
            }
        }
        charge(
            work,
            count
                .saturating_mul(4)
                .saturating_add(name_bytes.saturating_mul(2))
                .saturating_add(1),
        )?;
        let mut exports = reserve(count)?;
        let mut initializers = reserve(count)?;
        let mut bindings = self.tables.bindings.iter().filter(|b| b.top_level);
        let graph = &self.graph;
        for def in self.file.definitions() {
            let binding = bindings
                .next()
                .ok_or(Failure::InconsistentAnalysis(Origin {
                    source: slot,
                    span: def.binder.span.clone(),
                }))?;
            let expected_origin = Origin {
                source: slot,
                span: def.binder.span.clone(),
            };
            let inconsistent = || Failure::InconsistentAnalysis(expected_origin.clone());
            if !span_in_bounds(source, &def.binder.span)
                || !span_in_bounds(source, &def.span)
                || def.span.start > def.binder.span.start
                || def.binder.span.end > def.span.end
            {
                return Err(inconsistent());
            }
            let binder_text = &source[def.binder.span.clone()];
            if def.binder.value.as_deref() != Some(binder_text) && binder_text != "_" {
                return Err(inconsistent());
            }
            let Ok((judgment, origin, _)) = graph.initializer(binding.id) else {
                return Err(inconsistent());
            };
            if origin != &expected_origin {
                return Err(inconsistent());
            }
            let kind = binding_kind(binding.kind);
            if kind
                != classified_kind(
                    &def,
                    def.binder.value.is_some()
                        && self.fact(def.body).is_none_or(|f| f.constructor.is_none()),
                )
            {
                return Err(inconsistent());
            }
            let initializer = binding_initializer(binding.kind);
            let root_name = match &def.binder.value {
                Some(name) => {
                    if binder_text != name {
                        return Err(inconsistent());
                    }
                    Some(copy_string(name)?)
                }
                None => None,
            };
            let initializer_name = match &root_name {
                Some(name) => Some(copy_string(name)?),
                None => None,
            };
            initializers.push(ModuleInitializer {
                name: initializer_name,
                binding: binding.id,
                origin: expected_origin.clone(),
                declaration: def.span.clone(),
                judgment,
            });
            if let Some(name) = root_name.filter(|_| def.public) {
                exports.push(ModuleExport {
                    name,
                    binding: binding.id,
                    origin: expected_origin.clone(),
                    declaration: def.span.clone(),
                    kind,
                    visibility: Visibility::Public,
                    initializer,
                    judgment,
                });
            }
        }
        if bindings.next().is_some() {
            return Err(Failure::InconsistentAnalysis(Origin {
                source: slot,
                span: 0..0,
            }));
        }
        validate_unique_exports(&exports, work)?;
        let mut files = reserve(1)?;
        files.push(ModuleFile { slot });
        let mut dependencies: Vec<super::Families> = Vec::new();
        for link in meta.linked.as_deref().unwrap_or_default() {
            for group in link.types.groups() {
                charge(work, 1 + dependencies.len())?;
                if !dependencies.iter().any(|g| g[0].id == group[0].id) {
                    types::push(&mut dependencies, group.clone()).map_err(Failure::Resource)?;
                }
            }
        }
        Ok(ModuleExports {
            types: ModuleTypes {
                dependencies: (!dependencies.is_empty()).then(|| std::sync::Arc::new(dependencies)),
                direct: meta.module_types.clone(),
            },
            module: module.clone(),
            sources,
            source: graph,
            files,
            exports,
            initializers,
        })
    }

    pub fn module_identity(&self) -> Option<&ModuleIdentity> {
        self.meta.as_ref().and_then(|meta| meta.module.as_ref())
    }
}

impl<'a> ModuleInterface<'a> {
    /// Copy one validated export observation into an explicit import
    /// interface. Source origins remain checked when the interface is linked.
    #[allow(clippy::result_large_err)]
    pub fn new(exports: &ModuleExports<'a>, work: &mut u32) -> Result<Self, Failure> {
        if exports.files.len() != 1 || exports.files[0].slot != exports.module.slot() {
            return Err(Failure::InvalidHandle);
        }
        charge(
            work,
            exports
                .exports
                .iter()
                .map(|export| export.name.len())
                .fold(0usize, usize::saturating_add),
        )?;
        validate_unique_exports(&exports.exports, work)?;
        let mut traversal = if exports.exports.is_empty() {
            None
        } else {
            Some(
                crate::types::SchemeTraversal::new(exports.source, work)
                    .map_err(Failure::Resource)?,
            )
        };
        let mut validated = reserve(exports.exports.len())?;
        for export in &exports.exports {
            charge(work, 1)?;
            if traversal
                .as_mut()
                .expect("nonempty exports have traversal")
                .invalid_export(exports.source, export.binding, work, |id, _| {
                    Ok(!id.belongs_to(exports.module.generation())
                        || exports
                            .types
                            .direct
                            .as_ref()
                            .and_then(|g| g.get(id.ordinal() as usize))
                            .is_some_and(|d| {
                                d.id == id && d.visibility != types::TypeVisibility::Private
                            }))
                })
                .map_err(Failure::Resource)?
            {
                return Err(Failure::Unsupported(export.origin.clone()));
            }
            validated.push(ModuleExport {
                name: copy_string(&export.name)?,
                binding: export.binding,
                origin: export.origin.clone(),
                declaration: export.declaration.clone(),
                kind: export.kind,
                visibility: export.visibility,
                initializer: export.initializer,
                judgment: export.judgment,
            });
        }
        let mut files = reserve(1)?;
        files.push(ModuleFile {
            slot: exports.module.slot(),
        });
        let impure = exports
            .initializers
            .iter()
            .find(|root| !exports.source.row_is_empty(root.judgment.evaluation))
            .map(|root| root.origin.clone());
        Ok(Self {
            types: exports.types.clone(),
            module: exports.module.clone(),
            sources: exports.sources,
            source: exports.source,
            files,
            exports: validated,
            impure,
        })
    }
}

pub(super) fn build_link_specs<'g>(
    sources: &SourceTable,
    interfaces: &[ModuleInterface<'g>],
    enforce_purity: bool,
    work: &mut u32,
) -> Result<Vec<LinkedModuleSpec<'g>>, Failure> {
    if interfaces.is_empty() {
        return Ok(Vec::new());
    }
    let export_count = interfaces
        .iter()
        .map(|interface| interface.exports.len())
        .sum::<usize>();
    charge(
        work,
        interfaces
            .len()
            .saturating_mul(4)
            .saturating_add(export_count),
    )?;
    let mut specs = reserve(interfaces.len())?;
    let mut names: Vec<&str> = reserve(interfaces.len())?;
    for interface in interfaces {
        if !std::ptr::eq(interface.sources, sources) {
            return Err(Failure::InvalidHandle);
        }
        let module_name = interface.module.name();
        if module_name.is_empty() || names.contains(&module_name) {
            return Err(Failure::InvalidHandle);
        }
        names.push(module_name);
        if interface.files.len() != 1 || interface.files[0].slot != interface.module.slot() {
            return Err(Failure::InvalidHandle);
        }
        let module_source = sources
            .get(interface.module.slot())
            .ok_or(Failure::InvalidHandle)?;
        if module_source.module != Some(module_name)
            || module_source.path != Some(interface.module.path())
        {
            return Err(Failure::InvalidHandle);
        }
        let mut exports = reserve(interface.exports.len())?;
        for export in &interface.exports {
            let inconsistent = || Failure::InconsistentAnalysis(export.origin.clone());
            if export.origin.source != interface.module.slot()
                || sources.resolve(&export.origin) != Some(export.name.as_str())
                || !span_in_bounds(module_source.text, &export.declaration)
            {
                return Err(inconsistent());
            }
            let Ok((judgment, origin, _)) = interface.source.initializer(export.binding) else {
                return Err(inconsistent());
            };
            if judgment != export.judgment || origin != &export.origin {
                return Err(inconsistent());
            }
            exports.push(LinkedExportSpec {
                name: copy_string(&export.name)?,
                binding: export.binding,
                origin: export.origin.clone(),
            });
        }
        specs.push(LinkedModuleSpec {
            types: interface.types.clone(),
            module: copy_string(module_name)?,
            source: interface.source,
            session_sites: None,
            exports,
        });
    }
    if enforce_purity {
        for interface in interfaces {
            if let Some(origin) = &interface.impure {
                let inconsistent = || Failure::InconsistentAnalysis(origin.clone());
                if sources.resolve(origin).is_none() {
                    return Err(inconsistent());
                }
                return Err(Failure::Unsupported(origin.clone()));
            }
        }
    }
    Ok(specs)
}

pub struct ModuleAnalysisConfig<'a> {
    pub revision: u32,
    pub planning: Planning,
    pub retention: Retention,
    pub prelude: Option<u32>,
    pub selection: SourceSelection<'a>,
}

/// Analyze one module independently over shared source storage. Explicit
/// interfaces are validated and linked; imported top-level initializers must
/// have proved-empty evaluation rows, while latent effects remain permitted.
#[allow(clippy::result_large_err)]
pub fn analyze_module<'s>(
    sources: &'s SourceTable,
    module: &ModuleIdentity,
    imports: &[ModuleInterface<'_>],
    config: ModuleAnalysisConfig<'_>,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    if module.generation() != sources.generation_of(module.slot()) {
        return Err(Failure::InvalidHandle);
    }
    analyze_module_with_purity(sources, module, imports, config, true, &[], work)
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn analyze_module_with_purity<'s>(
    sources: &'s SourceTable,
    module: &ModuleIdentity,
    imports: &[ModuleInterface<'_>],
    config: ModuleAnalysisConfig<'_>,
    enforce_purity: bool,
    contracts: &'s [OperationDeclaration],
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    let source = sources.get(module.slot()).ok_or(Failure::InvalidHandle)?;
    if source.module != Some(module.name()) || source.path != Some(module.path()) {
        return Err(Failure::InvalidHandle);
    }
    let slot = module.slot();
    let source = source.text;
    let prelude = match config.prelude {
        Some(prelude_slot) => {
            let prelude_source = sources.text(prelude_slot).ok_or(Failure::InvalidHandle)?;
            Some(super::Prelude {
                source: prelude_source,
                revision: prelude_slot,
                contracts,
            })
        }
        None => None,
    };
    validate_source_selection(sources, config.selection, work)?;
    let links = build_link_specs(sources, imports, enforce_purity, work)?;
    let parsed =
        crate::parser::parse_file_for_check(source).map_err(|diagnostic| Failure::Parse {
            revision: slot,
            diagnostic,
        })?;
    let declarations = prelude
        .as_ref()
        .map(|prelude| {
            crate::parse_prelude(prelude.source)
                .map(|ops| (prelude.revision, ops))
                .map_err(|diagnostic| Failure::Parse {
                    revision: prelude.revision,
                    diagnostic,
                })
        })
        .transpose()?;
    let mut graph = Graph::default();
    let mut span = 0..source.len();
    let checked = (|| {
        let mut tx = graph.begin_with_planning(work, config.planning)?;
        let result = check::module_at(
            module.generation(),
            &mut tx,
            &parsed,
            source,
            slot,
            &mut span,
            check::Declarations {
                operations: declarations,
                contracts: prelude.as_ref().map_or(&[][..], |p| p.contracts),
                selection: config.selection.selection(),
            },
            config.retention,
            &links,
        )?;
        let stats = tx.scheme_stats();
        tx.commit()?;
        Ok((result, stats))
    })();
    let ((entry, mut tables, linked), stats) =
        checked.map_err(|problem: Problem| problem.at(Origin { source: slot, span }))?;
    let analysis = Analysis {
        source,
        revision: config.revision,
        meta: Some(Box::new(AnalysisMeta {
            origin_source: slot,
            sources: Some(sources),
            module_types: (!tables.types.is_empty())
                .then(|| std::sync::Arc::new(std::mem::take(&mut tables.types))),
            module: Some(module.clone()),
            dependencies: Vec::new(),
            linked,
        })),
        prelude,
        file: parsed,
        graph,
        entry,
        tables,
        stats,
    };
    validate_source_observation(&analysis, config.selection)?;
    Ok(analysis)
}

/// Explicit module-selection configuration for one dependency-ordered set.
pub struct ModuleSelection<'a> {
    pub entry: &'a str,
    pub config: ModuleAnalysisConfig<'a>,
}

/// Result of checking the transitive module closure in dependency-first order.
pub struct ModuleSet<'s> {
    analyses: Vec<Analysis<'s>>,
    entry: usize,
}

impl<'s> ModuleSet<'s> {
    pub fn modules(&self) -> &[Analysis<'s>] {
        &self.analyses
    }

    pub fn entry(&self) -> &Analysis<'s> {
        &self.analyses[self.entry]
    }

    pub fn module(&self, name: &str) -> Option<&Analysis<'s>> {
        self.analyses.iter().find(|analysis| {
            analysis
                .module_identity()
                .is_some_and(|id| id.name() == name)
        })
    }
}

pub(super) fn interfaces<'a, 'n>(
    analyses: &'a [Analysis<'_>],
    dependencies: impl ExactSizeIterator<Item = &'n String>,
    work: &mut u32,
) -> Result<Vec<ModuleInterface<'a>>, Failure> {
    let mut interfaces = reserve(dependencies.len())?;
    for dependency in dependencies {
        charge(work, analyses.len().max(1))?;
        let analysis = analyses
            .iter()
            .find(|analysis| {
                analysis
                    .module_identity()
                    .is_some_and(|id| id.name() == dependency)
            })
            .ok_or(Failure::InvalidHandle)?;
        interfaces.push(ModuleInterface::new(&analysis.module_exports(work)?, work)?);
    }
    Ok(interfaces)
}

fn analyze_graph_modules<'s>(
    sources: &'s SourceTable,
    graph: &ModuleGraph,
    config: ModuleAnalysisConfig<'_>,
    contracts: &'s [OperationDeclaration],
    work: &mut u32,
) -> Result<Vec<Analysis<'s>>, Failure> {
    analyze_graph_with(sources, graph, config, contracts, work, |_, _, _| Ok(()))
}

pub(super) fn analyze_graph_with<'s>(
    sources: &'s SourceTable,
    graph: &ModuleGraph,
    config: ModuleAnalysisConfig<'_>,
    contracts: &'s [OperationDeclaration],
    work: &mut u32,
    mut select: impl FnMut(&mut ModuleIdentity, &[ModuleInterface<'_>], &mut u32) -> Result<(), Failure>,
) -> Result<Vec<Analysis<'s>>, Failure> {
    if !graph.belongs_to(sources) {
        return Err(Failure::InvalidHandle);
    }
    let ModuleAnalysisConfig {
        revision,
        planning,
        retention,
        prelude,
        selection,
    } = config;
    let module_count = graph.modules().len();
    charge(
        work,
        module_count
            .saturating_mul(module_count.max(1))
            .saturating_add(module_count),
    )?;
    let mut analyses = Vec::new();
    analyses
        .try_reserve_exact(module_count)
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    for module in graph.modules() {
        let interfaces = interfaces(&analyses, graph.dependencies(module.name()).iter(), work)?;
        let mut module = module.clone();
        select(&mut module, &interfaces, work)?;
        let analysis = analyze_module_with_purity(
            sources,
            &module,
            &interfaces,
            ModuleAnalysisConfig {
                revision,
                planning,
                retention,
                prelude,
                selection,
            },
            true,
            contracts,
            work,
        )?;
        analyses.push(analysis);
    }
    Ok(analyses)
}

/// Check every module in a resolved transitive graph in dependency-first
/// order, linking each direct dependency through a validated interface.
#[allow(clippy::result_large_err)]
pub fn analyze_with_modules<'s>(
    sources: &'s SourceTable,
    graph: &ModuleGraph,
    selection: ModuleSelection<'_>,
    work: &mut u32,
) -> Result<ModuleSet<'s>, Failure> {
    analyze_with_modules_with_contracts(sources, graph, selection, &[], work)
}

/// Check every module in a resolved transitive graph in dependency-first
/// order with caller-selected operation contracts for the configured prelude.
#[allow(clippy::result_large_err)]
pub fn analyze_with_modules_with_contracts<'s>(
    sources: &'s SourceTable,
    graph: &ModuleGraph,
    selection: ModuleSelection<'_>,
    contracts: &'s [OperationDeclaration],
    work: &mut u32,
) -> Result<ModuleSet<'s>, Failure> {
    if !graph.belongs_to(sources) {
        return Err(Failure::InvalidHandle);
    }
    let entry_module = graph
        .module(selection.entry)
        .ok_or(Failure::InvalidHandle)?;
    let analyses = analyze_graph_modules(sources, graph, selection.config, contracts, work)?;
    let entry = analyses
        .iter()
        .position(|analysis| {
            analysis
                .module_identity()
                .is_some_and(|identity| identity.name() == entry_module.name())
        })
        .ok_or(Failure::InvalidHandle)?;
    // Lookup can observe the entry without a consumer to validate its interface.
    let exports = analyses[entry].module_exports(work)?;
    ModuleInterface::new(&exports, work)?;
    Ok(ModuleSet { analyses, entry })
}

/// Check source modules referenced transitively by a command root, then check
/// the command with those direct module interfaces linked.
#[allow(clippy::result_large_err)]
pub fn analyze_sources_with_graph<'s>(
    sources: &'s SourceTable,
    graph: &ModuleGraph,
    config: SourceAnalysis<'_>,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    analyze_sources_with_graph_with_contracts(sources, graph, config, &[], work)
}

/// Check source modules referenced transitively by a command root, then check
/// the command with those direct module interfaces linked and explicit
/// operation contracts anchored at the prelude source slot.
#[allow(clippy::result_large_err)]
pub fn analyze_sources_with_graph_with_contracts<'s>(
    sources: &'s SourceTable,
    graph: &ModuleGraph,
    config: SourceAnalysis<'_>,
    contracts: &'s [OperationDeclaration],
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    if !graph.belongs_to(sources) {
        return Err(Failure::InvalidHandle);
    }
    let dependencies = graph
        .root_dependencies(config.command)
        .ok_or(Failure::InvalidHandle)?;
    let mut analyses = analyze_graph_modules(
        sources,
        graph,
        ModuleAnalysisConfig {
            revision: config.revision,
            planning: config.planning,
            retention: config.retention,
            prelude: config.prelude,
            selection: config.selection,
        },
        contracts,
        work,
    )?;
    let interfaces = interfaces(&analyses, dependencies.iter(), work)?;
    let mut command =
        analyze_sources_with_modules_with_contracts(sources, config, &interfaces, contracts, work)?;
    // A shared graph can serve several commands. Preserve checking of the
    // graph, but never schedule another command's initializers for this one.
    if graph.multiple_roots() {
        let mut needed = std::collections::HashSet::new();
        needed
            .try_reserve(analyses.len())
            .map_err(|_| Failure::Resource(Error::Allocation))?;
        needed.extend(dependencies.iter().map(String::as_str));
        for module in analyses.iter().rev() {
            let name = module
                .module_identity()
                .ok_or(Failure::InvalidHandle)?
                .name();
            charge(work, 1 + name.len())?;
            if needed.contains(name) {
                for dependency in graph.dependencies(name) {
                    charge(work, 1 + dependency.len())?;
                    needed.insert(dependency);
                }
            }
        }
        analyses.retain(|module| {
            module
                .module_identity()
                .is_some_and(|id| needed.contains(id.name()))
        });
    }
    command
        .meta
        .as_mut()
        .ok_or(Failure::InvalidHandle)?
        .dependencies = analyses;
    Ok(command)
}

/// Immediate producer of one linked binding. Interpret the binding, definition,
/// types and expressions only in this analysis. The instance at the reference
/// (including its replay evidence) still belongs to the consumer.
#[derive(Clone, Copy)]
pub struct ResolvedImport<'a, 's> {
    pub analysis: &'a Analysis<'s>,
    pub binding: BindingId,
}

impl<'s> Analysis<'s> {
    /// Checked command dependencies, once each in initialization order.
    /// Individual producers and interface-only checks own no nested copies.
    pub fn dependencies(&self) -> &[Analysis<'s>] {
        self.meta.as_ref().map_or(&[], |meta| &meta.dependencies)
    }

    /// Resolve a consumer-local handle using this command's retained closure.
    /// Supply the command itself for a direct import. A valid local binding
    /// returns None. A foreign analysis or a missing producer is invalid.
    #[allow(clippy::result_large_err)]
    pub fn resolve_import<'a>(
        &'a self,
        consumer: &Analysis<'_>,
        binding: BindingId,
        work: &mut u32,
    ) -> Result<Option<ResolvedImport<'a, 's>>, Failure> {
        let modules = self.dependencies();
        if !std::ptr::eq(self, consumer) {
            return resolve_dependency(modules, consumer, binding, work);
        }
        resolve_link(
            modules,
            consumer.graph(),
            consumer.meta.as_ref().and_then(|m| m.linked.as_deref()),
            binding,
            work,
        )
    }
}

pub(super) fn resolve_dependency<'a, 's>(
    modules: &'a [Analysis<'s>],
    consumer: &Analysis<'_>,
    binding: BindingId,
    work: &mut u32,
) -> Result<Option<ResolvedImport<'a, 's>>, Failure> {
    charge(work, modules.len().max(1))?;
    if !modules.iter().any(|module| std::ptr::eq(module, consumer)) {
        return Err(Failure::InvalidHandle);
    }
    resolve_link(
        modules,
        consumer.graph(),
        consumer.meta.as_ref().and_then(|m| m.linked.as_deref()),
        binding,
        work,
    )
}

pub(super) fn resolve_link<'a, 's>(
    modules: &'a [Analysis<'s>],
    graph: &Graph,
    links: Option<&[LinkedModule]>,
    binding: BindingId,
    work: &mut u32,
) -> Result<Option<ResolvedImport<'a, 's>>, Failure> {
    charge(work, 1)?;
    graph
        .initializer(binding)
        .map_err(|_| Failure::InvalidHandle)?;
    for link in links.unwrap_or_default() {
        // import_schemes allocates one fresh binding per request in source order.
        charge(
            work,
            1 + (usize::BITS - link.exports.len().leading_zeros()) as usize,
        )?;
        let Ok(index) = link
            .exports
            .binary_search_by_key(&binding.index, |e| e.binding.index)
        else {
            continue;
        };
        let export = &link.exports[index];
        charge(work, modules.len() + link.module.len())?;
        let analysis = modules
            .iter()
            .find(|analysis| analysis.origin_source() == export.origin.source)
            .ok_or(Failure::InvalidHandle)?;
        let id = analysis.module_identity().ok_or(Failure::InvalidHandle)?;
        let producer = analysis
            .binding(export.producer)
            .ok_or(Failure::InvalidHandle)?;
        if export.binding != binding
            || id.name() != link.module
            || !producer.top_level
            || producer.span != export.origin.span
        {
            return Err(Failure::InvalidHandle);
        }
        return Ok(Some(ResolvedImport {
            analysis,
            binding: producer.id,
        }));
    }
    Ok(None)
}
