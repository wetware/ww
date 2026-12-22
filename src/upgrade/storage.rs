//! Fixed-path durable I/O for the native Host transaction.

use anyhow::{ensure, Context, Result};
use sha2::Digest;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::provenance::{AuthenticatedGeneration, ProofReference};
use super::{ArtifactIdentity, DigestAlgorithm};

pub(super) const MAX_RECORD: usize = 64 * 1024;
pub(super) const MAX_EXECUTABLE: u64 = 1024 * 1024 * 1024;

pub(super) struct Paths {
    pub executable: PathBuf,
    pub journal: PathBuf,
    pub retained: PathBuf,
    pub receipt: PathBuf,
    pub store: PathBuf,
    pub locator: PathBuf,
    pub proofs: PathBuf,
}

impl Paths {
    fn layout(home: &Path) -> Result<Self> {
        let root = home.join(".ww");
        directory(home)?;
        directory(&root)?;
        directory(&root.join("bin"))?;
        let store = root.join("bin/.ww-host-upgrade");
        Ok(Self {
            executable: root.join("bin/ww"),
            journal: root.join("host-upgrade.json"),
            retained: root.join("host-upgrade-retained.json"),
            receipt: root.join("installation.json"),
            locator: root.join("installed-release.json"),
            proofs: store.join("proofs"),
            store,
        })
    }

    pub fn open(home: &Path) -> Result<Self> {
        let paths = Self::layout(home)?;
        let store = &paths.store;
        if !exists(store)? {
            checkpoint("store.mkdir.before")?;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(store)
                .context("create Host recovery directory")?;
            checkpoint("store.mkdir.after")?;
        }
        directory(store)?;
        // Reopening must complete a directory creation interrupted before its
        // parent sync; existence alone is not evidence of durable admission.
        sync_parent(store)?;
        Ok(paths)
    }

    pub fn artifact(&self, identity: &ArtifactIdentity) -> PathBuf {
        let algorithm = match identity.algorithm {
            DigestAlgorithm::Sha256 => "sha256",
            DigestAlgorithm::Blake3 => "blake3",
        };
        self.store.join(format!(
            "{algorithm}-{}-{}.ww",
            identity.digest, identity.size
        ))
    }
}

pub fn directory(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("inspect directory {}", path.display()))?;
    // SAFETY: geteuid has no pointer arguments.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "{} must be a directory owned by this user without symlinks or other-user writes",
        path.display()
    );
    Ok(())
}

pub fn exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn regular(file: &File, path: &Path) -> Result<()> {
    let metadata = file.metadata()?;
    // SAFETY: geteuid has no pointer arguments.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == uid
            && metadata.mode() & 0o022 == 0,
        "{} must be a regular file owned by this user without hardlinks or other-user writes",
        path.display()
    );
    Ok(())
}

pub fn open_read(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    regular(&file, path)?;
    Ok(file)
}

fn open_write(path: &Path) -> Result<File> {
    // Validate before truncation: O_NOFOLLOW alone does not reject hardlinks.
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    regular(&file, path)?;
    file.set_len(0)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

// Image journals contain two 64 KiB receipts, each serialized as a JSON
// byte array (up to four bytes per octet), a locator and two proof references.
fn record_limit(path: &Path) -> usize {
    match path.file_name().and_then(|name| name.to_str()) {
        Some("image-update.json" | "image-update-retained.json") => MAX_RECORD * 8 + 1024,
        _ => MAX_RECORD,
    }
}

pub fn read_record(path: &Path) -> Result<Option<Vec<u8>>> {
    if !exists(path)? {
        return Ok(None);
    }
    let file = open_read(path)?;
    let mut bytes = Vec::new();
    file.take(record_limit(path) as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= record_limit(path),
        "{} exceeds the record limit",
        path.display()
    );
    Ok(Some(bytes))
}

/// Require a private record of at most 64 KiB, even for privileged readers.
pub fn read_private_record(path: &Path) -> Result<Option<Vec<u8>>> {
    if !exists(path)? {
        return Ok(None);
    }
    let file = open_read(path)?;
    ensure!(
        file.metadata()?.mode() & 0o177 == 0,
        "record must be private and non-executable"
    );
    let mut bytes = Vec::new();
    file.take(MAX_RECORD as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_RECORD, "private record exceeds 64 KiB");
    Ok(Some(bytes))
}

pub fn write_record(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() <= record_limit(path),
        "transaction record exceeds size limit"
    );
    if exists(path)? {
        open_read(path)?;
    }
    let temporary = path.with_file_name(format!(
        ".{}.pending",
        path.file_name()
            .context("record filename")?
            .to_string_lossy()
    ));
    checkpoint("record.open.before")?;
    let mut file = open_write(&temporary)?;
    checkpoint("record.open.after")?;
    file.write_all(bytes)?;
    checkpoint("record.write.after")?;
    file.sync_all()?;
    checkpoint("record.sync.after")?;
    rename(&temporary, path)?;
    Ok(())
}

