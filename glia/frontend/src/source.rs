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
use std::sync::Arc;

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

/// Logical module identity bound to one local source slot.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModuleIdentity {
    name: Arc<str>,
    path: Arc<str>,
    slot: u32,
}

impl ModuleIdentity {
    pub fn name(&self) -> &str {
        self.name.as_ref()
    }

    pub fn path(&self) -> &str {
        self.path.as_ref()
    }

    pub fn slot(&self) -> u32 {
        self.slot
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

/// Bounded compiler-local source storage. Slots never move and are not reused.
#[derive(Clone, Debug)]
pub struct SourceTable {
    limits: SourceLimits,
    entries: Vec<Entry>,
    total_bytes: usize,
}

impl SourceTable {
    pub fn new(limits: SourceLimits) -> Self {
        Self {
            limits,
            entries: Vec::new(),
            total_bytes: 0,
        }
    }

    pub fn push(&mut self, text: impl Into<String>) -> Result<u32, SourceError> {
        let text: Arc<str> = Arc::from(text.into());
        self.insert(text, None)
    }

    pub fn push_module(&mut self, module: &Module) -> Result<u32, SourceError> {
        self.insert(
            Arc::clone(&module.text),
            Some((Arc::clone(&module.name), Arc::clone(&module.path))),
        )
    }

    fn insert(
        &mut self,
        text: Arc<str>,
        module: Option<(Arc<str>, Arc<str>)>,
    ) -> Result<u32, SourceError> {
        let count = self
            .entries
            .len()
            .checked_add(1)
            .ok_or(SourceError::LengthOverflow { field: "entries" })?;
        if count > self.limits.max_entries {
            return Err(SourceError::LimitExceeded {
                field: "entries",
                limit: self.limits.max_entries,
                observed: count,
            });
        }
        let metadata = module
            .as_ref()
            .map_or(0usize, |(name, path)| name.len().saturating_add(path.len()));
        let entry_bytes = text.len().saturating_add(metadata);
        if entry_bytes > self.limits.max_source_bytes {
            return Err(SourceError::LimitExceeded {
                field: "source bytes",
                limit: self.limits.max_source_bytes,
                observed: entry_bytes,
            });
        }
        let total =
            self.total_bytes
                .checked_add(entry_bytes)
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
        self.entries
            .try_reserve(1)
            .map_err(|_| SourceError::AllocationFailed { field: "entries" })?;
        self.entries.push(Entry { text, module });
        self.total_bytes = total;
        Ok((self.entries.len() - 1) as u32)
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

    fn text_arc(&self, slot: u32) -> Option<Arc<str>> {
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

    pub fn root_dependencies(&self, slot: u32) -> &[String] {
        self.roots
            .get(&slot)
            .map_or(&[], |dependencies| dependencies.as_slice())
    }
}

#[derive(Debug)]
pub enum ResolveError<E> {
    Source(SourceError),
    Module(ModuleError),
    Parse {
        slot: u32,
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
            Self::Parse { slot, diagnostic } => {
                write!(f, "source slot {slot}: {diagnostic:?}")
            }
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
/// name applies. Each loaded module is inserted into `table`.
pub fn resolve_modules<E>(
    table: &mut SourceTable,
    roots: &[u32],
    mut load: impl FnMut(&str) -> Result<Option<Module>, E>,
) -> Result<ModuleGraph, ResolveError<E>> {
    let mut state = ResolveState::new(table);
    for &slot in roots {
        let text = state
            .table
            .text_arc(slot)
            .ok_or(ResolveError::MissingRoot(slot))?;
        let references = collect_qualified_names(&text)
            .map_err(|diagnostic| ResolveError::Parse { slot, diagnostic })?;
        let mut root_dependencies = Vec::new();
        for name in references {
            if let Some(loaded) = visit_module(&name, &mut load, &mut state)? {
                root_dependencies.push(loaded.name().to_owned());
            }
        }
        state.roots.insert(slot, root_dependencies);
    }
    Ok(ModuleGraph {
        modules: state.order,
        dependencies: state.dependencies,
        roots: state.roots,
    })
}

/// Load one named source module and its transitive dependencies.
pub fn resolve_module<E>(
    table: &mut SourceTable,
    entry: &str,
    mut load: impl FnMut(&str) -> Result<Option<Module>, E>,
) -> Result<ModuleGraph, ResolveError<E>> {
    let mut state = ResolveState::new(table);
    visit_module(entry, &mut load, &mut state)?
        .ok_or_else(|| ResolveError::MissingModule(entry.to_owned()))?;
    Ok(ModuleGraph {
        modules: state.order,
        dependencies: state.dependencies,
        roots: state.roots,
    })
}

struct ResolveState<'a> {
    table: &'a mut SourceTable,
    loaded: BTreeMap<String, ModuleIdentity>,
    stack: Vec<String>,
    order: Vec<ModuleIdentity>,
    dependencies: BTreeMap<String, Vec<String>>,
    roots: BTreeMap<u32, Vec<String>>,
}

impl<'a> ResolveState<'a> {
    fn new(table: &'a mut SourceTable) -> Self {
        Self {
            table,
            loaded: BTreeMap::new(),
            stack: Vec::new(),
            order: Vec::new(),
            dependencies: BTreeMap::new(),
            roots: BTreeMap::new(),
        }
    }
}

fn visit_module<E>(
    name: &str,
    load: &mut impl FnMut(&str) -> Result<Option<Module>, E>,
    state: &mut ResolveState<'_>,
) -> Result<Option<ModuleIdentity>, ResolveError<E>> {
    if let Some(loaded) = state.loaded.get(name) {
        return Ok(Some(loaded.clone()));
    }
    if let Some(position) = state.stack.iter().position(|entry| entry == name) {
        let mut cycle = state.stack[position..].to_vec();
        cycle.push(name.to_owned());
        return Err(ResolveError::Cycle(cycle));
    }
    let Some(module) = load(name).map_err(ResolveError::Provider)? else {
        return Ok(None);
    };
    if module.name() != name {
        return Err(ResolveError::IdentityMismatch {
            requested: name.to_owned(),
            loaded: module.name().to_owned(),
        });
    }
    let slot = state
        .table
        .push_module(&module)
        .map_err(ResolveError::Source)?;
    let identity = ModuleIdentity {
        name: Arc::clone(&module.name),
        path: Arc::clone(&module.path),
        slot,
    };
    state.stack.push(name.to_owned());
    let references = collect_qualified_names(module.text())
        .map_err(|diagnostic| ResolveError::Parse { slot, diagnostic })?;
    let mut dependencies = Vec::new();
    for dependency in references {
        if let Some(loaded) = visit_module(&dependency, load, state)? {
            dependencies.push(loaded.name().to_owned());
        }
    }
    state.stack.pop();
    state.loaded.insert(name.to_owned(), identity.clone());
    state.order.push(identity.clone());
    state.dependencies.insert(name.to_owned(), dependencies);
    Ok(Some(identity))
}

fn collect_qualified_names(text: &str) -> Result<BTreeSet<String>, crate::Diagnostic> {
    let parsed = crate::parse_file(text)?;
    let mut names = BTreeSet::new();
    for definition in parsed.definitions() {
        collect_expr(definition.body, &mut names);
    }
    Ok(names)
}

fn collect_name(name: &crate::Name, names: &mut BTreeSet<String>) {
    if let Some(module) = &name.module {
        names.insert(module.value.clone());
    }
}

fn collect_expr(expr: crate::Expr<'_>, names: &mut BTreeSet<String>) {
    let mut stack = vec![expr];
    while let Some(expr) = stack.pop() {
        match expr.kind() {
            crate::Expression::Name(name) => collect_name(name, names),
            crate::Expression::Perform(name, argument) => {
                collect_name(name, names);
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
            crate::Expression::Pair(left, right) => {
                stack.push(left);
                stack.push(right);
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
                stack.extend(entries.iter().map(|entry| entry.value));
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
                stack.extend(arms.iter().map(|(_, arm)| arm));
            }
            crate::Expression::Destructure(_, value, body) => {
                stack.push(value);
                stack.push(body);
            }
            crate::Expression::Integer(_)
            | crate::Expression::Bool(_)
            | crate::Expression::String(_)
            | crate::Expression::Unit => {}
        }
    }
}

/// Read-only source-module loader for an ordinary FHS standard-library
/// directory exposed at a known-CID path, conventionally `/ipfs/<dir-cid>`.
///
/// The directory is read lazily by validated module file name. No directory
/// enumeration, network, mutation or independent authentication policy exists.
/// The Cell's existing filesystem treats the known-CID path as read-only and
/// verifies block content identity.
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
        let filename = module_filename(name).map_err(|error| error.to_string())?;
        let path = format!("{}/{filename}", self.root);
        match std::fs::read_to_string(&path) {
            Ok(text) => Module::new(name, format!("{LIBRARY_PATH}/{filename}"), text)
                .map(Some)
                .map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{path}: {error}")),
        }
    }
}
