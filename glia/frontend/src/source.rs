//! Compiler-local source management and ordinary module resolution.
//!
//! Source bytes are programmer input. A [`SourceTable`] associates immutable
//! source text with dense local slots for `Origin` diagnostics and module
//! linking. It makes no authentication, digest or authority claim.
//!
//! [`resolve_modules`] loads only source modules referenced transitively by
//! the supplied root sources. A loader supplies a module by logical name or
//! reports that no source module has that name. Compiler primitives remain
//! separate declaration identities selected by the checker.

use crate::types::Origin;
use crate::Span;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static NEXT_SOURCE_TABLE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn span_in_bounds(text: &str, span: &Span) -> bool {
    span.start <= span.end
        && span.end <= text.len()
        && text.is_char_boundary(span.start)
        && text.is_char_boundary(span.end)
}

pub(crate) fn scheme_matches(text: &str, namespace: &str, member: &str) -> bool {
    text.len() == namespace.len() + 2 + member.len()
        && text.starts_with(namespace)
        && text.as_bytes().get(namespace.len()..namespace.len() + 2) == Some(b"::".as_slice())
        && text.as_bytes().get(namespace.len() + 2..) == Some(member.as_bytes())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceLimits {
    pub max_entries: usize,
    pub max_source_bytes: usize,
    pub max_total_source_bytes: usize,
}

impl SourceLimits {
    pub const fn new(
        max_entries: usize,
        max_source_bytes: usize,
        max_total_source_bytes: usize,
    ) -> Self {
        Self {
            max_entries,
            max_source_bytes,
            max_total_source_bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    LimitExceeded {
        field: &'static str,
        limit: usize,
        observed: usize,
    },
    LengthOverflow {
        field: &'static str,
    },
    AllocationFailed {
        field: &'static str,
    },
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LimitExceeded {
                field,
                limit,
                observed,
            } => write!(
                f,
                "source table {field} exceeds limit {limit}: observed {observed}"
            ),
            Self::LengthOverflow { field } => {
                write!(f, "source table {field} length overflow")
            }
            Self::AllocationFailed { field } => {
                write!(f, "source table allocation failed: {field}")
            }
        }
    }
}

impl std::error::Error for SourceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleError {
    InvalidName(String),
    InvalidPath(String),
}

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(f, "invalid module name: {name:?}"),
            Self::InvalidPath(path) => write!(f, "invalid module path: {path:?}"),
        }
    }
}

impl std::error::Error for ModuleError {}

/// One readable source module supplied by a library loader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    name: Arc<str>,
    path: Arc<str>,
    text: Arc<str>,
}

impl Module {
    pub fn new(
        name: impl Into<String>,
        path: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<Self, ModuleError> {
        let name = name.into();
        let path = path.into();
        validate_module_name(&name)?;
        validate_module_path(&path)?;
        Ok(Self {
            name: Arc::from(name),
            path: Arc::from(path),
            text: Arc::from(text.into()),
        })
    }

    pub fn name(&self) -> &str {
        self.name.as_ref()
    }

    pub fn path(&self) -> &str {
        self.path.as_ref()
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// Opaque owner of a checked module's declarations and definitions.
/// Command owners belong to a source table. A session can recognize the
/// same owner at different diagnostic slots in successive submissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleGeneration {
    pub(crate) owner: u64,
    pub(crate) slot: u32,
}

/// Logical module identity bound to one local source slot.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModuleIdentity {
    name: Arc<str>,
    path: Arc<str>,
    slot: u32,
    pub(crate) generation: ModuleGeneration,
}

impl ModuleIdentity {
    pub fn name(&self) -> &str {
        self.name.as_ref()
    }

    pub fn path(&self) -> &str {
        self.path.as_ref()
    }

    /// Diagnostic slot in the current source table.
    pub fn slot(&self) -> u32 {
        self.slot
    }

    /// During session admission this key is provisional until evaluation starts.
    pub fn generation(&self) -> ModuleGeneration {
        self.generation
    }
}

/// Borrowed view of one source table entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceRef<'a> {
    pub text: &'a str,
    pub module: Option<&'a str>,
    pub path: Option<&'a str>,
}

