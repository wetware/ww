//! Check a source revision once. Syntax and immutable facts live as long as
//! the result. Solver scratch and tentative refinements never escape.
use crate::numeric::IntegerKind;
use crate::parser::parse_file_for_check as parse_file;
use crate::source::{scheme_matches, span_in_bounds, ModuleIdentity, SourceRef, SourceTable};
use crate::types::{
    BindingId, Conflict, Constructor, Error, Graph, InstanceId, JoinOperand, Judgment, Origin,
    Planning, Row, SchemeStats,
};
use crate::{DiagnosticKind, Expr, Expression, File, Span};

mod arithmetic;
mod overflow;
pub use overflow::IntegerOverflow;
#[cfg(test)]
mod branching_tests;
mod check;
mod collection;
#[cfg(test)]
mod collection_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod map_tests;
mod modules;
mod operations;
mod ordinary;
mod ordinary_integer;
#[cfg(test)]
mod pattern_tests;
mod pinned;
#[cfg(test)]
mod pinned_tests;
mod pipe;
#[cfg(test)]
mod pipe_tests;
mod short_circuit;
#[cfg(test)]
mod short_circuit_tests;
use ordinary::Selection;
mod retention;
pub mod session;
pub use arithmetic::{ArithmeticOperand, ArithmeticOperator, ArithmeticStep, ArithmeticSteps};
pub use collection::{
    CallbackArgumentRole, CallbackConstruction, CallbackCount, CallbackEffectSite,
    CallbackEffectSites, CallbackKind, CallbackOrder, CallbackParameter, CallbackParameters,
    CallbackSchema, CallbackStop, CallbackTarget, CallbackTargetIssue, CollectionArgument,
    CollectionArguments, CollectionCall, CollectionInvocation,
};
pub use modules::{
    analyze_module, analyze_sources_with_graph, analyze_sources_with_graph_with_contracts,
    analyze_with_modules, analyze_with_modules_with_contracts, ExportKind, ModuleAnalysisConfig,
    ModuleExport, ModuleExports, ModuleFile, ModuleInitializer, ModuleInterface, ModuleSelection,
    ModuleSet, ModuleTypes, ResolvedImport, Visibility,
};
pub use operations::{OperationDeclaration, OperationId, OperationKind, OperationUse, Prelude};
pub use ordinary::{
    Ordinary, OrdinaryDeclaration, OrdinaryKind, Projection, ProjectionDeclaration,
    ProjectionField, RangeOp,
};
pub use ordinary_integer::IntegerFunction;
pub use pinned::{Pinned, PinnedDeclaration, PinnedKind};
pub use pipe::{PipeOperand, PipeStep, PipeSteps};
pub use short_circuit::{ShortCircuitStep, ShortCircuitSteps};

/// Retain the parser diagnostic and the solver's owned conflict record.
/// Resource failures give no language verdict.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Parse {
        revision: u32,
        diagnostic: crate::Diagnostic,
    },
    Entry(Origin),
    DuplicateOperation(Origin),
    Unresolved(Origin),
    NonExhaustive(Origin),
    RefutablePattern(Origin),
    DuplicateBinder(Origin),
    /// The callee prefix and its resolved outer constructor at the failed stage.
    NotCallable {
        site: Origin,
        actual: Constructor,
    },
    IntegerRange {
        site: Origin,
        kind: IntegerKind,
    },
    UnsignedNegation {
        site: Origin,
        kind: IntegerKind,
    },
    Unsupported(Origin),
    Mismatch {
        site: Origin,
        expected: Constructor,
        actual: Constructor,
    },
    InfiniteType(Origin),
    Conflict(Conflict),
    Resource(Error),
    InvalidHandle,
    InconsistentAnalysis(Origin),
}

impl Failure {
    pub fn is_resource(&self) -> bool {
        match self {
            Self::Parse { diagnostic, .. } => matches!(
                diagnostic.kind,
                DiagnosticKind::SourceLimit
                    | DiagnosticKind::TokenLimit
                    | DiagnosticKind::AllocationFailure
            ),
            Self::Resource(_) => true,
            _ => false,
        }
    }
}

enum Problem {
    Entry,
    DuplicateOperation(Origin),
    UnsupportedType(Origin),
    IntegerRange(IntegerKind),
    UnsignedNegation(IntegerKind),
    Unresolved,
    NonExhaustive,
    RefutablePattern,
    DuplicateBinder,
    NotCallable(Constructor),
    Unsupported,
    Solver(Error),
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        Self::Solver(error)
    }
}

impl Problem {
    fn at(self, site: Origin) -> Failure {
        match self {
            Self::DuplicateOperation(origin) => Failure::DuplicateOperation(origin),
            Self::UnsupportedType(origin) => Failure::Unsupported(origin),
            Self::IntegerRange(kind) => Failure::IntegerRange { site, kind },
            Self::UnsignedNegation(kind) => Failure::UnsignedNegation { site, kind },
            Self::Entry => Failure::Entry(site),
            Self::Unresolved => Failure::Unresolved(site),
            Self::NonExhaustive => Failure::NonExhaustive(site),
            Self::RefutablePattern => Failure::RefutablePattern(site),
            Self::DuplicateBinder => Failure::DuplicateBinder(site),
            Self::NotCallable(actual) => Failure::NotCallable { site, actual },
            Self::Unsupported => Failure::Unsupported(site),
            Self::Solver(Error::Mismatch { expected, actual }) => Failure::Mismatch {
                site,
                expected,
                actual,
            },
            Self::Solver(Error::InfiniteType) => Failure::InfiniteType(site),
            Self::Solver(Error::Conflict(proof)) => Failure::Conflict(proof),
            Self::Solver(Error::InvalidHandle) => Failure::InvalidHandle,
            Self::Solver(error) => Failure::Resource(error),
        }
    }
}