pub fn rename(from: &Path, to: &Path) -> Result<()> {
    open_read(from)?;
    if exists(to)? {
        open_read(to)?;
    }
    checkpoint("rename.before")?;
    std::fs::rename(from, to).with_context(|| format!("replace {}", to.display()))?;
    #[cfg(test)]
    if to.file_name() == Some("ww".as_ref()) {
        checkpoint("native.executable.renamed")?;
    }
    checkpoint("rename.after")?;
    sync_parent(to)?;
    // These paths normally share a parent. Moving across directories must also
    // persist removal of the source name.
    if from.parent() != to.parent() {
        sync_parent(from)?;
    }
    Ok(())
}

pub fn sync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().context("transaction file parent")?;
    directory(parent)?;
    checkpoint("directory.sync.before")?;
    File::open(parent)?
        .sync_all()
        .with_context(|| format!("sync directory {}", parent.display()))?;
    checkpoint("directory.sync.after")?;
    Ok(())
}

pub fn remove(path: &Path) -> Result<()> {
    if !exists(path)? {
        return Ok(());
    }
    open_read(path)?;
    checkpoint("remove.before")?;
    std::fs::remove_file(path)
        .with_context(|| format!("remove transaction file {}", path.display()))?;
    checkpoint("remove.after")?;
    sync_parent(path)
}

struct Hashes {
    sha256: sha2::Sha256,
    blake3: blake3::Hasher,
    size: u64,
}

impl Hashes {
    fn new() -> Self {
        Self {
            sha256: sha2::Sha256::new(),
            blake3: blake3::Hasher::new(),
            size: 0,
        }
    }
    fn update(&mut self, bytes: &[u8]) {
        self.sha256.update(bytes);
        self.blake3.update(bytes);
        self.size += bytes.len() as u64;
    }
    fn finish(self, expected: &ArtifactIdentity) -> Result<String> {
        let blake3 = self.blake3.finalize().to_hex().to_string();
        let digest = match expected.algorithm {
            DigestAlgorithm::Sha256 => hex::encode(self.sha256.finalize()),
            DigestAlgorithm::Blake3 => blake3.clone(),
        };
        ensure!(
            self.size == expected.size,
            "native artifact size mismatch: expected {}, got {}",
            expected.size,
            self.size
        );
        ensure!(
            digest == expected.digest,
            "native artifact {:?} digest mismatch",
            expected.algorithm
        );
        Ok(blake3)
    }
}

pub(super) fn verify(path: &Path, expected: &ArtifactIdentity) -> Result<String> {
    expected.validate()?;
    let mut reader = open_read(path)?.take(expected.size + 1);
    let mut hashes = Hashes::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hashes.update(&buffer[..count]);
    }
    hashes
        .finish(expected)
        .with_context(|| format!("verify {}", path.display()))
}

/// A metadata refusal must not trigger a service-manager containment action.
#[derive(Debug)]
pub(super) struct MetadataRefusal;
impl std::fmt::Display for MetadataRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cannot prepare exact executable ownership and permissions")
    }
}

/// Local executable policy from the owned, authenticated installed inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExecutableMetadata {
    uid: u32,
    gid: u32,
    mode: u32,
}

impl ExecutableMetadata {
    pub(super) fn capture(file: &File) -> Result<Self> {
        let stat = file.metadata()?;
        let metadata = Self {
            uid: stat.uid(),
            gid: stat.gid(),
            mode: stat.mode() & 0o7777,
        };
        // No set-id/sticky bits or other-user writes. The owner must be able
        // to read and execute the Host. open_read also checks inode custody.
        ensure!(
            metadata.uid == unsafe { libc::geteuid() }
                && metadata.mode & !0o755 == 0
                && metadata.mode & 0o500 == 0o500,
            "unsupported installed executable owner or mode"
        );
        Ok(metadata)
    }

