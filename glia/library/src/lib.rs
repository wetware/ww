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
//! ```compile_fail
//! let table: glia_library::SourceTable = todo!();
//! table.ipfs();
//! ```
//! ```compile_fail
//! let mut table: glia_library::SourceTable = todo!();
//! table.insert(todo!(), todo!());
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub type Span = std::ops::Range<usize>;

/// Exact canonical hashing specification for verified source evidence.
///
/// `Sha256V1` means SHA-256 over the exact retained source bytes (no extra
/// framing or domain-separation bytes); source length is carried separately and
/// source bytes are UTF-8 validated before evidence construction. Composite
/// encodings such as a future build identity must define their own separately
/// versioned, domain-separated schema version.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum DigestAlgorithm {
    /// SHA-256 over exact retained source bytes, specification version 1.
    Sha256V1,
}

impl DigestAlgorithm {
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Sha256V1 => "sha256-v1",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sha256V1 => "sha256",
        }
    }

    pub const fn version(self) -> u16 {
        match self {
            Self::Sha256V1 => 1,
        }
    }

    /// Validate an explicit algorithm label and version before constructing evidence.
    pub fn parse(label: &str, version: u16) -> Result<Self, DigestError> {
        if label != "sha256" {
            return Err(DigestError::UnknownAlgorithm {
                algorithm: label.to_owned(),
            });
        }
        if version != 1 {
            return Err(DigestError::UnsupportedVersion {
                algorithm: label.to_owned(),
                version,
            });
        }
        Ok(Self::Sha256V1)
    }

    /// Parse the stable serialized specification identifier.
    pub fn from_identifier(identifier: &str) -> Result<Self, DigestError> {
        match identifier {
            "sha256-v1" => Ok(Self::Sha256V1),
            other => Err(DigestError::UnknownAlgorithm {
                algorithm: other.to_owned(),
            }),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DigestError {
    UnknownAlgorithm { algorithm: String },
    UnsupportedVersion { algorithm: String, version: u16 },
}

impl fmt::Display for DigestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownAlgorithm { algorithm } => {
                write!(
                    f,
                    "unknown source evidence digest specification: {algorithm}"
                )
            }
            Self::UnsupportedVersion { algorithm, version } => write!(
                f,
                "unsupported source evidence digest version {version} for {algorithm}"
            ),
        }
    }
}

impl std::error::Error for DigestError {}

/// A verified source digest with one explicit canonical specification and bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Digest {
    spec: DigestAlgorithm,
    bytes: [u8; 32],
}

impl Digest {
    pub fn sha256(bytes: [u8; 32]) -> Self {
        Self {
            spec: DigestAlgorithm::Sha256V1,
            bytes,
        }
    }

    pub fn new(spec: DigestAlgorithm, bytes: [u8; 32]) -> Self {
        Self { spec, bytes }
    }

    pub fn from_parts(label: &str, version: u16, bytes: [u8; 32]) -> Result<Self, DigestError> {
        Ok(Self {
            spec: DigestAlgorithm::parse(label, version)?,
            bytes,
        })
    }

    pub fn from_identifier(identifier: &str, bytes: [u8; 32]) -> Result<Self, DigestError> {
        Ok(Self {
            spec: DigestAlgorithm::from_identifier(identifier)?,
            bytes,
        })
    }

    pub fn spec(self) -> DigestAlgorithm {
        self.spec
    }

    pub fn identifier(self) -> &'static str {
        self.spec.identifier()
    }

    pub fn label(self) -> &'static str {
        self.spec.label()
    }

    pub fn version(self) -> u16 {
        self.spec.version()
    }

    pub fn bytes(self) -> [u8; 32] {
        self.bytes
    }
}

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
    digest: Digest,
    bytes: Arc<[u8]>,
}