/// Physical graph allocations during checking, including nested declarations.
/// Overlapping intervals must not be summed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub types: usize,
    pub rows: usize,
    pub equalities: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parameters {
    start: usize,
    len: usize,
}

impl Parameters {
    fn range(self) -> std::ops::Range<usize> {
        self.start..self.start + self.len
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatternFact {
    alternatives: usize,
    pub constructor: Option<crate::types::ConstructorId>,
    /// On a case root, the ordered static join through this arm, starting
    /// with the scrutinee. Only the selected arm runs at evaluation time.
    pub arm_effect: Option<JoinOperand>,
    pub ty: crate::types::Ty,
    /// Only a named leaf extends the lexical scope.
    pub binding: Option<BindingId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParameterFact {
    pub ty: crate::types::Ty,
    /// Unit patterns have no binder. A discard has an ID but is invisible.
    pub binding: Option<BindingId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingKind {
    Parameter,
    Function { parameters: Parameters },
    Value,
    Alias(BindingId),
}

#[derive(Debug)]
pub struct Binding {
    pub id: BindingId,
    /// Binder site, including the underscore for a discard.
    pub span: Span,
    /// The preceding visible binding. Discards never extend a scope.
    pub parent: Option<BindingId>,
    pub kind: BindingKind,
    pub allocation: Allocation,
    /// This binding belongs to an explicit `let rec` group.
    pub recursive: bool,
    /// First member of the recursive group that introduced this binding.
    pub group: Option<BindingId>,
    pub(crate) top_level: bool,
}

/// One invocation, including the prefix ending at this argument.
#[derive(Debug)]
pub struct Application {
    pub span: Span,
    pub callee: Judgment,
    pub argument: Judgment,
    pub latent: Row,
    /// Evaluation includes all earlier stages, this argument and this call.
    pub result: Judgment,
    pub effect: JoinOperand,
}

/// One field as checked, before resolving any later type refinements.
#[derive(Clone, Copy)]
pub struct PairField<'a> {
    pub expr: Expr<'a>,
    pub judgment: Judgment,
    pub effect: JoinOperand,
}

/// Ordered construction of a product. The result occurrence identifies the
/// logical join even when its physical row is shared with one or both fields.
pub struct PairConstruction<'a> {
    pub expr: Expr<'a>,
    pub span: Span,
    pub left: PairField<'a>,
    pub right: PairField<'a>,
    pub judgment: Judgment,
    pub effect: JoinOperand,
}

#[derive(Clone, Copy, Debug)]
pub struct Fact {
    pub constructor: Option<crate::types::ConstructorId>,
    pub scope: Option<BindingId>,
    pub judgment: Judgment,
    /// Resolve a name occurrence through Graph::instance.
    pub reference: Option<InstanceId>,
    // Every argument occurrence belongs to exactly one application stage.
    stage: Option<usize>,
    detail: Detail,
    /// Binding introduced by this local let, even when discarded.
    pub binding: Option<BindingId>,
    effect: JoinOperand,
}

/// One precomputed direct callback-body effect site, grouped by owner body
/// expression and ordered by checker join occurrence index.
#[derive(Clone)]
pub(super) struct EffectSite {
    pub(super) owner: u32,
    pub(super) expression: u32,
    pub(super) join: u32,
    pub(super) operation: u32,
    pub(super) prefix: u32,
    pub(super) prefix_span: Span,
    pub(super) prefix_result: Option<JoinOperand>,
}

/// One precomputed collection observation entry. The lookup table maps a
/// source expression index to this entry without rescanning arena tables.
#[derive(Clone, Copy)]
pub(super) struct CollectionEntry {
    pub(super) expression: u32,
    pub(super) kind: PinnedKind,
    pub(super) callback: Option<CallbackCache>,
}

/// Precomputed callback target, capture and site-range metadata for one
/// recognized collection call. Observation validates live facts and joins.
#[derive(Clone, Copy)]
pub(super) struct CallbackCache {
    pub(super) issue: Option<collection::CallbackTargetIssue>,
    pub(super) named: Option<NamedCallbackCache>,
    pub(super) body: Option<u32>,
    pub(super) syntax: SyntaxCache,
    pub(super) formals: Option<Parameters>,
    pub(super) capture: bool,
    pub(super) sites_start: u32,
    pub(super) sites_len: u32,
}

#[derive(Clone, Copy)]
pub(super) struct NamedCallbackCache {
    pub(super) instance: InstanceId,
    pub(super) binding: BindingId,
    pub(super) declaration: BindingId,
}

/// Where callback parameter syntax lives. Both variants are O(1) arena reads.
#[derive(Clone, Copy)]
pub(super) enum SyntaxCache {
    None,
    Func(u32),
    Definition(u32),
}

#[derive(Clone, Copy, Debug)]
enum Detail {
    Ordinary,
    Atom,
    NonexpansiveProduct,
    NonexpansiveConstructor,
    /// Ordered map construction. Keys and values evaluate in source order.
    Map {
        start: usize,
        nonexpansive: bool,
    },
    Literal(Parameters),
    Perform(usize),
    Infix(usize),
    List {
        start: usize,
        nonexpansive: bool,
    },
    Pipe(usize),
    ShortCircuit,
    LetGroup {
        start: usize,
        len: usize,
    },
}

/// Join construction is independent of capture planning and scheme replay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Retention {
    /// Keep every binary join when the file contains a purity annotation.
    #[default]
    Conservative,
    /// Also fold shared empty operands in certified closed first-order groups.
    ClosedFirstOrder,
}

type Families = std::sync::Arc<Vec<crate::types::TypeDeclaration>>;

#[derive(Default)]
struct Tables {
    types: Vec<crate::types::TypeDeclaration>,
    first_binding: usize,
    ordinary: Vec<ordinary::Registered>,
    pinned: Vec<pinned::Registered>,
    retention_work: u32,
    operations: Option<operations::Operations>,
    bindings: Vec<Binding>,
    facts: Vec<Option<Fact>>,
    patterns: Vec<Option<PatternFact>>,
    parameters: Vec<ParameterFact>,
    stages: Vec<Application>,
    // Ordered cumulative joins for flat infix chains, list literals and map
    // literal keys and values. Subranges are reserved before descending into
    // children.
    join_indices: Vec<u32>,
    // One index into Application stages per forward stage, grouped by expression.
    pipes: Vec<u32>,
    // Direct callback-body effect sites when pinned declarations are selected.
    effect_sites: Vec<EffectSite>,
    // Recognized collection calls ordered by source expression index.
    collection_entries: Vec<CollectionEntry>,
    // Local recursive group member bindings in source order.
    group_bindings: Vec<BindingId>,
}

impl Tables {
    fn map<'a>(
        &'a self,
        expr: Expr<'a>,
        fact: &Fact,
        joins: &'a [crate::types::Join],
    ) -> Option<MapItems<'a>> {
        let (Expression::Map(entries), Detail::Map { start, .. }) = (expr.kind(), fact.detail)
        else {
            return None;
        };
        let count = entries.len();
        let indices = if count == 0 {
            &[][..]
        } else {
            let len = count.checked_mul(2)?.checked_sub(1)?;
            let end = start.checked_add(len)?;
            self.join_indices.get(start..end)?
        };
        Some(MapItems {
            entries,
            facts: &self.facts,
            joins,
            indices,
            remaining: 0..count,
        })
    }

    fn list<'a>(
        &'a self,
        expr: Expr<'a>,
        fact: &Fact,
        joins: &'a [crate::types::Join],
    ) -> Option<impl ExactSizeIterator<Item = ListItem<'a>> + DoubleEndedIterator + 'a> {
        let (Expression::List(elements, tail), Detail::List { start, .. }) =
            (expr.kind(), fact.detail)
        else {
            return None;
        };
        let count = elements.iter().len();
        Some((0..count + usize::from(tail.is_some())).map(move |i| {
            let expression = elements.get(i).or(tail).unwrap();
            let item = self.facts[expression.index()].unwrap();
            let prefix = if i == 0 {
                item.effect
            } else {
                joins[self.join_indices[start + i - 1] as usize].result
            };
            ListItem {
                expression,
                is_tail: i == count,
                judgment: item.judgment,
                effect: item.effect,
                prefix,
            }
        }))
    }

    fn pattern(
        &self,
        arena: &crate::syntax::arena::Arena,
        pattern: crate::Pattern<'_>,
    ) -> Option<PatternFact> {
        if !std::ptr::eq(pattern.arena, arena) {
            return None;
        }
        self.patterns[pattern.index()]
    }
}