    pub(super) fn verify(self, file: &File) -> Result<()> {
        ensure!(
            Self::capture(file)? == self,
            "executable ownership or permissions changed"
        );
        Ok(())
    }

    fn apply(self, file: &File) -> Result<()> {
        if file.metadata()?.gid() != self.gid {
            std::os::unix::fs::fchown(file, None, Some(self.gid))
                .context("restore executable group")?;
        }
        file.set_permissions(std::fs::Permissions::from_mode(self.mode))?;
        self.verify(file)
    }
}

pub(super) fn stage(reader: impl Read, path: &Path, expected: &ArtifactIdentity) -> Result<String> {
    stage_file(reader, path, expected, None)
}

pub(super) fn stage_file(
    mut reader: impl Read,
    path: &Path,
    expected: &ArtifactIdentity,
    metadata: Option<ExecutableMetadata>,
) -> Result<String> {
    expected.validate()?;
    checkpoint("stage.open.before")?;
    // A previous interrupted copy can already have its final, read-only
    // mode. Replace the owned scratch inode and start private on every retry.
    remove(path)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    checkpoint("stage.open.after")?;
    let mut hashes = Hashes::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let remaining = (expected.size + 1).saturating_sub(hashes.size);
        ensure!(remaining > 0, "native artifact exceeds selected size");
        let limit = usize::try_from(remaining.min(buffer.len() as u64))?;
        let count = reader
            .read(&mut buffer[..limit])
            .context("read selected native artifact")?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count])?;
        hashes.update(&buffer[..count]);
        checkpoint("stage.write.after")?;
    }
    let digest = hashes.finish(expected)?;
    match metadata {
        Some(metadata) => metadata.apply(&file).context(MetadataRefusal)?,
        None => file.set_permissions(std::fs::Permissions::from_mode(0o755))?,
    }
    file.sync_all()?;
    checkpoint("stage.sync.after")?;
    sync_parent(path)?;
    Ok(digest)
}

