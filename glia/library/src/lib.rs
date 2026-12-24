//! Verified Glia source snapshots and deterministic module resolution.
//!
//! This crate is the authority-free consumer boundary for authenticated source
//! libraries. It owns verified source bytes and revision-qualified identities;
//! it exposes no filesystem, network, root selection, `Runtime`, `Executor` or
//! grant API. Host provisioning verifies bytes against the installed release
//! before constructing a [`Snapshot`].
//!
//! Dependency edges are caller-supplied data. Source syntax, imports, public
//! visibility and package inventory encoding remain review decisions; this
//! crate resolves the graph deterministically once those edges are supplied.
//!
//! The consumer handle is read-only:
//!
//! ```compile_fail
//! let snapshot: glia_library::Snapshot = todo!();
//! snapshot.modules_mut();
//! ```
//! ```compile_fail
//! let snapshot: glia_library::Snapshot = todo!();
//! let _ = &snapshot.modules;
//! ```
//! ```compile_fail
//! let snapshot: glia_library::Snapshot = todo!();
//! snapshot.ipfs();
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub type Span = std::ops::Range<usize>;

/// Identity of one authenticated source-library snapshot.
///
/// `root` is the independently retained immutable baseline/effective root,
/// `descriptor` is the authenticated release descriptor CID, `inventory` is the
/// signed index artifact CID and `profile` selects the supported library
/// language contract. Tool CIDs are not part of this identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SnapshotIdentity {
    pub root: String,
    pub descriptor: String,
    pub inventory: String,
    pub profile: String,
}

/// A revision-qualified logical module identity inside one snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleIdentity {
    snapshot: SnapshotIdentity,
    name: String,
}

impl ModuleIdentity {
    pub fn snapshot(&self) -> &SnapshotIdentity {
        &self.snapshot
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// One signed source file and its verified bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFile {
    path: String,
    digest: [u8; 32],
    bytes: Box<[u8]>,
}

impl SourceFile {
    pub fn new(path: impl Into<String>, digest: [u8; 32], bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            digest,
            bytes: bytes.into().into_boxed_slice(),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Exact signed-path and half-open byte range of an edge or diagnostic.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceSite {
    pub path: String,
    pub span: Span,
}

impl SourceSite {
    pub fn new(path: impl Into<String>, span: Span) -> Self {
        Self {
            path: path.into(),
            span,
        }
    }

    fn sort_key(&self) -> (&str, usize, usize) {
        (&self.path, self.span.start, self.span.end)
    }
}

impl PartialOrd for SourceSite {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SourceSite {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.sort_key().cmp(&other.sort_key())
    }
}

/// One caller-supplied dependency edge: `from` module refers to `to` module.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Dependency {
    pub from: String,
    pub to: String,
    pub site: Option<SourceSite>,
}

impl Dependency {
    pub fn new(from: impl Into<String>, to: impl Into<String>, site: Option<SourceSite>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            site,
        }
    }

    fn site_key(&self) -> Option<(&str, usize, usize)> {
        self.site.as_ref().map(SourceSite::sort_key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    EmptyModuleName,
    EmptyModuleFiles {
        name: String,
    },
    InvalidSourcePath {
        module: String,
        path: String,
    },
    DuplicateIdentity {
        name: String,
        first_path: String,
        second_path: String,
    },
    DuplicateSource {
        path: String,
        first_module: String,
        second_module: String,
    },
    MissingPrelude {
        prelude: String,
    },
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyModuleName => f.write_str("empty library module name"),
            Self::EmptyModuleFiles { name } => {
                write!(f, "library module has no signed source: {name}")
            }
            Self::InvalidSourcePath { module, path } => {
                write!(
                    f,
                    "invalid signed source path for module {module}: {path:?}"
                )
            }
            Self::DuplicateIdentity {
                name,
                first_path,
                second_path,
            } => write!(
                f,
                "duplicate library module identity {name}: {first_path} and {second_path}"
            ),
            Self::DuplicateSource {
                path,
                first_module,
                second_module,
            } => write!(
                f,
                "duplicate signed source path {path}: {first_module} and {second_module}"
            ),
            Self::MissingPrelude { prelude } => {
                write!(f, "missing library prelude module: {prelude}")
            }
        }
    }
}

impl std::error::Error for SnapshotError {}

/// A read-only, verified source snapshot.
///
/// Construction sorts modules and files by stable snapshot-relative path and
/// rejects duplicate identities and duplicate signed paths. Bytes are owned by
/// this value and remain available independently of later generations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    identity: SnapshotIdentity,
    prelude: String,
    modules: BTreeMap<String, Module>,
}