/// One map entry in source order with its static evaluation prefixes.
pub struct MapItem<'a> {
    pub key: Span,
    pub key_text: Option<&'a str>,
    pub key_expr: Expr<'a>,
    pub key_judgment: Judgment,
    pub key_effect: JoinOperand,
    pub key_prefix: JoinOperand,
    pub value: Expr<'a>,
    pub judgment: Judgment,
    pub effect: JoinOperand,
    pub prefix: JoinOperand,
}

/// One original list operand. A final spread contributes its tail once.
pub struct ListItem<'a> {
    pub expression: Expr<'a>,
    pub is_tail: bool,
    pub judgment: Judgment,
    pub effect: JoinOperand,
    /// Static evaluation through this item, including identity folds.
    pub prefix: JoinOperand,
}

/// Allocation-free, source-ordered map entries with constant-time indexed access.
pub struct MapItems<'a> {
    entries: crate::syntax::MapEntries<'a>,
    facts: &'a [Option<Fact>],
    joins: &'a [crate::types::Join],
    indices: &'a [u32],
    remaining: std::ops::Range<usize>,
}

impl<'a> MapItems<'a> {
    /// Constant-time access by absolute entry index, independent of iteration.
    pub fn get(&self, index: usize) -> Option<MapItem<'a>> {
        let entry = self.entries.get(index)?;
        let key = self.facts.get(entry.key_expr.index())?.as_ref()?;
        let value = self.facts.get(entry.value.index())?.as_ref()?;
        let key_prefix = if index == 0 {
            key.effect
        } else {
            let slot = *self.indices.get(index.checked_mul(2)?.checked_sub(1)?)? as usize;
            self.joins.get(slot)?.result
        };
        let prefix = {
            let slot = *self.indices.get(index.checked_mul(2)?)? as usize;
            self.joins.get(slot)?.result
        };
        Some(MapItem {
            key: entry.key,
            key_text: entry.key_text,
            key_expr: entry.key_expr,
            key_judgment: key.judgment,
            key_effect: key.effect,
            key_prefix,
            value: entry.value,
            judgment: value.judgment,
            effect: value.effect,
            prefix,
        })
    }
}

