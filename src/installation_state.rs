//! Shared installation exclusion and existing version-1 ownership receipts.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Installer-owned Glia forwarder, placed beside the installed Host.
pub const GLIA_SHIM: &str = "bin/glia";
const GLIA_SHIM_LIMIT: u64 = 64 * 1024;
const GLIA_DIAGNOSTIC_PATH_LIMIT: usize = 512;

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn shell_text(value: &str) -> String {
    let mut result = String::new();
    let limit = GLIA_DIAGNOSTIC_PATH_LIMIT.saturating_sub(3);
    for character in value.chars() {
        let rendered = match character {
            '\n' => "\\n".to_owned(),
            '\r' => "\\r".to_owned(),
            '\t' => "\\t".to_owned(),
            character if character.is_control() => format!("\\u{{{:x}}}", character as u32),
            character => character.to_string(),
        };
        if result.len() + rendered.len() > limit {
            result.push_str("...");
            break;
        }
        result.push_str(&rendered);
    }
    result
}

/// Generate the regular executable forwarder from the installed Host path.
/// The path is embedded as an absolute literal; no PATH lookup is consulted.
pub fn glia_shim_bytes(home: &Path) -> Result<Vec<u8>> {
    let root = home.join(".ww");
    ensure!(
        home.is_absolute() && root.is_absolute(),
        "installation HOME must be absolute"
    );
    let ww = root
        .join("bin/ww")
        .to_str()
        .context("installed Host path is not UTF-8")?
        .to_owned();
    let message = format!(
        "glia: installed ww is missing or not executable: {}",
        shell_text(&ww)
    );
    Ok(format!(
        "#!/bin/sh\n\
# Installer-owned forwarder to the installed Wetware CLI.\n\
ww={}\n\
if [ ! -f \"$ww\" ] || [ ! -x \"$ww\" ]; then\n\
    printf '%s\\n' {} >&2\n\
    exit 127\n\
fi\n\
exec \"$ww\" glia \"$@\"\n",
        shell_quote(&ww),
        shell_quote(&message)
    )
    .into_bytes())
}

fn read_glia_shim(path: &Path) -> Result<Option<Vec<u8>>> {
    if !crate::upgrade::storage::exists(path)? {
        return Ok(None);
    }
    let file = crate::upgrade::storage::open_read(path)?;
    ensure!(
        file.metadata()?.len() <= GLIA_SHIM_LIMIT,
        "oversized installation file {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(GLIA_SHIM_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= GLIA_SHIM_LIMIT,
        "oversized installation file"
    );
    Ok(Some(bytes))
}

fn shim_incompatible(path: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "unrecognized or altered installation file {}; preserve it and restore the recorded artifact before retrying",
        path.display()
    )
}

pub fn shim_requires_write(path: &Path, expected: &[u8]) -> Result<bool> {
    match read_glia_shim(path)? {
        None => Ok(true),
        Some(bytes) => {
            ensure!(bytes == expected, "{}", shim_incompatible(path));
            Ok(std::fs::symlink_metadata(path)?.permissions().mode() & 0o7777 != 0o755)
        }
    }
}

pub fn shim_present(path: &Path, expected: &[u8]) -> Result<bool> {
    match read_glia_shim(path)? {
        None => Ok(false),
        Some(bytes) => {
            ensure!(bytes == expected, "{}", shim_incompatible(path));
            Ok(true)
        }
    }
}

pub fn write_glia_shim(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("installation file parent")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    crate::upgrade::storage::directory(parent)?;
    if crate::upgrade::storage::exists(path)? {
        crate::upgrade::storage::open_read(path)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o755))?;
    file.as_file().sync_all()?;
    std::fs::rename(file.path(), path).with_context(|| format!("replace {}", path.display()))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// Validate parent safety, then repair a missing or non-executable shim when