impl Snapshot {
    pub fn new(
        identity: SnapshotIdentity,
        prelude: impl Into<String>,
        modules: impl IntoIterator<Item = (String, Vec<SourceFile>)>,
    ) -> Result<Self, SnapshotError> {
        let prelude = prelude.into();
        let mut raw = Vec::new();
        for (name, mut files) in modules {
            if name.is_empty() {
                return Err(SnapshotError::EmptyModuleName);
            }
            if files.is_empty() {
                return Err(SnapshotError::EmptyModuleFiles { name });
            }
            for file in &mut files {
                validate_source_path(&name, file.path())?;
            }
            files.sort_by(|left, right| left.path().cmp(right.path()));
            let primary = files[0].path().to_owned();
            raw.push((name, primary, files));
        }
        raw.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));

        for pair in raw.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(SnapshotError::DuplicateIdentity {
                    name: pair[0].0.clone(),
                    first_path: pair[0].1.clone(),
                    second_path: pair[1].1.clone(),
                });
            }
        }
        let mut paths = BTreeMap::new();
        for (name, _, files) in &raw {
            for file in files {
                if let Some(first) = paths.insert(file.path().to_owned(), name.clone()) {
                    return Err(SnapshotError::DuplicateSource {
                        path: file.path().to_owned(),
                        first_module: first,
                        second_module: name.clone(),
                    });
                }
            }
        }
        if !raw.iter().any(|(name, _, _)| name == &prelude) {
            return Err(SnapshotError::MissingPrelude { prelude });
        }
        let mut modules = BTreeMap::new();
        for (name, _, files) in raw {
            let module = Module {
                identity: ModuleIdentity {
                    snapshot: identity.clone(),
                    name: name.clone(),
                },
                files,
            };
            modules.insert(name, module);
        }
        Ok(Self {
            identity,
            prelude,
            modules,
        })
    }

    pub fn identity(&self) -> &SnapshotIdentity {
        &self.identity
    }

    pub fn prelude(&self) -> &str {
        &self.prelude
    }

    pub fn profile(&self) -> &str {
        &self.identity.profile
    }

    /// Modules in stable logical-name order, independent of discovery order.
    pub fn modules(&self) -> impl ExactSizeIterator<Item = &Module> {
        self.modules.values()
    }

    pub fn module(&self, name: &str) -> Option<&Module> {
        self.modules.get(name)
    }

    pub fn source(&self, module: &str, path: &str) -> Option<SourceEvidence<'_>> {
        let module = self.module(module)?;
        let file = module.file(path)?;
        Some(SourceEvidence {
            identity: &self.identity,
            module: module.name(),
            path: file.path(),
            digest: file.digest(),
            bytes: file.bytes(),
        })
    }

    /// Resolve the complete module graph for one supported profile.
    ///
    /// Dependencies precede dependents. Independent modules are ordered by
    /// stable snapshot-relative primary source path, then logical name. Missing
    /// dependencies, unknown edge sources, cycles and unsupported profiles are
    /// deterministic and independent of input permutation.
    pub fn resolve<'a>(
        &'a self,
        requested_profile: &str,
        dependencies: &[Dependency],
    ) -> Result<ResolvedGraph<'a>, ResolveError> {
        if requested_profile != self.identity.profile {
            return Err(ResolveError::UnsupportedProfile {
                requested: requested_profile.to_owned(),
                available: self.identity.profile.clone(),
            });
        }

        let mut unknown_sources = Vec::new();
        let mut missing = Vec::new();
        let mut canonical_edges: BTreeMap<(&str, &str), Option<SourceSite>> = BTreeMap::new();
        for dependency in dependencies {
            let Some(from) = self.modules.get(&dependency.from) else {
                unknown_sources.push((
                    dependency.from.clone(),
                    dependency.to.clone(),
                    dependency.site_key(),
                    dependency.site.clone(),
                ));
                continue;
            };
            if !self.modules.contains_key(&dependency.to) {
                missing.push((
                    dependency.from.clone(),
                    dependency.to.clone(),
                    dependency.site_key(),
                    dependency.site.clone(),
                ));
                continue;
            }
            let key = (from.name(), dependency.to.as_str());
            let candidate = dependency.site.clone();
            canonical_edges
                .entry(key)
                .and_modify(|current| {
                    if candidate
                        .as_ref()
                        .zip(current.as_ref())
                        .is_some_and(|(new, old)| new < old)
                        || (current.is_none() && candidate.is_some())
                    {
                        *current = candidate.clone();
                    }
                })
                .or_insert(candidate);
        }
        if !unknown_sources.is_empty() {
            unknown_sources.sort_by(|left, right| {
                (&left.0, &left.1, left.2).cmp(&(&right.0, &right.1, right.2))
            });
            let (module, _, _, site) = unknown_sources.remove(0);
            return Err(ResolveError::UnknownDependencySource { module, site });
        }
        if !missing.is_empty() {
            missing.sort_by(|left, right| {
                (&left.0, &left.1, left.2).cmp(&(&right.0, &right.1, right.2))
            });
            let (from, dependency, _, site) = missing.remove(0);
            return Err(ResolveError::MissingDependency {
                from,
                dependency,
                site,
            });
        }

        let mut adjacency: BTreeMap<&str, Vec<(&str, Option<SourceSite>)>> = BTreeMap::new();
        for (&(from, to), site) in &canonical_edges {
            adjacency.entry(from).or_default().push((to, site.clone()));
        }
        for edges in adjacency.values_mut() {
            edges.sort_by(|left, right| left.0.cmp(right.0).then_with(|| left.1.cmp(&right.1)));
        }

        if let Some(path) = find_cycle(&adjacency, self) {
            return Err(ResolveError::Cycle { path });
        }

        let mut pending: BTreeMap<&str, usize> =
            self.modules.keys().map(|name| (name.as_str(), 0)).collect();
        let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for &(from, to) in canonical_edges.keys() {
            *pending.get_mut(from).expect("known module") += 1;
            dependents.entry(to).or_default().push(from);
        }
        let mut ready: BTreeSet<(String, String)> = BTreeSet::new();
        for (name, count) in &pending {
            if *count == 0 {
                let module = self.modules.get(*name).expect("known module");
                ready.insert((module.primary_path().to_owned(), module.name().to_owned()));
            }
        }
        let mut order = Vec::with_capacity(self.modules.len());
        while let Some((_, name)) = ready.pop_first() {
            let module = self.modules.get(&name).expect("known module");
            order.push(module);
            if let Some(users) = dependents.get(name.as_str()) {
                for user in users {
                    let count = pending.get_mut(*user).expect("known module");
                    *count -= 1;
                    if *count == 0 {
                        let module = self.modules.get(*user).expect("known module");
                        ready.insert((module.primary_path().to_owned(), module.name().to_owned()));
                    }
                }
            }
        }
        debug_assert_eq!(order.len(), self.modules.len());
        Ok(ResolvedGraph {
            snapshot: self,
            order,
        })
    }
}

