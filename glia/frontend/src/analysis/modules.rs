//! Per-module checking over shared retained source evidence and explicit
//! validated interface linking. No global cross-module inference graph exists:
//! each module analysis owns its graph and imports only copied interface schemes.
use super::{
    check, validate_registered_observation, validate_registered_selection, Analysis, AnalysisMeta,
    BindingKind, Failure, Problem, RegisteredSelection, Retention,
};
use crate::source::{
    copy_evidence_origin, evidence_text, span_in_bounds, EvidenceOrigin, Module as LibraryModule,
    ModuleIdentity, SnapshotIdentity, SourceEvidence, SourceTable,
};
use crate::types::{self, BindingId, Error, Graph, Initializer, Judgment, Origin, Planning};
use crate::{Definition, Expr, Expression, Span};
use glia_library::ResolvedGraph;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Public,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Function,
    Value,
    Alias,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleFile {
    pub slot: u32,
    pub evidence: EvidenceOrigin,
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
    pub evidence: EvidenceOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleInitializer {
    pub name: Option<String>,
    pub binding: BindingId,
    pub origin: Origin,
    pub declaration: Span,
    pub judgment: Judgment,
    pub evidence: EvidenceOrigin,
}

pub(crate) struct AnalysisModule {
    pub(crate) identity: ModuleIdentity,
    pub(crate) files: Vec<ModuleFile>,
}

/// Ordered, bounded indexed export observation for one checked module.
pub struct ModuleExports<'a> {
    module: ModuleIdentity,
    source: &'a Graph,
    table: &'a SourceTable,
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

    pub fn exports(&self) -> &[ModuleExport] {
        &self.exports
    }

    pub fn initializers(&self) -> &[ModuleInitializer] {
        &self.initializers
    }
}

/// Validated explicit module interface used for linking imports.
pub struct ModuleInterface<'a> {
    module: ModuleIdentity,
    source: &'a Graph,
    files: Vec<ModuleFile>,
    exports: Vec<ModuleExport>,
    impure: Option<(Origin, EvidenceOrigin)>,
}

impl<'a> ModuleInterface<'a> {
    pub fn module(&self) -> &ModuleIdentity {
        &self.module
    }

    pub fn files(&self) -> &[ModuleFile] {
        &self.files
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
        self.impure.as_ref().map(|(origin, _)| origin)
    }
}

pub(crate) struct LinkedExport {
    pub(super) name: String,
    pub(super) binding: BindingId,
    pub(super) origin: Origin,
}

pub(crate) struct LinkedModule {
    pub(super) module: String,
    pub(super) exports: Vec<LinkedExport>,
}

pub(super) struct LinkedExportSpec {
    pub(super) name: String,
    pub(super) binding: BindingId,
    pub(super) origin: Origin,
}

pub(super) struct LinkedModuleSpec<'g> {
    pub(super) module: String,
    pub(super) source: &'g Graph,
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