#[derive(Clone, Debug)]
struct Entry {
    text: Arc<str>,
    module: Option<(Arc<str>, Arc<str>)>,
}

#[derive(Clone, Copy)]
enum Metering {
    Limited,
    Exempt { limit: usize },
}

fn module_entry_bytes(module: &Module) -> usize {
    module
        .text
        .len()
        .saturating_add(module.name.len())
        .saturating_add(module.path.len())
}

/// Bounded compiler-local source storage. Slots never move and are not reused.
/// Identity and generation belong to this table instance; cloning is not
/// supported so independently modified tables cannot share graph validity.
#[derive(Debug)]
pub struct SourceTable {
    id: u64,
    generation: u64,
    limits: SourceLimits,
    entries: Vec<Entry>,
    total_bytes: usize,
    limited_entries: usize,
    limited_bytes: usize,
}

impl SourceTable {
    pub(crate) fn identity(&self) -> u64 {
        self.id
    }

    pub(crate) fn fresh_owner() -> u64 {
        NEXT_SOURCE_TABLE_ID.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn generation_of(&self, slot: u32) -> ModuleGeneration {
        ModuleGeneration {
            owner: self.id,
            slot,
        }
    }

    pub fn new(limits: SourceLimits) -> Self {
        Self {
            id: Self::fresh_owner(),
            generation: 0,
            limits,
            entries: Vec::new(),
            total_bytes: 0,
            limited_entries: 0,
            limited_bytes: 0,
        }
    }

    /// Insert an ordinary bounded source entry. Metadata counts toward entry and
    /// aggregate limits.
    pub fn push(&mut self, text: impl Into<String>) -> Result<u32, SourceError> {
        let text: Arc<str> = Arc::from(text.into());
        self.insert(text, None, Metering::Limited)
    }

    /// Insert the command source. Its `SOURCE_BYTES` allowance is independent of
    /// module and embedded bootstrap limits.
    pub fn push_command(&mut self, text: impl Into<String>) -> Result<u32, SourceError> {
        let text: Arc<str> = Arc::from(text.into());
        self.insert(
            text,
            None,
            Metering::Exempt {
                limit: crate::SOURCE_BYTES,
            },
        )
    }

    /// Insert compiler-owned bootstrap source outside module limits and entry
    /// counts.
    pub fn push_auxiliary(&mut self, text: impl Into<String>) -> Result<u32, SourceError> {
        let text: Arc<str> = Arc::from(text.into());
        self.insert(
            text,
            None,
            Metering::Exempt {
                limit: crate::SOURCE_BYTES,
            },
        )
    }

    pub fn push_module(&mut self, module: &Module) -> Result<u32, SourceError> {
        self.insert(
            Arc::clone(&module.text),
            Some((Arc::clone(&module.name), Arc::clone(&module.path))),
            Metering::Limited,
        )
    }

    fn insert(
        &mut self,
        text: Arc<str>,
        module: Option<(Arc<str>, Arc<str>)>,
        metering: Metering,
    ) -> Result<u32, SourceError> {
        self.entries
            .len()
            .checked_add(1)
            .ok_or(SourceError::LengthOverflow { field: "entries" })?;
        let metadata = module
            .as_ref()
            .map_or(0usize, |(name, path)| name.len().saturating_add(path.len()));
        let entry_bytes = text.len().saturating_add(metadata);
        let limited = match metering {
            Metering::Limited => {
                let limited_count = self
                    .limited_entries
                    .checked_add(1)
                    .ok_or(SourceError::LengthOverflow { field: "entries" })?;
                if limited_count > self.limits.max_entries {
                    return Err(SourceError::LimitExceeded {
                        field: "entries",
                        limit: self.limits.max_entries,
                        observed: limited_count,
                    });
                }
                if entry_bytes > self.limits.max_source_bytes {
                    return Err(SourceError::LimitExceeded {
                        field: "source bytes",
                        limit: self.limits.max_source_bytes,
                        observed: entry_bytes,
                    });
                }
                let total = self.limited_bytes.checked_add(entry_bytes).ok_or(
                    SourceError::LengthOverflow {
                        field: "total source bytes",
                    },
                )?;
                if total > self.limits.max_total_source_bytes {
                    return Err(SourceError::LimitExceeded {
                        field: "total source bytes",
                        limit: self.limits.max_total_source_bytes,
                        observed: total,
                    });
                }
                Some((limited_count, total))
            }
            Metering::Exempt { limit } => {
                if entry_bytes > limit {
                    return Err(SourceError::LimitExceeded {
                        field: "source bytes",
                        limit,
                        observed: entry_bytes,
                    });
                }
                None
            }
        };
        let total_bytes =
            self.total_bytes
                .checked_add(entry_bytes)
                .ok_or(SourceError::LengthOverflow {
                    field: "total source bytes",
                })?;
        self.entries
            .try_reserve(1)
            .map_err(|_| SourceError::AllocationFailed { field: "entries" })?;
        self.entries.push(Entry { text, module });
        self.total_bytes = total_bytes;
        if let Some((limited_count, total)) = limited {
            self.limited_entries = limited_count;
            self.limited_bytes = total;
        }
        self.generation = self.generation.wrapping_add(1);
        Ok((self.entries.len() - 1) as u32)
    }

    fn check_module_budget(
        &self,
        module: &Module,
        pending_entries: usize,
        pending_bytes: usize,
    ) -> Result<(), SourceError> {
        let count = self
            .limited_entries
            .checked_add(pending_entries)
            .and_then(|count| count.checked_add(1))
            .ok_or(SourceError::LengthOverflow { field: "entries" })?;
        if count > self.limits.max_entries {
            return Err(SourceError::LimitExceeded {
                field: "entries",
                limit: self.limits.max_entries,
                observed: count,
            });
        }
        let entry_bytes = module_entry_bytes(module);
        if entry_bytes > self.limits.max_source_bytes {
            return Err(SourceError::LimitExceeded {
                field: "source bytes",
                limit: self.limits.max_source_bytes,
                observed: entry_bytes,
            });
        }
        let total = self
            .limited_bytes
            .checked_add(pending_bytes)
            .and_then(|total| total.checked_add(entry_bytes))
            .ok_or(SourceError::LengthOverflow {
                field: "total source bytes",
            })?;
        if total > self.limits.max_total_source_bytes {
            return Err(SourceError::LimitExceeded {
                field: "total source bytes",
                limit: self.limits.max_total_source_bytes,
                observed: total,
            });
        }
        Ok(())
    }

    fn module_read_allowance(&self, pending_bytes: usize) -> usize {
        let used = self.limited_bytes.saturating_add(pending_bytes);
        let remaining = self.limits.max_total_source_bytes.saturating_sub(used);
        self.limits.max_source_bytes.min(remaining)
    }

    fn checkpoint(&self) -> (usize, usize, usize, usize, u64) {
        (
            self.entries.len(),
            self.total_bytes,
            self.limited_entries,
            self.limited_bytes,
            self.generation,
        )
    }

    fn rollback(&mut self, checkpoint: (usize, usize, usize, usize, u64)) {
        self.entries.truncate(checkpoint.0);
        self.total_bytes = checkpoint.1;
        self.limited_entries = checkpoint.2;
        self.limited_bytes = checkpoint.3;
        self.generation = checkpoint.4;
    }

    pub(crate) fn belongs_to_graph(&self, graph: &ModuleGraph) -> bool {
        graph.source == self.id && graph.generation == self.generation
    }
    pub fn get(&self, slot: u32) -> Option<SourceRef<'_>> {
        let entry = self.entries.get(slot as usize)?;
        let (module, path) = match &entry.module {
            Some((name, path)) => (Some(name.as_ref()), Some(path.as_ref())),
            None => (None, None),
        };
        Some(SourceRef {
            text: &entry.text,
            module,
            path,
        })
    }