fn validate_source_path(module: &str, path: &str) -> Result<(), SnapshotError> {
    if path.is_empty()
        || path.starts_with('/')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(SnapshotError::InvalidSourcePath {
            module: module.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(())
}

/// One logical module in the verified snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    identity: ModuleIdentity,
    files: Vec<SourceFile>,
}

impl Module {
    pub fn identity(&self) -> &ModuleIdentity {
        &self.identity
    }

    pub fn name(&self) -> &str {
        &self.identity.name
    }

    pub fn files(&self) -> &[SourceFile] {
        &self.files
    }

    pub fn file(&self, path: &str) -> Option<&SourceFile> {
        self.files.iter().find(|file| file.path() == path)
    }

    /// Stable snapshot-relative primary path used for independent-module ties.
    pub fn primary_path(&self) -> &str {
        self.files[0].path()
    }

    /// Revision-qualified source evidence borrowed from this snapshot.
    pub fn sources(&self) -> impl ExactSizeIterator<Item = SourceEvidence<'_>> {
        let identity = &self.identity.snapshot;
        let module = self.identity.name.as_str();
        self.files.iter().map(move |file| SourceEvidence {
            identity,
            module,
            path: file.path(),
            digest: file.digest,
            bytes: file.bytes(),
        })
    }
}