/// `write` is true. Unrelated, symlinked, hardlinked or altered content fails
/// closed before any mutation.
pub fn ensure_glia_shim(home: &Path, write: bool) -> Result<bool> {
    ensure!(home.is_absolute(), "installation HOME must be absolute");
    let path = home.join(".ww").join(GLIA_SHIM);
    let mut parent = path.parent();
    while let Some(component) = parent {
        if crate::upgrade::storage::exists(component)? {
            crate::upgrade::storage::directory(component)?;
        }
        if component == home {
            break;
        }
        parent = component.parent();
    }
    let expected = glia_shim_bytes(home)?;
    let changed = shim_requires_write(&path, &expected)?;
    if changed && write {
        write_glia_shim(&path, &expected)?;
    }
    Ok(changed)
}

/// Exclusive installation mutation guard.
pub struct MutationLock {
    // The open descriptor holds flock until Drop, including on error returns.
    _file: File,
    home: PathBuf,
}

/// Short-lived exclusion between managed FHS capture and FHS modification.
///
/// Readers take only the shared guard and release it after source capture.
/// Writers must first acquire `MutationLock`, then call `exclusive_fhs`.
/// A native upgrade holds `MutationLock` but does not modify the FHS, so its
/// replacement Host can capture the FHS without inheriting updater authority.
pub struct FhsGuard<'a> {
    _file: File,
    // An exclusive guard cannot outlive the mutation owner that acquired it.
    _mutation: Option<&'a MutationLock>,
}

impl FhsGuard<'static> {
    pub fn shared(home: &Path) -> Result<Self> {
        Ok(Self {
            _file: fhs_lock(home, libc::LOCK_SH)?,
            _mutation: None,
        })
    }
}

fn fhs_lock(home: &Path, operation: libc::c_int) -> Result<File> {
    ensure!(home.is_absolute(), "installation HOME must be absolute");
    ensure!(
        std::fs::symlink_metadata(home)?.is_dir(),
        "installation HOME must be a directory without symlink traversal"
    );
    // Keep the inode outside the removable installation, just like MutationLock.
    // This file contains no persistent lease or transaction state.
    let path = home.join(".ww-fhs.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
        .with_context(|| format!("open FHS capture lock {}", path.display()))?;
    let metadata = file.metadata()?;
    // SAFETY: geteuid takes no pointers.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == uid
            && metadata.mode() & 0o022 == 0,
        "FHS capture lock must be a private regular file owned by this user"
    );
    // SAFETY: file owns the descriptor and flock retains no pointer.
    if unsafe { libc::flock(file.as_raw_fd(), operation | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("FHS capture or modification is in progress; retry after it completes");
    }
    Ok(file)
}

impl MutationLock {
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Writer order is always MutationLock → exclusive FHS guard.
    pub fn exclusive_fhs(&self) -> Result<FhsGuard<'_>> {
        Ok(FhsGuard {
            _file: fhs_lock(&self.home, libc::LOCK_EX)?,
            _mutation: Some(self),
        })
    }

    /// Retain exclusion while an existing lifecycle command executes.
    pub fn inherit_to(&self, command: &mut std::process::Command) -> Result<()> {
        use std::os::unix::process::CommandExt;
        let file = self
            ._file
            .try_clone()
            .context("retain installation lock for lifecycle command")?;
        // SAFETY: the closure only calls async-signal-safe fcntl after fork.
        // Capturing File keeps the descriptor alive through spawn. Clearing
        // CLOEXEC in the child leaves the parent's descriptor policy intact.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }

    pub fn acquire(home: &Path) -> Result<Self> {
        ensure!(home.is_absolute(), "installation HOME must be absolute");
        ensure!(
            std::fs::symlink_metadata(home)?.is_dir(),
            "installation HOME must be a directory without symlink traversal"
        );
        // Keep the inode outside the software tree: legacy software removal
        // must not unlink a held lock and let a second mutator acquire another.
        let path = home.join(".ww-installation.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open installation lock {}", path.display()))?;
        let metadata = file.metadata()?;
        // SAFETY: geteuid has no pointer arguments or ownership requirements.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            metadata.is_file()
                && metadata.nlink() == 1
                && metadata.uid() == uid
                && metadata.mode() & 0o022 == 0,
            "installation lock must be a private regular file owned by this user"
        );
        // SAFETY: file owns a valid descriptor; flock does not retain a pointer.
        let status = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if status != 0 {
            return Err(std::io::Error::last_os_error())
                .context("installation mutation already in progress; retry after it completes");
        }
        Ok(Self {
            _file: file,
            home: home.to_owned(),
        })
    }

    pub fn reject_pending(&self) -> Result<()> {
        let root = self.home.join(".ww");
        match std::fs::symlink_metadata(&root) {
            Ok(metadata) => ensure!(
                metadata.is_dir(),
                "installation directory is not a directory"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("inspect installation directory"),
        }
        match std::fs::symlink_metadata(root.join("host-upgrade.json")) {
            Ok(_) => anyhow::bail!(
                "pending Host upgrade; recover the recorded transaction before modifying the installation"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error).context("inspect pending Host upgrade"),
        }
        self.reject_pending_image()?;
        Ok(())
    }

    pub fn reject_pending_image(&self) -> Result<()> {
        match std::fs::symlink_metadata(self.home.join(".ww/image-update.json")) {
            Ok(_) => anyhow::bail!(
                "pending FHS update; run ww image upgrade to recover the recorded baseline"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("inspect pending FHS update"),
        }
    }
}

/// Existing five-artifact ownership receipt. Digests are explicitly BLAKE3;
/// they establish local ownership, never release authentication.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub version: u8,
    pub hashes: [String; 5],
    // Scoped receipts can own arbitrary validated FHS paths.
    #[serde(skip)]
    pub additional: BTreeMap<String, String>,
    pub previous: Option<[String; 5]>,
    pub complete: bool,
}