    pub fn text(&self, slot: u32) -> Option<&str> {
        self.entries.get(slot as usize).map(|entry| &*entry.text)
    }

    pub(crate) fn text_arc(&self, slot: u32) -> Option<Arc<str>> {
        self.entries
            .get(slot as usize)
            .map(|entry| Arc::clone(&entry.text))
    }

    /// Resolve an origin when its slot exists and its half-open span lies on
    /// UTF-8 boundaries within that exact source text.
    pub fn resolve(&self, origin: &Origin) -> Option<&str> {
        let text = self.text(origin.source)?;
        if origin.span.start > origin.span.end
            || origin.span.end > text.len()
            || !text.is_char_boundary(origin.span.start)
            || !text.is_char_boundary(origin.span.end)
        {
            return None;
        }
        text.get(origin.span.clone())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

pub const LIBRARY_PATH: &str = "lib/glia/stdlib";
pub const LIBRARY_ENV: &str = "WW_GLIA_STDLIB";

pub fn module_filename(name: &str) -> Result<String, ModuleError> {
    validate_module_name(name)?;
    Ok(format!("{name}.glia"))
}

pub fn validate_module_name(name: &str) -> Result<(), ModuleError> {
    let token = glia_lex::next(name, 0);
    if name.is_empty()
        || token.span != (0..name.len())
        || token.value != name
        || !token.identifier()
    {
        return Err(ModuleError::InvalidName(name.to_owned()));
    }
    Ok(())
}

pub fn validate_module_path(path: &str) -> Result<(), ModuleError> {
    if path.is_empty()
        || !path.is_ascii()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || !path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(ModuleError::InvalidPath(path.to_owned()));
    }
    Ok(())
}

/// Resolved transitive source-module set in dependency-first order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleGraph {
    source: u64,
    generation: u64,
    modules: Vec<ModuleIdentity>,
    dependencies: BTreeMap<String, Vec<String>>,
    roots: BTreeMap<u32, Vec<String>>,
}