pub(super) fn checkpoint(label: &str) -> Result<()> {
    #[cfg(test)]
    return faults::checkpoint(label);
    #[cfg(not(test))]
    {
        let _ = label;
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod faults {
    use anyhow::{bail, Result};
    use std::cell::RefCell;
    use std::time::{Duration, Instant};
    #[derive(Default)]
    struct State {
        fail_at: Option<usize>,
        exit_process: bool,
        fail_label: Option<&'static str>,
        trace: Vec<String>,
        advance_at: Option<usize>,
        elapsed: Duration,
    }
    thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }
    pub fn configure(fail_at: Option<usize>) {
        STATE.with(|state| {
            *state.borrow_mut() = State {
                fail_at,
                exit_process: false,
                ..State::default()
            }
        });
    }
    pub fn exit_at(point: usize) {
        STATE.with(|state| {
            *state.borrow_mut() = State {
                fail_at: Some(point),
                exit_process: true,
                ..State::default()
            }
        });
    }
    pub fn advance_clock_at(point: usize) {
        STATE.with(|state| {
            *state.borrow_mut() = State {
                advance_at: Some(point),
                ..State::default()
            };
        });
    }
    pub fn fail_on(label: &'static str) {
        STATE.with(|state| {
            *state.borrow_mut() = State {
                fail_label: Some(label),
                ..State::default()
            };
        });
    }
    #[cfg(target_os = "linux")]
    pub fn exit_on(label: &'static str) {
        fail_on(label);
        STATE.with(|state| state.borrow_mut().exit_process = true);
    }
    pub fn clock_now(now: Instant) -> Instant {
        STATE.with(|state| now + state.borrow().elapsed)
    }
    pub fn trace() -> Vec<String> {
        STATE.with(|state| state.borrow().trace.clone())
    }
    pub fn checkpoint(label: &str) -> Result<()> {
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.trace.push(label.to_owned());
            if state.advance_at == Some(state.trace.len()) {
                state.elapsed = Duration::from_secs(60);
            }
            if state.fail_at == Some(state.trace.len()) || state.fail_label == Some(label) {
                if state.exit_process {
                    std::process::exit(86);
                }
                bail!(
                    "injected process interruption at {}: {label}",
                    state.trace.len()
                );
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod proof_tests {
    use super::*;

    #[test]
    fn proof_storage_is_bounded_immutable_and_private() {
        faults::configure(None);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("proof");
        write_proof(&path, b"retained signed envelope").unwrap();
        assert_eq!(read_proof(&path).unwrap(), b"retained signed envelope");
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        write_proof(&path, b"retained signed envelope").unwrap();
        assert!(write_proof(&path, b"different signed envelope").is_err());
        assert_eq!(read_proof(&path).unwrap(), b"retained signed envelope");
        assert!(write_proof(&dir.path().join("too-large"), &vec![0; MAX_PROOF + 1]).is_err());
        assert!(!dir.path().join("too-large").exists());
        let large = dir.path().join("oversize-read");
        std::fs::write(&large, vec![0; MAX_PROOF + 1]).unwrap();
        std::fs::set_permissions(&large, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_proof(&large).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_proof(&path).is_err());
    }

    #[test]
    fn proof_storage_refuses_symlinks_and_hardlinks_without_target_changes() {
        use std::os::unix::fs::symlink;
        faults::configure(None);
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        write_proof(&original, b"preserved").unwrap();
        let link = dir.path().join("link");
        symlink(&original, &link).unwrap();
        assert!(write_proof(&link, b"overwrite").is_err());
        assert!(read_proof(&link).is_err());
        std::fs::remove_file(&link).unwrap();
        std::fs::hard_link(&original, &link).unwrap();
        assert!(write_proof(&link, b"overwrite").is_err());
        assert!(read_proof(&link).is_err());
        assert_eq!(std::fs::read(original).unwrap(), b"preserved");
    }
}

const MAX_PROOF: usize = crate::release::descriptor::MAX_SIGNED_RELEASE_PROOF_BYTES;

/// Read an immutable envelope without creating recovery directories during
/// preflight. The caller must still authenticate it against independent keys.
pub fn release_proof(
    home: &Path,
    reference: &ProofReference,
) -> Result<crate::release::descriptor::SignedReleaseProof> {
    let paths = Paths::layout(home)?;
    directory(&paths.store)?;
    paths.validate_proof_directory()?;
    reference.verify(&read_proof(&paths.proof(reference)?)?)
}

/// Native and FHS selections can refer to the same immutable proof. Neither
/// retaining nor finding an envelope changes either active selection.
pub fn retain_release_proof(
    home: &Path,
    generation: &AuthenticatedGeneration,
) -> Result<ProofReference> {
    Paths::open(home)?.retain_proof(generation)?;
    Ok(generation.record().proof.clone())
}

pub(super) fn read_proof(path: &Path) -> Result<Vec<u8>> {
    let file = open_read(path)?;
    ensure!(
        file.metadata()?.mode() & 0o177 == 0,
        "retained proof must be private and non-executable"
    );
    let mut bytes = Vec::new();
    file.take(MAX_PROOF as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_PROOF, "retained proof exceeds 8 MiB");
    Ok(bytes)
}

/// Persist one immutable authenticated envelope. A staged proof alone cannot
/// authorize mutation; the coordinator records its association in the journal.
/// Existing evidence is never overwritten merely because its filename matches.
pub(super) fn write_proof(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_PROOF,
        "retained proof must contain at most 8 MiB"
    );
    if exists(path)? {
        ensure!(
            read_proof(path)? == bytes,
            "existing retained proof has different bytes"
        );
        // A prior process may have died after rename but before parent sync.
        open_read(path)?.sync_all()?;
        checkpoint("proof.reuse.sync.after")?;
        sync_parent(path)?;
        return Ok(());
    }
    let temporary = path.with_file_name(format!(
        ".{}.pending",
        path.file_name()
            .context("proof filename")?
            .to_string_lossy()
    ));
    if exists(&temporary)? {
        let file = open_read(&temporary)?;
        ensure!(
            file.metadata()?.mode() & 0o177 == 0,
            "pending proof must be private and non-executable"
        );
    }
    checkpoint("proof.open.before")?;
    let mut file = open_write(&temporary)?;
    checkpoint("proof.open.after")?;
    file.write_all(bytes)?;
    checkpoint("proof.write.after")?;
    file.sync_all()?;
    checkpoint("proof.sync.after")?;
    rename(&temporary, path)?;
    ensure!(read_proof(path)? == bytes, "persisted proof changed");
    Ok(())
}

impl Paths {
    pub(super) fn retain_proof(&self, generation: &AuthenticatedGeneration) -> Result<()> {
        self.create_proof_directory()?;
        write_proof(
            &self.proof(&generation.record().proof)?,
            generation.proof_bytes(),
        )
    }

    pub(super) fn proof(&self, reference: &ProofReference) -> Result<PathBuf> {
        reference.validate()?;
        Ok(self.proofs.join(&reference.root))
    }

    /// Create storage for independently authenticated evidence. Directory
    /// creation alone grants no release authority.
    pub(super) fn create_proof_directory(&self) -> Result<()> {
        if !exists(&self.proofs)? {
            checkpoint("proof.directory.before")?;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&self.proofs)?;
            checkpoint("proof.directory.after")?;
        }
        self.validate_proof_directory()?;
        sync_parent(&self.proofs)
    }

    pub(super) fn validate_proof_directory(&self) -> Result<()> {
        directory(&self.proofs)?;
        ensure!(
            std::fs::symlink_metadata(&self.proofs)?.mode() & 0o077 == 0,
            "retained proof directory must be private"
        );
        Ok(())
    }
}

/// Preserve damaged metadata verbatim, without parsing it or changing its source.
/// Archive creation, file sync, and directory sync precede repair journal writes.
pub(super) fn archive(source: &Path, target: &Path) -> Result<ArtifactIdentity> {
    use sha2::Digest;
    let mut input = open_read(source)?;
    ensure!(
        input.metadata()?.len() <= MAX_EXECUTABLE,
        "damaged evidence exceeds archive bound; preserve and inspect manually"
    );
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(target)?;
    let mut hash = sha2::Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        ensure!(
            size <= MAX_EXECUTABLE,
            "damaged evidence exceeds archive bound"
        );
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    output.sync_all()?;
    sync_parent(target)?;
    Ok(ArtifactIdentity {
        algorithm: DigestAlgorithm::Sha256,
        digest: hex::encode(hash.finalize()),
        size,
    })
}

pub(super) fn verify_archive(path: &Path, identity: &ArtifactIdentity) -> Result<()> {
    use sha2::Digest;
    let mut file = open_read(path)?;
    ensure!(
        file.metadata()?.len() == identity.size,
        "repair evidence archive size changed"
    );
    let mut hash = sha2::Sha256::new();
    let mut count = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        count += size as u64;
        ensure!(count <= identity.size, "repair evidence archive grew");
        hash.update(&buffer[..size]);
    }
    ensure!(
        count == identity.size && hex::encode(hash.finalize()) == identity.digest,
        "repair evidence archive changed"
    );
    Ok(())
}

#[cfg(test)]
mod integrity_tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn artifact_copy_checks_known_sha256_vector_size_and_corruption_at_buffer_boundaries() {
        use sha2::Digest;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let copy = dir.path().join("copy");
        let known = ArtifactIdentity {
            algorithm: DigestAlgorithm::Sha256,
            digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            size: 3,
        };
        stage(&b"abc"[..], &copy, &known).unwrap();
        for size in [55, 56, 63, 64, 65, 65535, 65536, 65537, 131073] {
            let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            std::fs::write(&source, &bytes).unwrap();
            for algorithm in [DigestAlgorithm::Sha256, DigestAlgorithm::Blake3] {
                let digest = match algorithm {
                    DigestAlgorithm::Sha256 => hex::encode(sha2::Sha256::digest(&bytes)),
                    DigestAlgorithm::Blake3 => blake3::hash(&bytes).to_hex().to_string(),
                };
                let identity = ArtifactIdentity {
                    algorithm,
                    digest,
                    size: size as u64,
                };
                stage(open_read(&source).unwrap(), &copy, &identity).unwrap();
                let mut changed = bytes.clone();
                changed[size - 1] ^= 1;
                std::fs::write(&copy, &changed).unwrap();
                assert!(verify(&copy, &identity).is_err());
                let mut wrong = identity.clone();
                wrong.size += 1;
                assert!(stage(open_read(&source).unwrap(), &copy, &wrong).is_err());
            }
        }
    }
    #[test]
    fn artifact_open_refuses_symlinks_hardlinks_and_other_user_writes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::write(&source, b"fixture").unwrap();
        let link = dir.path().join("link");
        symlink(&source, &link).unwrap();
        assert!(open_read(&link).is_err());
        std::fs::remove_file(&link).unwrap();
        std::fs::hard_link(&source, &link).unwrap();
        assert!(open_read(&source).is_err());
        std::fs::remove_file(&link).unwrap();
        for mode in [0o620, 0o602] {
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(open_read(&source).is_err());
        }
    }
}