/// Version 2 separates owned software from preserved legacy provenance.
/// The in-memory slots remain compatible with `UpgradeCoordinator`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedReceipt {
    version: u8,
    executable: String,
    fhs: FhsDigests,
    legacy: LegacyDigests,
    previous: Option<[String; 5]>,
    complete: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FhsDigests {
    kernel: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    welcome: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyDigests {
    namespace: String,
    service: String,
}

impl Receipt {
    /// Additional names come from a validated inventory. Slots 3 and 4 retain legacy metadata.
    pub fn fhs_hashes(&self) -> impl DoubleEndedIterator<Item = (&str, &String)> {
        use crate::release::descriptor::{KERNEL_PATH, STATUS_PATH};
        [
            (KERNEL_PATH, &self.hashes[1]),
            (STATUS_PATH, &self.hashes[2]),
        ]
        .into_iter()
        .chain(
            self.additional
                .iter()
                .map(|(name, hash)| (name.as_str(), hash)),
        )
    }

    /// Read known complete or incomplete receipts for the existing installer.
    pub fn read(ww_dir: &Path) -> Result<Option<Self>> {
        let path = ww_dir.join("installation.json");
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("read installation ownership metadata"),
        };
        ensure!(
            file.metadata()?.is_file(),
            "installation ownership metadata is not a regular file"
        );
        let mut bytes = Vec::new();
        (&mut file).take(65537).read_to_end(&mut bytes)?;
        Self::decode(&bytes).map(Some)
    }

    /// Parse the exact receipt bytes retained by a transaction, without rereading.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= 65536,
            "installation ownership metadata exceeds 64 KiB"
        );
        let value: serde_json::Value =
            serde_json::from_slice(bytes).context("invalid installation ownership metadata")?;
        if value["version"] == 2 {
            let state: ScopedReceipt = serde_json::from_slice(bytes)
                .context("invalid scoped installation ownership metadata")?;
            let mut additional = BTreeMap::new();
            if let Some(hash) = state.fhs.welcome {
                additional.insert(crate::release::descriptor::WELCOME_PATH.to_owned(), hash);
            }
            for (name, hash) in state.fhs.files {
                ensure!(
                    additional.insert(name, hash).is_none(),
                    "duplicate FHS receipt path"
                );
            }
            let receipt = Self {
                version: 2,
                hashes: [
                    state.executable,
                    state.fhs.kernel,
                    state.fhs.status,
                    state.legacy.namespace,
                    state.legacy.service,
                ],
                additional,
                previous: state.previous,
                complete: state.complete,
            };
            let mut paths = receipt
                .fhs_hashes()
                .map(|(path, _)| {
                    path.strip_prefix("fhs/")
                        .context("invalid FHS receipt path")
                })
                .collect::<Result<Vec<_>>>()?;
            paths.sort_unstable();
            crate::packaging::validate_paths(&paths)?;
            return Ok(receipt);
        }
        let state: Self = serde_json::from_value(value)
            .context("invalid installation ownership metadata; preserve the original receipt")?;
        ensure!(
            state.version == 1,
            "unsupported installation ownership metadata; use the current installer"
        );
        Ok(state)
    }

    /// Upgrades cannot relabel an interrupted multi-artifact installation.
    pub fn load(ww_dir: &Path) -> Result<Self> {
        let state = Self::read(ww_dir)?.context("installation ownership receipt is missing")?;
        ensure!(
            state.complete,
            "installation is incomplete; recover the original installation before upgrading"
        );
        Ok(state)
    }

    pub fn executable_digest(&self) -> &str {
        &self.hashes[0]
    }

    /// Preserve every field except the native executable ownership slot.
    pub fn with_executable_digest(&self, digest: String) -> Self {
        let mut next = self.clone();
        next.hashes[0] = digest;
        next
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.version == 2 {
            return Ok(serde_json::to_vec_pretty(&ScopedReceipt {
                version: 2,
                executable: self.hashes[0].clone(),
                fhs: FhsDigests {
                    kernel: self.hashes[1].clone(),
                    status: self.hashes[2].clone(),
                    welcome: self
                        .additional
                        .get(crate::release::descriptor::WELCOME_PATH)
                        .cloned(),
                    files: self
                        .additional
                        .iter()
                        .filter(|(p, _)| p.as_str() != crate::release::descriptor::WELCOME_PATH)
                        .map(|(p, h)| (p.clone(), h.clone()))
                        .collect(),
                },
                legacy: LegacyDigests {
                    namespace: self.hashes[3].clone(),
                    service: self.hashes[4].clone(),
                },
                previous: self.previous.clone(),
                complete: self.complete,
            })?);
        }
        Ok(serde_json::to_vec_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fhs_readers_allow_native_owner_but_exclude_fhs_writes() {
        let home = tempfile::tempdir().unwrap();
        let first = FhsGuard::shared(home.path()).unwrap();
        let second = FhsGuard::shared(home.path()).unwrap();
        let mutation = MutationLock::acquire(home.path()).unwrap();
        assert!(mutation.exclusive_fhs().is_err());
        drop(first);
        assert!(mutation.exclusive_fhs().is_err());
        drop(second);
        let writer = mutation.exclusive_fhs().unwrap();
        assert!(FhsGuard::shared(home.path()).is_err());
        // The inode stays outside the removable FHS and contains no lease state.
        std::fs::create_dir(home.path().join(".ww")).unwrap();
        std::fs::remove_dir(home.path().join(".ww")).unwrap();
        assert!(FhsGuard::shared(home.path()).is_err());
        assert_eq!(
            std::fs::metadata(home.path().join(".ww-fhs.lock"))
                .unwrap()
                .len(),
            0
        );
        drop(writer);
        assert!(FhsGuard::shared(home.path()).is_ok());
    }

    #[test]
    fn fhs_lock_refuses_symlink_without_touching_target() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("identity");
        std::fs::write(&target, b"private sentinel").unwrap();
        std::os::unix::fs::symlink(&target, home.path().join(".ww-fhs.lock")).unwrap();
        assert!(FhsGuard::shared(home.path()).is_err());
        let mutation = MutationLock::acquire(home.path()).unwrap();
        assert!(mutation.exclusive_fhs().is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"private sentinel");
    }

    fn reacquire_after_drop(home: &Path) -> Result<MutationLock> {
        // Another parallel test can fork between close and reacquire. CLOEXEC
        // releases unrelated inherited descriptors at exec, not at fork.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match MutationLock::acquire(home) {
                Ok(lock) => return Ok(lock),
                Err(error) if std::time::Instant::now() >= deadline => return Err(error),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
    }

    #[test]
    fn manager_child_retains_lock_when_parent_guard_drops() {
        let home = tempfile::tempdir().unwrap();
        let lock = MutationLock::acquire(home.path()).unwrap();
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", "read ignored"])
            .stdin(std::process::Stdio::piped());
        lock.inherit_to(&mut command).unwrap();
        let mut child = command.spawn().unwrap();
        drop(command);
        drop(lock);
        let contended = MutationLock::acquire(home.path()).is_err();
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(
            contended,
            "active manager child lost installation exclusion"
        );
        assert!(reacquire_after_drop(home.path()).is_ok());
    }

    #[test]
    fn exclusive_lock_survives_software_directory_removal() {
        let home = tempfile::tempdir().unwrap();
        let first = MutationLock::acquire(home.path()).unwrap();
        std::fs::create_dir(home.path().join(".ww")).unwrap();
        std::fs::remove_dir(home.path().join(".ww")).unwrap();
        assert!(MutationLock::acquire(home.path()).is_err());
        drop(first);
        assert!(reacquire_after_drop(home.path()).is_ok());
    }

    #[test]
    fn pending_upgrade_excludes_legacy_mutators() {
        let home = tempfile::tempdir().unwrap();
        let lock = MutationLock::acquire(home.path()).unwrap();
        lock.reject_pending().unwrap();
        std::fs::create_dir(home.path().join(".ww")).unwrap();
        std::fs::write(home.path().join(".ww/host-upgrade.json"), b"interrupted").unwrap();
        assert!(lock.reject_pending().is_err());
    }

    #[test]
    fn lock_symlink_does_not_touch_target() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("identity");
        std::fs::write(&target, b"private key sentinel").unwrap();
        std::os::unix::fs::symlink(&target, home.path().join(".ww-installation.lock")).unwrap();
        assert!(MutationLock::acquire(home.path()).is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"private key sentinel");
    }

    #[test]
    fn receipt_preserves_other_ownership_and_requires_complete_known_format() {
        let home = tempfile::tempdir().unwrap();
        let receipt = Receipt {
            additional: Default::default(),
            version: 1,
            hashes: std::array::from_fn(|n| format!("artifact-{n}")),
            previous: Some(std::array::from_fn(|n| format!("previous-{n}"))),
            complete: true,
        };
        let path = home.path().join("installation.json");
        let original = receipt.encode().unwrap();
        std::fs::write(&path, &original).unwrap();
        let updated = Receipt::load(home.path())
            .unwrap()
            .with_executable_digest("new-native".into());
        assert_eq!(updated.executable_digest(), "new-native");
        assert_eq!(updated.hashes[1..], receipt.hashes[1..]);
        assert_eq!(updated.previous, receipt.previous);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let mut pending = receipt.clone();
        pending.complete = false;
        std::fs::write(&path, pending.encode().unwrap()).unwrap();
        assert!(Receipt::load(home.path()).is_err());
        assert!(!Receipt::read(home.path()).unwrap().unwrap().complete);
        pending.version = 3;
        std::fs::write(&path, pending.encode().unwrap()).unwrap();
        assert!(Receipt::read(home.path()).is_err());
    }

    #[test]
    fn receipt_refuses_symlink_fifo_oversize_and_unknown_fields() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("installation.json");
        std::os::unix::fs::symlink("absent", &path).unwrap();
        assert!(Receipt::read(home.path()).is_err());
        std::fs::remove_file(&path).unwrap();
        let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: cpath is a valid terminated path; mode contains permission bits.
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        assert!(Receipt::read(home.path()).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, vec![b' '; 65537]).unwrap();
        assert!(Receipt::read(home.path())
            .unwrap_err()
            .to_string()
            .contains("64 KiB"));
        let receipt = Receipt {
            additional: Default::default(),
            version: 1,
            hashes: std::array::from_fn(|_| "hash".into()),
            previous: None,
            complete: true,
        };
        let mut json = serde_json::to_value(receipt).unwrap();
        json["future"] = true.into();
        std::fs::write(path, serde_json::to_vec(&json).unwrap()).unwrap();
        assert!(Receipt::read(home.path()).is_err());
    }
}