impl SourceFile {
    pub fn new(path: impl Into<String>, digest: Digest, bytes: impl Into<Vec<u8>>) -> Self {
        let bytes: Vec<u8> = bytes.into();
        Self {
            path: path.into(),
            digest,
            bytes: bytes.into(),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn digest(&self) -> Digest {
        self.digest
    }

    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_ref()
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
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    EmptyModuleName,
    InvalidModuleName {
        name: String,
    },
    EmptyModuleFiles {
        name: String,
    },
    InvalidSourcePath {
        module: String,
        path: String,
    },
    InvalidUtf8 {
        module: String,
        path: String,
    },
    DigestMismatch {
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
            Self::InvalidModuleName { name } => {
                write!(f, "invalid library module name: {name:?}")
            }
            Self::EmptyModuleFiles { name } => {
                write!(f, "library module has no signed source: {name}")
            }
            Self::InvalidSourcePath { module, path } => {
                write!(
                    f,
                    "invalid signed source path for module {module}: {path:?}"
                )
            }
            Self::InvalidUtf8 { module, path } => {
                write!(
                    f,
                    "source bytes for module {module} are not valid UTF-8: {path}"
                )
            }
            Self::DigestMismatch { module, path } => {
                write!(
                    f,
                    "source digest does not match bytes for module {module}: {path}"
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
            validate_module_name(&name)?;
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
        for (name, _, files) in &raw {
            for file in files {
                if std::str::from_utf8(file.bytes()).is_err() {
                    return Err(SnapshotError::InvalidUtf8 {
                        module: name.clone(),
                        path: file.path().to_owned(),
                    });
                }
            }
        }
        for (name, _, files) in &raw {
            for file in files {
                if !digest_matches(file.digest().spec(), file.bytes(), &file.digest().bytes()) {
                    return Err(SnapshotError::DigestMismatch {
                        module: name.clone(),
                        path: file.path().to_owned(),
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

    /// Canonical evidence records for every source in snapshot-only stable
    /// path/name tie order (snapshot-relative primary signed path, then logical
    /// module name), with each module's files in signed path order. For
    /// dependency-first order use [`ResolvedGraph::evidence_records`]. No
    /// consumer-local `SourceId` is encoded. Explicit limits and fallible
    /// allocation are applied before output.
    pub fn evidence_records(
        &self,
        limits: SourceTableLimits,
    ) -> Result<Vec<EvidenceRecord>, ProjectionError> {
        let count = preflight_projection_limits(self.modules.values(), limits)?;
        let mut modules: Vec<&Module> = Vec::new();
        modules.try_reserve_exact(self.modules.len()).map_err(|_| {
            ProjectionError::AllocationFailed {
                field: "module projection order",
            }
        })?;
        for module in self.modules.values() {
            modules.push(module);
        }
        modules.sort_unstable_by(|left, right| {
            left.primary_path()
                .cmp(right.primary_path())
                .then_with(|| left.name().cmp(right.name()))
        });
        let mut records = Vec::new();
        records
            .try_reserve_exact(count)
            .map_err(|_| ProjectionError::AllocationFailed {
                field: "evidence records",
            })?;
        for module in modules {
            for file in &module.files {
                records.push(EvidenceRecord::from_shared(
                    &module.identity.snapshot,
                    module.identity.name.as_str(),
                    file.path(),
                    file.digest(),
                    Arc::clone(&file.bytes),
                )?);
            }
        }
        Ok(records)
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

        let mut validated = dependencies.to_vec();
        validated.sort();
        let mut previous: Option<(ModuleIdentity, ModuleIdentity, SourceSite)> = None;
        let mut canonical_edges: BTreeMap<(&str, &str), SourceSite> = BTreeMap::new();
        for dependency in &validated {
            let Some(from_module) = self.modules.get(&dependency.from) else {
                return Err(ResolveError::UnknownDependencySource {
                    module: dependency.from.clone(),
                    site: dependency.site.clone(),
                });
            };
            let Some(to_module) = self.modules.get(&dependency.to) else {
                return Err(ResolveError::MissingDependency {
                    from: dependency.from.clone(),
                    dependency: dependency.to.clone(),
                    site: dependency.site.clone(),
                });
            };
            let from_identity = from_module.identity().clone();
            let to_identity = to_module.identity().clone();
            let Some(site) = &dependency.site else {
                return Err(ResolveError::MissingSourceSite {
                    from: Box::new(from_identity),
                    to: Box::new(to_identity),
                });
            };
            let Some(file) = from_module.file(&site.path) else {
                return Err(ResolveError::InvalidDependencySite {
                    from: dependency.from.clone(),
                    dependency: dependency.to.clone(),
                    path: site.path.clone(),
                    span: site.span.clone(),
                });
            };
            let text = std::str::from_utf8(file.bytes()).expect("validated UTF-8");
            if site.span.start > site.span.end
                || site.span.end > text.len()
                || !text.is_char_boundary(site.span.start)
                || !text.is_char_boundary(site.span.end)
            {
                return Err(ResolveError::InvalidDependencySite {
                    from: dependency.from.clone(),
                    dependency: dependency.to.clone(),
                    path: site.path.clone(),
                    span: site.span.clone(),
                });
            }
            let identity = (from_identity, to_identity, site.clone());
            if let Some((first_from, first_to, first_site)) = &previous {
                if first_from == &identity.0 && first_to == &identity.1 && first_site == &identity.2
                {
                    return Err(ResolveError::DuplicateDependency {
                        from: Box::new(identity.0),
                        to: Box::new(identity.1),
                        first_site: Some(first_site.clone()),
                        second_site: Some(identity.2),
                    });
                }
            }
            previous = Some(identity);
            let key = (from_module.name(), dependency.to.as_str());
            canonical_edges
                .entry(key)
                .and_modify(|current| {
                    if site < current {
                        *current = site.clone();
                    }
                })
                .or_insert(site.clone());
        }

        let mut adjacency: BTreeMap<&str, Vec<(&str, Option<SourceSite>)>> = BTreeMap::new();
        for (&(from, to), site) in &canonical_edges {
            adjacency
                .entry(from)
                .or_default()
                .push((to, Some(site.clone())));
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
            dependencies: validated,
        })
    }
}

fn validate_module_name(name: &str) -> Result<(), SnapshotError> {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return Err(SnapshotError::EmptyModuleName);
    };
    if !name.is_ascii()
        || !(first.is_ascii_alphabetic() || first == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(SnapshotError::InvalidModuleName {
            name: name.to_owned(),
        });
    }
    Ok(())
}

fn validate_source_path(module: &str, path: &str) -> Result<(), SnapshotError> {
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

    /// Canonical evidence records for this module's files in signed path order.
    /// Source bytes are shared immutably from the snapshot without copying.
    /// Explicit limits and fallible allocation are applied before output.
    pub fn evidence_records(
        &self,
        limits: SourceTableLimits,
    ) -> Result<Vec<EvidenceRecord>, ProjectionError> {
        let count = preflight_projection_limits(std::iter::once(self), limits)?;
        let mut records = Vec::new();
        records
            .try_reserve_exact(count)
            .map_err(|_| ProjectionError::AllocationFailed {
                field: "evidence records",
            })?;
        for file in &self.files {
            records.push(EvidenceRecord::from_shared(
                &self.identity.snapshot,
                self.identity.name.as_str(),
                file.path(),
                file.digest(),
                Arc::clone(&file.bytes),
            )?);
        }
        Ok(records)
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
    pub digest: Digest,
    pub bytes: &'a [u8],
}

/// Domain separator for canonical source-evidence records.
pub const EVIDENCE_DOMAIN: &[u8] = b"glia.source-evidence\0";
/// Evidence record schema version, distinct from digest specification version.
pub const EVIDENCE_SCHEMA_VERSION: u16 = 1;

impl SourceEvidence<'_> {
    /// Convert borrowed evidence into an owned canonical record.
    pub fn to_record(&self) -> Result<EvidenceRecord, CanonicalError> {
        EvidenceRecord::from_evidence(self)
    }

    /// Encode this exact evidence record using the canonical format.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, CanonicalError> {
        self.to_record()?.encode_canonical()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanonicalError {
    WrongDomain,
    UnsupportedSchemaVersion { version: u16 },
    Truncated,
    TrailingBytes,
    LengthOverflow { field: &'static str },
    InvalidSnapshotField { field: &'static str },
    InvalidUtf8 { field: &'static str },
    InvalidModuleName { name: String },
    InvalidSourcePath { module: String, path: String },
    UnknownDigestSpecification { identifier: String },
    DigestMismatch { specification: String },
    InvalidDigestLength { specification: String, length: u16 },
}

impl fmt::Display for CanonicalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongDomain => f.write_str("invalid source evidence domain separator"),
            Self::UnsupportedSchemaVersion { version } => {
                write!(f, "unsupported source evidence schema version {version}")
            }
            Self::Truncated => f.write_str("truncated source evidence record"),
            Self::TrailingBytes => f.write_str("trailing bytes after source evidence record"),
            Self::LengthOverflow { field } => {
                write!(f, "source evidence field exceeds length encoding: {field}")
            }
            Self::InvalidSnapshotField { field } => {
                write!(f, "invalid source evidence snapshot field: {field}")
            }
            Self::InvalidUtf8 { field } => {
                write!(f, "invalid UTF-8 in source evidence field: {field}")
            }
            Self::InvalidModuleName { name } => {
                write!(f, "invalid library module name: {name:?}")
            }
            Self::InvalidSourcePath { module, path } => {
                write!(
                    f,
                    "invalid signed source path for module {module}: {path:?}"
                )
            }
            Self::UnknownDigestSpecification { identifier } => {
                write!(
                    f,
                    "unknown source evidence digest specification: {identifier}"
                )
            }
            Self::DigestMismatch { specification } => write!(
                f,
                "source digest does not match decoded source bytes for {specification}"
            ),
            Self::InvalidDigestLength {
                specification,
                length,
            } => write!(
                f,
                "invalid digest byte length {length} for specification {specification}"
            ),
        }
    }
}

impl std::error::Error for CanonicalError {}

/// Owned source-evidence record with canonical serialization.
///
/// Canonical field order (no padding):
/// domain separator `b"glia.source-evidence\0"` (21 bytes), schema version
/// (`u16` big-endian), snapshot root/descriptor/inventory/profile (each
/// `u32` big-endian length + exact UTF-8 bytes), module name and signed path
/// (each `u32` big-endian length + exact case-sensitive bytes), digest
/// specification identifier (`u16` big-endian length + exact bytes, e.g.
/// `sha256-v1` carrying algorithm and version atomically), digest byte length
/// (`u16` big-endian) + digest bytes, source length (`u64` big-endian), exact
/// source bytes. The evidence schema version is distinct from the digest
/// specification identifier/version. The decoder recomputes the digest over
/// the exact decoded source bytes and rejects mismatches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceRecord {
    identity: SnapshotIdentity,
    module: String,
    path: String,
    digest: Digest,
    source: Arc<[u8]>,
}

impl EvidenceRecord {
    pub fn from_evidence(evidence: &SourceEvidence<'_>) -> Result<Self, CanonicalError> {
        validate_record_parts(
            evidence.identity,
            evidence.module,
            evidence.path,
            evidence.bytes,
        )?;
        if !digest_matches(
            evidence.digest.spec(),
            evidence.bytes,
            &evidence.digest.bytes(),
        ) {
            return Err(CanonicalError::DigestMismatch {
                specification: evidence.digest.identifier().to_owned(),
            });
        }
        Ok(Self {
            identity: evidence.identity.clone(),
            module: evidence.module.to_owned(),
            path: evidence.path.to_owned(),
            digest: evidence.digest,
            source: Arc::from(evidence.bytes),
        })
    }

    /// Construct from already-owned shared source bytes without copying them.
    fn from_shared(
        identity: &SnapshotIdentity,
        module: &str,
        path: &str,
        digest: Digest,
        source: Arc<[u8]>,
    ) -> Result<Self, CanonicalError> {
        validate_record_parts(identity, module, path, source.as_ref())?;
        if !digest_matches(digest.spec(), source.as_ref(), &digest.bytes()) {
            return Err(CanonicalError::DigestMismatch {
                specification: digest.identifier().to_owned(),
            });
        }
        Ok(Self {
            identity: identity.clone(),
            module: module.to_owned(),
            path: path.to_owned(),
            digest,
            source,
        })
    }

    pub fn encode_canonical(&self) -> Result<Vec<u8>, CanonicalError> {
        validate_record_parts(&self.identity, &self.module, &self.path, &self.source)?;
        if !digest_matches(self.digest.spec(), &self.source, &self.digest.bytes()) {
            return Err(CanonicalError::DigestMismatch {
                specification: self.digest.identifier().to_owned(),
            });
        }
        let mut out = Vec::new();
        out.extend_from_slice(EVIDENCE_DOMAIN);
        out.extend_from_slice(&EVIDENCE_SCHEMA_VERSION.to_be_bytes());
        for (field, value) in [
            ("root", self.identity.root.as_str()),
            ("descriptor", self.identity.descriptor.as_str()),
            ("inventory", self.identity.inventory.as_str()),
            ("profile", self.identity.profile.as_str()),
            ("module", self.module.as_str()),
            ("path", self.path.as_str()),
        ] {
            encode_u32_length(&mut out, field, value.as_bytes())?;
        }
        encode_u16_length(
            &mut out,
            "digest specification",
            self.digest.identifier().as_bytes(),
        )?;
        let digest_bytes = self.digest.bytes();
        encode_u16_length(&mut out, "digest bytes", &digest_bytes)?;
        let source_len =
            u64::try_from(self.source.len()).map_err(|_| CanonicalError::LengthOverflow {
                field: "source bytes",
            })?;
        out.extend_from_slice(&source_len.to_be_bytes());
        out.extend_from_slice(self.source.as_ref());
        Ok(out)
    }

    pub fn decode_canonical(bytes: &[u8]) -> Result<Self, CanonicalError> {
        let mut cursor = Cursor::new(bytes);
        if cursor.take(EVIDENCE_DOMAIN.len())? != EVIDENCE_DOMAIN {
            return Err(CanonicalError::WrongDomain);
        }
        let schema_version = cursor.u16()?;
        if schema_version != EVIDENCE_SCHEMA_VERSION {
            return Err(CanonicalError::UnsupportedSchemaVersion {
                version: schema_version,
            });
        }
        let root = read_snapshot_field(&mut cursor, "root")?;
        let descriptor = read_snapshot_field(&mut cursor, "descriptor")?;
        let inventory = read_snapshot_field(&mut cursor, "inventory")?;
        let profile = read_snapshot_field(&mut cursor, "profile")?;
        let module = read_u32_str(&mut cursor, "module")?;
        validate_module_name(module).map_err(|_| CanonicalError::InvalidModuleName {
            name: module.to_owned(),
        })?;
        let path = read_u32_str(&mut cursor, "path")?;
        validate_source_path(module, path).map_err(|_| CanonicalError::InvalidSourcePath {
            module: module.to_owned(),
            path: path.to_owned(),
        })?;
        let specification = read_u16_str(&mut cursor, "digest specification")?;
        let spec = DigestAlgorithm::from_identifier(specification).map_err(|_| {
            CanonicalError::UnknownDigestSpecification {
                identifier: specification.to_owned(),
            }
        })?;
        let digest_len = cursor.u16()?;
        if digest_len != 32 {
            return Err(CanonicalError::InvalidDigestLength {
                specification: spec.identifier().to_owned(),
                length: digest_len,
            });
        }
        let digest_raw: [u8; 32] = cursor.take(32)?.try_into().expect("checked digest length");
        let digest = Digest::new(spec, digest_raw);
        let source_len = cursor.u64()?;
        let source_len =
            usize::try_from(source_len).map_err(|_| CanonicalError::LengthOverflow {
                field: "source bytes",
            })?;
        let source_slice = cursor.take(source_len)?;
        std::str::from_utf8(source_slice).map_err(|_| CanonicalError::InvalidUtf8 {
            field: "source bytes",
        })?;
        if cursor.remaining() != 0 {
            return Err(CanonicalError::TrailingBytes);
        }
        if !digest_matches(spec, source_slice, &digest.bytes()) {
            return Err(CanonicalError::DigestMismatch {
                specification: spec.identifier().to_owned(),
            });
        }
        // All validation (including digest and trailing checks) precedes cloning.
        Ok(Self {
            identity: SnapshotIdentity {
                root: root.to_owned(),
                descriptor: descriptor.to_owned(),
                inventory: inventory.to_owned(),
                profile: profile.to_owned(),
            },
            module: module.to_owned(),
            path: path.to_owned(),
            digest,
            source: Arc::from(source_slice),
        })
    }

    pub fn identity(&self) -> &SnapshotIdentity {
        &self.identity
    }

    pub fn module(&self) -> &str {
        &self.module
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn digest(&self) -> Digest {
        self.digest
    }

    pub fn source(&self) -> &[u8] {
        self.source.as_ref()
    }

    /// Borrow this validated record as exact source evidence.
    pub fn as_evidence(&self) -> SourceEvidence<'_> {
        SourceEvidence {
            identity: &self.identity,
            module: &self.module,
            path: &self.path,
            digest: self.digest,
            bytes: &self.source,
        }
    }

    /// Provenance summary naming this origin without source bytes or a
    /// consumer-local `SourceId`.
    pub fn origin(&self) -> EvidenceOrigin {
        EvidenceOrigin {
            identity: self.identity.clone(),
            module: self.module.clone(),
            path: self.path.clone(),
            digest: self.digest,
        }
    }

    /// Exact-field and digest verification against borrowed evidence.
    pub fn verify_evidence(&self, evidence: &SourceEvidence<'_>) -> bool {
        digest_matches(self.digest.spec(), &self.source, &self.digest.bytes())
            && digest_matches(
                evidence.digest.spec(),
                evidence.bytes,
                &evidence.digest.bytes(),
            )
            && self.identity == *evidence.identity
            && self.module == evidence.module
            && self.path == evidence.path
            && self.digest == evidence.digest
            && self.source.as_ref() == evidence.bytes
    }
}

static NEXT_TABLE_TOKEN: AtomicU64 = AtomicU64::new(1);

fn next_table_token() -> u64 {
    NEXT_TABLE_TOKEN.fetch_add(1, Ordering::Relaxed)
}

/// Consumer-local opaque table-scoped source identifier used with [`SourceTable`].
///
/// `SourceId` binds a caller-local slot `u32` (for explicit legacy `Origin.source`
/// interop via [`SourceId::get`]) to one table-scoped private token. It is never
/// derived from source bytes, identity, insertion order or contiguous numeric
/// ranges, is never forgeable outside a [`SourceTable`], and must never be
/// reused/remapped or serialized into snapshot, cache, build or canonical
/// evidence identity. Cross-table lookups return `None` rather than another
/// table's evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId {
    table: u64,
    slot: u32,
}

impl SourceId {
    /// Raw caller-local slot for explicit legacy `Origin.source` interop.
    pub const fn get(self) -> u32 {
        self.slot
    }
}

/// Provenance summary for one canonical evidence record.
///
/// Carries no source bytes and no consumer-local [`SourceId`]. Diagnostics and
/// conflict errors use it to name exact origins deterministically.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EvidenceOrigin {
    pub identity: SnapshotIdentity,
    pub module: String,
    pub path: String,
    pub digest: Digest,
}

impl fmt::Display for EvidenceOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "snapshot(root={}, descriptor={}, inventory={}, profile={}) module={} path={} digest={}:",
            self.identity.root,
            self.identity.descriptor,
            self.identity.inventory,
            self.identity.profile,
            self.module,
            self.path,
            self.digest.identifier()
        )?;
        for byte in self.digest.bytes() {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Explicit finite bounds applied before constructing a [`SourceTable`].
///
/// Callers own production policy; no hidden default is applied. Limits cover
/// accepted record count, per-record source bytes and aggregate source bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceTableLimits {
    pub max_entries: usize,
    pub max_source_bytes: usize,
    pub max_total_source_bytes: usize,
}

impl SourceTableLimits {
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
pub enum SourceTableError {
    DuplicateId {
        slot: u32,
        first: Box<EvidenceOrigin>,
        second: Box<EvidenceOrigin>,
    },
    DuplicateEvidence {
        first_slot: u32,
        second_slot: u32,
        origin: Box<EvidenceOrigin>,
    },
    ConflictingRevision {
        first_slot: u32,
        second_slot: u32,
        first: Box<EvidenceOrigin>,
        second: Box<EvidenceOrigin>,
    },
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

impl fmt::Display for SourceTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId {
                slot,
                first,
                second,
            } => write!(
                f,
                "source id {slot} maps conflicting origins: {} and {}",
                first, second
            ),
            Self::DuplicateEvidence {
                first_slot,
                second_slot,
                origin,
            } => write!(
                f,
                "source ids {first_slot} and {second_slot} map duplicate evidence: {origin}"
            ),
            Self::ConflictingRevision {
                first_slot,
                second_slot,
                first,
                second,
            } => write!(
                f,
                "source ids {first_slot} and {second_slot} map conflicting revisions for the same snapshot/module/path: {first} and {second}"
            ),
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

impl std::error::Error for SourceTableError {}

/// Failure while projecting bounded canonical evidence from a verified snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectionError {
    Canonical(CanonicalError),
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

impl fmt::Display for ProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canonical(error) => write!(f, "invalid projected evidence: {error}"),
            Self::LimitExceeded {
                field,
                limit,
                observed,
            } => write!(
                f,
                "evidence projection {field} exceeds limit {limit}: observed {observed}"
            ),
            Self::LengthOverflow { field } => {
                write!(f, "evidence projection {field} length overflow")
            }
            Self::AllocationFailed { field } => {
                write!(f, "evidence projection allocation failed: {field}")
            }
        }
    }
}

impl std::error::Error for ProjectionError {}

impl From<CanonicalError> for ProjectionError {
    fn from(error: CanonicalError) -> Self {
        Self::Canonical(error)
    }
}

fn preflight_projection_limits<'a>(
    modules: impl IntoIterator<Item = &'a Module>,
    limits: SourceTableLimits,
) -> Result<usize, ProjectionError> {
    let mut count = 0usize;
    let mut total_source_bytes = 0usize;
    for module in modules {
        for file in module.files() {
            count = count
                .checked_add(1)
                .ok_or(ProjectionError::LengthOverflow { field: "records" })?;
            if count > limits.max_entries {
                return Err(ProjectionError::LimitExceeded {
                    field: "records",
                    limit: limits.max_entries,
                    observed: count,
                });
            }
            let source_len = file.bytes().len();
            if source_len > limits.max_source_bytes {
                return Err(ProjectionError::LimitExceeded {
                    field: "source bytes",
                    limit: limits.max_source_bytes,
                    observed: source_len,
                });
            }
            total_source_bytes = total_source_bytes.checked_add(source_len).ok_or(
                ProjectionError::LengthOverflow {
                    field: "total source bytes",
                },
            )?;
            if total_source_bytes > limits.max_total_source_bytes {
                return Err(ProjectionError::LimitExceeded {
                    field: "total source bytes",
                    limit: limits.max_total_source_bytes,
                    observed: total_source_bytes,
                });
            }
        }
    }
    Ok(count)
}

type EvidenceExactKey<'a> = (&'a SnapshotIdentity, &'a str, &'a str, Digest, &'a [u8]);
type EvidenceConflictKey<'a> = (&'a SnapshotIdentity, &'a str, &'a str);

fn evidence_exact_key(record: &EvidenceRecord) -> EvidenceExactKey<'_> {
    (
        &record.identity,
        &record.module,
        &record.path,
        record.digest,
        record.source.as_ref(),
    )
}

fn evidence_conflict_key(record: &EvidenceRecord) -> EvidenceConflictKey<'_> {
    (&record.identity, &record.module, &record.path)
}