impl ModuleGraph {
    pub fn modules(&self) -> impl ExactSizeIterator<Item = &ModuleIdentity> {
        self.modules.iter()
    }

    pub fn module(&self, name: &str) -> Option<&ModuleIdentity> {
        self.modules
            .iter()
            .find(|module| module.name.as_ref() == name)
    }

    pub fn dependencies(&self, name: &str) -> &[String] {
        self.dependencies
            .get(name)
            .map_or(&[], |dependencies| dependencies.as_slice())
    }

    pub fn root_dependencies(&self, slot: u32) -> Option<&[String]> {
        self.roots.get(&slot).map(Vec::as_slice)
    }

    pub(crate) fn multiple_roots(&self) -> bool {
        self.roots.len() > 1
    }

    pub(crate) fn belongs_to(&self, sources: &SourceTable) -> bool {
        sources.belongs_to_graph(self)
    }
}

#[derive(Debug)]
pub enum ParseOrigin {
    Source(u32),
    Module { name: Arc<str>, path: Arc<str> },
}

#[derive(Debug)]
pub enum ResolveError<E> {
    Source(SourceError),
    Module(ModuleError),
    Parse {
        origin: ParseOrigin,
        diagnostic: crate::Diagnostic,
    },
    Provider(E),
    MissingRoot(u32),
    MissingModule(String),
    Cycle(Vec<String>),
    IdentityMismatch {
        requested: String,
        loaded: String,
    },
}

impl<E: fmt::Display> fmt::Display for ResolveError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(error) => error.fmt(f),
            Self::Module(error) => error.fmt(f),
            Self::Parse { origin, diagnostic } => match origin {
                ParseOrigin::Source(slot) => {
                    write!(f, "source slot {slot}: {diagnostic:?}")
                }
                ParseOrigin::Module { name, path } => {
                    write!(f, "module {name} ({path}): {diagnostic:?}")
                }
            },
            Self::Provider(error) => error.fmt(f),
            Self::MissingRoot(slot) => write!(f, "source slot {slot} not found"),
            Self::MissingModule(name) => write!(f, "source module {name:?} not found"),
            Self::Cycle(path) => {
                write!(f, "module dependency cycle: {}", path.join(" -> "))
            }
            Self::IdentityMismatch { requested, loaded } => write!(
                f,
                "module loader returned {loaded:?} for requested module {requested:?}"
            ),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for ResolveError<E> {}