impl<'a> Iterator for MapItems<'a> {
    type Item = MapItem<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth(n)?;
        self.get(index)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}

impl DoubleEndedIterator for MapItems<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth_back(n)?;
        self.get(index)
    }
}

impl ExactSizeIterator for MapItems<'_> {}

/// One validated import binding in a module analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Imported<'a> {
    pub module: &'a str,
    pub member: &'a str,
    pub binding: BindingId,
    pub origin: &'a Origin,
}

/// Resolve an already checked nominal ID in one owner's validated dependency
/// closure. Use only links from the source table that issued the ID. Link
/// construction checks that every interface belongs to that same table.
/// This does not make transitive names visible. Only the defining analysis
/// can supply a private or opaque representation. Clients use public_equality
/// for visible declarations, including those with opaque fields.
pub(crate) fn linked_declaration<'a>(
    links: &'a [modules::LinkedModule],
    id: crate::types::DeclarationId,
    work: &mut u32,
) -> Result<Option<&'a crate::types::TypeDeclaration>, Error> {
    Ok(linked_type(links, id, work)?
        .filter(|decl| decl.visibility == crate::types::TypeVisibility::Public))
}

// Keep the unfiltered lookup private. A client may use an opaque type's
// derived summary without gaining access to its layout or constructors.
fn linked_type<'a>(
    links: &'a [modules::LinkedModule],
    id: crate::types::DeclarationId,
    work: &mut u32,
) -> Result<Option<&'a crate::types::TypeDeclaration>, Error> {
    for link in links {
        crate::types::charge(work, 1)?;
        for group in link.types.groups() {
            crate::types::charge(work, 1)?;
            if let Some(decl) = group.get(id.ordinal() as usize).filter(|d| d.id == id) {
                return Ok(Some(decl));
            }
        }
    }
    Ok(None)
}

pub(crate) struct AnalysisMeta<'s> {
    module_types: Option<Families>,
    pub(crate) origin_source: u32,
    pub(crate) sources: Option<&'s SourceTable>,
    pub(crate) module: Option<ModuleIdentity>,
    pub(crate) linked: Option<Vec<modules::LinkedModule>>,
    pub(crate) dependencies: Vec<Analysis<'s>>,
}

pub struct Analysis<'s> {
    source: &'s str,
    revision: u32,
    pub(crate) meta: Option<Box<AnalysisMeta<'s>>>,
    prelude: Option<Prelude<'s>>,
    file: File,
    graph: Graph,
    entry: BindingId,
    tables: Tables,
    stats: SchemeStats,
}

impl<'s> Analysis<'s> {
    pub fn type_declarations(&self) -> &[crate::types::TypeDeclaration] {
        self.meta
            .as_ref()
            .and_then(|meta| meta.module_types.as_ref())
            .map_or(&self.tables.types, |group| group.as_slice())
    }