fn checked_source_total(total: usize, source_len: usize) -> Result<usize, SourceTableError> {
    total
        .checked_add(source_len)
        .ok_or(SourceTableError::LengthOverflow {
            field: "total source bytes",
        })
}

/// Bounded immutable consumer-local mapping from table-scoped opaque
/// [`SourceId`] handles to exact canonical source evidence.
///
/// Entries own moved validated immutable [`EvidenceRecord`] values (source
/// bytes are `Arc<[u8]>`-shared, never copied by the table), so retained
/// evidence outlives snapshot borrows/lifetimes without any borrow or authority
/// lease and keeps its original snapshot identity across A/B switches. Each
/// table has a unique private token; [`SourceTable::id`] returns bound handles
/// for registered sparse slots, and lookups with an ID from another table
/// return `None`, never that table's evidence. [`SourceTable::get_slot`]
/// provides explicit table-bound legacy `Origin.source` lookup with `None` for
/// unregistered slots. The table never resolves paths, reads storage, consults
/// hosts or confers authority. Construction checks explicit limits and
/// allocation with checked arithmetic before accepting entries and rejects
/// duplicate IDs, duplicate exact evidence, conflicting revisions for one
/// `(SnapshotIdentity, module, signed path)` with differing digest/bytes, and
/// limit/overflow/allocation failures without returning a partial table or
/// consumed table handle. Canonical evidence never contains a `SourceId`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceTable {
    token: u64,
    records: Vec<(u32, EvidenceRecord)>,
}

impl SourceTable {
    pub fn new(
        entries: impl IntoIterator<Item = (u32, EvidenceRecord)>,
        limits: SourceTableLimits,
    ) -> Result<Self, SourceTableError> {
        let iterator = entries.into_iter();
        let (lower, _) = iterator.size_hint();
        if lower > limits.max_entries {
            return Err(SourceTableError::LimitExceeded {
                field: "records",
                limit: limits.max_entries,
                observed: lower,
            });
        }
        let mut entries: Vec<(u32, EvidenceRecord)> = Vec::new();
        entries
            .try_reserve_exact(lower)
            .map_err(|_| SourceTableError::AllocationFailed {
                field: "source table entries",
            })?;
        let mut total_source_bytes = 0usize;
        for (slot, record) in iterator {
            let next_count = entries
                .len()
                .checked_add(1)
                .ok_or(SourceTableError::LengthOverflow { field: "records" })?;
            if next_count > limits.max_entries {
                return Err(SourceTableError::LimitExceeded {
                    field: "records",
                    limit: limits.max_entries,
                    observed: next_count,
                });
            }
            let source_len = record.source().len();
            if source_len > limits.max_source_bytes {
                return Err(SourceTableError::LimitExceeded {
                    field: "source bytes",
                    limit: limits.max_source_bytes,
                    observed: source_len,
                });
            }
            total_source_bytes = checked_source_total(total_source_bytes, source_len)?;
            if total_source_bytes > limits.max_total_source_bytes {
                return Err(SourceTableError::LimitExceeded {
                    field: "total source bytes",
                    limit: limits.max_total_source_bytes,
                    observed: total_source_bytes,
                });
            }
            if entries.len() == entries.capacity() {
                entries
                    .try_reserve(1)
                    .map_err(|_| SourceTableError::AllocationFailed {
                        field: "source table entries",
                    })?;
            }
            entries.push((slot, record));
        }
        // Total-order tie-breaks make this in-place, non-allocating sort
        // deterministic without fallible internal allocation.
        entries.sort_unstable_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| evidence_exact_key(&left.1).cmp(&evidence_exact_key(&right.1)))
        });
        for pair in entries.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(SourceTableError::DuplicateId {
                    slot: pair[0].0,
                    first: Box::new(pair[0].1.origin()),
                    second: Box::new(pair[1].1.origin()),
                });
            }
        }
        let mut groups: Vec<(EvidenceConflictKey<'_>, usize)> = Vec::new();
        groups.try_reserve_exact(entries.len()).map_err(|_| {
            SourceTableError::AllocationFailed {
                field: "source table revision index",
            }
        })?;
        for (index, (_, record)) in entries.iter().enumerate() {
            groups.push((evidence_conflict_key(record), index));
        }
        groups.sort_unstable_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| entries[left.1].0.cmp(&entries[right.1].0))
        });
        let mut start = 0;
        while start < groups.len() {
            let mut end = start + 1;
            while end < groups.len() && groups[end].0 == groups[start].0 {
                end += 1;
            }
            if end - start > 1 {
                let base_index = groups[start].1;
                let base_slot = entries[base_index].0;
                let base_record = &entries[base_index].1;
                let exact = evidence_exact_key(base_record);
                if let Some(&(_, diff_index)) = groups[start + 1..end]
                    .iter()
                    .find(|(_, index)| evidence_exact_key(&entries[*index].1) != exact)
                {
                    return Err(SourceTableError::ConflictingRevision {
                        first_slot: base_slot,
                        second_slot: entries[diff_index].0,
                        first: Box::new(base_record.origin()),
                        second: Box::new(entries[diff_index].1.origin()),
                    });
                }
                let second_index = groups[start + 1].1;
                return Err(SourceTableError::DuplicateEvidence {
                    first_slot: base_slot,
                    second_slot: entries[second_index].0,
                    origin: Box::new(base_record.origin()),
                });
            }
            start = end;
        }
        drop(groups);
        Ok(Self {
            token: next_table_token(),
            records: entries,
        })
    }

    fn record_by_slot(&self, slot: u32) -> Option<&EvidenceRecord> {
        self.records
            .binary_search_by_key(&slot, |&(existing, _)| existing)
            .ok()
            .map(|index| &self.records[index].1)
    }

    /// Bound opaque handle for a registered caller-local slot.
    pub fn id(&self, slot: u32) -> Option<SourceId> {
        self.record_by_slot(slot)?;
        Some(SourceId {
            table: self.token,
            slot,
        })
    }

    /// Table-bound legacy lookup by raw caller-local slot.
    pub fn get_slot(&self, slot: u32) -> Option<SourceEvidence<'_>> {
        self.record_by_slot(slot).map(EvidenceRecord::as_evidence)
    }

    /// Resolve a table-scoped handle; foreign-table IDs return `None`.
    pub fn get(&self, id: SourceId) -> Option<SourceEvidence<'_>> {
        if id.table != self.token {
            return None;
        }
        self.get_slot(id.slot)
    }

    /// Resolve a table-scoped handle to its owned record; foreign IDs return `None`.
    pub fn record(&self, id: SourceId) -> Option<&EvidenceRecord> {
        if id.table != self.token {
            return None;
        }
        self.record_by_slot(id.slot)
    }

    pub fn iter(&self) -> impl Iterator<Item = (SourceId, SourceEvidence<'_>)> + '_ {
        self.records.iter().map(|(slot, record)| {
            (
                SourceId {
                    table: self.token,
                    slot: *slot,
                },
                record.as_evidence(),
            )
        })
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

/// Logical kind of a non-module source registered alongside snapshot modules.
///
/// Variants are ordered in canonical registration order: entry text, operation
/// prelude, ordinary bootstrap scheme evidence, pinned collection scheme
/// evidence, then collection scheme evidence. Kinds are exact namespaces; the
/// same key in two kinds is distinct evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum NonModuleKind {
    Entry,
    Prelude,
    OrdinaryBootstrap,
    PinnedScheme,
    CollectionScheme,
}

impl NonModuleKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Prelude => "prelude",
            Self::OrdinaryBootstrap => "ordinary-bootstrap",
            Self::PinnedScheme => "pinned-scheme",
            Self::CollectionScheme => "collection-scheme",
        }
    }
}

/// Explicit finite bounds applied before registering snapshot and non-module
/// sources into one immutable [`SourceRegistry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceRegistrationLimits {
    pub max_records: usize,
    pub max_source_bytes: usize,
    pub max_total_source_bytes: usize,
    pub max_key_bytes: usize,
}

impl SourceRegistrationLimits {
    pub const fn new(
        max_records: usize,
        max_source_bytes: usize,
        max_total_source_bytes: usize,
        max_key_bytes: usize,
    ) -> Self {
        Self {
            max_records,
            max_source_bytes,
            max_total_source_bytes,
            max_key_bytes,
        }
    }

    const fn table_limits(self) -> SourceTableLimits {
        SourceTableLimits::new(
            self.max_records,
            self.max_source_bytes,
            self.max_total_source_bytes,
        )
    }
}

/// Provenance summary for one non-module source registration.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NonModuleOrigin {
    pub kind: NonModuleKind,
    pub key: String,
    pub digest: Digest,
    pub length: usize,
}