/// Load source modules referenced by the root source slots and their
/// transitive dependencies. A loader returning `None` means no source module
/// has that name; the checker decides whether a primitive or an unresolved
/// name applies. The loader receives the remaining per-module text allowance so
/// filesystem-backed loaders can bound reads before allocating. Modules are
/// inserted into `table` only after the complete graph parses and validates
/// without cycles.
pub fn resolve_modules<E>(
    table: &mut SourceTable,
    roots: &[u32],
    mut load: impl FnMut(&str, usize) -> Result<Option<Module>, E>,
) -> Result<ModuleGraph, ResolveError<E>> {
    let mut state = ResolveState::new(table);
    for &slot in roots {
        let text = state
            .table
            .text_arc(slot)
            .ok_or(ResolveError::MissingRoot(slot))?;
        let references =
            collect_qualified_names(&text).map_err(|diagnostic| ResolveError::Parse {
                origin: ParseOrigin::Source(slot),
                diagnostic,
            })?;
        let mut root_dependencies = Vec::new();
        for name in references {
            if visit_module(&name, &mut load, &mut state)? {
                root_dependencies.push(name);
            }
        }
        state.roots.insert(slot, root_dependencies);
    }
    commit_state(state)
}

/// A phrase and its resolved source dependencies. The borrowed syntax keeps
/// the import sites tied to the exact submission used during discovery.
pub struct ResolvedPhrase<'p> {
    pub(crate) parsed: &'p crate::ParsedPhrase,
    pub(crate) graph: ModuleGraph,
    pub(crate) direct: BTreeMap<String, BTreeMap<String, Span>>,
}

/// Discover dependencies of a parsed submission through the ordinary resolver.
/// Missing names remain available to the checker's namespace diagnostics.
pub fn resolve_phrase<'p, E>(
    table: &mut SourceTable,
    parsed: &'p crate::ParsedPhrase,
    mut load: impl FnMut(&str, usize) -> Result<Option<Module>, E>,
) -> Result<ResolvedPhrase<'p>, ResolveError<E>> {
    let mut names = BTreeMap::<String, BTreeMap<String, Span>>::new();
    let mut record = |name: &crate::Name| {
        if let Some(module) = &name.module {
            let site = module.span.start..name.member.span.end;
            let members = names.entry(module.value.clone()).or_default();
            let first = members
                .entry(name.member.value.clone())
                .or_insert_with(|| site.clone());
            if site.start < first.start {
                *first = site;
            }
        }
    };
    match parsed.root() {
        crate::Phrase::Types(types) => collect_types(types, &mut record),
        crate::Phrase::Expression(expr) => collect_expr(expr, &mut record),
        crate::Phrase::Definition(def) => collect_expr(def.body, &mut record),
        crate::Phrase::Group(group) => {
            for def in group.definitions() {
                collect_expr(def.body, &mut record);
            }
        }
    }
    let mut state = ResolveState::new(table);
    let mut direct = BTreeMap::new();
    for (name, site) in names {
        if visit_module(&name, &mut load, &mut state)? {
            direct.insert(name, site);
        }
    }
    Ok(ResolvedPhrase {
        parsed,
        graph: commit_state(state)?,
        direct,
    })
}

/// Load one named source module and its transitive dependencies.
pub fn resolve_module<E>(
    table: &mut SourceTable,
    entry: &str,
    mut load: impl FnMut(&str, usize) -> Result<Option<Module>, E>,
) -> Result<ModuleGraph, ResolveError<E>> {
    let mut state = ResolveState::new(table);
    if !visit_module(entry, &mut load, &mut state)? {
        return Err(ResolveError::MissingModule(entry.to_owned()));
    }
    commit_state(state)
}

struct ResolvedModule {
    module: Module,
    dependencies: Vec<String>,
}

struct ResolveState<'a> {
    table: &'a mut SourceTable,
    loaded: BTreeSet<String>,
    stack: Vec<String>,
    pending: Vec<ResolvedModule>,
    pending_entries: usize,
    pending_bytes: usize,
    roots: BTreeMap<u32, Vec<String>>,
}

impl<'a> ResolveState<'a> {
    fn new(table: &'a mut SourceTable) -> Self {
        Self {
            table,
            loaded: BTreeSet::new(),
            stack: Vec::new(),
            pending: Vec::new(),
            pending_entries: 0,
            pending_bytes: 0,
            roots: BTreeMap::new(),
        }
    }

    fn module_read_allowance(&self) -> usize {
        self.table.module_read_allowance(self.pending_bytes)
    }