fn copy_evidence(origin: &EvidenceOrigin) -> Result<EvidenceOrigin, Failure> {
    copy_evidence_origin(origin).map_err(Failure::Resource)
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
            return Err(Failure::InconsistentAnalysis(
                exports[pair[1]].origin.clone(),
            ));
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

fn evidence_matches(evidence: &SourceEvidence<'_>, expected: &EvidenceOrigin) -> bool {
    evidence.identity == &expected.identity
        && evidence.module == expected.module
        && evidence.path == expected.path
        && evidence.digest == expected.digest
}

impl<'s> Analysis<'s> {
    /// Build a bounded, validated, source-ordered export observation for one
    /// module analysis over its shared SourceTable.
    pub fn module_exports(&self, work: &mut u32) -> Result<ModuleExports<'_>, Failure> {
        let meta = self.meta.as_ref().ok_or(Failure::InvalidHandle)?;
        let module = meta.module.as_ref().ok_or(Failure::InvalidHandle)?;
        let table = meta.table.ok_or(Failure::InvalidHandle)?;
        let file = module.files.first().ok_or(Failure::InvalidHandle)?;
        if module.files.len() != 1 {
            return Err(Failure::InvalidHandle);
        }
        let evidence = table.get_slot(file.slot).ok_or(Failure::InvalidHandle)?;
        let id = table.id(file.slot).ok_or(Failure::InvalidHandle)?;
        let record = table.record(id).ok_or(Failure::InvalidHandle)?;
        if record.origin() != file.evidence || !evidence_matches(&evidence, &file.evidence) {
            return Err(Failure::InconsistentAnalysis(Origin {
                source: file.slot,
                span: 0..0,
            }));
        }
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
                .saturating_add(module.files.len()),
        )?;
        let mut exports = reserve(count)?;
        let mut initializers = reserve(count)?;
        let mut bindings = self.tables.bindings.iter().filter(|b| b.top_level);
        let source = self.source;
        let graph = &self.graph;
        for def in self.file.definitions() {
            let binding = bindings
                .next()
                .ok_or(Failure::InconsistentAnalysis(Origin {
                    source: file.slot,
                    span: def.binder.span.clone(),
                }))?;
            let expected_origin = Origin {
                source: file.slot,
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
            if kind != classified_kind(&def, def.binder.value.is_some()) {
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
                evidence: copy_evidence(&file.evidence)?,
            });
            if let Some(name) = root_name {
                exports.push(ModuleExport {
                    name,
                    binding: binding.id,
                    origin: expected_origin.clone(),
                    declaration: def.span.clone(),
                    kind,
                    visibility: Visibility::Public,
                    initializer,
                    judgment,
                    evidence: copy_evidence(&file.evidence)?,
                });
            }
        }
        if bindings.next().is_some() {
            return Err(Failure::InconsistentAnalysis(Origin {
                source: file.slot,
                span: 0..0,
            }));
        }
        validate_unique_exports(&exports, work)?;
        let mut files = reserve(module.files.len())?;
        for file in &module.files {
            files.push(ModuleFile {
                slot: file.slot,
                evidence: copy_evidence(&file.evidence)?,
            });
        }
        Ok(ModuleExports {
            module: module.identity.clone(),
            source: graph,
            table,
            files,
            exports,
            initializers,
        })
    }

    pub fn module_identity(&self) -> Option<&ModuleIdentity> {
        self.meta
            .as_ref()
            .and_then(|meta| meta.module.as_ref())
            .map(|module| &module.identity)
    }
}

impl<'a> ModuleInterface<'a> {
    /// Revalidate every export against producer source bytes, canonical
    /// evidence and exact graph binding judgment/origin/effects.
    #[allow(clippy::result_large_err)]
    pub fn new(exports: &ModuleExports<'a>, work: &mut u32) -> Result<Self, Failure> {
        let fallback_origin = exports
            .initializers
            .first()
            .map(|root| root.origin.clone())
            .or_else(|| exports.exports.first().map(|export| export.origin.clone()))
            .unwrap_or(Origin {
                source: exports.files.first().map_or(0, |file| file.slot),
                span: 0..0,
            });
        let inconsistent = |origin: Origin| Failure::InconsistentAnalysis(origin);
        if exports.files.len() != 1 {
            return Err(inconsistent(fallback_origin));
        }
        let file = &exports.files[0];
        let table = exports.table;
        let evidence = table
            .get_slot(file.slot)
            .ok_or_else(|| inconsistent(fallback_origin.clone()))?;
        let id = table
            .id(file.slot)
            .ok_or_else(|| inconsistent(fallback_origin.clone()))?;
        let record = table
            .record(id)
            .ok_or_else(|| inconsistent(fallback_origin.clone()))?;
        if record.origin() != file.evidence || !evidence_matches(&evidence, &file.evidence) {
            return Err(inconsistent(fallback_origin));
        }
        if file.evidence.identity != *exports.module.snapshot()
            || file.evidence.module != exports.module.name()
        {
            return Err(inconsistent(fallback_origin));
        }
        let text = evidence_text(&evidence).ok_or_else(|| inconsistent(fallback_origin.clone()))?;
        charge(
            work,
            text.len()
                .saturating_add(exports.initializers.len().saturating_mul(4))
                .saturating_add(exports.exports.len().saturating_mul(2)),
        )?;
        let parsed = crate::parse_file(text).map_err(|diagnostic| match diagnostic.kind {
            crate::DiagnosticKind::AllocationFailure => Failure::Resource(Error::Allocation),
            crate::DiagnosticKind::SourceLimit | crate::DiagnosticKind::TokenLimit => {
                Failure::Resource(Error::SchemeLimit)
            }
            _ => Failure::InconsistentAnalysis(Origin {
                source: file.slot,
                span: diagnostic.span,
            }),
        })?;
        let parsed_defs = parsed.definitions();
        if parsed_defs.len() != exports.initializers.len() {
            return Err(inconsistent(fallback_origin));
        }
        let mut next_export = 0usize;
        for (root, def) in exports.initializers.iter().zip(parsed.definitions()) {
            let inconsistent_root = || Failure::InconsistentAnalysis(root.origin.clone());
            if root.origin.source != file.slot
                || root.origin.span != def.binder.span
                || root.declaration != def.span
                || !span_in_bounds(text, &def.binder.span)
                || !span_in_bounds(text, &def.span)
                || root.evidence != file.evidence
            {
                return Err(inconsistent_root());
            }
            let binder_text = &text[def.binder.span.clone()];
            if def.binder.value.as_deref() != Some(binder_text) && binder_text != "_" {
                return Err(inconsistent_root());
            }
            if let Some(name) = &root.name {
                if def.binder.value.as_deref() != Some(name.as_str()) || binder_text != name {
                    return Err(inconsistent_root());
                }
                let Some(export) = exports.exports.get(next_export) else {
                    return Err(inconsistent_root());
                };
                if export.name != *name
                    || export.binding != root.binding
                    || export.origin != root.origin
                    || export.declaration != root.declaration
                    || export.evidence != root.evidence
                    || export.judgment != root.judgment
                    || export.visibility != Visibility::Public
                    || export.kind != classified_kind(&def, true)
                {
                    return Err(inconsistent_root());
                }
                next_export += 1;
            } else if def.binder.value.is_some() || binder_text != "_" {
                return Err(inconsistent_root());
            }
            let Ok((judgment, origin, _)) = exports.source.initializer(root.binding) else {
                return Err(inconsistent_root());
            };
            if judgment != root.judgment || origin != &root.origin {
                return Err(inconsistent_root());
            }
        }
        if next_export != exports.exports.len() {
            return Err(inconsistent(fallback_origin));
        }
        validate_unique_exports(&exports.exports, work)?;
        let mut impure = None;
        for root in &exports.initializers {
            if !exports.source.row_is_empty(root.judgment.evaluation) && impure.is_none() {
                impure = Some((root.origin.clone(), copy_evidence(&root.evidence)?));
            }
        }
        charge(
            work,
            exports
                .exports
                .iter()
                .map(|export| export.name.len())
                .fold(0usize, usize::saturating_add),
        )?;
        let mut validated = reserve(exports.exports.len())?;
        for export in &exports.exports {
            validated.push(ModuleExport {
                name: copy_string(&export.name)?,
                binding: export.binding,
                origin: export.origin.clone(),
                declaration: export.declaration.clone(),
                kind: export.kind,
                visibility: export.visibility,
                initializer: export.initializer,
                judgment: export.judgment,
                evidence: copy_evidence(&export.evidence)?,
            });
        }
        let mut files = reserve(exports.files.len())?;
        for file in &exports.files {
            files.push(ModuleFile {
                slot: file.slot,
                evidence: copy_evidence(&file.evidence)?,
            });
        }
        let impure = match impure {
            Some((origin, evidence)) => Some((origin, copy_evidence(&evidence)?)),
            None => None,
        };
        Ok(Self {
            module: exports.module.clone(),
            source: exports.source,
            files,
            exports: validated,
            impure,
        })
    }
}

