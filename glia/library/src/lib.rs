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
    bytes: Box<[u8]>,
}

impl SourceFile {
    pub fn new(path: impl Into<String>, digest: Digest, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            digest,
            bytes: bytes.into().into_boxed_slice(),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn digest(&self) -> Digest {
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
    source: Box<[u8]>,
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
            source: evidence.bytes.to_vec().into_boxed_slice(),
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
        out.extend_from_slice(&self.source);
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
            source: source_slice.to_vec().into_boxed_slice(),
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
        &self.source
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
            source: source.to_vec().into_boxed_slice(),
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
}