    pub fn source(&self) -> &'s str {
        self.source
    }
    /// Registered linked module imports, separate from ordinary/pinned prefixes.
    pub fn imported(&self, module: &str, member: &str) -> Option<Imported<'_>> {
        let linked = self.meta.as_ref()?.linked.as_deref()?;
        for linked in linked.iter() {
            if linked.module == module {
                for export in &linked.exports {
                    if export.name == member {
                        return Some(Imported {
                            module: &linked.module,
                            member: &export.name,
                            binding: export.binding,
                            origin: &export.origin,
                        });
                    }
                }
                return None;
            }
        }
        None
    }
    pub fn linked_modules(&self) -> impl Iterator<Item = &str> {
        self.meta
            .as_ref()
            .and_then(|meta| meta.linked.as_deref())
            .into_iter()
            .flat_map(|modules| modules.iter())
            .map(|module| module.module.as_str())
    }
    pub fn revision(&self) -> u32 {
        self.revision
    }
    /// Opaque origin source key used in this analysis. Legacy analyses use
    /// the caller revision; registered analyses use the command SourceId slot.
    pub fn origin_source(&self) -> u32 {
        self.meta
            .as_ref()
            .map_or(self.revision, |meta| meta.origin_source)
    }
    pub(crate) fn source_key(&self) -> u32 {
        self.origin_source()
    }
    /// Source table for multi-source analyses; legacy entry points retain
    /// opaque origins and return `None`.
    pub fn sources(&self) -> Option<&'s SourceTable> {
        self.meta.as_ref().and_then(|meta| meta.sources)
    }

    pub fn source_ref(&self, origin: &Origin) -> Option<SourceRef<'s>> {
        let sources = self.sources()?;
        let entry = sources.get(origin.source)?;
        if !span_in_bounds(entry.text, &origin.span) {
            return None;
        }
        Some(entry)
    }

    /// Borrow exact source text for a half-open origin span.
    pub fn source_text(&self, origin: &Origin) -> Option<&'s str> {
        let sources = self.sources()?;
        sources.resolve(origin)
    }
    pub fn file(&self) -> &File {
        &self.file
    }
    pub fn graph(&self) -> &Graph {
        &self.graph
    }
    pub fn entry(&self) -> BindingId {
        self.entry
    }
    pub fn stats(&self) -> SchemeStats {
        self.stats
    }
    /// Work spent classifying definitions, including groups that declined.
    pub fn retention_work(&self) -> u32 {
        self.tables.retention_work
    }
    pub fn bindings(&self) -> &[Binding] {
        &self.tables.bindings
    }

    /// Source-order definitions paired with their exact binding identities.
    pub fn definitions(&self) -> impl Iterator<Item = (crate::Definition<'_>, &Binding)> {
        self.file
            .definitions()
            .zip(self.tables.bindings.iter().filter(|b| b.top_level))
    }

    pub fn binding(&self, id: BindingId) -> Option<&Binding> {
        self.tables.binding(id)
    }

    /// Formal parameters in source order for an explicit definition or bound literal.
    pub fn parameters(&self, id: BindingId) -> Option<&[ParameterFact]> {
        let BindingKind::Function { parameters } = self.binding(id)?.kind else {
            return None;
        };
        Some(&self.tables.parameters[parameters.range()])
    }

    pub fn literal_parameters(&self, expr: Expr<'_>) -> Option<&[ParameterFact]> {
        let Detail::Literal(parameters) = self.fact(expr)?.detail else {
            return None;
        };
        Some(&self.tables.parameters[parameters.range()])
    }

    /// Pair each argument occurrence with its stage. Nested calls can append
    /// stages between two arguments of this expression.
    pub fn stages<'a>(
        &'a self,
        expr: Expr<'a>,
    ) -> Option<impl ExactSizeIterator<Item = (Expr<'a>, &'a Application)> + DoubleEndedIterator>
    {
        self.fact(expr)?;
        self.tables.stages(expr)
    }

    pub fn stage_count(&self) -> usize {
        self.tables.stages.len()
    }

    /// Ordered forward stages, including input-first evaluation joins.
    pub fn pipe<'a>(&'a self, expr: Expr<'a>) -> Option<PipeSteps<'a>> {
        self.tables.pipe(expr, self.fact(expr)?)
    }

    /// Checked short-circuit operator view with exact operand and join identity.
    pub fn short_circuit<'a>(&'a self, expr: Expr<'a>) -> Option<ShortCircuitSteps<'a>> {
        self.tables
            .short_circuit(expr, self.fact(expr)?, self.graph.joins())
    }

    /// Checked pinned collection call observation with exact argument and
    /// invocation join identities, callback schema and static body sites.
    pub fn collection<'a>(&'a self, expr: Expr<'a>) -> Option<CollectionCall<'a>> {
        if !self.file.owns(expr) {
            return None;
        }
        self.tables
            .collection(expr, &self.graph, self.origin_source())
    }

    /// Constant-time, allocation-free access to a pair in this analysis.
    /// A surrounding group has no construction of its own.
    pub fn pair<'a>(&'a self, expr: Expr<'a>) -> Option<PairConstruction<'a>> {
        self.tables.pair(expr, self.fact(expr)?)
    }

    /// Exact occurrence, even if a join reused a child's physical row.
    pub fn effect(&self, expr: Expr<'_>) -> Option<JoinOperand> {
        self.fact(expr).map(|fact| fact.effect)
    }

    /// Ordered map entries without allocation, including optional literal key
    /// bytes and ordered key/value prefixes.
    pub fn map<'a>(&'a self, expr: Expr<'a>) -> Option<MapItems<'a>> {
        self.tables.map(expr, self.fact(expr)?, self.graph.joins())
    }

    /// Ordered elements followed by the optional spread, without allocation.
    pub fn list<'a>(
        &'a self,
        expr: Expr<'a>,
    ) -> Option<
        impl ExactSizeIterator<Item = crate::analysis::ListItem<'a>> + DoubleEndedIterator + 'a,
    > {
        self.tables.list(expr, self.fact(expr)?, self.graph.joins())
    }

    /// Pattern identities are local to this parse, including discarded fields.
    pub fn pattern(&self, pattern: crate::Pattern<'_>) -> Option<PatternFact> {
        self.tables.pattern(&self.file.arena, pattern)
    }

    /// Reject expressions borrowed from another parse, even at identical spans.
    pub fn fact(&self, expr: Expr<'_>) -> Option<&Fact> {
        if !self.file.owns(expr) {
            return None;
        }
        self.tables.facts[expr.index()].as_ref()
    }

    /// Local `let rec` group members in source order.
    pub fn let_group_bindings(&self, expr: Expr<'_>) -> Option<&[BindingId]> {
        if !self.file.owns(expr) {
            return None;
        }
        let fact = self.tables.facts[expr.index()].as_ref()?;
        let Detail::LetGroup { start, len } = fact.detail else {
            return None;
        };
        self.tables.group_bindings.get(start..start + len)
    }

    /// All members of the recursive group that introduced this binding.
    pub fn recursive_group(&self, id: BindingId) -> Option<impl Iterator<Item = BindingId> + '_> {
        let group = self.binding(id)?.group?;
        Some(
            self.tables
                .bindings
                .iter()
                .filter(move |binding| binding.group == Some(group))
                .map(|binding| binding.id),
        )
    }
}