impl fmt::Display for NonModuleOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "non-module({}) key={:?} length={} digest={}:",
            self.kind.label(),
            self.key,
            self.length,
            self.digest.identifier()
        )?;
        for byte in self.digest.bytes() {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Immutable, validated non-module source evidence (entry text, prelude or
/// scheme evidence) with exact kind/key/digest/length and shared source bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NonModuleSource {
    kind: NonModuleKind,
    key: String,
    digest: Digest,
    source: Arc<[u8]>,
}

impl NonModuleSource {
    pub fn new(
        kind: NonModuleKind,
        key: impl Into<String>,
        source: impl Into<Vec<u8>>,
    ) -> Result<Self, SourceRegistrationError> {
        let bytes: Vec<u8> = source.into();
        let digest = sha256_digest(&bytes);
        Self::from_evidence(kind, key, digest, bytes)
    }

    /// Validate a caller-supplied digest against the exact source bytes.
    pub fn from_evidence(
        kind: NonModuleKind,
        key: impl Into<String>,
        digest: Digest,
        source: impl Into<Vec<u8>>,
    ) -> Result<Self, SourceRegistrationError> {
        let key = key.into();
        validate_non_module_key(kind, &key)?;
        let bytes: Vec<u8> = source.into();
        if std::str::from_utf8(&bytes).is_err() {
            return Err(SourceRegistrationError::InvalidUtf8 { kind, key });
        }
        if !digest_matches(digest.spec(), &bytes, &digest.bytes()) {
            return Err(SourceRegistrationError::DigestMismatch { kind, key });
        }
        Ok(Self {
            kind,
            key,
            digest,
            source: Arc::from(bytes),
        })
    }

    pub fn kind(&self) -> NonModuleKind {
        self.kind
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn digest(&self) -> Digest {
        self.digest
    }

    pub fn bytes(&self) -> &[u8] {
        self.source.as_ref()
    }

    pub fn length(&self) -> usize {
        self.source.len()
    }

    pub fn origin(&self) -> NonModuleOrigin {
        NonModuleOrigin {
            kind: self.kind,
            key: self.key.clone(),
            digest: self.digest,
            length: self.source.len(),
        }
    }
}

fn validate_non_module_key(kind: NonModuleKind, key: &str) -> Result<(), SourceRegistrationError> {
    if key.is_empty() || key.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(SourceRegistrationError::InvalidKey {
            kind,
            key: key.to_owned(),
        });
    }
    Ok(())
}

fn sha256_digest(bytes: &[u8]) -> Digest {
    use sha2::Digest as _;
    Digest::sha256(sha2::Sha256::digest(bytes).into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRegistrationError {
    Projection(Box<ProjectionError>),
    InvalidKey {
        kind: NonModuleKind,
        key: String,
    },
    InvalidUtf8 {
        kind: NonModuleKind,
        key: String,
    },
    DigestMismatch {
        kind: NonModuleKind,
        key: String,
    },
    DuplicateSource {
        kind: NonModuleKind,
        key: String,
        first: Box<NonModuleOrigin>,
        second: Box<NonModuleOrigin>,
    },
    ConflictingSource {
        kind: NonModuleKind,
        key: String,
        first: Box<NonModuleOrigin>,
        second: Box<NonModuleOrigin>,
    },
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

impl fmt::Display for SourceRegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Projection(error) => write!(f, "invalid snapshot source: {error}"),
            Self::InvalidKey { kind, key } => {
                write!(f, "invalid non-module {} source key: {key:?}", kind.label())
            }
            Self::InvalidUtf8 { kind, key } => write!(
                f,
                "non-module {} source {key:?} is not valid UTF-8",
                kind.label()
            ),
            Self::DigestMismatch { kind, key } => write!(
                f,
                "non-module {} source {key:?} digest does not match exact bytes",
                kind.label()
            ),
            Self::DuplicateSource {
                kind,
                key,
                first,
                second,
            } => write!(
                f,
                "non-module {} source {key:?} is duplicated: {first} and {second}",
                kind.label()
            ),
            Self::ConflictingSource {
                kind,
                key,
                first,
                second,
            } => write!(
                f,
                "non-module {} source {key:?} has conflicting content: {first} and {second}",
                kind.label()
            ),
            Self::LimitExceeded {
                field,
                limit,
                observed,
            } => write!(
                f,
                "source registration {field} exceeds limit {limit}: observed {observed}"
            ),
            Self::LengthOverflow { field } => {
                write!(f, "source registration {field} length overflow")
            }
            Self::AllocationFailed { field } => {
                write!(f, "source registration allocation failed: {field}")
            }
        }
    }
}

impl std::error::Error for SourceRegistrationError {}

impl From<ProjectionError> for SourceRegistrationError {
    fn from(error: ProjectionError) -> Self {
        Self::Projection(Box::new(error))
    }
}

/// Borrowed view of one registered source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisteredSource<'a> {
    Snapshot(&'a EvidenceRecord),
    NonModule(&'a NonModuleSource),
}

impl<'a> RegisteredSource<'a> {
    pub fn digest(self) -> Digest {
        match self {
            Self::Snapshot(record) => record.digest(),
            Self::NonModule(source) => source.digest(),
        }
    }

    pub fn bytes(self) -> &'a [u8] {
        match self {
            Self::Snapshot(record) => record.source(),
            Self::NonModule(source) => source.bytes(),
        }
    }

    pub fn length(self) -> usize {
        self.bytes().len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RegisteredEntry {
    Snapshot(EvidenceRecord),
    NonModule(NonModuleSource),
}

impl RegisteredEntry {
    fn view(&self) -> RegisteredSource<'_> {
        match self {
            Self::Snapshot(record) => RegisteredSource::Snapshot(record),
            Self::NonModule(source) => RegisteredSource::NonModule(source),
        }
    }
}

/// Bounded immutable canonical registration of snapshot module sources and
/// non-module sources with deterministic dense table-scoped slots.
///
/// Registration order is: snapshot module evidence in the graph's dependency-
/// first resolver order (files by signed path), then non-module sources sorted
/// by kind in fixed logical order and exact case-sensitive key bytes. Slots are
/// dense `0..len` in that order, independent of caller insertion/transport
/// order or private table tokens. Independent registries reject foreign IDs;
/// clones preserve handles. Retained evidence owns `Arc` source bytes without
/// generation authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRegistry {
    token: u64,
    records: Vec<RegisteredEntry>,
}

impl SourceRegistry {
    pub fn new(
        graph: &ResolvedGraph<'_>,
        non_modules: impl IntoIterator<Item = NonModuleSource>,
        limits: SourceRegistrationLimits,
    ) -> Result<Self, SourceRegistrationError> {
        let snapshot_records = graph.evidence_records(limits.table_limits())?;
        if snapshot_records.len() > limits.max_records {
            return Err(SourceRegistrationError::LimitExceeded {
                field: "records",
                limit: limits.max_records,
                observed: snapshot_records.len(),
            });
        }
        let mut total_source_bytes = 0usize;
        for record in &snapshot_records {
            let len = record.source().len();
            if len > limits.max_source_bytes {
                return Err(SourceRegistrationError::LimitExceeded {
                    field: "source bytes",
                    limit: limits.max_source_bytes,
                    observed: len,
                });
            }
            total_source_bytes = total_source_bytes.checked_add(len).ok_or(
                SourceRegistrationError::LengthOverflow {
                    field: "total source bytes",
                },
            )?;
            if total_source_bytes > limits.max_total_source_bytes {
                return Err(SourceRegistrationError::LimitExceeded {
                    field: "total source bytes",
                    limit: limits.max_total_source_bytes,
                    observed: total_source_bytes,
                });
            }
        }
        let iterator = non_modules.into_iter();
        let (lower, _) = iterator.size_hint();
        let remaining = limits
            .max_records
            .checked_sub(snapshot_records.len())
            .ok_or(SourceRegistrationError::LimitExceeded {
                field: "records",
                limit: limits.max_records,
                observed: snapshot_records.len(),
            })?;
        if lower > remaining {
            return Err(SourceRegistrationError::LimitExceeded {
                field: "records",
                limit: limits.max_records,
                observed: snapshot_records.len().saturating_add(lower),
            });
        }
        let mut non_modules: Vec<NonModuleSource> = Vec::new();
        non_modules.try_reserve_exact(lower).map_err(|_| {
            SourceRegistrationError::AllocationFailed {
                field: "non-module source registrations",
            }
        })?;
        let mut total_records = snapshot_records.len();
        for source in iterator {
            total_records = total_records
                .checked_add(1)
                .ok_or(SourceRegistrationError::LengthOverflow { field: "records" })?;
            if total_records > limits.max_records {
                return Err(SourceRegistrationError::LimitExceeded {
                    field: "records",
                    limit: limits.max_records,
                    observed: total_records,
                });
            }
            if non_modules.len() == non_modules.capacity() {
                non_modules.try_reserve(1).map_err(|_| {
                    SourceRegistrationError::AllocationFailed {
                        field: "non-module source registrations",
                    }
                })?;
            }
            non_modules.push(source);
        }
        non_modules.sort_unstable_by(|left, right| {
            left.kind()
                .cmp(&right.kind())
                .then_with(|| left.key.as_bytes().cmp(right.key.as_bytes()))
                .then_with(|| left.digest.bytes().cmp(&right.digest.bytes()))
                .then_with(|| left.bytes().cmp(right.bytes()))
        });
        // Canonical-order preflight: equivalent source sets produce the same
        // first limit error independent of caller insertion/transport order.
        for source in &non_modules {
            let key_len = source.key().len();
            if key_len > limits.max_key_bytes {
                return Err(SourceRegistrationError::LimitExceeded {
                    field: "source key bytes",
                    limit: limits.max_key_bytes,
                    observed: key_len,
                });
            }
            let source_len = source.length();
            if source_len > limits.max_source_bytes {
                return Err(SourceRegistrationError::LimitExceeded {
                    field: "source bytes",
                    limit: limits.max_source_bytes,
                    observed: source_len,
                });
            }
            total_source_bytes = total_source_bytes.checked_add(source_len).ok_or(
                SourceRegistrationError::LengthOverflow {
                    field: "total source bytes",
                },
            )?;
            if total_source_bytes > limits.max_total_source_bytes {
                return Err(SourceRegistrationError::LimitExceeded {
                    field: "total source bytes",
                    limit: limits.max_total_source_bytes,
                    observed: total_source_bytes,
                });
            }
        }
        let mut start = 0;
        while start < non_modules.len() {
            let mut end = start + 1;
            while end < non_modules.len()
                && non_modules[end].kind == non_modules[start].kind
                && non_modules[end].key == non_modules[start].key
            {
                end += 1;
            }
            if end - start > 1 {
                let base = &non_modules[start];
                if let Some(index) = (start + 1..end).find(|&index| {
                    non_modules[index].digest != base.digest
                        || non_modules[index].bytes() != base.bytes()
                }) {
                    return Err(SourceRegistrationError::ConflictingSource {
                        kind: base.kind,
                        key: base.key.clone(),
                        first: Box::new(base.origin()),
                        second: Box::new(non_modules[index].origin()),
                    });
                }
                return Err(SourceRegistrationError::DuplicateSource {
                    kind: base.kind,
                    key: base.key.clone(),
                    first: Box::new(base.origin()),
                    second: Box::new(non_modules[start + 1].origin()),
                });
            }
            start = end;
        }
        if total_records > 0 && u32::try_from(total_records - 1).is_err() {
            return Err(SourceRegistrationError::LimitExceeded {
                field: "records",
                limit: u32::MAX as usize,
                observed: total_records,
            });
        }
        let mut records: Vec<RegisteredEntry> = Vec::new();
        records.try_reserve_exact(total_records).map_err(|_| {
            SourceRegistrationError::AllocationFailed {
                field: "source registry records",
            }
        })?;
        for record in snapshot_records {
            records.push(RegisteredEntry::Snapshot(record));
        }
        for source in non_modules {
            records.push(RegisteredEntry::NonModule(source));
        }
        Ok(Self {
            token: next_table_token(),
            records,
        })
    }

    fn entry_slot(&self, slot: u32) -> Option<&RegisteredEntry> {
        self.records.get(usize::try_from(slot).ok()?)
    }

    fn checked_entry(&self, id: SourceId) -> Option<&RegisteredEntry> {
        if id.table != self.token {
            return None;
        }
        self.entry_slot(id.slot)
    }

    pub fn id(&self, slot: u32) -> Option<SourceId> {
        self.entry_slot(slot)?;
        Some(SourceId {
            table: self.token,
            slot,
        })
    }

    pub fn get_slot(&self, slot: u32) -> Option<RegisteredSource<'_>> {
        self.entry_slot(slot).map(RegisteredEntry::view)
    }

    pub fn get(&self, id: SourceId) -> Option<RegisteredSource<'_>> {
        self.checked_entry(id).map(RegisteredEntry::view)
    }

    pub fn snapshot_record(&self, id: SourceId) -> Option<&EvidenceRecord> {
        match self.get(id)? {
            RegisteredSource::Snapshot(record) => Some(record),
            RegisteredSource::NonModule(_) => None,
        }
    }

    pub fn non_module(&self, id: SourceId) -> Option<&NonModuleSource> {
        match self.get(id)? {
            RegisteredSource::NonModule(source) => Some(source),
            RegisteredSource::Snapshot(_) => None,
        }
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (SourceId, RegisteredSource<'_>)> + '_ {
        self.records.iter().enumerate().map(|(slot, entry)| {
            (
                SourceId {
                    table: self.token,
                    slot: u32::try_from(slot).expect("validated slot count"),
                },
                entry.view(),
            )
        })
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

fn digest_matches(spec: DigestAlgorithm, bytes: &[u8], expected: &[u8; 32]) -> bool {
    use sha2::Digest as _;
    match spec {
        DigestAlgorithm::Sha256V1 => sha2::Sha256::digest(bytes).as_slice() == expected,
    }
}

fn validate_record_parts(
    identity: &SnapshotIdentity,
    module: &str,
    path: &str,
    source: &[u8],
) -> Result<(), CanonicalError> {
    for (field, value) in [
        ("root", identity.root.as_str()),
        ("descriptor", identity.descriptor.as_str()),
        ("inventory", identity.inventory.as_str()),
        ("profile", identity.profile.as_str()),
    ] {
        if value.is_empty() {
            return Err(CanonicalError::InvalidSnapshotField { field });
        }
    }
    validate_module_name(module).map_err(|_| CanonicalError::InvalidModuleName {
        name: module.to_owned(),
    })?;
    validate_source_path(module, path).map_err(|_| CanonicalError::InvalidSourcePath {
        module: module.to_owned(),
        path: path.to_owned(),
    })?;
    if std::str::from_utf8(source).is_err() {
        return Err(CanonicalError::InvalidUtf8 {
            field: "source bytes",
        });
    }
    Ok(())
}

fn encode_u32_length(
    out: &mut Vec<u8>,
    field: &'static str,
    bytes: &[u8],
) -> Result<(), CanonicalError> {
    let length =
        u32::try_from(bytes.len()).map_err(|_| CanonicalError::LengthOverflow { field })?;
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn encode_u16_length(
    out: &mut Vec<u8>,
    field: &'static str,
    bytes: &[u8],
) -> Result<(), CanonicalError> {
    let length =
        u16::try_from(bytes.len()).map_err(|_| CanonicalError::LengthOverflow { field })?;
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

struct Cursor<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len() - self.offset
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], CanonicalError> {
        let end = self
            .offset
            .checked_add(length)
            .filter(|&end| end <= self.data.len())
            .ok_or(CanonicalError::Truncated)?;
        let bytes = &self.data[self.offset..end];
        self.offset = end;
        Ok(bytes)
    }

    fn u16(&mut self) -> Result<u16, CanonicalError> {
        Ok(u16::from_be_bytes(
            self.take(2)?.try_into().expect("checked u16"),
        ))
    }

    fn u32(&mut self) -> Result<u32, CanonicalError> {
        Ok(u32::from_be_bytes(
            self.take(4)?.try_into().expect("checked u32"),
        ))
    }

    fn u64(&mut self) -> Result<u64, CanonicalError> {
        Ok(u64::from_be_bytes(
            self.take(8)?.try_into().expect("checked u64"),
        ))
    }
}

fn read_snapshot_field<'a>(
    cursor: &mut Cursor<'a>,
    field: &'static str,
) -> Result<&'a str, CanonicalError> {
    let value = read_u32_str(cursor, field)?;
    if value.is_empty() {
        return Err(CanonicalError::InvalidSnapshotField { field });
    }
    Ok(value)
}

fn read_u32_str<'a>(
    cursor: &mut Cursor<'a>,
    field: &'static str,
) -> Result<&'a str, CanonicalError> {
    let length =
        usize::try_from(cursor.u32()?).map_err(|_| CanonicalError::LengthOverflow { field })?;
    let bytes = cursor.take(length)?;
    std::str::from_utf8(bytes).map_err(|_| CanonicalError::InvalidUtf8 { field })
}