/// One source revision bound to its snapshot, logical module, signed path and
/// digest. Consumers may map distinct source revisions to caller-local source
/// indices while this evidence and its snapshot remain alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceEvidence<'a> {
    pub identity: &'a SnapshotIdentity,
    pub module: &'a str,
    pub path: &'a str,
    pub digest: [u8; 32],
    pub bytes: &'a [u8],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleEdge {
    pub from: String,
    pub to: String,
    pub site: Option<SourceSite>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    UnsupportedProfile {
        requested: String,
        available: String,
    },
    UnknownDependencySource {
        module: String,
        site: Option<SourceSite>,
    },
    MissingDependency {
        from: String,
        dependency: String,
        site: Option<SourceSite>,
    },
    Cycle {
        path: Vec<CycleEdge>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedProfile {
                requested,
                available,
            } => write!(
                f,
                "unsupported library profile {requested:?}; snapshot provides {available:?}"
            ),
            Self::UnknownDependencySource { module, site } => {
                write!(f, "dependency from unknown module {module}")?;
                write_site(f, site.as_ref())
            }
            Self::MissingDependency {
                from,
                dependency,
                site,
            } => {
                write!(
                    f,
                    "missing library dependency {dependency} required by {from}"
                )?;
                write_site(f, site.as_ref())
            }
            Self::Cycle { path } => {
                f.write_str("library module dependency cycle: ")?;
                for (index, edge) in path.iter().enumerate() {
                    if index > 0 {
                        f.write_str(" -> ")?;
                    }
                    write!(f, "{}", edge.from)?;
                    if let Some(site) = &edge.site {
                        write!(f, " [{}:{}..{}]", site.path, site.span.start, site.span.end)?;
                    }
                }
                if let Some(last) = path.last() {
                    write!(f, " -> {}", last.to)?;
                }
                Ok(())
            }
        }
    }
}

fn write_site(f: &mut fmt::Formatter<'_>, site: Option<&SourceSite>) -> fmt::Result {
    if let Some(site) = site {
        write!(
            f,
            " at {}:{}..{}",
            site.path, site.span.start, site.span.end
        )
    } else {
        Ok(())
    }
}

impl std::error::Error for ResolveError {}

/// One resolved module graph in deterministic dependency order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedGraph<'a> {
    snapshot: &'a Snapshot,
    order: Vec<&'a Module>,
}