// Called only after checking ownership of the parent expression.
impl Tables {
    fn stages<'a>(
        &'a self,
        expr: Expr<'a>,
    ) -> Option<impl ExactSizeIterator<Item = (Expr<'a>, &'a Application)> + DoubleEndedIterator>
    {
        let Expression::Apply(_, args) = expr.kind() else {
            return None;
        };
        Some(args.iter().map(move |arg| {
            let index = self.facts[arg.index()].as_ref().unwrap().stage.unwrap();
            (arg, &self.stages[index])
        }))
    }

    fn pair<'a>(&self, expr: Expr<'a>, parent: &Fact) -> Option<PairConstruction<'a>> {
        let Expression::Pair(left, right) = expr.kind() else {
            return None;
        };
        let field = |expr: Expr<'a>| {
            let fact = self.facts[expr.index()]?;
            Some(PairField {
                expr,
                judgment: fact.judgment,
                effect: fact.effect,
            })
        };
        Some(PairConstruction {
            expr,
            span: expr.span(),
            left: field(left)?,
            right: field(right)?,
            judgment: parent.judgment,
            effect: parent.effect,
        })
    }
}

/// Check a command using the default graph and planner. Parsing has its own
/// byte and token limits. The caller supplies one allowance for all inference.
pub fn analyze<'s>(
    source: &'s str,
    revision: u32,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        None,
        None,
        Selection::Empty,
        Retention::Conservative,
    )
}

/// Use the same source checker with an explicitly selected capture planner.
pub fn analyze_with_planning<'s>(
    source: &'s str,
    revision: u32,
    work: &mut u32,
    planning: Planning,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        Some(planning),
        None,
        Selection::Empty,
        Retention::Conservative,
    )
}

/// Check against caller-selected operation signatures using the default planner.
pub fn analyze_with_prelude<'s>(
    source: &'s str,
    revision: u32,
    prelude: Prelude<'s>,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        None,
        Some(prelude),
        Selection::Empty,
        Retention::Conservative,
    )
}

/// Use the same prelude and checker with an explicit planner.
pub fn analyze_with_prelude_and_planning<'s>(
    source: &'s str,
    revision: u32,
    prelude: Prelude<'s>,
    work: &mut u32,
    planning: Planning,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        Some(planning),
        Some(prelude),
        Selection::Empty,
        Retention::Conservative,
    )
}

/// Check one complete command with explicit join construction and capture planning.
/// The optional prelude supplies operation signatures only.
pub fn analyze_with_retention<'s>(
    source: &'s str,
    revision: u32,
    prelude: Option<Prelude<'s>>,
    work: &mut u32,
    planning: Planning,
    retention: Retention,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        Some(planning),
        prelude,
        Selection::Empty,
        retention,
    )
}

/// Select up to two ordinary Pair projections, independently of operation
/// signatures. Repeated fields, duplicate declaration sites and reversed
/// spans are invalid caller input and return `Failure::InvalidHandle`.
pub fn analyze_with_projections<'s>(
    source: &'s str,
    revision: u32,
    prelude: Option<Prelude<'s>>,
    projections: &[ProjectionDeclaration],
    work: &mut u32,
    planning: Planning,
    retention: Retention,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        Some(planning),
        prelude,
        Selection::Projections(projections),
        retention,
    )
}

/// Select up to 17 bootstrap, range, bit or integer conversion declarations.
/// No declarations are implicit. Binary bit operations take two words of one
/// kind. Shifts take an `i32` count first. Population count returns `i32`.
/// Conversions require distinct integer kinds. Only lossless `from_*` and
/// explicit `wrapping_from_*` declarations are pure. The module for `u8` is
/// `U8`. Duplicate kinds, duplicate sites and reversed spans return
/// `Failure::InvalidHandle`.
pub fn analyze_with_ordinary<'s>(
    source: &'s str,
    revision: u32,
    prelude: Option<Prelude<'s>>,
    ordinary: &[OrdinaryDeclaration],
    work: &mut u32,
    planning: Planning,
    retention: Retention,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        Some(planning),
        prelude,
        Selection::Ordinary(ordinary),
        retention,
    )
}

/// Select up to four pinned collection declarations independently of the
/// five ordinary bootstrap entries. No declarations are implicit. Duplicate
/// kinds, duplicate sites and reversed spans return Failure::InvalidHandle.
pub fn analyze_with_pinned<'s>(
    source: &'s str,
    revision: u32,
    prelude: Option<Prelude<'s>>,
    pinned: &[PinnedDeclaration],
    work: &mut u32,
    planning: Planning,
    retention: Retention,
) -> Result<Analysis<'s>, Failure> {
    run(
        source,
        revision,
        work,
        Some(planning),
        prelude,
        Selection::Pinned(pinned),
        retention,
    )
}