const BUILTIN_NAMESPACES: [&str; 5] = ["Pair", "Byte", "Option", "List", "Map"];

pub(super) fn build_link_specs<'g>(
    table: &SourceTable,
    expected: &SnapshotIdentity,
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
        let module_name = interface.module.name();
        if module_name.is_empty()
            || BUILTIN_NAMESPACES.contains(&module_name)
            || names.contains(&module_name)
        {
            return Err(Failure::InvalidHandle);
        }
        names.push(module_name);
        if interface.module.snapshot() != expected {
            let origin = Origin {
                source: interface.files.first().map_or(0, |file| file.slot),
                span: 0..0,
            };
            return Err(Failure::InconsistentAnalysis(origin));
        }
        if interface.files.is_empty() {
            return Err(Failure::InvalidHandle);
        }
        for file in &interface.files {
            let inconsistent = || {
                Failure::InconsistentAnalysis(Origin {
                    source: file.slot,
                    span: 0..0,
                })
            };
            let evidence = table.get_slot(file.slot).ok_or_else(inconsistent)?;
            let id = table.id(file.slot).ok_or_else(inconsistent)?;
            let record = table.record(id).ok_or_else(inconsistent)?;
            if record.origin() != file.evidence
                || !evidence_matches(&evidence, &file.evidence)
                || file.evidence.identity != *interface.module.snapshot()
                || file.evidence.module != interface.module.name()
            {
                return Err(inconsistent());
            }
            let text = evidence_text(&evidence).ok_or_else(inconsistent)?;
            if !span_in_bounds(text, &(0..0)) {
                return Err(inconsistent());
            }
        }
        let mut exports = reserve(interface.exports.len())?;
        for export in &interface.exports {
            let inconsistent = || Failure::InconsistentAnalysis(export.origin.clone());
            let evidence = table
                .get_slot(export.origin.source)
                .ok_or_else(inconsistent)?;
            let id = table.id(export.origin.source).ok_or_else(inconsistent)?;
            let record = table.record(id).ok_or_else(inconsistent)?;
            if record.origin() != export.evidence || !evidence_matches(&evidence, &export.evidence)
            {
                return Err(inconsistent());
            }
            let text = evidence_text(&evidence).ok_or_else(inconsistent)?;
            if !span_in_bounds(text, &export.origin.span)
                || text[export.origin.span.clone()] != export.name
                || !span_in_bounds(text, &export.declaration)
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
            module: copy_string(module_name)?,
            source: interface.source,
            exports,
        });
    }
    if enforce_purity {
        for interface in interfaces {
            if let Some((origin, expected)) = &interface.impure {
                let inconsistent = || Failure::InconsistentAnalysis(origin.clone());
                let evidence = table.get_slot(origin.source).ok_or_else(inconsistent)?;
                let id = table.id(origin.source).ok_or_else(inconsistent)?;
                let record = table.record(id).ok_or_else(inconsistent)?;
                if record.origin() != *expected || !evidence_matches(&evidence, expected) {
                    return Err(inconsistent());
                }
                let text = evidence_text(&evidence).ok_or_else(inconsistent)?;
                if !span_in_bounds(text, &origin.span) {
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
    pub selection: RegisteredSelection<'a>,
}

/// Analyze one module independently over the shared SourceTable. Explicit
/// interfaces are validated and linked; imported top-level initializers must
/// have proved-empty evaluation rows, while latent effects remain permitted.
#[allow(clippy::result_large_err)]
pub fn analyze_module<'s>(
    table: &'s SourceTable,
    module: &LibraryModule,
    imports: &[ModuleInterface<'_>],
    config: ModuleAnalysisConfig<'_>,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    analyze_module_with_purity(table, module, imports, config, true, work)
}

#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn analyze_module_with_purity<'s>(
    table: &'s SourceTable,
    module: &LibraryModule,
    imports: &[ModuleInterface<'_>],
    config: ModuleAnalysisConfig<'_>,
    enforce_purity: bool,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    let files = module.files();
    if files.len() != 1 {
        return Err(Failure::InvalidHandle);
    }
    let file = &files[0];
    charge(work, table.len().max(1))?;
    let mut found = None;
    let identity = module.identity().snapshot();
    for (id, evidence) in table.iter() {
        if evidence.identity == identity
            && evidence.module == module.name()
            && evidence.path == file.path()
            && evidence.digest == file.digest()
            && evidence.bytes == file.bytes()
        {
            let record = table.record(id).ok_or(Failure::InvalidHandle)?;
            found = Some((id.get(), record.origin()));
            break;
        }
    }
    let (slot, module_evidence) = found.ok_or(Failure::InvalidHandle)?;
    let evidence = table.get_slot(slot).ok_or(Failure::InvalidHandle)?;
    let source = evidence_text(&evidence).ok_or(Failure::InvalidHandle)?;
    let prelude = match config.prelude {
        Some(prelude_slot) => {
            let prelude_evidence = table.get_slot(prelude_slot).ok_or(Failure::InvalidHandle)?;
            let prelude_source = evidence_text(&prelude_evidence).ok_or(Failure::InvalidHandle)?;
            Some(super::Prelude {
                source: prelude_source,
                revision: prelude_slot,
            })
        }
        None => None,
    };
    validate_registered_selection(table, config.selection)?;
    let links = build_link_specs(
        table,
        module.identity().snapshot(),
        imports,
        enforce_purity,
        work,
    )?;
    let parsed = crate::parse_file(source).map_err(|diagnostic| Failure::Parse {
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
            &mut tx,
            &parsed,
            source,
            slot,
            &mut span,
            check::Declarations {
                operations: declarations,
                selection: config.selection.selection(),
            },
            config.retention,
            &links,
        )?;
        let stats = tx.scheme_stats();
        tx.commit()?;
        Ok((result, stats))
    })();
    let ((entry, tables, linked), stats) =
        checked.map_err(|problem: Problem| problem.at(Origin { source: slot, span }))?;
    let analysis = Analysis {
        source,
        revision: config.revision,
        meta: Some(Box::new(AnalysisMeta {
            origin_source: slot,
            table: Some(table),
            module: Some(AnalysisModule {
                identity: module.identity().clone(),
                files: vec![ModuleFile {
                    slot,
                    evidence: module_evidence,
                }],
            }),
            linked,
        })),
        prelude,
        file: parsed,
        graph,
        entry,
        tables,
        stats,
    };
    validate_registered_observation(&analysis, config.selection)?;
    Ok(analysis)
}

/// Explicit module-selection configuration for one dependency-ordered set.
pub struct ModuleSelection<'a> {
    pub entry: &'a str,
    pub config: ModuleAnalysisConfig<'a>,
}

/// Result of checking every module in dependency-first order over one table.
pub struct ModuleSet<'s> {
    analyses: Vec<Analysis<'s>>,
    entry: usize,
    closure: Vec<usize>,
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

    pub fn selected_closure(&self) -> impl Iterator<Item = &Analysis<'s>> {
        self.closure.iter().map(|&index| &self.analyses[index])
    }

    pub fn unused(&self) -> impl Iterator<Item = &Analysis<'s>> {
        self.analyses
            .iter()
            .enumerate()
            .filter(|(index, _)| !self.closure.contains(index))
            .map(|(_, analysis)| analysis)
    }
}