    fn admit_module_budget(&mut self, module: &Module) -> Result<(), SourceError> {
        self.table
            .check_module_budget(module, self.pending_entries, self.pending_bytes)?;
        self.pending_entries = self
            .pending_entries
            .checked_add(1)
            .ok_or(SourceError::LengthOverflow { field: "entries" })?;
        self.pending_bytes = self
            .pending_bytes
            .checked_add(module_entry_bytes(module))
            .ok_or(SourceError::LengthOverflow {
                field: "total source bytes",
            })?;
        Ok(())
    }
}

fn visit_module<E>(
    name: &str,
    load: &mut impl FnMut(&str, usize) -> Result<Option<Module>, E>,
    state: &mut ResolveState<'_>,
) -> Result<bool, ResolveError<E>> {
    if state.loaded.contains(name) {
        return Ok(true);
    }
    if let Some(position) = state.stack.iter().position(|entry| entry == name) {
        let mut cycle = state.stack[position..].to_vec();
        cycle.push(name.to_owned());
        return Err(ResolveError::Cycle(cycle));
    }
    let allowance = state.module_read_allowance();
    let Some(module) = load(name, allowance).map_err(ResolveError::Provider)? else {
        return Ok(false);
    };
    if module.name() != name {
        return Err(ResolveError::IdentityMismatch {
            requested: name.to_owned(),
            loaded: module.name().to_owned(),
        });
    }
    state
        .admit_module_budget(&module)
        .map_err(ResolveError::Source)?;
    let references =
        collect_qualified_names(module.text()).map_err(|diagnostic| ResolveError::Parse {
            origin: ParseOrigin::Module {
                name: Arc::clone(&module.name),
                path: Arc::clone(&module.path),
            },
            diagnostic,
        })?;
    state.stack.push(name.to_owned());
    let mut dependencies = Vec::new();
    for dependency in references {
        if visit_module(&dependency, load, state)? {
            dependencies.push(dependency);
        }
    }
    state.stack.pop();
    state.loaded.insert(name.to_owned());
    state.pending.push(ResolvedModule {
        module,
        dependencies,
    });
    Ok(true)
}

fn commit_state<E>(state: ResolveState<'_>) -> Result<ModuleGraph, ResolveError<E>> {
    let ResolveState {
        table,
        pending,
        roots,
        ..
    } = state;
    let checkpoint = table.checkpoint();
    let mut modules = Vec::with_capacity(pending.len());
    let mut dependencies = BTreeMap::new();
    let result = (|| {
        for resolved in pending {
            let name = Arc::clone(&resolved.module.name);
            let path = Arc::clone(&resolved.module.path);
            let slot = table
                .push_module(&resolved.module)
                .map_err(ResolveError::Source)?;
            dependencies.insert(name.as_ref().to_owned(), resolved.dependencies);
            modules.push(ModuleIdentity {
                name,
                path,
                slot,
                generation: table.generation_of(slot),
            });
        }
        Ok::<_, ResolveError<E>>(())
    })();
    if let Err(error) = result {
        table.rollback(checkpoint);
        return Err(error);
    }
    Ok(ModuleGraph {
        source: table.id,
        generation: table.generation,
        modules,
        dependencies,
        roots,
    })
}

fn collect_qualified_names(text: &str) -> Result<BTreeSet<String>, crate::Diagnostic> {
    let parsed = crate::parser::parse_file_for_check(text)?;
    let mut names = BTreeSet::new();
    let mut record = |name: &crate::Name| {
        if let Some(module) = &name.module {
            names.insert(module.value.clone());
        }
    };
    collect_types(parsed.types(), &mut record);
    for definition in parsed.definitions() {
        collect_expr(definition.body, &mut record);
    }
    Ok(names)
}

fn collect_types(types: &[crate::TypeSyntax], record: &mut impl FnMut(&crate::Name)) {
    for ty in types {
        for payload in ty.constructors.iter().filter_map(|c| c.payload.as_ref()) {
            for node in &payload.nodes {
                if let crate::TypeExprKind::Named(name, _) = &node.value {
                    record(name);
                }
            }
        }
    }
}