fn read_u16_str<'a>(
    cursor: &mut Cursor<'a>,
    field: &'static str,
) -> Result<&'a str, CanonicalError> {
    let length = usize::from(cursor.u16()?);
    let bytes = cursor.take(length)?;
    std::str::from_utf8(bytes).map_err(|_| CanonicalError::InvalidUtf8 { field })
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
    MissingSourceSite {
        from: Box<ModuleIdentity>,
        to: Box<ModuleIdentity>,
    },
    InvalidDependencySite {
        from: String,
        dependency: String,
        path: String,
        span: Span,
    },
    DuplicateDependency {
        from: Box<ModuleIdentity>,
        to: Box<ModuleIdentity>,
        first_site: Option<SourceSite>,
        second_site: Option<SourceSite>,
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
            Self::MissingSourceSite { from, to } => write!(
                f,
                "library dependency {} -> {} has no source site",
                from.name(),
                to.name()
            ),
            Self::InvalidDependencySite {
                from,
                dependency,
                path,
                span,
            } => write!(
                f,
                "invalid dependency site for {from} -> {dependency}: {path}:{}..{}",
                span.start, span.end
            ),
            Self::DuplicateDependency {
                from,
                to,
                first_site,
                second_site,
            } => {
                write!(
                    f,
                    "duplicate library dependency {} -> {}",
                    from.name(),
                    to.name()
                )?;
                write_site(f, first_site.as_ref())?;
                write_site(f, second_site.as_ref())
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
    dependencies: Vec<Dependency>,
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

    /// Canonical dependency occurrences in deterministic path/span order.
    pub fn dependencies(
        &self,
    ) -> impl ExactSizeIterator<Item = &Dependency> + DoubleEndedIterator + '_ {
        self.dependencies.iter()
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
    /// Canonical evidence records for graph modules in dependency-first
    /// `modules()` order (path/name ties for independent modules), with each
    /// module's files in signed path order. Explicit limits and fallible
    /// allocation are applied before output.
    pub fn evidence_records(
        &self,
        limits: SourceTableLimits,
    ) -> Result<Vec<EvidenceRecord>, ProjectionError> {
        let count = preflight_projection_limits(self.order.iter().copied(), limits)?;
        let mut records = Vec::new();
        records
            .try_reserve_exact(count)
            .map_err(|_| ProjectionError::AllocationFailed {
                field: "evidence records",
            })?;
        for module in &self.order {
            for file in &module.files {
                records.push(EvidenceRecord::from_shared(
                    &module.identity.snapshot,
                    module.identity.name.as_str(),
                    file.path(),
                    file.digest(),
                    Arc::clone(&file.bytes),
                )?);
            }
        }
        Ok(records)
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
    use sha2::{Digest as _, Sha256};

    fn identity(root: &str, profile: &str) -> SnapshotIdentity {
        SnapshotIdentity {
            root: root.to_owned(),
            descriptor: format!("descriptor-{root}"),
            inventory: format!("inventory-{root}"),
            profile: profile.to_owned(),
        }
    }

    fn file(path: &str, bytes: &[u8]) -> SourceFile {
        SourceFile::new(
            path,
            Digest::sha256(Sha256::digest(bytes).into()),
            bytes.to_vec(),
        )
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

    fn table_limits() -> SourceTableLimits {
        SourceTableLimits::new(64, 4096, 16384)
    }

    struct HugeSizeHint {
        lower: usize,
    }

    impl Iterator for HugeSizeHint {
        type Item = (u32, EvidenceRecord);

        fn next(&mut self) -> Option<Self::Item> {
            panic!("source table must check size hint before iteration");
        }

        fn size_hint(&self) -> (usize, Option<usize>) {
            (self.lower, Some(self.lower))
        }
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

    #[test]
    fn digest_metadata_and_unknown_versions_are_explicit() {
        let bytes = [7u8; 32];
        let digest = Digest::sha256(bytes);
        assert_eq!(digest.spec(), DigestAlgorithm::Sha256V1);
        assert_eq!(digest.identifier(), "sha256-v1");
        assert_eq!(digest.label(), "sha256");
        assert_eq!(digest.version(), 1);
        assert_eq!(digest.bytes(), bytes);
        assert_eq!(
            DigestAlgorithm::from_identifier("sha256-v1").unwrap(),
            DigestAlgorithm::Sha256V1
        );
        assert!(DigestAlgorithm::from_identifier("sha512-v1").is_err());
        assert_eq!(Digest::from_identifier("sha256-v1", bytes).unwrap(), digest);
        assert!(Digest::sha256([1; 32]) < Digest::sha256([2; 32]));
        assert_eq!(Digest::from_parts("sha256", 1, bytes).unwrap(), digest);
        assert_eq!(
            Digest::from_parts("sha512", 1, bytes),
            Err(DigestError::UnknownAlgorithm {
                algorithm: "sha512".into()
            })
        );
        assert_eq!(
            Digest::from_parts("sha256", 2, bytes),
            Err(DigestError::UnsupportedVersion {
                algorithm: "sha256".into(),
                version: 2
            })
        );
    }

    #[test]
    fn invalid_utf8_names_and_paths_are_rejected() {
        let mk = |name: &str, path: &str, bytes: &[u8]| {
            Snapshot::new(
                identity("root", "synthetic-v1"),
                name,
                vec![(name.to_owned(), vec![file(path, bytes)])],
            )
        };
        assert_eq!(
            mk("Leaf", "lib/leaf.glia", b"let value = \xff\n"),
            Err(SnapshotError::InvalidUtf8 {
                module: "Leaf".into(),
                path: "lib/leaf.glia".into(),
            })
        );
        for name in ["", "Leaf One", "Leaf/One", "Léaf", "Leaf\\One", "Leaf\0"] {
            let result = mk(name, "lib/leaf.glia", b"let value = 1\n");
            assert!(matches!(
                result,
                Err(SnapshotError::EmptyModuleName | SnapshotError::InvalidModuleName { .. })
            ));
        }
        for path in [
            "",
            "/lib/leaf.glia",
            "lib/../leaf.glia",
            "lib/./leaf.glia",
            "lib//leaf.glia",
            "lib\\leaf.glia",
            "lib/leaf\0.glia",
            "lib/léaf.glia",
            "lib/leaf file.glia",
        ] {
            let result = mk("Leaf", path, b"let value = 1\n");
            assert!(matches!(
                result,
                Err(SnapshotError::InvalidSourcePath { .. })
            ));
        }
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges)]
    fn duplicate_and_invalid_dependency_sites_are_rejected_deterministically() {
        let snapshot = base_snapshot();
        let site = SourceSite::new("lib/consumer.glia", 13..23);
        let duplicate = Dependency::new("Consumer", "Leaf", Some(site.clone()));
        let error = snapshot
            .resolve("synthetic-v1", &[duplicate.clone(), duplicate])
            .unwrap_err();
        assert_eq!(
            error,
            ResolveError::DuplicateDependency {
                from: Box::new(snapshot.module("Consumer").unwrap().identity().clone()),
                to: Box::new(snapshot.module("Leaf").unwrap().identity().clone()),
                first_site: Some(site.clone()),
                second_site: Some(site),
            }
        );
        assert!(error
            .to_string()
            .contains("duplicate library dependency Consumer -> Leaf"));
        assert!(error.to_string().contains("lib/consumer.glia:13..23"));
        let missing_site = snapshot
            .resolve("synthetic-v1", &[Dependency::new("Consumer", "Leaf", None)])
            .unwrap_err();
        assert!(matches!(
            missing_site,
            ResolveError::MissingSourceSite { .. }
        ));
        for site in [
            SourceSite::new("lib/leaf.glia", 13..23),
            SourceSite::new("lib/consumer.glia", 20..5),
            SourceSite::new("lib/consumer.glia", 0..999),
        ] {
            let error = snapshot
                .resolve(
                    "synthetic-v1",
                    &[Dependency::new("Consumer", "Leaf", Some(site.clone()))],
                )
                .unwrap_err();
            assert!(matches!(
                error,
                ResolveError::InvalidDependencySite { ref path, ref span, .. }
                    if path == &site.path && span == &site.span
            ));
        }
    }

    #[test]
    fn distinct_dependency_sites_are_retained_in_deterministic_order() {
        let snapshot = base_snapshot();
        let later = Dependency::new(
            "Consumer",
            "Leaf",
            Some(SourceSite::new("lib/consumer.glia", 13..17)),
        );
        let earlier = Dependency::new(
            "Consumer",
            "Leaf",
            Some(SourceSite::new("lib/consumer.glia", 1..5)),
        );
        for edges in [
            vec![later.clone(), earlier.clone()],
            vec![earlier.clone(), later.clone()],
        ] {
            let graph = snapshot.resolve("synthetic-v1", &edges).unwrap();
            let sites: Vec<_> = graph
                .dependencies()
                .map(|dependency| dependency.site.clone().unwrap())
                .collect();
            assert_eq!(
                sites,
                vec![earlier.site.clone().unwrap(), later.site.clone().unwrap()]
            );
            assert!(graph.modules().any(|module| module.name() == "Consumer"));
        }
    }
    const GOLDEN_1: &str = "676c69612e736f757263652d65766964656e63650000010000000b62616679626569726f6f740000000b62616679626569646573630000000a62616679626569696e760000000c73796e7468657469632d7631000000044c656166000000196c69622f676c69612f7374646c69622f6c6561662e676c696100097368613235362d76310020ccdab916a2664126bae77709d63891fea8e32421e01f33fa9814de8abe9ba3e3000000000000000e6c65742076616c7565203d20310a";
    const GOLDEN_2: &str = "676c69612e736f757263652d65766964656e63650000010000000f6261667962656974657874726f6f740000000f6261667962656974657874646573630000000e6261667962656974657874696e760000000e636f6c6c656374696f6e732d76310000000454657874000000196c69622f676c69612f7374646c69622f746578742e676c696100097368613235362d763100206d20c7a34f0ae28bd7e9efdc66064d5ed2c79d7c965f683c3ca4b7d17725525d00000000000000106c65742074657874203d2022c3a9220a";

    fn decode_hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn canonical_evidence_golden_vectors_and_roundtrip() {
        let identity = SnapshotIdentity {
            root: "bafybeiroot".into(),
            descriptor: "bafybeidesc".into(),
            inventory: "bafybeiinv".into(),
            profile: "synthetic-v1".into(),
        };
        let source = b"let value = 1\n";
        let digest = Digest::sha256(Sha256::digest(source).into());
        let evidence = SourceEvidence {
            identity: &identity,
            module: "Leaf",
            path: "lib/glia/stdlib/leaf.glia",
            digest,
            bytes: source,
        };
        let record = EvidenceRecord::from_evidence(&evidence).unwrap();
        let encoded = record.encode_canonical().unwrap();
        assert_eq!(encoded.len(), 187);
        assert_eq!(encoded, decode_hex(GOLDEN_1));
        assert_eq!(evidence.canonical_bytes().unwrap(), encoded);
        let decoded = EvidenceRecord::decode_canonical(&encoded).unwrap();
        assert_eq!(decoded, record);
        assert_eq!(decoded.identity(), &identity);
        assert_eq!(decoded.module(), "Leaf");
        assert_eq!(decoded.path(), "lib/glia/stdlib/leaf.glia");
        assert_eq!(decoded.digest(), digest);
        assert_eq!(decoded.source(), source);
        assert!(decoded.verify_evidence(&evidence));

        let identity = SnapshotIdentity {
            root: "bafybeitextroot".into(),
            descriptor: "bafybeitextdesc".into(),
            inventory: "bafybeitextinv".into(),
            profile: "collections-v1".into(),
        };
        let source = "let text = \"é\"\n".as_bytes();
        let digest = Digest::sha256(Sha256::digest(source).into());
        let evidence = SourceEvidence {
            identity: &identity,
            module: "Text",
            path: "lib/glia/stdlib/text.glia",
            digest,
            bytes: source,
        };
        let record = EvidenceRecord::from_evidence(&evidence).unwrap();
        let encoded = record.encode_canonical().unwrap();
        assert_eq!(encoded.len(), 203);
        assert_eq!(encoded, decode_hex(GOLDEN_2));
        let decoded = EvidenceRecord::decode_canonical(&encoded).unwrap();
        assert_eq!(decoded, record);
        assert!(decoded.verify_evidence(&evidence));
    }

    #[test]
    fn canonical_evidence_preserves_case_sensitive_bytes_without_normalization() {
        let identity = SnapshotIdentity {
            root: "Root-CID".into(),
            descriptor: "Descriptor-CID".into(),
            inventory: "Inventory-CID".into(),
            profile: "Profile-V1".into(),
        };
        let source = b"let value = 1\n";
        let digest = Digest::sha256(Sha256::digest(source).into());
        let evidence = SourceEvidence {
            identity: &identity,
            module: "LEAF",
            path: "Lib/Leaf.glia",
            digest,
            bytes: source,
        };
        let record = EvidenceRecord::from_evidence(&evidence).unwrap();
        let decoded =
            EvidenceRecord::decode_canonical(&record.encode_canonical().unwrap()).unwrap();
        assert_eq!(decoded.identity(), &identity);
        assert_eq!(decoded.module(), "LEAF");
        assert_eq!(decoded.path(), "Lib/Leaf.glia");
        assert!(decoded.verify_evidence(&evidence));
    }

    #[test]
    fn canonical_evidence_rejects_unknown_specs_and_malformed_records() {
        let golden = decode_hex(GOLDEN_1);
        let source_len = "let value = 1\n".len();
        let source_start = golden.len() - source_len;
        let source_len_pos = source_start - 8;
        let spec_pos = golden
            .windows(9)
            .position(|window| window == b"sha256-v1")
            .unwrap();
        let digest_len_pos = spec_pos + 9;
        let digest_start = digest_len_pos + 2;

        let mut wrong_domain = golden.clone();
        wrong_domain[0] ^= 1;
        assert_eq!(
            EvidenceRecord::decode_canonical(&wrong_domain),
            Err(CanonicalError::WrongDomain)
        );

        let mut schema = golden.clone();
        schema[21..23].copy_from_slice(&2u16.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&schema),
            Err(CanonicalError::UnsupportedSchemaVersion { version: 2 })
        );

        for unknown in [b"sha512-v1", b"sha256-v2"] {
            let mut record = golden.clone();
            record[spec_pos..spec_pos + 9].copy_from_slice(unknown);
            assert_eq!(
                EvidenceRecord::decode_canonical(&record),
                Err(CanonicalError::UnknownDigestSpecification {
                    identifier: std::str::from_utf8(unknown).unwrap().into()
                })
            );
        }

        let mut digest_len = golden.clone();
        digest_len[digest_len_pos..digest_len_pos + 2].copy_from_slice(&31u16.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&digest_len),
            Err(CanonicalError::InvalidDigestLength {
                specification: "sha256-v1".into(),
                length: 31
            })
        );

        let mut flipped_digest = golden.clone();
        flipped_digest[digest_start] ^= 1;
        assert_eq!(
            EvidenceRecord::decode_canonical(&flipped_digest),
            Err(CanonicalError::DigestMismatch {
                specification: "sha256-v1".into()
            })
        );

        let mut source_mismatch = golden.clone();
        source_mismatch[source_start + 12] = b'2';
        assert_eq!(
            EvidenceRecord::decode_canonical(&source_mismatch),
            Err(CanonicalError::DigestMismatch {
                specification: "sha256-v1".into()
            })
        );

        let mut wrong_length = golden.clone();
        wrong_length[source_len_pos..source_len_pos + 8].copy_from_slice(&13u64.to_be_bytes());
        wrong_length.pop();
        assert_eq!(
            EvidenceRecord::decode_canonical(&wrong_length),
            Err(CanonicalError::DigestMismatch {
                specification: "sha256-v1".into()
            })
        );

        let mut short_length = golden.clone();
        short_length[source_len_pos..source_len_pos + 8].copy_from_slice(&13u64.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&short_length),
            Err(CanonicalError::TrailingBytes)
        );

        let mut long_length = golden.clone();
        long_length[source_len_pos..source_len_pos + 8].copy_from_slice(&15u64.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&long_length),
            Err(CanonicalError::Truncated)
        );

        let mut invalid_utf8 = golden.clone();
        invalid_utf8[source_start] = 0xff;
        assert_eq!(
            EvidenceRecord::decode_canonical(&invalid_utf8),
            Err(CanonicalError::InvalidUtf8 {
                field: "source bytes"
            })
        );

        let mut root_len = golden.clone();
        root_len[23..27].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&root_len),
            Err(CanonicalError::Truncated)
        );

        let module_pos = golden
            .windows(4)
            .position(|window| window == b"Leaf")
            .unwrap();
        let mut huge_module = golden.clone();
        huge_module[module_pos - 4..module_pos].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&huge_module),
            Err(CanonicalError::Truncated)
        );

        let mut empty_root = golden.clone();
        empty_root[23..27].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&empty_root),
            Err(CanonicalError::InvalidSnapshotField { field: "root" })
        );

        let mut huge_source = golden.clone();
        huge_source[source_len_pos..source_len_pos + 8].copy_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&huge_source),
            Err(CanonicalError::Truncated)
        );

        let module_pos = golden
            .windows(4)
            .position(|window| window == b"Leaf")
            .unwrap();
        let mut invalid_module = golden.clone();
        invalid_module[module_pos] = b'1';
        assert_eq!(
            EvidenceRecord::decode_canonical(&invalid_module),
            Err(CanonicalError::InvalidModuleName {
                name: "1eaf".into()
            })
        );
        let mut empty_module = golden.clone();
        empty_module[module_pos - 4..module_pos].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&empty_module),
            Err(CanonicalError::InvalidModuleName {
                name: String::new()
            })
        );

        let path = b"lib/glia/stdlib/leaf.glia";
        let path_pos = golden
            .windows(path.len())
            .position(|window| window == path)
            .unwrap();
        let mut invalid_path = golden.clone();
        invalid_path[path_pos] = b'/';
        assert_eq!(
            EvidenceRecord::decode_canonical(&invalid_path),
            Err(CanonicalError::InvalidSourcePath {
                module: "Leaf".into(),
                path: "/ib/glia/stdlib/leaf.glia".into()
            })
        );
        let mut empty_path = golden.clone();
        empty_path[path_pos - 4..path_pos].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(
            EvidenceRecord::decode_canonical(&empty_path),
            Err(CanonicalError::InvalidSourcePath {
                module: "Leaf".into(),
                path: String::new()
            })
        );

        for (offset, marker) in [(3usize, b'\\'), (3, 0), (3, b'\n'), (4, b'/')] {
            let mut invalid = golden.clone();
            invalid[path_pos + offset] = marker;
            assert!(matches!(
                EvidenceRecord::decode_canonical(&invalid),
                Err(CanonicalError::InvalidSourcePath { ref module, .. }) if module == "Leaf"
            ));
        }

        let identity = SnapshotIdentity {
            root: "root".into(),
            descriptor: "descriptor".into(),
            inventory: "inventory".into(),
            profile: "synthetic-v1".into(),
        };
        let digest = Digest::sha256([0; 32]);
        for module in [
            "",
            "Leaf One",
            "Leaf/One",
            "1Leaf",
            "Leaf-1",
            "Léaf",
            "Leaf\\One",
            "Leaf\n",
        ] {
            let invalid = SourceEvidence {
                identity: &identity,
                module,
                path: "lib/leaf.glia",
                digest,
                bytes: b"let value = 1\n",
            };
            assert_eq!(
                EvidenceRecord::from_evidence(&invalid),
                Err(CanonicalError::InvalidModuleName {
                    name: module.into()
                })
            );
        }
        for path in [
            "",
            "/lib/leaf.glia",
            "lib/../leaf.glia",
            "lib/./leaf.glia",
            "lib//leaf.glia",
            "lib\\leaf.glia",
            "lib/leaf\0.glia",
            "lib/leaf\n.glia",
            "lib/léaf.glia",
            "lib/leaf file.glia",
        ] {
            let invalid = SourceEvidence {
                identity: &identity,
                module: "Leaf",
                path,
                digest,
                bytes: b"let value = 1\n",
            };
            assert_eq!(
                EvidenceRecord::from_evidence(&invalid),
                Err(CanonicalError::InvalidSourcePath {
                    module: "Leaf".into(),
                    path: path.into()
                })
            );
        }

        let mut trailing = golden.clone();
        trailing.push(0);
        assert_eq!(
            EvidenceRecord::decode_canonical(&trailing),
            Err(CanonicalError::TrailingBytes)
        );
        assert_eq!(
            EvidenceRecord::decode_canonical(&golden[..golden.len() - 1]),
            Err(CanonicalError::Truncated)
        );
        assert_eq!(
            EvidenceRecord::decode_canonical(&[]),
            Err(CanonicalError::Truncated)
        );

        for field in ["root", "descriptor", "inventory", "profile"] {
            let identity = SnapshotIdentity {
                root: if field == "root" {
                    String::new()
                } else {
                    "root".into()
                },
                descriptor: if field == "descriptor" {
                    String::new()
                } else {
                    "descriptor".into()
                },
                inventory: if field == "inventory" {
                    String::new()
                } else {
                    "inventory".into()
                },
                profile: if field == "profile" {
                    String::new()
                } else {
                    "synthetic-v1".into()
                },
            };
            let invalid = SourceEvidence {
                identity: &identity,
                module: "Leaf",
                path: "lib/leaf.glia",
                digest: Digest::sha256([0; 32]),
                bytes: b"let value = 1\n",
            };
            assert_eq!(
                EvidenceRecord::from_evidence(&invalid),
                Err(CanonicalError::InvalidSnapshotField { field })
            );
        }
        let identity = SnapshotIdentity {
            root: "root".into(),
            descriptor: "descriptor".into(),
            inventory: "inventory".into(),
            profile: "synthetic-v1".into(),
        };
        let invalid = SourceEvidence {
            identity: &identity,
            module: "Leaf",
            path: "lib/leaf.glia",
            digest: Digest::sha256([0; 32]),
            bytes: b"let value = \xff\n",
        };
        assert_eq!(
            EvidenceRecord::from_evidence(&invalid),
            Err(CanonicalError::InvalidUtf8 {
                field: "source bytes"
            })
        );
    }
    #[test]
    fn digest_invariants_are_enforced_for_snapshot_evidence_and_records() {
        let source = b"let value = 1\n";
        let good = Digest::sha256(Sha256::digest(source).into());
        let bad = Digest::sha256([0; 32]);
        let identity = SnapshotIdentity {
            root: "root".into(),
            descriptor: "descriptor".into(),
            inventory: "inventory".into(),
            profile: "synthetic-v1".into(),
        };
        let malformed = SourceEvidence {
            identity: &identity,
            module: "Leaf",
            path: "lib/leaf.glia",
            digest: bad,
            bytes: source,
        };
        assert_eq!(
            EvidenceRecord::from_evidence(&malformed),
            Err(CanonicalError::DigestMismatch {
                specification: "sha256-v1".into()
            })
        );
        assert_eq!(
            malformed.canonical_bytes(),
            Err(CanonicalError::DigestMismatch {
                specification: "sha256-v1".into()
            })
        );

        let invalid_record = EvidenceRecord {
            identity: identity.clone(),
            module: "Leaf".into(),
            path: "lib/leaf.glia".into(),
            digest: bad,
            source: Arc::from(&source[..]),
        };
        assert_eq!(
            invalid_record.encode_canonical(),
            Err(CanonicalError::DigestMismatch {
                specification: "sha256-v1".into()
            })
        );
        assert!(!invalid_record.verify_evidence(&malformed));

        let valid_evidence = SourceEvidence {
            identity: &identity,
            module: "Leaf",
            path: "lib/leaf.glia",
            digest: good,
            bytes: source,
        };
        let valid_record = EvidenceRecord::from_evidence(&valid_evidence).unwrap();
        assert!(valid_record.verify_evidence(&valid_evidence));
        assert!(!valid_record.verify_evidence(&malformed));

        let mismatched_snapshot = Snapshot::new(
            identity.clone(),
            "Leaf",
            vec![(
                "Leaf".to_owned(),
                vec![SourceFile::new("lib/leaf.glia", bad, source.to_vec())],
            )],
        );
        assert_eq!(
            mismatched_snapshot,
            Err(SnapshotError::DigestMismatch {
                module: "Leaf".into(),
                path: "lib/leaf.glia".into()
            })
        );
    }
    #[test]
    fn snapshot_projection_matches_golden_and_table_retains_owned_evidence() {
        let identity = SnapshotIdentity {
            root: "bafybeiroot".into(),
            descriptor: "bafybeidesc".into(),
            inventory: "bafybeiinv".into(),
            profile: "synthetic-v1".into(),
        };
        let snapshot = Snapshot::new(
            identity.clone(),
            "Prelude",
            vec![
                (
                    "Leaf".into(),
                    vec![file("lib/glia/stdlib/leaf.glia", b"let value = 1\n")],
                ),
                (
                    "Prelude".into(),
                    vec![file(
                        "lib/glia/stdlib/prelude.glia",
                        b"let identity x = x\n",
                    )],
                ),
            ],
        )
        .unwrap();
        let records = snapshot.evidence_records(table_limits()).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].module(), "Leaf");
        assert_eq!(records[0].encode_canonical().unwrap(), decode_hex(GOLDEN_1));
        assert_eq!(
            records[0],
            EvidenceRecord::decode_canonical(&decode_hex(GOLDEN_1)).unwrap()
        );
        assert!(records[0].verify_evidence(
            &snapshot
                .source("Leaf", "lib/glia/stdlib/leaf.glia")
                .unwrap()
        ));
        assert_eq!(records[0].origin().module, "Leaf");
        assert_eq!(records[0].origin().identity, identity);
        assert_eq!(
            snapshot
                .module("Leaf")
                .unwrap()
                .evidence_records(table_limits())
                .unwrap(),
            vec![records[0].clone()]
        );
        // Projection shares immutable Arc source bytes with the snapshot and
        // clones share bytes rather than copying.
        let leaf_file = snapshot
            .module("Leaf")
            .unwrap()
            .file("lib/glia/stdlib/leaf.glia")
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&leaf_file.bytes, &records[0].source));
        let record_clone = records[0].clone();
        assert!(std::sync::Arc::ptr_eq(
            &record_clone.source,
            &records[0].source
        ));
        let graph = snapshot.resolve("synthetic-v1", &[]).unwrap();
        assert_eq!(graph.evidence_records(table_limits()).unwrap(), records);

        let table = SourceTable::new(
            [(0, records[0].clone()), (7, records[1].clone())],
            table_limits(),
        )
        .unwrap();
        let id0 = table.id(0).unwrap();
        let id7 = table.id(7).unwrap();
        assert_eq!(id0.get(), 0);
        assert_eq!(id7.get(), 7);
        assert_eq!(table.len(), 2);
        assert!(!table.is_empty());
        assert_eq!(table.record(id0), Some(&records[0]));
        assert_eq!(table.record(id7), Some(&records[1]));
        assert!(table.get_slot(99).is_none());
        assert!(table.id(99).is_none());
        assert_eq!(table.get(id0).unwrap().module, "Leaf");
        assert_eq!(table.get(id0).unwrap().bytes, b"let value = 1\n");
        assert_eq!(
            table.record(id0).unwrap().encode_canonical().unwrap(),
            decode_hex(GOLDEN_1)
        );
        let ids: Vec<_> = table.iter().map(|(id, _)| id).collect();
        assert_eq!(ids, vec![id0, id7]);
        let table_clone = table.clone();
        assert_eq!(table_clone.id(0), Some(id0));
        assert!(std::sync::Arc::ptr_eq(
            &table.record(id0).unwrap().source,
            &table_clone.record(id0).unwrap().source
        ));
        // Owned evidence remains available after the snapshot is dropped.
        drop(snapshot);
        assert_eq!(table.get(id0).unwrap().bytes, b"let value = 1\n");
        assert_eq!(table.get(id7).unwrap().module, "Prelude");

        // Duplicate IDs (even with identical evidence) and duplicate evidence
        // across IDs are rejected deterministically naming both origins.
        let duplicate_id = SourceTable::new(
            [(0, records[0].clone()), (0, records[1].clone())],
            table_limits(),
        )
        .unwrap_err();
        assert!(matches!(duplicate_id, SourceTableError::DuplicateId { slot, .. } if slot == 0));
        let text = duplicate_id.to_string();
        assert!(text.contains("Leaf") && text.contains("Prelude"), "{text}");
        assert!(
            text.contains("bafybeiroot") && text.contains("lib/glia/stdlib/leaf.glia"),
            "{text}"
        );
        assert_eq!(
            SourceTable::new(
                [(0, records[1].clone()), (0, records[0].clone())],
                table_limits()
            )
            .unwrap_err(),
            duplicate_id
        );
        let identical_duplicate = SourceTable::new(
            [(0, records[0].clone()), (0, records[0].clone())],
            table_limits(),
        )
        .unwrap_err();
        assert!(matches!(
            identical_duplicate,
            SourceTableError::DuplicateId { slot, ref first, ref second }
                if slot == 0 && first == second && first.module == "Leaf"
        ));
        let duplicate_evidence = SourceTable::new(
            [(7, records[0].clone()), (0, records[0].clone())],
            table_limits(),
        )
        .unwrap_err();
        assert_eq!(
            duplicate_evidence,
            SourceTableError::DuplicateEvidence {
                first_slot: 0,
                second_slot: 7,
                origin: Box::new(records[0].origin()),
            }
        );
        let text = duplicate_evidence.to_string();
        assert!(
            text.contains("Leaf") && text.contains("lib/glia/stdlib/leaf.glia"),
            "{text}"
        );
        assert_eq!(
            SourceTable::new(
                [(0, records[0].clone()), (7, records[0].clone())],
                table_limits()
            )
            .unwrap_err(),
            duplicate_evidence
        );
    }

    #[test]
    fn source_table_enforces_limits_and_sparse_ids() {
        let snapshot = snapshot(
            "root-limits",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let records = snapshot.evidence_records(table_limits()).unwrap();
        let first = records[0].clone();
        let second = records[1].clone();
        let first_len = first.source().len();
        let second_len = second.source().len();
        let max_len = first_len.max(second_len);
        let total_len = first_len + second_len;
        let slot_low = 7u32;
        let slot_high = u32::MAX;
        let sparse = SourceTable::new(
            [(slot_high, second.clone()), (slot_low, first.clone())],
            SourceTableLimits::new(2, max_len, total_len),
        )
        .unwrap();
        let id_low = sparse.id(slot_low).unwrap();
        let id_high = sparse.id(slot_high).unwrap();
        assert_eq!(id_low.get(), slot_low);
        assert_eq!(id_high.get(), slot_high);
        assert_eq!(sparse.len(), 2);
        assert_eq!(sparse.get(id_low).unwrap().bytes, first.source());
        assert_eq!(sparse.get(id_high).unwrap().bytes, second.source());
        assert!(sparse.get_slot(0).is_none());
        assert!(sparse.get_slot(8).is_none());
        assert!(sparse.id(0).is_none());
        assert!(sparse.id(8).is_none());
        assert_eq!(
            sparse.iter().map(|(id, _)| id.get()).collect::<Vec<_>>(),
            vec![slot_low, slot_high]
        );

        let too_many = SourceTable::new(
            [(slot_low, first.clone()), (slot_high, second.clone())],
            SourceTableLimits::new(1, max_len, total_len),
        )
        .unwrap_err();
        assert_eq!(
            too_many,
            SourceTableError::LimitExceeded {
                field: "records",
                limit: 1,
                observed: 2,
            }
        );
        let record_too_large = SourceTable::new(
            [(slot_low, first.clone())],
            SourceTableLimits::new(1, first_len - 1, first_len),
        )
        .unwrap_err();
        assert_eq!(
            record_too_large,
            SourceTableError::LimitExceeded {
                field: "source bytes",
                limit: first_len - 1,
                observed: first_len,
            }
        );
        let total_too_large = SourceTable::new(
            [(slot_low, first.clone()), (slot_high, second.clone())],
            SourceTableLimits::new(2, max_len, total_len - 1),
        )
        .unwrap_err();
        assert_eq!(
            total_too_large,
            SourceTableError::LimitExceeded {
                field: "total source bytes",
                limit: total_len - 1,
                observed: total_len,
            }
        );
        let hint_exceeded =
            SourceTable::new(HugeSizeHint { lower: 65 }, table_limits()).unwrap_err();
        assert_eq!(
            hint_exceeded,
            SourceTableError::LimitExceeded {
                field: "records",
                limit: 64,
                observed: 65,
            }
        );
        let allocation_failed = SourceTable::new(
            HugeSizeHint { lower: usize::MAX },
            SourceTableLimits::new(usize::MAX, usize::MAX, usize::MAX),
        )
        .unwrap_err();
        assert_eq!(
            allocation_failed,
            SourceTableError::AllocationFailed {
                field: "source table entries",
            }
        );
        assert!(allocation_failed.to_string().contains("allocation failed"));
    }

    #[test]
    fn source_table_distinguishes_ab_equal_bytes_and_projection_orders() {
        let a = snapshot(
            "root-shared-a",
            &[
                ("Leaf", "lib/leaf.glia", "let shared = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let b = snapshot(
            "root-shared-b",
            &[
                ("Leaf", "lib/leaf.glia", "let shared = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let leaf_a = a
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let leaf_b = b
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        assert_eq!(leaf_a.source(), leaf_b.source());
        assert_eq!(leaf_a.digest(), leaf_b.digest());
        assert_ne!(leaf_a.identity(), leaf_b.identity());
        assert_ne!(leaf_a, leaf_b);
        let table =
            SourceTable::new([(100, leaf_a.clone()), (7, leaf_b.clone())], table_limits()).unwrap();
        let id_a = table.id(100).unwrap();
        let id_b = table.id(7).unwrap();
        assert_eq!(table.get(id_a).unwrap().identity, a.identity());
        assert_eq!(table.get(id_b).unwrap().identity, b.identity());
        assert_eq!(
            table.get(id_a).unwrap().bytes,
            table.get(id_b).unwrap().bytes
        );
        assert_ne!(table.record(id_a).unwrap(), table.record(id_b).unwrap());
        assert!(table.id(9).is_none());
        assert!(table.get_slot(9).is_none());

        // Snapshot-only projection uses stable path/name order; graph
        // projection preserves dependency-first graph.modules() order.
        let graph_snapshot = base_snapshot();
        let snapshot_order: Vec<_> = graph_snapshot
            .evidence_records(table_limits())
            .unwrap()
            .iter()
            .map(|record| record.module().to_owned())
            .collect();
        assert_eq!(snapshot_order, ["Consumer", "Leaf", "Prelude", "Sample"]);
        let graph = graph_snapshot.resolve("synthetic-v1", &edges()).unwrap();
        let graph_names: Vec<_> = graph.modules().map(Module::name).collect();
        let projected_order: Vec<_> = graph
            .evidence_records(table_limits())
            .unwrap()
            .iter()
            .map(|record| record.module().to_owned())
            .collect();
        assert_eq!(graph_names, ["Prelude", "Leaf", "Consumer", "Sample"]);
        assert_eq!(projected_order, graph_names);
        assert_ne!(snapshot_order, projected_order);

        // Files inside one module project in signed path order.
        let multi = Snapshot::new(
            identity("root-multi", "synthetic-v1"),
            "Prelude",
            vec![
                (
                    "Multi".into(),
                    vec![file("lib/z.glia", b"z"), file("lib/a.glia", b"a")],
                ),
                ("Prelude".into(), vec![file("lib/prelude.glia", b"p")]),
            ],
        )
        .unwrap();
        let module_records = multi
            .module("Multi")
            .unwrap()
            .evidence_records(table_limits())
            .unwrap();
        let paths: Vec<_> = module_records
            .iter()
            .map(|record| record.path().to_owned())
            .collect();
        assert_eq!(paths, ["lib/a.glia", "lib/z.glia"]);
        let projected: Vec<_> = multi
            .evidence_records(table_limits())
            .unwrap()
            .iter()
            .map(|record| (record.module().to_owned(), record.path().to_owned()))
            .collect();
        assert_eq!(
            projected,
            [
                ("Multi".to_owned(), "lib/a.glia".to_owned()),
                ("Multi".to_owned(), "lib/z.glia".to_owned()),
                ("Prelude".to_owned(), "lib/prelude.glia".to_owned()),
            ]
        );
    }

    #[test]
    fn source_table_source_ids_are_table_scoped_and_cannot_alias_across_tables() {
        let a = snapshot(
            "root-scope-a",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let b = snapshot(
            "root-scope-b",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 2\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let record_a = a
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let record_b = b
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let table_a = SourceTable::new([(5, record_a.clone())], table_limits()).unwrap();
        let table_b = SourceTable::new([(5, record_b.clone())], table_limits()).unwrap();
        let id_a = table_a.id(5).unwrap();
        let id_b = table_b.id(5).unwrap();
        assert_eq!(id_a.get(), 5);
        assert_eq!(id_b.get(), 5);
        assert_ne!(id_a, id_b);
        assert!(table_b.get(id_a).is_none());
        assert!(table_b.record(id_a).is_none());
        assert!(table_a.get(id_b).is_none());
        assert!(table_a.record(id_b).is_none());
        assert_eq!(table_a.get(id_a).unwrap().identity, a.identity());
        assert_eq!(table_b.get(id_b).unwrap().identity, b.identity());
        assert_eq!(table_b.get_slot(5).unwrap().identity, b.identity());
        assert_eq!(table_a.id(5), Some(id_a));
        assert!(table_a.id(6).is_none());
        assert!(table_a.get_slot(6).is_none());
        let clone = table_a.clone();
        assert_eq!(clone.id(5), Some(id_a));
        assert_eq!(clone.get(id_a).unwrap().identity, a.identity());
        assert!(std::sync::Arc::ptr_eq(
            &table_a.record(id_a).unwrap().source,
            &clone.record(id_a).unwrap().source
        ));
    }
    #[test]
    fn source_table_rejects_conflicting_revisions_and_checks_limit_boundaries() {
        let first = snapshot(
            "root-boundary",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let second = snapshot(
            "root-boundary",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 2\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let record_a = first
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let record_b = second
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let record_c = first
            .source("Prelude", "lib/prelude.glia")
            .unwrap()
            .to_record()
            .unwrap();
        assert_eq!(record_a.identity(), record_b.identity());
        assert_eq!(record_a.module(), record_b.module());
        assert_eq!(record_a.path(), record_b.path());
        assert_ne!(record_a.digest(), record_b.digest());
        assert_ne!(record_a.source(), record_b.source());
        let len_a = record_a.source().len();
        let len_b = record_b.source().len();
        let len_c = record_c.source().len();
        let at_limits = SourceTableLimits::new(2, len_a.max(len_c), len_a + len_c);
        let conflict_limits = SourceTableLimits::new(2, len_a.max(len_b), len_a + len_b);
        let duplicate_limits = SourceTableLimits::new(2, len_a, len_a * 2);

        // Exactly at every limit succeeds for distinct module/path evidence.
        let accepted =
            SourceTable::new([(0, record_a.clone()), (1, record_c.clone())], at_limits).unwrap();
        assert_eq!(accepted.len(), 2);

        // Same snapshot/module/path with differing digest/bytes is a distinct
        // deterministic conflict naming both full origins/IDs, independent of
        // input order and at exact capacity/byte limits.
        let conflict = SourceTable::new(
            [(7, record_a.clone()), (2, record_b.clone())],
            conflict_limits,
        )
        .unwrap_err();
        assert_eq!(
            conflict,
            SourceTableError::ConflictingRevision {
                first_slot: 2,
                second_slot: 7,
                first: Box::new(record_b.origin()),
                second: Box::new(record_a.origin()),
            }
        );
        let text = conflict.to_string();
        assert!(text.contains("conflicting revisions"), "{text}");
        assert!(text.contains(&record_a.origin().to_string()), "{text}");
        assert!(text.contains(&record_b.origin().to_string()), "{text}");
        assert_eq!(
            SourceTable::new(
                [(2, record_b.clone()), (7, record_a.clone())],
                conflict_limits
            )
            .unwrap_err(),
            conflict
        );

        // Exact duplicate evidence and duplicate IDs remain deterministic at
        // exact limits.
        let duplicate = SourceTable::new(
            [(1, record_a.clone()), (0, record_a.clone())],
            duplicate_limits,
        )
        .unwrap_err();
        let duplicate_reversed = SourceTable::new(
            [(0, record_a.clone()), (1, record_a.clone())],
            duplicate_limits,
        )
        .unwrap_err();
        assert_eq!(duplicate, duplicate_reversed);
        assert_eq!(
            duplicate,
            SourceTableError::DuplicateEvidence {
                first_slot: 0,
                second_slot: 1,
                origin: Box::new(record_a.origin()),
            }
        );
        let duplicate_id = SourceTable::new(
            [(1, record_a.clone()), (1, record_b.clone())],
            conflict_limits,
        )
        .unwrap_err();
        assert_eq!(
            SourceTable::new(
                [(1, record_b.clone()), (1, record_a.clone())],
                conflict_limits
            )
            .unwrap_err(),
            duplicate_id
        );
        assert!(matches!(
            duplicate_id,
            SourceTableError::DuplicateId { slot: 1, .. }
        ));

        // Zero limits: empty table is allowed; any entry exceeding a zero
        // record/per-record/total limit fails deterministically.
        assert!(
            SourceTable::new(std::iter::empty(), SourceTableLimits::new(0, 0, 0))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            SourceTable::new(
                [(0, record_a.clone())],
                SourceTableLimits::new(0, len_a, len_a)
            )
            .unwrap_err(),
            SourceTableError::LimitExceeded {
                field: "records",
                limit: 0,
                observed: 1,
            }
        );
        assert_eq!(
            SourceTable::new([(0, record_a.clone())], SourceTableLimits::new(1, 0, len_a))
                .unwrap_err(),
            SourceTableError::LimitExceeded {
                field: "source bytes",
                limit: 0,
                observed: len_a,
            }
        );
        assert_eq!(
            SourceTable::new([(0, record_a.clone())], SourceTableLimits::new(1, len_a, 0))
                .unwrap_err(),
            SourceTableError::LimitExceeded {
                field: "total source bytes",
                limit: 0,
                observed: len_a,
            }
        );

        // Checked aggregate arithmetic rejects extreme sum overflow before
        // allocation/sorting.
        assert_eq!(
            super::checked_source_total(usize::MAX, 1),
            Err(SourceTableError::LengthOverflow {
                field: "total source bytes",
            })
        );
        assert_eq!(
            super::checked_source_total(usize::MAX - 1, 1),
            Ok(usize::MAX)
        );
        assert!(SourceTableError::LengthOverflow {
            field: "total source bytes",
        }
        .to_string()
        .contains("length overflow"));
    }
    #[test]
    fn source_table_unstable_sort_order_and_errors_are_input_permutation_independent() {
        let first = snapshot(
            "root-perm-a",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let first_other = snapshot(
            "root-perm-a",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 2\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let second = snapshot(
            "root-perm-b",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let leaf_a = first
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let leaf_a_other = first_other
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let leaf_b = second
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let prelude_a = first
            .source("Prelude", "lib/prelude.glia")
            .unwrap()
            .to_record()
            .unwrap();
        assert_eq!(leaf_a.identity(), leaf_a_other.identity());
        assert_eq!(leaf_a.module(), leaf_a_other.module());
        assert_eq!(leaf_a.path(), leaf_a_other.path());
        assert_ne!(leaf_a.source(), leaf_a_other.source());
        assert_ne!(leaf_a.identity(), leaf_b.identity());
        assert_eq!(leaf_a.source(), leaf_b.source());

        let permutations = [
            [0usize, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];

        // Accepted tables sort by opaque sparse slot independently of input
        // permutation; distinct identity/module/path evidence never conflicts.
        let accepted_entries = [
            (9, leaf_a.clone()),
            (2, leaf_b.clone()),
            (5, prelude_a.clone()),
        ];
        let mut expected_records = Vec::new();
        for permutation in permutations {
            let input: Vec<_> = permutation
                .iter()
                .map(|&index| accepted_entries[index].clone())
                .collect();
            let table = SourceTable::new(input, table_limits()).unwrap();
            let slots: Vec<_> = table.iter().map(|(id, _)| id.get()).collect();
            assert_eq!(slots, [2, 5, 9]);
            let rows: Vec<_> = table
                .iter()
                .map(|(id, evidence)| {
                    (
                        id.get(),
                        evidence.module.to_owned(),
                        evidence.path.to_owned(),
                        evidence.bytes.to_vec(),
                    )
                })
                .collect();
            if expected_records.is_empty() {
                expected_records = rows;
            } else {
                assert_eq!(rows, expected_records);
            }
        }

        // Conflict diagnostics are identical for every input permutation.
        let conflict_entries = [
            (5, leaf_a.clone()),
            (9, leaf_a_other.clone()),
            (2, leaf_b.clone()),
        ];
        let expected_conflict = SourceTableError::ConflictingRevision {
            first_slot: 5,
            second_slot: 9,
            first: Box::new(leaf_a.origin()),
            second: Box::new(leaf_a_other.origin()),
        };
        for permutation in permutations {
            let input: Vec<_> = permutation
                .iter()
                .map(|&index| conflict_entries[index].clone())
                .collect();
            assert_eq!(
                SourceTable::new(input, table_limits()).unwrap_err(),
                expected_conflict
            );
        }

        // Duplicate-evidence diagnostics are identical for every permutation,
        // selecting the two lowest slots deterministically.
        let duplicate_entries = [
            (30, leaf_a.clone()),
            (10, leaf_a.clone()),
            (20, leaf_a.clone()),
        ];
        let expected_duplicate = SourceTableError::DuplicateEvidence {
            first_slot: 10,
            second_slot: 20,
            origin: Box::new(leaf_a.origin()),
        };
        for permutation in permutations {
            let input: Vec<_> = permutation
                .iter()
                .map(|&index| duplicate_entries[index].clone())
                .collect();
            assert_eq!(
                SourceTable::new(input, table_limits()).unwrap_err(),
                expected_duplicate
            );
        }

        // Duplicate-ID diagnostics are identical for every permutation under
        // total-order exact-key tie-breaks.
        let duplicate_id_entries = [
            (7, leaf_a.clone()),
            (7, leaf_a_other.clone()),
            (7, prelude_a.clone()),
        ];
        let mut expected_duplicate_id = None;
        for permutation in permutations {
            let input: Vec<_> = permutation
                .iter()
                .map(|&index| duplicate_id_entries[index].clone())
                .collect();
            let error = SourceTable::new(input, table_limits()).unwrap_err();
            assert!(matches!(
                error,
                SourceTableError::DuplicateId { slot: 7, .. }
            ));
            if let Some(expected) = &expected_duplicate_id {
                assert_eq!(&error, expected);
            } else {
                expected_duplicate_id = Some(error);
            }
        }
    }
    #[test]
    fn source_table_clone_preserves_handle_identity_and_independent_table_rejects_it() {
        let a = snapshot(
            "root-clone-a",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let b = snapshot(
            "root-clone-b",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 2\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let record_a = a
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let record_b = b
            .source("Leaf", "lib/leaf.glia")
            .unwrap()
            .to_record()
            .unwrap();
        let table = SourceTable::new([(5, record_a)], table_limits()).unwrap();
        let id: SourceId = table.id(5).unwrap();
        let clone = table.clone();
        // A cloned immutable table retains the same token and bound handles.
        assert_eq!(clone.id(5), Some(id));
        assert_eq!(clone.id(5).unwrap(), id);
        assert_eq!(
            clone.get(id).unwrap().identity,
            table.get(id).unwrap().identity
        );
        assert_eq!(clone.get(id).unwrap().bytes, table.get(id).unwrap().bytes);
        assert!(std::sync::Arc::ptr_eq(
            &table.record(id).unwrap().source,
            &clone.record(id).unwrap().source
        ));

        // An independently constructed table assigns a distinct token even at
        // the same numeric slot and rejects the original handle.
        let foreign = SourceTable::new([(5, record_b)], table_limits()).unwrap();
        let foreign_id: SourceId = foreign.id(5).unwrap();
        assert_ne!(foreign_id, id);
        assert_eq!(foreign_id.get(), id.get());
        assert!(foreign.get(id).is_none());
        assert!(foreign.record(id).is_none());
        assert!(table.get(foreign_id).is_none());
        assert_eq!(foreign.get_slot(5).unwrap().identity, b.identity());
    }
    #[test]
    fn projection_limits_are_enforced_before_output() {
        let snapshot = snapshot(
            "root-proj",
            &[
                ("Leaf", "lib/leaf.glia", "let value = 1\n"),
                ("Prelude", "lib/prelude.glia", "let identity x = x\n"),
            ],
        );
        let records = snapshot.evidence_records(table_limits()).unwrap();
        assert_eq!(records.len(), 2);
        let max_len = records
            .iter()
            .map(|record| record.source().len())
            .max()
            .unwrap();
        let total: usize = records.iter().map(|record| record.source().len()).sum();
        let exact = SourceTableLimits::new(2, max_len, total);
        assert_eq!(snapshot.evidence_records(exact).unwrap(), records,);
        assert_eq!(
            snapshot
                .evidence_records(SourceTableLimits::new(1, max_len, total))
                .unwrap_err(),
            ProjectionError::LimitExceeded {
                field: "records",
                limit: 1,
                observed: 2,
            }
        );
        let per_record = snapshot
            .evidence_records(SourceTableLimits::new(2, max_len - 1, total))
            .unwrap_err();
        assert_eq!(
            per_record,
            ProjectionError::LimitExceeded {
                field: "source bytes",
                limit: max_len - 1,
                observed: max_len,
            }
        );
        assert!(per_record.to_string().contains("source bytes"));
        assert_eq!(
            snapshot
                .evidence_records(SourceTableLimits::new(2, max_len, total - 1))
                .unwrap_err(),
            ProjectionError::LimitExceeded {
                field: "total source bytes",
                limit: total - 1,
                observed: total,
            }
        );
        assert_eq!(
            snapshot
                .evidence_records(SourceTableLimits::new(0, 0, 0))
                .unwrap_err(),
            ProjectionError::LimitExceeded {
                field: "records",
                limit: 0,
                observed: 1,
            }
        );

        let leaf = snapshot.module("Leaf").unwrap();
        assert_eq!(
            leaf.evidence_records(SourceTableLimits::new(1, max_len, total))
                .unwrap(),
            vec![records[0].clone()]
        );
        assert_eq!(
            leaf.evidence_records(SourceTableLimits::new(0, max_len, total))
                .unwrap_err(),
            ProjectionError::LimitExceeded {
                field: "records",
                limit: 0,
                observed: 1,
            }
        );

        let graph_snapshot = base_snapshot();
        let graph = graph_snapshot.resolve("synthetic-v1", &edges()).unwrap();
        let graph_records = graph.evidence_records(table_limits()).unwrap();
        assert_eq!(graph_records.len(), 4);
        let graph_max = graph_records
            .iter()
            .map(|record| record.source().len())
            .max()
            .unwrap();
        let graph_total: usize = graph_records
            .iter()
            .map(|record| record.source().len())
            .sum();
        assert_eq!(
            graph
                .evidence_records(SourceTableLimits::new(3, graph_max, graph_total))
                .unwrap_err(),
            ProjectionError::LimitExceeded {
                field: "records",
                limit: 3,
                observed: 4,
            }
        );
        assert_eq!(
            graph
                .evidence_records(SourceTableLimits::new(4, graph_max, graph_total - 1))
                .unwrap_err(),
            ProjectionError::LimitExceeded {
                field: "total source bytes",
                limit: graph_total - 1,
                observed: graph_total,
            }
        );
    }
}