/// Check all modules in a resolved snapshot graph in dependency-first order,
/// linking each direct dependency through a validated ModuleInterface.
#[allow(clippy::result_large_err)]
pub fn analyze_with_modules<'s>(
    table: &'s SourceTable,
    graph: &ResolvedGraph<'_>,
    selection: ModuleSelection<'_>,
    work: &mut u32,
) -> Result<ModuleSet<'s>, Failure> {
    let entry_module = graph
        .module(selection.entry)
        .ok_or(Failure::InvalidHandle)?;
    let module_count = graph.modules().len();
    let dependency_count = graph.dependencies().len();
    charge(
        work,
        module_count
            .saturating_mul(dependency_count.max(1))
            .saturating_add(dependency_count)
            .saturating_add(module_count),
    )?;
    let mut dependencies = Vec::new();
    dependencies
        .try_reserve_exact(dependency_count)
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    dependencies.extend(graph.dependencies());
    let mut closure: Vec<&str> = Vec::new();
    closure
        .try_reserve_exact(module_count)
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    let mut stack: Vec<&str> = Vec::new();
    stack
        .try_reserve_exact(
            module_count
                .saturating_add(dependency_count)
                .saturating_add(1),
        )
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    stack.push(entry_module.name());
    while let Some(name) = stack.pop() {
        if closure.contains(&name) {
            continue;
        }
        closure.push(name);
        for dependency in &dependencies {
            if dependency.from == name && !closure.contains(&dependency.to.as_str()) {
                stack.push(dependency.to.as_str());
            }
        }
    }
    let mut analyses = Vec::new();
    analyses
        .try_reserve_exact(module_count)
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    let mut closure_indices = Vec::new();
    closure_indices
        .try_reserve_exact(closure.len())
        .map_err(|_| Failure::Resource(Error::Allocation))?;
    for module in graph.modules() {
        let mut dep_names: Vec<&str> = Vec::new();
        dep_names
            .try_reserve_exact(dependency_count)
            .map_err(|_| Failure::Resource(Error::Allocation))?;
        for dependency in &dependencies {
            if dependency.from == module.name() {
                dep_names.push(dependency.to.as_str());
            }
        }
        dep_names.sort_unstable();
        dep_names.dedup();
        let enforce_purity = closure.contains(&module.name());
        let analysis = {
            let mut interfaces = Vec::new();
            interfaces
                .try_reserve_exact(dep_names.len())
                .map_err(|_| Failure::Resource(Error::Allocation))?;
            for dep in dep_names {
                let index = analyses
                    .iter()
                    .position(|analysis: &Analysis<'s>| {
                        analysis
                            .module_identity()
                            .is_some_and(|identity| identity.name() == dep)
                    })
                    .ok_or(Failure::InvalidHandle)?;
                charge(work, analyses.len().max(1))?;
                let exports = analyses[index].module_exports(work)?;
                let interface = ModuleInterface::new(&exports, work)?;
                interfaces.push(interface);
            }
            analyze_module_with_purity(
                table,
                module,
                &interfaces,
                ModuleAnalysisConfig {
                    revision: selection.config.revision,
                    planning: selection.config.planning,
                    retention: selection.config.retention,
                    prelude: selection.config.prelude,
                    selection: selection.config.selection,
                },
                enforce_purity,
                work,
            )?
        };
        let index = analyses.len();
        analyses.push(analysis);
        if closure.contains(&module.name()) {
            closure_indices.push(index);
        }
    }
    let entry = analyses
        .iter()
        .position(|analysis| {
            analysis
                .module_identity()
                .is_some_and(|identity| identity.name() == entry_module.name())
        })
        .ok_or(Failure::InvalidHandle)?;
    Ok(ModuleSet {
        analyses,
        entry,
        closure: closure_indices,
    })
}