fn run<'s>(
    source: &'s str,
    revision: u32,
    work: &mut u32,
    planning: Option<Planning>,
    prelude: Option<Prelude<'s>>,
    selection: Selection<'_>,
    retention: Retention,
) -> Result<Analysis<'s>, Failure> {
    let file = parse_file(source).map_err(|diagnostic| Failure::Parse {
        revision,
        diagnostic,
    })?;
    let declarations = prelude
        .map(|p| {
            crate::parse_prelude(p.source)
                .map(|ops| (p.revision, ops))
                .map_err(|diagnostic| Failure::Parse {
                    revision: p.revision,
                    diagnostic,
                })
        })
        .transpose()?;
    let contracts = prelude.map_or(&[][..], |p| p.contracts);
    let mut graph = Graph::default();
    let mut span = 0..source.len();
    let checked = (|| {
        let mut tx = match planning {
            Some(policy) => graph.begin_with_planning(work, policy)?,
            None => graph.begin(work)?,
        };
        let result = check::command(
            &mut tx,
            &file,
            source,
            revision,
            &mut span,
            check::Declarations {
                operations: declarations,
                contracts,
                selection,
            },
            retention,
        )?;
        let stats = tx.scheme_stats();
        tx.commit()?;
        Ok((result, stats))
    })();
    let ((entry, tables), stats) = checked.map_err(|problem: Problem| {
        problem.at(Origin {
            source: revision,
            span,
        })
    })?;
    Ok(Analysis {
        source,
        revision,
        meta: None,
        prelude,
        file,
        graph,
        entry,
        tables,
        stats,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_with_links<'s>(
    source: &'s str,
    revision: u32,
    origin_source: u32,
    work: &mut u32,
    planning: Option<Planning>,
    prelude: Option<Prelude<'s>>,
    selection: Selection<'_>,
    retention: Retention,
    sources: Option<&'s SourceTable>,
    links: &[modules::LinkedModuleSpec<'_>],
) -> Result<Analysis<'s>, Failure> {
    let file = parse_file(source).map_err(|diagnostic| Failure::Parse {
        revision: origin_source,
        diagnostic,
    })?;
    let declarations = prelude
        .map(|p| {
            crate::parse_prelude(p.source)
                .map(|ops| (p.revision, ops))
                .map_err(|diagnostic| Failure::Parse {
                    revision: p.revision,
                    diagnostic,
                })
        })
        .transpose()?;
    let contracts = prelude.map_or(&[][..], |p| p.contracts);
    let mut graph = Graph::default();
    let mut span = 0..source.len();
    let checked = (|| {
        let mut tx = match planning {
            Some(policy) => graph.begin_with_planning(work, policy)?,
            None => graph.begin(work)?,
        };
        let result = check::command_with_links(
            &mut tx,
            &file,
            source,
            origin_source,
            revision,
            &mut span,
            check::Declarations {
                operations: declarations,
                contracts,
                selection,
            },
            retention,
            links,
        )?;
        let stats = tx.scheme_stats();
        tx.commit()?;
        Ok((result, stats))
    })();
    let ((entry, tables, linked), stats) = checked.map_err(|problem: Problem| {
        problem.at(Origin {
            source: origin_source,
            span,
        })
    })?;
    let meta = sources.map(|sources| {
        Box::new(AnalysisMeta {
            origin_source,
            sources: Some(sources),
            module_types: None,
            module: None,
            dependencies: Vec::new(),
            linked,
        })
    });
    Ok(Analysis {
        source,
        revision,
        meta,
        prelude,
        file,
        graph,
        entry,
        tables,
        stats,
    })
}

/// Declaration selection for source-table analyses.
#[derive(Clone, Copy)]
pub enum SourceSelection<'a> {
    Empty,
    Projections(&'a [ProjectionDeclaration]),
    Ordinary(&'a [OrdinaryDeclaration]),
    Pinned(&'a [PinnedDeclaration]),
}

/// Explicit source slots for one command analysis. Every source used by the
/// analysis must be a slot in the caller-supplied [`SourceTable`].
pub struct SourceAnalysis<'a> {
    /// Command source slot.
    pub command: u32,
    /// Optional operation prelude source slot.
    pub prelude: Option<u32>,
    /// Caller revision retained for diagnostics.
    pub revision: u32,
    pub planning: Planning,
    pub retention: Retention,
    pub selection: SourceSelection<'a>,
}

impl<'a> SourceSelection<'a> {
    fn selection(self) -> Selection<'a> {
        match self {
            Self::Empty => Selection::Empty,
            Self::Projections(items) => Selection::Projections(items),
            Self::Ordinary(items) => Selection::Ordinary(items),
            Self::Pinned(items) => Selection::Pinned(items),
        }
    }
}

fn validate_scheme_spelling(
    sources: &SourceTable,
    origin: &Origin,
    namespace: &str,
    member: &str,
) -> Result<(), Failure> {
    let actual = sources.resolve(origin).ok_or(Failure::InvalidHandle)?;
    if !scheme_matches(actual, namespace, member) {
        return Err(Failure::InvalidHandle);
    }
    Ok(())
}

fn validate_source_selection(
    sources: &SourceTable,
    selection: SourceSelection<'_>,
    work: &mut u32,
) -> Result<(), Failure> {
    match selection {
        SourceSelection::Empty => Ok(()),
        SourceSelection::Projections(items) => {
            for item in items {
                let declaration = OrdinaryDeclaration::from(item);
                let (namespace, member) = declaration.kind.name();
                validate_scheme_spelling(sources, &declaration.origin, namespace, member)?;
            }
            Ok(())
        }
        SourceSelection::Ordinary(items) => {
            if items.len() > ordinary::MAX_ORDINARY {
                return Err(Failure::InvalidHandle);
            }
            crate::types::charge(work, items.len()).map_err(Failure::Resource)?;
            for declaration in items {
                let (namespace, member) = declaration.kind.name();
                validate_scheme_spelling(sources, &declaration.origin, namespace, member)?;
            }
            Ok(())
        }
        SourceSelection::Pinned(items) => {
            for declaration in items {
                let (namespace, member) = declaration.kind.name();
                validate_scheme_spelling(sources, &declaration.origin, namespace, member)?;
            }
            Ok(())
        }
    }
}

fn validate_source_observation<'a>(
    analysis: &Analysis<'a>,
    selection: SourceSelection<'_>,
) -> Result<(), Failure> {
    let inconsistent = |origin: &Origin| Failure::InconsistentAnalysis(origin.clone());
    match selection {
        SourceSelection::Empty => Ok(()),
        SourceSelection::Projections(items) => {
            let expected = analysis.ordinaries().len();
            if expected != items.len() {
                return Err(inconsistent(&Origin {
                    source: analysis.origin_source(),
                    span: 0..0,
                }));
            }
            for (item, expected) in analysis.ordinaries().zip(items) {
                let declaration = OrdinaryDeclaration::from(expected);
                if item.kind != declaration.kind || item.origin != &declaration.origin {
                    return Err(inconsistent(&declaration.origin));
                }
                if analysis
                    .graph()
                    .initializer(item.id)
                    .map(|(_, origin, _)| origin)
                    != Ok(&declaration.origin)
                    || analysis.binding(item.id).is_some()
                {
                    return Err(inconsistent(&declaration.origin));
                }
            }
            Ok(())
        }
        SourceSelection::Ordinary(items) => {
            if analysis.ordinaries().len() != items.len() {
                return Err(inconsistent(&Origin {
                    source: analysis.origin_source(),
                    span: 0..0,
                }));
            }
            for (item, expected) in analysis.ordinaries().zip(items) {
                if item.kind != expected.kind
                    || item.origin != &expected.origin
                    || analysis
                        .graph()
                        .initializer(item.id)
                        .map(|(_, origin, _)| origin)
                        != Ok(&expected.origin)
                    || analysis.binding(item.id).is_some()
                {
                    return Err(inconsistent(&expected.origin));
                }
            }
            Ok(())
        }
        SourceSelection::Pinned(items) => {
            if analysis.pinneds().len() != items.len() {
                return Err(inconsistent(&Origin {
                    source: analysis.origin_source(),
                    span: 0..0,
                }));
            }
            for (item, expected) in analysis.pinneds().zip(items) {
                if item.kind != expected.kind
                    || item.origin != &expected.origin
                    || analysis
                        .graph()
                        .initializer(item.id)
                        .map(|(_, origin, _)| origin)
                        != Ok(&expected.origin)
                    || analysis.binding(item.id).is_some()
                {
                    return Err(inconsistent(&expected.origin));
                }
            }
            Ok(())
        }
    }
}