fn collect_pattern(pattern: crate::Pattern<'_>, record: &mut impl FnMut(&crate::Name)) {
    let mut stack = vec![pattern];
    while let Some(p) = stack.pop() {
        use crate::PatternKind as P;
        match p.kind() {
            P::Constructor(name, payload) => {
                record(name);
                stack.extend(payload)
            }
            P::Pair(a, b) | P::Cons(a, b) => stack.extend([a, b]),
            P::Tuple(fields) => stack.extend(fields.iter()),
            P::Some(child) => stack.push(child),
            P::Bind(_) | P::EmptyList | P::None | P::Bool(_) => (),
        }
    }
}

fn collect_expr(expr: crate::Expr<'_>, record: &mut impl FnMut(&crate::Name)) {
    let mut stack = vec![expr];
    while let Some(expr) = stack.pop() {
        match expr.kind() {
            crate::Expression::Name(name) => record(name),
            crate::Expression::Perform(_, argument) => {
                // Operation names resolve only through the operation prelude;
                // they never introduce a source-module dependency.
                stack.push(argument);
            }
            crate::Expression::Group(child) | crate::Expression::Negate(_, child) => {
                stack.push(child)
            }
            crate::Expression::Compare(left, _, right)
            | crate::Expression::ShortCircuit(left, _, right) => {
                stack.push(left);
                stack.push(right);
            }
            crate::Expression::If(condition, when_true, when_false) => {
                stack.push(condition);
                stack.push(when_true);
                stack.push(when_false);
            }
            crate::Expression::Tuple(fields) => stack.extend(fields.iter()),
            crate::Expression::Pair(left, right) => {
                stack.push(left);
                stack.push(right);
            }
            crate::Expression::LetGroup(group, tail) => {
                stack.extend(group.definitions().map(|def| def.body));
                stack.push(tail);
            }
            crate::Expression::Let(binding, tail) => {
                stack.push(binding.body);
                stack.push(tail);
            }
            crate::Expression::Func(_, body) => stack.push(body),
            crate::Expression::Apply(callee, arguments) => {
                stack.push(callee);
                stack.extend(arguments.iter());
            }
            crate::Expression::Infix(first, terms) => {
                stack.push(first);
                stack.extend(terms.iter().map(|(_, term)| term));
            }
            crate::Expression::Pipe(first, stages) => {
                stack.push(first);
                stack.extend(stages.iter().map(|(_, stage)| stage));
            }
            crate::Expression::Map(entries) => {
                stack.extend(
                    entries
                        .iter()
                        .flat_map(|entry| [entry.key_expr, entry.value]),
                );
            }
            crate::Expression::List(arguments, spread) => {
                stack.extend(arguments.iter());
                if let Some(spread) = spread {
                    stack.push(spread);
                }
            }
            crate::Expression::OptionNone => {}
            crate::Expression::OptionSome(inner) => stack.push(inner),
            crate::Expression::Match(subject, arms) => {
                stack.push(subject);
                for (pattern, arm) in arms.iter() {
                    collect_pattern(pattern, record);
                    stack.push(arm);
                }
            }
            crate::Expression::Destructure(pattern, value, body) => {
                collect_pattern(pattern, record);
                stack.push(value);
                stack.push(body);
            }
            crate::Expression::Integer(_)
            | crate::Expression::Magnitude { .. }
            | crate::Expression::Bool(_)
            | crate::Expression::String(_)
            | crate::Expression::Bytes(_)
            | crate::Expression::Unit => {}
        }
    }
}

/// Read-only source-module loader for an ordinary FHS standard-library
/// directory exposed at a known-CID path, conventionally `/ipfs/<dir-cid>`.
///
/// Listing reads entry names and types. Loading reads one validated file name.
/// The Host verifies directory selection. The ordinary Cell treats the
/// known-CID path as read-only; its shared cache materializes subpaths through
/// the configured pinner. The Host's `RetainedPinner` reads them through
/// `cell::image::read_verified_path`, which verifies UnixFS directory and file
/// blocks and returns `MissingPath` for an absent edge; the generic
/// `HttpClient` pinner delegates to Kubo `cat` without that per-file
/// verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FhsLibrary {
    root: String,
}