impl<'a> ResolvedGraph<'a> {
    pub fn identity(&self) -> &'a SnapshotIdentity {
        self.snapshot.identity()
    }

    pub fn profile(&self) -> &'a str {
        self.snapshot.profile()
    }

    pub fn prelude(&self) -> &'a str {
        self.snapshot.prelude()
    }

    pub fn modules(&self) -> impl ExactSizeIterator<Item = &'a Module> + DoubleEndedIterator + '_ {
        self.order.iter().copied()
    }

    pub fn module(&self, name: &str) -> Option<&'a Module> {
        self.snapshot.module(name)
    }

    pub fn source(&self, module: &str, path: &str) -> Option<SourceEvidence<'a>> {
        let module = self.snapshot.module(module)?;
        let identity = &module.identity.snapshot;
        let file = module.file(path)?;
        Some(SourceEvidence {
            identity,
            module: module.name(),
            path: file.path(),
            digest: file.digest,
            bytes: file.bytes(),
        })
    }
}

type Edges<'a> = BTreeMap<&'a str, Vec<(&'a str, Option<SourceSite>)>>;

fn find_cycle<'a>(adjacency: &Edges<'a>, snapshot: &'a Snapshot) -> Option<Vec<CycleEdge>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mark {
        White,
        Grey,
        Black,
    }
    fn visit<'a>(
        node: &'a str,
        adjacency: &Edges<'a>,
        marks: &mut BTreeMap<&'a str, Mark>,
        stack: &mut Vec<&'a str>,
        path: &mut Vec<CycleEdge>,
    ) -> Option<Vec<CycleEdge>> {
        marks.insert(node, Mark::Grey);
        stack.push(node);
        if let Some(edges) = adjacency.get(node) {
            for &(next, ref site) in edges {
                match marks.get(next).copied().unwrap_or(Mark::White) {
                    Mark::White => {
                        path.push(CycleEdge {
                            from: node.to_owned(),
                            to: next.to_owned(),
                            site: site.clone(),
                        });
                        if let Some(cycle) = visit(next, adjacency, marks, stack, path) {
                            return Some(cycle);
                        }
                        path.pop();
                    }
                    Mark::Grey => {
                        let start = stack
                            .iter()
                            .position(|&item| item == next)
                            .expect("grey node on stack");
                        let mut cycle: Vec<CycleEdge> = path[start..].to_vec();
                        cycle.push(CycleEdge {
                            from: node.to_owned(),
                            to: next.to_owned(),
                            site: site.clone(),
                        });
                        let rotate = cycle
                            .iter()
                            .enumerate()
                            .min_by(|(_, left), (_, right)| left.from.cmp(&right.from))
                            .map(|(index, _)| index)
                            .unwrap_or(0);
                        cycle.rotate_left(rotate);
                        return Some(cycle);
                    }
                    Mark::Black => {}
                }
            }
        }
        stack.pop();
        marks.insert(node, Mark::Black);
        None
    }

    let mut marks = BTreeMap::new();
    let mut stack = Vec::new();
    let mut path = Vec::new();
    let modules: Vec<&str> = snapshot.modules.keys().map(String::as_str).collect();
    for module in modules {
        if marks.get(module).copied().unwrap_or(Mark::White) == Mark::White {
            if let Some(cycle) = visit(module, adjacency, &mut marks, &mut stack, &mut path) {
                return Some(cycle);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn identity(root: &str, profile: &str) -> SnapshotIdentity {
        SnapshotIdentity {
            root: root.to_owned(),
            descriptor: format!("descriptor-{root}"),
            inventory: format!("inventory-{root}"),
            profile: profile.to_owned(),
        }
    }

    fn file(path: &str, bytes: &[u8]) -> SourceFile {
        SourceFile::new(path, Sha256::digest(bytes).into(), bytes.to_vec())
    }

    fn snapshot(root: &str, modules: &[(&str, &str, &str)]) -> Snapshot {
        Snapshot::new(
            identity(root, "synthetic-v1"),
            "Prelude",
            modules.iter().map(|(name, path, bytes)| {
                ((*name).to_owned(), vec![file(path, bytes.as_bytes())])
            }),
        )
        .unwrap()
    }

    fn base_snapshot() -> Snapshot {
        snapshot(
            "root-a",
            &[
                ("Consumer", "lib/consumer.glia", "let use x = Leaf::value\n"),
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
                ("Sample", "lib/sample.glia", "let sample x = x\n"),
            ],
        )
    }

    fn edges() -> Vec<Dependency> {
        vec![
            Dependency::new(
                "Consumer",
                "Leaf",
                Some(SourceSite::new("lib/consumer.glia", 13..23)),
            ),
            Dependency::new(
                "Leaf",
                "Prelude",
                Some(SourceSite::new("lib/leaf.glia", 0..13)),
            ),
        ]
    }

    #[test]
    fn resolves_dependencies_deterministically_with_stable_ties() {
        let snapshot = base_snapshot();
        let expected: Vec<&str> = ["Prelude", "Leaf", "Consumer", "Sample"].to_vec();
        for permutation in [
            edges(),
            edges().into_iter().rev().collect(),
            vec![edges()[1].clone(), edges()[0].clone()],
        ] {
            let graph = snapshot.resolve("synthetic-v1", &permutation).unwrap();
            let names: Vec<&str> = graph.modules().map(Module::name).collect();
            assert_eq!(names, expected);
            assert_eq!(graph.identity(), snapshot.identity());
            assert_eq!(graph.profile(), "synthetic-v1");
            assert_eq!(graph.prelude(), "Prelude");
            for module in graph.modules() {
                let evidence: Vec<_> = module.sources().collect();
                assert_eq!(evidence.len(), 1);
                let source = evidence[0];
                assert_eq!(source.identity, snapshot.identity());
                assert_eq!(source.module, module.name());
                assert_eq!(source.path, module.primary_path());
                assert_eq!(source.digest, module.files()[0].digest());
                assert_eq!(source.bytes, module.files()[0].bytes());
                assert_eq!(graph.source(module.name(), source.path), Some(source));
            }
        }
    }

    #[test]
    fn unsupported_profile_is_explicit() {
        let snapshot = base_snapshot();
        assert_eq!(
            snapshot.resolve("other", &[]),
            Err(ResolveError::UnsupportedProfile {
                requested: "other".into(),
                available: "synthetic-v1".into(),
            })
        );
    }

    #[test]
    fn missing_dependency_is_canonical_and_keeps_source_site() {
        let snapshot = base_snapshot();
        let missing = vec![
            Dependency::new(
                "Sample",
                "Absent",
                Some(SourceSite::new("lib/sample.glia", 4..8)),
            ),
            Dependency::new(
                "Leaf",
                "Missing",
                Some(SourceSite::new("lib/leaf.glia", 1..3)),
            ),
        ];
        let expected = Err(ResolveError::MissingDependency {
            from: "Leaf".into(),
            dependency: "Missing".into(),
            site: Some(SourceSite::new("lib/leaf.glia", 1..3)),
        });
        assert_eq!(snapshot.resolve("synthetic-v1", &missing), expected);
        let mut reversed = missing.clone();
        reversed.reverse();
        assert_eq!(snapshot.resolve("synthetic-v1", &reversed), expected);
        assert_eq!(
            snapshot.resolve("synthetic-v1", &[Dependency::new("Unknown", "Leaf", None)],),
            Err(ResolveError::UnknownDependencySource {
                module: "Unknown".into(),
                site: None,
            })
        );
    }

    #[test]
    fn cycles_are_rejected_with_stable_paths() {
        let cycle_snapshot = snapshot(
            "root-cycle",
            &[
                ("A", "lib/a.glia", "let a = B::x\n"),
                ("B", "lib/b.glia", "let b = C::x\n"),
                ("C", "lib/c.glia", "let c = A::x\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let cycle = vec![
            Dependency::new("A", "B", Some(SourceSite::new("lib/a.glia", 8..12))),
            Dependency::new("B", "C", Some(SourceSite::new("lib/b.glia", 8..12))),
            Dependency::new("C", "A", Some(SourceSite::new("lib/c.glia", 8..12))),
        ];
        let error = cycle_snapshot.resolve("synthetic-v1", &cycle).unwrap_err();
        let ResolveError::Cycle { path } = &error else {
            panic!("expected cycle, got {error}");
        };
        assert_eq!(path.len(), 3);
        assert_eq!(path[0].from, "A");
        assert_eq!(path[1].from, "B");
        assert_eq!(path[2].from, "C");
        assert_eq!(path[0].to, "B");
        assert_eq!(path[2].to, "A");
        let text = error.to_string();
        assert!(text.contains("lib/a.glia:8..12"));
        assert!(text.contains("lib/b.glia:8..12"));
        assert!(text.contains("lib/c.glia:8..12"));
        let mut permuted = cycle.clone();
        permuted.rotate_left(1);
        assert_eq!(
            cycle_snapshot.resolve("synthetic-v1", &permuted),
            Err(error)
        );

        let self_cycle = snapshot(
            "root-self",
            &[
                ("A", "lib/a.glia", "let a = A::x\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        assert!(matches!(
            self_cycle.resolve(
                "synthetic-v1",
                &[Dependency::new(
                    "A",
                    "A",
                    Some(SourceSite::new("lib/a.glia", 8..12))
                )]
            ),
            Err(ResolveError::Cycle { ref path }) if path.len() == 1 && path[0].from == "A"
        ));
    }

    #[test]
    fn duplicate_identities_and_sources_are_rejected_in_canonical_order() {
        let mk = |name: &str, path: &str| (name.to_owned(), vec![file(path, b"x")]);
        for modules in [
            vec![mk("Leaf", "lib/b.glia"), mk("Leaf", "lib/a.glia")],
            vec![mk("Leaf", "lib/a.glia"), mk("Leaf", "lib/b.glia")],
        ] {
            assert_eq!(
                Snapshot::new(identity("root", "synthetic-v1"), "Leaf", modules),
                Err(SnapshotError::DuplicateIdentity {
                    name: "Leaf".into(),
                    first_path: "lib/a.glia".into(),
                    second_path: "lib/b.glia".into(),
                })
            );
        }
        let modules = vec![
            ("A".to_owned(), vec![file("lib/shared.glia", b"a")]),
            ("Prelude".to_owned(), vec![file("lib/shared.glia", b"p")]),
        ];
        assert_eq!(
            Snapshot::new(identity("root", "synthetic-v1"), "Prelude", modules),
            Err(SnapshotError::DuplicateSource {
                path: "lib/shared.glia".into(),
                first_module: "A".into(),
                second_module: "Prelude".into(),
            })
        );
        assert_eq!(
            Snapshot::new(
                identity("root", "synthetic-v1"),
                "Prelude",
                vec![("Leaf".to_owned(), vec![file("/abs.glia", b"x")])],
            ),
            Err(SnapshotError::InvalidSourcePath {
                module: "Leaf".into(),
                path: "/abs.glia".into(),
            })
        );
    }

    #[test]
    fn retained_snapshot_keeps_original_revision_after_new_snapshot() {
        let a = snapshot(
            "root-a",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let b = snapshot(
            "root-b",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 2\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        assert_ne!(a.identity(), b.identity());
        assert_ne!(
            a.module("Leaf").unwrap().identity(),
            b.module("Leaf").unwrap().identity()
        );
        let ga = a.resolve("synthetic-v1", &[]).unwrap();
        let gb = b.resolve("synthetic-v1", &[]).unwrap();
        assert_ne!(ga.identity(), gb.identity());
        assert_eq!(
            ga.source("Leaf", "lib/leaf.glia").unwrap().bytes,
            b"let value = 1\n"
        );
        assert_eq!(
            gb.source("Leaf", "lib/leaf.glia").unwrap().bytes,
            b"let value = 2\n"
        );
        assert_eq!(
            a.source("Leaf", "lib/leaf.glia").unwrap().bytes,
            b"let value = 1\n"
        );
    }
}