fn source_prelude<'s>(
    sources: &'s SourceTable,
    slot: Option<u32>,
    contracts: &'s [OperationDeclaration],
) -> Result<Option<Prelude<'s>>, Failure> {
    match slot {
        Some(slot) => {
            let source = sources.text(slot).ok_or(Failure::InvalidHandle)?;
            Ok(Some(Prelude {
                source,
                revision: slot,
                contracts,
            }))
        }
        None => Ok(None),
    }
}

/// Check one command over a caller-supplied [`SourceTable`].
///
/// Declaration provenance is validated before parsing; post-check provenance
/// mismatches are `InconsistentAnalysis`. Legacy entry points keep opaque
/// revision origins and no table lookup.
#[allow(clippy::result_large_err)]
pub fn analyze_sources<'s>(
    sources: &'s SourceTable,
    config: SourceAnalysis<'_>,
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    analyze_sources_with_contracts(sources, config, &[], work)
}

/// Check one command over a source table with caller-selected operation
/// contracts anchored at the prelude source slot.
#[allow(clippy::result_large_err)]
pub fn analyze_sources_with_contracts<'s>(
    sources: &'s SourceTable,
    config: SourceAnalysis<'_>,
    contracts: &'s [OperationDeclaration],
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    let command_source = sources.text(config.command).ok_or(Failure::InvalidHandle)?;
    let prelude = source_prelude(sources, config.prelude, contracts)?;
    validate_source_selection(sources, config.selection, work)?;
    let analysis = run_with_links(
        command_source,
        config.revision,
        config.command,
        work,
        Some(config.planning),
        prelude,
        config.selection.selection(),
        config.retention,
        Some(sources),
        &[],
    )?;
    validate_source_observation(&analysis, config.selection)?;
    Ok(analysis)
}

/// Check one command with linked validated module interfaces.
#[allow(clippy::result_large_err)]
pub fn analyze_sources_with_modules<'s>(
    sources: &'s SourceTable,
    config: SourceAnalysis<'_>,
    imports: &[ModuleInterface<'_>],
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    analyze_sources_with_modules_with_contracts(sources, config, imports, &[], work)
}

/// Check one command with linked validated module interfaces and explicit
/// operation contracts anchored at the prelude source slot.
#[allow(clippy::result_large_err)]
pub fn analyze_sources_with_modules_with_contracts<'s>(
    sources: &'s SourceTable,
    config: SourceAnalysis<'_>,
    imports: &[ModuleInterface<'_>],
    contracts: &'s [OperationDeclaration],
    work: &mut u32,
) -> Result<Analysis<'s>, Failure> {
    let command_source = sources.text(config.command).ok_or(Failure::InvalidHandle)?;
    let prelude = source_prelude(sources, config.prelude, contracts)?;
    validate_source_selection(sources, config.selection, work)?;
    let links = modules::build_link_specs(sources, imports, true, work)?;
    let analysis = run_with_links(
        command_source,
        config.revision,
        config.command,
        work,
        Some(config.planning),
        prelude,
        config.selection.selection(),
        config.retention,
        Some(sources),
        &links,
    )?;
    validate_source_observation(&analysis, config.selection)?;
    Ok(analysis)
}

#[cfg(test)]
mod arithmetic_tests;
#[cfg(test)]
mod ordinary_tests;
#[cfg(test)]
mod pair_tests;
#[cfg(test)]
mod projection_tests;
#[cfg(test)]
mod provenance_tests;
#[cfg(test)]
mod purity_tests;
#[cfg(test)]
mod retention_faults;