impl FhsLibrary {
    pub fn new(root: impl Into<String>) -> Result<Self, String> {
        let root = root.into();
        let trimmed = root.trim_end_matches('/');
        let relative = trimmed.strip_prefix('/').unwrap_or("");
        if relative.is_empty()
            || root.contains('\0')
            || root.contains('\\')
            || relative
                .split('/')
                .any(|part| part.is_empty() || part == ".." || part == ".")
        {
            return Err(format!("invalid standard library root {root:?}"));
        }
        Ok(Self {
            root: trimmed.to_owned(),
        })
    }

    pub fn from_env() -> Result<Option<Self>, String> {
        let Some(root) = std::env::var_os(LIBRARY_ENV) else {
            return Ok(None);
        };
        let root = root
            .into_string()
            .map_err(|_| format!("{LIBRARY_ENV} is not valid UTF-8"))?;
        let cid = root
            .strip_prefix("/ipfs/")
            .ok_or_else(|| format!("{LIBRARY_ENV} must name an /ipfs/<cid> directory"))?;
        if cid.is_empty() || !cid.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(format!("{LIBRARY_ENV} must name an /ipfs/<cid> directory"));
        }
        Ok(Some(Self { root }))
    }

    pub fn load(&self, name: &str) -> Result<Option<Module>, String> {
        self.load_within(name, crate::SOURCE_BYTES)
    }

    /// Return sorted validated module names available as `<Name>.glia` regular
    /// files in this directory. Other files, invalid module names and
    /// directories are ignored. Reads only directory entries; module source is
    /// not opened or parsed. The returned list is never prefix-truncated:
    /// callers must filter their completion prefix before applying response
    /// bounds so matches anywhere in the directory remain eligible.
    pub fn module_names(&self) -> Result<Vec<String>, String> {
        let directory =
            std::fs::read_dir(&self.root).map_err(|error| format!("{}: {error}", self.root))?;
        let mut names = Vec::new();
        for entry in directory {
            let entry = entry.map_err(|error| format!("{}: {error}", self.root))?;
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Some(name) = file_name.strip_suffix(".glia") else {
                continue;
            };
            if validate_module_name(name).is_err() {
                continue;
            }
            let file_type = entry
                .file_type()
                .map_err(|error| format!("{}/{file_name}: {error}", self.root))?;
            if !file_type.is_file() {
                continue;
            }
            names.push(name.to_owned());
        }
        names.sort_unstable();
        Ok(names)
    }

    /// Read one module file while allocating at most `max_bytes + 1` bytes of
    /// source text. A file larger than `max_bytes` is rejected before parsing or
    /// inserting into a source table.
    pub fn load_within(&self, name: &str, max_bytes: usize) -> Result<Option<Module>, String> {
        self.load_for_lookup(name, max_bytes, &mut None)
    }

    // Keep the existing provider diagnostic for compiler callers. Lookup also
    // needs to distinguish an exhausted allowance from an ordinary I/O error.
    pub(crate) fn load_for_lookup(
        &self,
        name: &str,
        max_bytes: usize,
        resource: &mut Option<SourceError>,
    ) -> Result<Option<Module>, String> {
        use std::io::Read as _;

        let filename = module_filename(name).map_err(|error| error.to_string())?;
        let path = format!("{}/{filename}", self.root);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{path}: {error}")),
        };
        let read_limit = max_bytes.saturating_add(1);
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(read_limit).map_err(|_| {
            *resource = Some(SourceError::AllocationFailed {
                field: "module bytes",
            });
            format!("{path}: allocation failed")
        })?;
        file.take(u64::try_from(read_limit).unwrap_or(u64::MAX))
            .read_to_end(&mut bytes)
            .map_err(|error| format!("{path}: {error}"))?;
        if bytes.len() > max_bytes {
            *resource = Some(SourceError::LimitExceeded {
                field: "module bytes",
                limit: max_bytes,
                observed: bytes.len(),
            });
            return Err(format!(
                "{path}: module source exceeds remaining allowance of {max_bytes} bytes"
            ));
        }
        let text = String::from_utf8(bytes).map_err(|error| format!("{path}: {error}"))?;
        Module::new(name, format!("{LIBRARY_PATH}/{filename}"), text)
            .map(Some)
            .map_err(|error| error.to_string())
    }
}
