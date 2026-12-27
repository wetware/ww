//! Scoped installation ownership. Private state never enters the FHS.
use anyhow::{ensure, Context, Result};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use ww::installation_state::{
    ensure_glia_shim, glia_shim_bytes, shim_present, shim_requires_write, write_glia_shim,
    FhsGuard, MutationLock, Receipt, GLIA_SHIM,
};
use ww::release::descriptor::{AUTH_PATH, KERNEL_PATH, STATUS_PATH, WELCOME_PATH as WELCOME};
use ww::upgrade::storage as durable;

use super::upgrade_cmd::{self, ReleaseArgs, Scope};

mod proof;
pub(super) mod startup;
use proof::Baseline;

const EXECUTABLE: &str = "bin/ww";
#[cfg(test)]
const SOFTWARE: [&str; 5] = ["bin/ww", KERNEL_PATH, STATUS_PATH, WELCOME, AUTH_PATH];

fn software_hashes(state: &Receipt) -> impl DoubleEndedIterator<Item = (&str, &String)> {
    std::iter::once((EXECUTABLE, &state.hashes[0])).chain(state.fhs_hashes())
}

// Include removals as well as additions. Only receipt-owned names can be written.
fn transaction_paths<'a>(before: &'a Receipt, after: &'a Receipt) -> BTreeSet<&'a str> {
    before
        .fhs_hashes()
        .chain(after.fhs_hashes())
        .map(|(name, _)| name)
        .collect()
}

#[derive(Args)]
pub(super) struct InstallArgs {
    #[command(flatten)]
    release: ReleaseArgs,
    /// Authenticated bootstrap handoff; ordinary users select --release instead.
    #[arg(long, hide = true, conflicts_with = "release", requires_all = ["manifest", "signature"])]
    payload: Option<PathBuf>,
    #[arg(long, hide = true, requires = "payload")]
    manifest: Option<PathBuf>,
    #[arg(long, hide = true, requires = "payload")]
    signature: Option<PathBuf>,
    /// An untrusted locator. Future upgrades independently authenticate it.
    #[arg(long, hide = true, requires = "payload", conflicts_with = "release")]
    bootstrap_release: Option<String>,
    /// Independently pinned channel passed by the fresh-install entry point.
    #[arg(long,hide=true,conflicts_with_all=["release","payload","bootstrap_release"])]
    bootstrap_channel: Option<String>,
    /// Validate selected software and destinations without installing.
    #[arg(long)]
    check: bool,
    /// Print one versioned result object.
    #[arg(long)]
    pub(super) json: bool,
}

// Both CLI spellings retain the version 1 JSON operation name.
pub(super) const IMAGE_UPGRADE_OPERATION: &str = "image update";

#[derive(Args)]
pub(super) struct ImageUpgradeArgs {
    #[command(flatten)]
    release: ReleaseArgs,
    /// Independently configured ww-release IPNS identity used without --release.
    #[arg(long, env = "WW_RELEASE_IPNS", value_name = "NAME")]
    release_ipns: Option<String>,
    /// Show proposed FHS changes without installing files.
    #[arg(long)]
    check: bool,
    /// Print one versioned result object.
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Serialize)]
struct Report {
    version: u8,
    operation: &'static str,
    changed_paths: Vec<PathBuf>,
    target: PathBuf,
    release: Option<String>,
    fhs: Option<FhsDigests>,
    previous_fhs: Option<FhsDigests>,
    activation: bool,
    check: bool,
    recovery: Option<&'static str>,
    warnings: Vec<String>,
    service: Option<super::daemon_cmd::RemovalReport>,
}

#[derive(Debug, PartialEq, Serialize)]
struct FhsDigests {
    kernel_blake3: String,
    status_blake3: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    welcome_blake3: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    files_blake3: BTreeMap<String, String>,
}

impl From<&Receipt> for FhsDigests {
    fn from(receipt: &Receipt) -> Self {
        Self {
            kernel_blake3: receipt.hashes[1].clone(),
            status_blake3: receipt.hashes[2].clone(),
            welcome_blake3: receipt.additional.get(WELCOME).cloned(),
            files_blake3: receipt.additional.clone(),
        }
    }
}

struct ImageRecovery {
    changed_paths: Vec<PathBuf>,
    release: Option<String>,
    fhs: FhsDigests,
    previous_fhs: FhsDigests,
    action: &'static str,
}

impl Report {
    fn print(self, json: bool) -> Result<()> {
        if json {
            println!("{}", serde_json::to_string(&self)?);
        } else {
            eprintln!(
                "{}{}: {}",
                self.operation,
                if self.check { " preflight" } else { "" },
                self.target.display()
            );
            for path in &self.changed_paths {
                eprintln!("  {}", path.display());
            }
            if let Some(release) = &self.release {
                eprintln!("Release: {release}");
            }
            if let Some(fhs) = &self.previous_fhs {
                eprintln!("Previous kernel BLAKE3: {}", fhs.kernel_blake3);
                eprintln!("Previous status BLAKE3: {}", fhs.status_blake3);
            }
            if let Some(fhs) = &self.fhs {
                eprintln!("Kernel BLAKE3: {}", fhs.kernel_blake3);
                eprintln!("Status BLAKE3: {}", fhs.status_blake3);
                if let Some(hash) = &fhs.welcome_blake3 {
                    eprintln!("Welcome BLAKE3: {hash}");
                }
            }
            if let Some(recovery) = self.recovery {
                eprintln!("Recovery: {recovery}");
            }
            for warning in &self.warnings {
                eprintln!("{warning}");
            }
        }
        Ok(())
    }
}

fn incompatible(path: &Path) -> anyhow::Error {
    anyhow::anyhow!("unrecognized or altered installation file {}; preserve it and restore the recorded artifact before retrying", path.display())
}

fn parents(home: &Path, path: &Path) -> Result<()> {
    ensure!(path.starts_with(home), "installation path escapes HOME");
    let mut parent = path.parent();
    while let Some(p) = parent {
        if durable::exists(p)? {
            durable::directory(p)?;
        }
        if p == home {
            break;
        }
        parent = p.parent();
    }
    Ok(())
}

fn read_regular(path: &Path) -> Result<Option<Vec<u8>>> {
    use std::io::Read;
    if !durable::exists(path)? {
        return Ok(None);
    }
    let file = durable::open_read(path)?;
    ensure!(
        file.metadata()?.len() <= 1024 * 1024 * 1024,
        "oversized installation file {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(1024 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024 * 1024,
        "oversized installation file"
    );
    Ok(Some(bytes))
}

pub(super) fn persist_identity(path: &Path, key: &ed25519_dalek::SigningKey) -> Result<()> {
    create_private_file(path, ww::keys::encode(key).as_bytes())
}

fn create_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let path = absolute.as_path();
    let parent = path.parent().context("identity parent")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).with_context(|| {
        format!(
            "create identity {}; existing identity was preserved",
            path.display()
        )
    })?;
    std::fs::File::open(parent)?
        .sync_all()
        .context("sync identity parent")
}

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn recognized(state: &Receipt, index: usize, bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && (state.hashes[index] == digest(bytes)
            || state
                .previous
                .as_ref()
                .is_some_and(|old| old[index] == digest(bytes)))
}

fn atomic_write(path: &Path, bytes: &[u8], executable: bool) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let parent = path.parent().context("installation file parent")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    durable::directory(parent)?;
    if durable::exists(path)? {
        durable::open_read(path)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o600
        }))?;
    file.as_file().sync_all()?;
    durable::rename(file.path(), path)?;
    Ok(())
}

fn migrate(root: &Path, state: &Receipt) -> Result<Receipt> {
    let mut next = state.clone();
    if next.version == 1 {
        ensure!(next.complete, "incomplete version-1 installation; recover the exact recorded package before migration");
        let backup = root.join("installation-v1.json");
        if !durable::exists(&backup)? {
            durable::write_record(&backup, &state.encode()?)?;
        }
        next.version = 2;
    }
    Ok(next)
}

pub(super) fn installed_fhs(root: &Path) -> Result<()> {
    check_fhs(root, None).map(drop)
}

fn check_fhs(root: &Path, signed: Option<&ww::release::descriptor::Selection>) -> Result<Receipt> {
    let home = root.parent().context("installation HOME")?;
    parents(home, &root.join("installation.json"))?;
    ensure!(
        !durable::exists(&root.join("image-update.json"))?,
        "pending FHS update; run ww image upgrade to recover"
    );
    let state = Receipt::load(root)?;
    if let Some(selection) = signed {
        ensure!(
            state.fhs_hashes().count() == selection.deployment().files.len(),
            "installed FHS differs from signed inventory"
        );
    }
    for (name, hash) in state.fhs_hashes() {
        let path = root.join(name);
        parents(home, &path)?;
        let bytes = read_regular(&path)?.with_context(|| {
            format!(
                "missing {}; rerun ww install with the recorded package",
                path.display()
            )
        })?;
        ensure!(*hash == digest(&bytes), "{}", incompatible(&path));
        if let Some(selection) = signed {
            selection
                .deployment()
                .artifacts()
                .find(|file| file.path == name)
                .context("missing installed file in signed FHS inventory")?
                .verify(&bytes)?;
        }
    }
    Ok(state)
}

struct StartupGuard {
    lock: FhsGuard<'static>,
    receipt: Option<Receipt>,
}

/// Check every local mount, including explicit overlays and ancestor directories.
fn startup_guard_at(
    home: &Path,
    mounts: &[ww::cell::mount::Mount],
) -> Result<Option<StartupGuard>> {
    use ww::cell::mount::{classify_source, MountSource};
    let root = home.join(".ww");
    let managed = match root.join("fhs").canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("resolve managed FHS"),
    };
    let mut overlaps = false;
    for mount in mounts {
        if matches!(classify_source(&mount.source)?, MountSource::Local) {
            let source = Path::new(&mount.source)
                .canonicalize()
                .context("resolve local capture source")?;
            overlaps |= source.starts_with(&managed) || managed.starts_with(&source);
        }
    }
    if !overlaps {
        return Ok(None);
    }
    let guard = FhsGuard::shared(home)?;
    ensure!(
        managed == root.join("fhs").canonicalize()?,
        "managed FHS changed before capture; retry startup"
    );
    let receipt = if durable::exists(&root.join("installation.json"))?
        || durable::exists(&root.join("image-update.json"))?
    {
        Some(check_fhs(&root, None)?)
    } else {
        None
    };
    Ok(Some(StartupGuard {
        lock: guard,
        receipt,
    }))
}

fn relative_files(files: BTreeMap<String, Vec<u8>>) -> Result<BTreeMap<String, Vec<u8>>> {
    files
        .into_iter()
        .map(|(path, bytes)| {
            Ok((
                path.strip_prefix("fhs/")
                    .context("invalid FHS path")?
                    .to_owned(),
                bytes,
            ))
        })
        .collect()
}

// The native coordinator retains the two original runtime slots.
fn record_image(receipt: &mut Receipt, files: &BTreeMap<String, Vec<u8>>) {
    receipt.additional.clear();
    for (name, bytes) in files {
        match name.as_str() {
            ww::packaging::KERNEL_PATH => receipt.hashes[1] = digest(bytes),
            ww::packaging::STATUS_PATH => receipt.hashes[2] = digest(bytes),
            _ => {
                receipt
                    .additional
                    .insert(format!("fhs/{name}"), digest(bytes));
            }
        }
    }
}

const OBSOLETE_COMMAND_ENV: [&str; 5] = [
    "WW_EXECUTOR_FD",
    "WW_COMMAND_RECIPIENT",
    "WW_COMMAND_IMAGE",
    "WW_COMMAND_HOST",
    "WW_COMMAND_IDENTITY",
];

fn reject_obsolete_command_environment() -> Result<()> {
    for name in OBSOLETE_COMMAND_ENV {
        if std::env::var_os(name).is_some() {
            anyhow::bail!(
                "{name} is obsolete and was removed; unset it. Command admission uses /boot/auth.wasm and the authenticated user Terminal."
            );
        }
    }
    Ok(())
}

fn reject_obsolete_command_files(files: &[(&str, &str)]) -> Result<()> {
    let Some(home) = dirs::home_dir() else {
        return Ok(());
    };
    let root = home.join(".ww");
    for (file, detail) in files {
        let path = root.join(file);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => anyhow::bail!(
                "obsolete legacy command configuration {}; {detail}. Existing identities, keys, policies and application data are preserved.",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect obsolete command configuration {}", path.display())
                })
            }
        }
    }
    Ok(())
}

/// Reject legacy client command configuration without falling back to ordinary
/// user authority or deleting preserved private state.
pub(super) fn reject_obsolete_command_configuration() -> Result<()> {
    reject_obsolete_command_environment()?;
    reject_obsolete_command_files(&[
        (
            "welcome-grant.json",
            "installer-generated welcome grants were removed; remove this obsolete file and use /boot/auth.wasm",
        ),
        (
            "command-host",
            "explicit command Host settings were removed; remove this obsolete file",
        ),
        (
            "command-identity",
            "legacy caller settings were removed; remove this obsolete file",
        ),
        (
            "command-recipient",
            "the legacy caller key is not used for command admission; move or remove this obsolete file",
        ),
    ])
}

/// Reject obsolete Host command provisioning and legacy welcome grants.
pub(super) fn reject_obsolete_host_configuration() -> Result<()> {
    reject_obsolete_command_environment()?;
    reject_obsolete_command_files(&[(
        "welcome-grant.json",
        "installer-generated welcome grants were removed; remove this obsolete file and use /boot/auth.wasm",
    )])
}

pub(super) async fn install(mut args: InstallArgs) -> Result<()> {
    let home = dirs::home_dir().context("cannot determine HOME")?;
    let lock = MutationLock::acquire(&home)?;
    lock.reject_pending()?;
    let root = home.join(".ww");
    let mut selected = if let Some(channel) = args.bootstrap_channel.as_deref() {
        ensure!(
            !durable::exists(&root.join("release-consumer"))?,
            "existing release consumer requires native upgrade"
        );
        Some(upgrade_cmd::bootstrap(&mut args.release, channel).await?)
    } else if args.release.release.is_some() {
        Some(upgrade_cmd::select_release(&args.release, Scope::Both).await?)
    } else if let Some(root) = &args.bootstrap_release {
        let mut release = args.release.clone();
        release.release = Some(root.clone());
        Some(upgrade_cmd::select_release(&release, Scope::Metadata).await?)
    } else {
        None
    };
    let state = Receipt::read(&root)?;
    let _fhs = lock.exclusive_fhs()?;
    ensure!(args.release.release.is_some() || args.payload.is_some() || state.is_some(), "automatic release discovery awaits trusted channel provisioning; use ww install --release <CID> or the authenticated shell bootstrap");
    let baseline = Baseline::read(&root)?;
    ensure!(
        state.is_some() || baseline == Baseline::Unbound,
        "orphaned FHS proof reference; preserve installation evidence"
    );
    let current = std::env::current_exe()?.canonicalize()?;
    let native = if args.release.release.is_some() {
        selected
            .as_mut()
            .and_then(|s| s.host.take())
            .context("selected Host bytes missing")?
    } else {
        std::fs::read(&current)?
    };
    let files = if args.release.release.is_some() {
        std::mem::take(&mut selected.as_mut().context("missing release")?.fhs)
    } else if let Some(payload) = &args.payload {
        let keys = ww::release::auth::TrustedKeys::from_bytes(&upgrade_cmd::read_bounded(
            &args.release.keyring_path()?,
            122,
        )?)?;
        let manifest = upgrade_cmd::read_bounded(
            args.manifest
                .as_ref()
                .context("bootstrap manifest required")?,
            ww::release::auth::MAX_MANIFEST_BYTES,
        )?;
        let signature = upgrade_cmd::read_bounded(
            args.signature
                .as_ref()
                .context("bootstrap signature required")?,
            64,
        )?;
        let authenticated = keys.authenticate(&manifest, &signature)?;
        authenticated.verify_artifact(
            ww::release::descriptor::platform_path(upgrade_cmd::platform()?)?,
            &native,
        )?;
        let paths = authenticated.fhs_paths().collect::<Vec<_>>();
        ww::packaging::validate_paths(&paths)?;
        let mut files = BTreeMap::new();
        let mut remaining = ww::packaging::MAX_TOTAL_SIZE;
        for relative in paths {
            let path = payload.join(relative);
            parents(payload, &path)?;
            let bytes = upgrade_cmd::read_bounded(
                &path,
                remaining.min(ww::packaging::MAX_FILE_SIZE) as usize,
            )?;
            remaining -= bytes.len() as u64;
            let name = format!("fhs/{relative}");
            authenticated.verify_artifact(&name, &bytes)?;
            files.insert(name, bytes);
        }
        files
    } else {
        installed_fhs(&root)?;
        state
            .as_ref()
            .context("missing installation receipt")?
            .fhs_hashes()
            .map(|(name, _)| {
                Ok((
                    name.to_owned(),
                    ww::packaging::read_payload(&root.join(name))?,
                ))
            })
            .collect::<Result<_>>()?
    };
    if let Some(selected) = &selected {
        selected.selection.verify_host(&native)?;
        selected.selection.verify_deployment(&files)?;
    }
    // A retry may finish a partially written installation, but may not
    // relabel already bound bytes with another release.
    if let Some(selection) = baseline.selection(&root, &args.release)? {
        selection.verify_deployment(&files)?;
    }
    let files = relative_files(files)?;
    if let Some(payload) = &args.payload {
        ww::packaging::verify_tree(payload, &files)?;
    } else {
        ww::packaging::validate_files(&files)?;
    }
    let software = std::iter::once((EXECUTABLE.to_owned(), &native))
        .chain(
            files
                .iter()
                .map(|(path, bytes)| (format!("fhs/{path}"), bytes)),
        )
        .collect::<BTreeMap<_, _>>();
    let mut next = state.clone().unwrap_or(Receipt {
        additional: Default::default(),
        version: 2,
        hashes: std::array::from_fn(|_| digest(b"")),
        previous: None,
        complete: true,
    });
    next.previous = Some(next.hashes.clone());
    next.hashes[0] = digest(&native);
    record_image(&mut next, &files);
    if let Some(old) = &state {
        ensure!(old.hashes[0] == next.hashes[0],"Host differs from the recorded artifact; install made no changes. Use ww upgrade --release <CID>");
        ensure!(old.fhs_hashes().eq(next.fhs_hashes()), "image differs from the recorded artifact; install made no changes. Use ww image upgrade --release <CID>");
    }
    for (name, hash) in software_hashes(&next) {
        let path = root.join(name);
        parents(&home, &path)?;
        if let Some(existing) = read_regular(&path)? {
            let same_running_exe = name == EXECUTABLE
                && path.canonicalize().is_ok_and(|p| p == current)
                && existing == native;
            let owned = state.as_ref().is_some_and(|s| match name {
                EXECUTABLE => recognized(s, 0, &existing),
                KERNEL_PATH => recognized(s, 1, &existing),
                STATUS_PATH => recognized(s, 2, &existing),
                _ => digest(&existing) == *hash,
            });
            ensure!(same_running_exe || owned, "{}", incompatible(&path));
        }
    }
    let shim = glia_shim_bytes(&home)?;
    let shim_path = root.join(GLIA_SHIM);
    parents(&home, &shim_path)?;
    let shim_changed = shim_requires_write(&shim_path, &shim)?;
    let identity = root.join("identity");
    parents(&home, &identity)?;
    let key = if read_regular(&identity)?.is_some() {
        Some(
            ww::keys::load(identity.to_str().context("identity path is non-UTF-8")?)
                .context("cannot use existing identity; refusing to replace it")?,
        )
    } else {
        None
    };
    ensure!(
        state.is_none() || key.is_some(),
        "managed installation identity is missing; restore the original identity from backup"
    );
    if let Some(s) = &state {
        if !s.complete && s.version == 1 {
            // Exact v1 recovery preserves all five legacy ownership slots.
            for (index, path) in [(3, root.join("etc/ns/ww")), (4, service_path(&home))] {
                parents(&home, &path)?;
                let existing = read_regular(&path)?.with_context(|| {
                    format!(
                        "incomplete version-1 installation: restore recorded {} before retrying",
                        path.display()
                    )
                })?;
                ensure!(
                    digest(&existing) == s.hashes[index],
                    "incomplete version-1 installation: {} is not the recorded generation",
                    path.display()
                );
            }
        }
    }
    let changed_paths = software
        .iter()
        .filter_map(|(name, bytes)| {
            let path = root.join(name);
            match read_regular(&path) {
                Ok(Some(old)) if old == **bytes => None,
                _ => Some(path),
            }
        })
        .chain(key.is_none().then_some(identity.clone()))
        .chain(shim_changed.then_some(shim_path.clone()))
        .collect();
    let release = installation_release(
        &root,
        state.is_some(),
        selected
            .as_ref()
            .map(|s| s.root.to_string())
            .or(args.bootstrap_release),
    )?;
    if !args.check {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        if key.is_none() {
            let key = ww::keys::generate()?;
            persist_identity(&identity, &key)?;
        }
        if next.version == 1 && next.complete {
            next = migrate(&root, state.as_ref().context("missing receipt")?)?;
            next.previous = Some(next.hashes.clone());
        }
        next.complete = false;
        durable::write_record(&root.join("installation.json"), &next.encode()?)?;
        for (name, payload) in &software {
            let path = root.join(name);
            if read_regular(&path)?.as_deref() != Some(payload.as_slice()) {
                atomic_write(&path, payload, name == EXECUTABLE)?;
            }
        }
        if shim_changed {
            write_glia_shim(&shim_path, &shim)?;
        }
        // Publish the binding before completing ownership. A crash here
        // leaves startup closed until the exact package has been restored.
        if baseline == Baseline::Unbound {
            if let Some(selected) = &selected {
                let proof = durable::retain_release_proof(&home, selected.native.generation())?;
                Baseline::Signed(proof).publish(&root)?;
            }
        }
        next.complete = true;
        next.previous = None;
        durable::write_record(&root.join("installation.json"), &next.encode()?)?;
        if next.version == 1 {
            let migrated = migrate(&root, &next)?;
            durable::write_record(&root.join("installation.json"), &migrated.encode()?)?;
        }
        if let Some(release) = &release {
            // Reinstalling identical bytes cannot select a different native
            // generation. Keep the accepted locator and retained proof together.
            if state.is_none() {
                durable::write_record(
                    &root.join("installed-release.json"),
                    &serde_json::to_vec(&upgrade_cmd::InstalledRelease {
                        version: 1,
                        release: release.clone(),
                    })?,
                )?;
            }
        }
    }
    drop(_fhs);
    // Fresh signed installations retain proofs for offline native recovery.
    // Existing installations with missing provenance require explicit repair.
    if !args.check && state.is_none() {
        if let Some(selected) = &selected {
            ww::upgrade::UpgradeCoordinator::from_lock(lock)?
                .initialize_completed_installation(selected.native.generation())?;
        }
    }
    Report {
        version: 1,
        operation: "install",
        changed_paths,
        target: root,
        release,
        fhs: Some((&next).into()),
        previous_fhs: state.as_ref().map(FhsDigests::from),
        activation: false,
        check: args.check,
        recovery: None,
        warnings: vec!["Register a daemon separately with ww daemon install.".into()],
        service: None,
    }
    .print(args.json)?;
    if args.bootstrap_channel.is_some() && !args.check && !args.json {
        match offer_path(&home) {
            Ok(true) => {}
            result => {
                if let Err(e) = result {
                    eprintln!("Could not configure PATH: {e}");
                }
                eprintln!(
                    "Run ~/.ww/bin/ww --version and ~/.ww/bin/ww boot.\n\
                     To use ww by name, add ~/.ww/bin to PATH in your shell configuration."
                );
            }
        }
    }
    Ok(())
}

const PATH_LINE: &str = "case \":$PATH:\" in *\":$HOME/.ww/bin:\"*) ;; *) export PATH=\"$HOME/.ww/bin:$PATH\" ;; esac # Wetware PATH\n";

// Keep the startup file's inode, permissions and existing bytes. Check the
// append descriptor against the regular, user-owned file opened without links.
fn append_startup_path(path: &Path) -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let input = durable::open_read(path)?;
    let mut output = std::fs::OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    output.try_lock().context("lock startup file")?;
    let checked = input.metadata()?;
    let target = output.metadata()?;
    ensure!(
        (target.dev(), target.ino()) == (checked.dev(), checked.ino())
            && target.nlink() == 1
            && target.mode() & 0o7222 == 0o200,
        "unsafe startup file"
    );

    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    let mut terminated = true;
    let legacy = PATH_LINE.replace("$PATH:", "${PATH}:");
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        terminated = line.ends_with(b"\n");
        let text = line.trim_ascii_end();
        if text == PATH_LINE.trim_end().as_bytes() || text == legacy.trim_end().as_bytes() {
            return Ok(());
        }
    }

    let addition = if terminated {
        PATH_LINE.to_owned()
    } else {
        format!("\n{PATH_LINE}")
    };
    let written = output.write(addition.as_bytes())?;
    if written != addition.len() {
        if output.metadata()?.len() == target.len() + written as u64 {
            output.set_len(target.len())?;
        }
        anyhow::bail!("incomplete startup file write");
    }
    output.sync_all()?;
    Ok(())
}

#[test]
fn existing_zsh_path_is_appended_once() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".zshrc");
    std::fs::write(&path, "# personal settings").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    append_startup_path(&path).unwrap();
    append_startup_path(&path).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("# personal settings\n{PATH_LINE}")
    );
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o640);
}

#[test]
fn unsafe_zsh_files_are_preserved() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".zshrc");
    let link = dir.path().join("link");
    std::fs::write(&path, "unchanged").unwrap();
    for mode in [0o666, 0o400, 0o4600] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        assert!(append_startup_path(&path).is_err());
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&path, &link).unwrap();
    assert!(append_startup_path(&link).is_err());
    std::fs::hard_link(&path, dir.path().join("hard")).unwrap();
    assert!(append_startup_path(&path).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "unchanged");
}

fn offer_path(home: &Path) -> Result<bool> {
    use std::{
        env,
        io::{IsTerminal, Read, Write},
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    };
    if env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|p| p == home.join(".ww/bin"))
    {
        return Ok(true);
    }
    if env::var("WW_CONFIGURE_PATH").as_deref() == Ok("0")
        || ["CI", "NONINTERACTIVE", "WW_NONINTERACTIVE"]
            .iter()
            .any(|k| env::var_os(k).is_some())
        || !std::io::stdout().is_terminal()
        || !std::io::stderr().is_terminal()
        || env::var("TERM").map_or(true, |v| v == "dumb" || v.is_empty())
    {
        return Ok(false);
    }
    let file = match env::var("SHELL").as_deref() {
        Ok("/bin/zsh") if env::var_os("ZDOTDIR").is_none() => ".zshrc",
        Ok("/bin/bash") if cfg!(target_os = "linux") => ".bashrc",
        _ => return Ok(false),
    };
    let path = home.join(file);
    ensure!(
        home.is_absolute()
            && home.canonicalize()? == home
            && !home.as_os_str().as_encoded_bytes().contains(&b':'),
        "unexpected home path"
    );
    durable::directory(home)?;
    let existing = durable::exists(&path)?;
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/tty")?;
    let fd = tty.as_raw_fd();
    if fd as usize >= libc::FD_SETSIZE {
        return Ok(false);
    }
    // Check the foreground pipeline against the shell that started install.sh.
    let caller = env::var("WW_INSTALL_CALLER")?.parse::<libc::pid_t>()?;
    if caller <= 1 {
        return Ok(false);
    }
    // SAFETY: the live terminal owns fd throughout these calls.
    if unsafe {
        libc::tcgetpgrp(fd) != libc::getpgrp()
            || libc::getpgid(caller) == libc::getpgrp()
            || libc::getsid(caller) != libc::getsid(0)
    } {
        return Ok(false);
    }
    write!(
        tty,
        "Startup file: {}\nProposed modification:\n{}Add Wetware to your shell PATH? [Y/n] ",
        path.display(),
        PATH_LINE
    )?;
    // Darwin poll can report POLLNVAL for /dev/tty. Use select to wait for
    // input, and keep the read nonblocking in case readiness changes.
    let mut timeout = libc::timeval {
        tv_sec: 15,
        tv_usec: 0,
    };
    // SAFETY: fd is within the set bounds and the descriptor stays open.
    let ready = unsafe {
        let mut readable: libc::fd_set = std::mem::zeroed();
        libc::FD_SET(fd, &mut readable);
        libc::select(
            fd + 1,
            &mut readable,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut timeout,
        )
    };
    if ready <= 0 {
        writeln!(tty)?;
        return Ok(false);
    }
    let mut answer = [0; 256];
    let read = tty.read(&mut answer);
    if !path_consent(read, &answer) {
        return Ok(false);
    }
    if existing {
        append_startup_path(&path)?;
    } else {
        create_private_file(&path, PATH_LINE.as_bytes())?;
    }
    writeln!(tty, "Open a new terminal to use ww by name.")?;
    Ok(true)
}

/// Return true only for a completed input line selecting Enter or y/yes.
/// Unterminated input, empty reads (EOF) and read errors decline even though
/// Enter is the default.
fn path_consent(result: std::io::Result<usize>, buffer: &[u8]) -> bool {
    let Ok(count) = result else {
        return false;
    };
    if count == 0 || count > buffer.len() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&buffer[..count]) else {
        return false;
    };
    let Some(line) = text.strip_suffix('\n') else {
        return false;
    };
    let answer = line.strip_suffix('\r').unwrap_or(line);
    answer.is_empty() || answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes")
}

#[test]
fn path_consent_requires_completed_line_and_rejects_unsafe_inputs() {
    for accepted in [&b"\n"[..], b"\r\n", b"y\n", b"Y\r\n", b"yes\n", b"YES\r\n"] {
        assert!(
            path_consent(Ok(accepted.len()), accepted),
            "accepted {accepted:?}"
        );
    }
    for rejected in [
        &b""[..],
        b"y",
        b"yes",
        b"YES",
        b"y\r",
        b"yes\r",
        b"ye\n",
        b"ye",
        b"n\n",
        b"no\n",
        b"maybe\n",
        b" \n",
        b"\n\n",
        b"\n\nn\n",
        b"\xff\n",
    ] {
        assert!(
            !path_consent(Ok(rejected.len()), rejected),
            "rejected {rejected:?}"
        );
    }
    assert!(!path_consent(Ok(0), b""));
    assert!(!path_consent(Ok(0), b"\n"));
    assert!(!path_consent(Ok(0), b"y\n"));
    assert!(!path_consent(Ok(0), b"yes\n"));
    assert!(!path_consent(Ok(2), b"y"));
    for kind in [
        std::io::ErrorKind::Interrupted,
        std::io::ErrorKind::UnexpectedEof,
    ] {
        for buffer in [&b"yes\n"[..], b"\n", b"y"] {
            let error = std::io::Error::new(kind, "read failed");
            assert!(
                !path_consent(Err(error), buffer),
                "read error accepted {buffer:?}"
            );
        }
    }
}

fn installation_release(
    root: &Path,
    installed: bool,
    selected: Option<String>,
) -> Result<Option<String>> {
    let release = if installed {
        read_regular(&root.join("installed-release.json"))?
            .map(|bytes| -> Result<String> {
                let locator: upgrade_cmd::InstalledRelease = serde_json::from_slice(&bytes)
                    .context("invalid installed release locator; preserve evidence and explicitly repair baseline")?;
                ensure!(locator.version == 1, "unsupported installed release locator");
                Ok(locator.release)
            }).transpose()?
    } else {
        selected
    };
    release
        .map(|value| upgrade_cmd::release_cid(&value).map(|cid| cid.to_string()))
        .transpose()
}

fn service_path(home: &Path) -> PathBuf {
    home.join(if cfg!(target_os = "macos") {
        "Library/LaunchAgents/io.wetware.ww.plist"
    } else {
        ".config/systemd/user/ww.service"
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageJournal {
    version: u8,
    before: Vec<u8>,
    after: Vec<u8>,
    release: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    proofs: Option<proof::Transition>,
}

fn image_store(root: &Path, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "invalid retained FHS digest"
    );
    Ok(root.join(".fhs-recovery").join(hash))
}

fn image_generation(root: &Path, state: &Receipt) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut result = BTreeMap::new();
    for (name, hash) in state.fhs_hashes() {
        let path = image_store(root, hash)?;
        parents(root.parent().context("HOME")?, &path)?;
        let bytes = read_regular(&path)?.context("retained FHS artifact is missing")?;
        ensure!(digest(&bytes) == *hash, "retained FHS artifact is corrupt");
        result.insert(name.to_owned(), bytes);
    }
    Ok(result)
}

fn recover_image(root: &Path, check: bool, args: &ReleaseArgs) -> Result<Option<ImageRecovery>> {
    let Some(bytes) = durable::read_record(&root.join("image-update.json"))? else {
        return Ok(None);
    };
    let journal: ImageJournal =
        serde_json::from_slice(&bytes).context("invalid FHS recovery journal")?;
    match (journal.version, &journal.proofs) {
        (1, None) => ensure!(
            Baseline::read(root)? == Baseline::Unbound,
            "legacy journal cannot replace a proof-bound FHS"
        ),
        (2, Some(proofs)) => proofs.validate(root, &journal.release)?,
        _ => anyhow::bail!("unsupported FHS recovery journal"),
    }
    let before = Receipt::decode(&journal.before)?;
    let after = Receipt::decode(&journal.after)?;
    ensure!(
        before.complete
            && after.complete
            && before.hashes[0] == after.hashes[0]
            && before.hashes[3..] == after.hashes[3..],
        "invalid FHS recovery scope"
    );
    let current = Receipt::read(root)?.context("FHS recovery ownership receipt is missing")?;
    ensure!(current.encode()? == before.encode()? || current.encode()? == after.encode()?, "installation receipt changed outside the recorded FHS transaction; preserve recovery evidence");
    let (prior, target) = match journal.proofs {
        Some(proofs) => (proofs.before, Baseline::Signed(proofs.after)),
        None => (Baseline::Unbound, Baseline::Unbound),
    };
    let (state, binding, payload, action, release) = match image_generation(root, &after) {
        Ok(payload) => (
            &after,
            target,
            payload,
            "completed recorded FHS update",
            Some(journal.release),
        ),
        Err(error) => {
            let payload = image_generation(root, &before).with_context(|| format!(
                "neither recorded FHS generation is recoverable; preserve journal and restore retained artifacts (target: {error:#})"))?;
            (
                &before,
                prior,
                payload,
                "restored previous FHS baseline",
                None,
            )
        }
    };
    // Only missing or corrupt payloads select rollback. A missing proof
    // or a trust failure must never downgrade a transaction to unbound.
    if let Some(selection) = binding.selection(root, args)? {
        selection.verify_deployment(&payload)?;
    }
    let paths = transaction_paths(&before, &after);
    for &name in &paths {
        let path = root.join(name);
        parents(root.parent().context("HOME")?, &path)?;
        if let Some(existing) = read_regular(&path)? {
            let hash = digest(&existing);
            ensure!(
                before
                    .fhs_hashes()
                    .chain(after.fhs_hashes())
                    .any(|(owned, expected)| owned == name && *expected == hash),
                "{}",
                incompatible(&path)
            );
        }
    }
    if !check {
        for &name in &paths {
            let path = root.join(name);
            match payload.get(name) {
                Some(data) => atomic_write(&path, data, false)?,
                None => durable::remove(&path)?,
            }
        }
        binding.publish(root)?;
        durable::write_record(&root.join("installation.json"), &state.encode()?)?;
        durable::write_record(&root.join("image-update-retained.json"), &bytes)?;
        durable::remove(&root.join("image-update.json"))?;
    }
    Ok(Some(ImageRecovery {
        changed_paths: if check {
            Vec::new()
        } else {
            paths.iter().map(|name| root.join(name)).collect()
        },
        release,
        fhs: state.into(),
        previous_fhs: (&before).into(),
        action,
    }))
}

// The JSON report lists the full transaction. Show only content changes here.
fn image_summary(before: &Receipt, after: &Receipt, check: bool) -> (&'static str, Vec<String>) {
    let old: BTreeMap<_, _> = before.fhs_hashes().collect();
    let new: BTreeMap<_, _> = after.fhs_hashes().collect();
    let mut lines = Vec::new();
    for name in transaction_paths(before, after) {
        let action = match (old.get(name), new.get(name)) {
            (a, b) if a == b => continue,
            (None, _) => ("Would add", "Added"),
            (_, None) => ("Would remove", "Removed"),
            _ => ("Would update", "Updated"),
        };
        let verb = if check { action.0 } else { action.1 };
        let path = name.strip_prefix("fhs/").unwrap_or(name);
        lines.push(format!("{verb} {path}"));
    }
    let heading = if lines.is_empty() {
        "Already up to date"
    } else if check {
        "Image upgrade available"
    } else {
        "Image upgraded"
    };
    if check {
        lines.push("No files installed.".into());
    } else if !lines.is_empty() {
        lines.push("Restart the Host to activate the updated image.".into());
    }
    (heading, lines)
}

pub(super) async fn image_upgrade(args: ImageUpgradeArgs) -> Result<()> {
    let home = dirs::home_dir().context("cannot determine HOME")?;
    let lock = MutationLock::acquire(&home)?;
    let _fhs = lock.exclusive_fhs()?;
    let root = home.join(".ww");
    parents(&home, &root.join("image-update.json"))?;
    ensure!(
        !durable::exists(&root.join("host-upgrade.json"))?,
        "pending Host upgrade; recover it with ww upgrade first"
    );
    let mut shim_changed = ensure_glia_shim(&home, false)?;
    if let Some(recovered) = recover_image(&root, args.check, &args.release)? {
        if !args.check {
            shim_changed = ensure_glia_shim(&home, true)?;
        }
        let mut changed_paths = recovered.changed_paths;
        if shim_changed {
            changed_paths.push(root.join(GLIA_SHIM));
        }
        return Report {
            version: 1,
            operation: if args.json { IMAGE_UPGRADE_OPERATION } else { "image upgrade" },
            changed_paths,
            target: root.join("fhs"),
            release: recovered.release,
            fhs: Some(recovered.fhs),
            previous_fhs: Some(recovered.previous_fhs),
            activation: false,
            check: args.check,
            recovery: Some(recovered.action),
                        warnings: vec!["Recovery handled only the recorded generation. Run ww image upgrade again to request another release.".into()],
            service: None,
        }.print(args.json);
    }
    lock.reject_pending()?;
    let prior = Baseline::read(&root)?;
    let before = check_fhs(&root, prior.selection(&root, &args.release)?.as_ref())?;
    let installed = read_regular(&root.join(EXECUTABLE))?.context("installed Host is missing")?;
    ensure!(
        digest(&installed) == before.hashes[0],
        "installed Host differs from its ownership receipt"
    );
    ensure!(std::fs::read(std::env::current_exe()?)? == installed, "ww image upgrade must run with the installed Host so baseline validation uses its production engine");
    let selected = upgrade_cmd::select_update_release(
        &args.release,
        Scope::Fhs,
        &home,
        args.release_ipns.as_deref(),
    )
    .await?;
    let payload = relative_files(selected.fhs)?;
    ww::packaging::validate_files(&payload)?;
    let mut after = before.clone();
    record_image(&mut after, &payload);
    match (before.additional.get(AUTH_PATH), after.additional.get(AUTH_PATH)) {
        (None, None) => {}
        (Some(old), Some(new)) if old == new => {}
        (None, Some(_)) => anyhow::bail!(
            "selected release adds an authorization policy for an existing installation; preserve existing state and migrate explicitly"
        ),
        (Some(_), None) => anyhow::bail!(
            "selected release omits the installed authorization policy {}; preserve the existing policy and migrate explicitly",
            root.join(AUTH_PATH).display()
        ),
        (Some(_), Some(_)) => anyhow::bail!(
            "installed authorization policy {} differs from the selected release; preserve the existing policy and migrate explicitly",
            root.join(AUTH_PATH).display()
        ),
    }
    after.version = 2;
    after.previous = None;
    for (name, _) in after.fhs_hashes() {
        if !before.fhs_hashes().any(|(owned, _)| owned == name) {
            let path = root.join(name);
            parents(&home, &path)?;
            ensure!(!durable::exists(&path)?, "{}", incompatible(&path));
        }
    }
    let changed = !before.fhs_hashes().eq(after.fhs_hashes());
    let mut warnings = Vec::new();
    if args.json {
        warnings.push("Baseline only; the Host was not restarted. Activation requires an explicit later start or restart.".into());
    }
    if root.join("etc/ns").is_dir() {
        for entry in std::fs::read_dir(root.join("etc/ns"))? {
            let path = entry?.path();
            warnings.push(format!("Preserved namespace {} can shadow updated baseline paths and retain its configured publication target.", path.display()));
        }
    }
    if let Some(external) = std::env::var_os("WW_FHS_ROOT") {
        if Path::new(&external) != root.join("fhs") {
            warnings.push(format!(
                "WW_FHS_ROOT selects {}; this operation targets only {}.",
                Path::new(&external).display(),
                root.join("fhs").display()
            ));
        }
    }
    // A manifest-only installation can acquire its first descriptor even
    // when an authenticated update has no payload changes. Verify the actual
    // installed bytes before publishing the single new record. Never relabel
    // an already bound generation on an equivalent update.
    if !changed && prior == Baseline::Unbound {
        check_fhs(&root, Some(&selected.selection))?;
        if !args.check {
            let proof = durable::retain_release_proof(&home, selected.native.generation())?;
            Baseline::Signed(proof).publish(&root)?;
        }
    }
    if !args.check && changed {
        let _ = migrate(&root, &before)?;
        let store = root.join(".fhs-recovery");
        parents(&home, &store.join("artifact"))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&store)?;
        durable::directory(&store)?;
        for (name, hash) in before.fhs_hashes() {
            let bytes = read_regular(&root.join(name))?.context("missing installed FHS")?;
            ensure!(
                digest(&bytes) == *hash,
                "installed FHS changed during staging: {name}"
            );
            atomic_write(&image_store(&root, hash)?, &bytes, false)?;
        }
        for (name, hash) in after.fhs_hashes() {
            let bytes = payload
                .get(name.strip_prefix("fhs/").context("invalid FHS path")?)
                .context("missing signed FHS artifact")?;
            atomic_write(&image_store(&root, hash)?, bytes, false)?;
        }
        let proof = durable::retain_release_proof(&home, selected.native.generation())?;
        let journal = ImageJournal {
            version: 2,
            proofs: Some(proof::Transition {
                before: prior,
                after: proof,
            }),
            before: before.encode()?,
            after: after.encode()?,
            release: selected.root.to_string(),
        };
        durable::write_record(
            &root.join("image-update.json"),
            &serde_json::to_vec(&journal)?,
        )?;
        let recovered =
            recover_image(&root, false, &args.release)?.context("missing FHS recovery journal")?;
        ensure!(
            recovered.release.is_some(),
            "target FHS unavailable; restored previous FHS baseline"
        );
    }
    if !args.check {
        shim_changed = ensure_glia_shim(&home, true)?;
    }
    if !args.json {
        let (heading, lines) = image_summary(&before, &after, args.check);
        use std::io::IsTerminal;
        let terminal = std::io::stderr().is_terminal();
        let indent = if terminal { "  " } else { "" };
        eprintln!(
            "{}",
            super::update_heading(
                heading,
                args.check,
                changed,
                terminal,
                super::color_allowed()
            )
        );
        for line in lines.into_iter().chain(warnings) {
            eprintln!("{indent}{line}");
        }
        return Ok(());
    }
    let mut changed_paths: Vec<PathBuf> = if changed {
        transaction_paths(&before, &after)
            .iter()
            .map(|name| root.join(name))
            .collect()
    } else {
        Vec::new()
    };
    if shim_changed {
        changed_paths.push(root.join(GLIA_SHIM));
    }
    Report {
        version: 1,
        operation: IMAGE_UPGRADE_OPERATION,
        changed_paths,
        target: root.join("fhs"),
        release: Some(selected.root.to_string()),
        fhs: Some((&after).into()),
        previous_fhs: Some((&before).into()),
        activation: false,
        check: args.check,
        recovery: None,
        warnings,
        service: None,
    }
    .print(args.json)
}

pub(super) async fn uninstall(check: bool, json: bool) -> Result<()> {
    let home = dirs::home_dir().context("cannot determine HOME")?;
    let lock = MutationLock::acquire(&home)?;
    uninstall_with(&lock, check, |lock, check| {
        let service = super::daemon_cmd::preflight_removal(lock)?;
        super::daemon_cmd::remove_locked(lock, service, check)
    })?
    .print(json)
}

fn uninstall_with(
    lock: &MutationLock,
    check: bool,
    remove_service: impl FnOnce(&MutationLock, bool) -> Result<super::daemon_cmd::RemovalReport>,
) -> Result<Report> {
    lock.reject_pending()?;
    let _fhs = lock.exclusive_fhs()?;
    let home = lock.home();
    let root = home.join(".ww");
    parents(home, &root.join("installation.json"))?;
    let state = match Receipt::read(&root)? {
        Some(state) => state,
        None => Receipt::decode(&durable::read_record(&root.join("uninstalled-software.json"))?
            .context("uninstall requires managed ownership; external/package-manager software is not owned")?)?,
    };
    ensure!(
        state.complete,
        "recover the incomplete installation before removing software"
    );
    let mut paths = Vec::new();
    for (name, hash) in software_hashes(&state) {
        let path = root.join(name);
        parents(home, &path)?;
        if let Some(bytes) = read_regular(&path)? {
            ensure!(digest(&bytes) == *hash, "{}", incompatible(&path));
            paths.push(path);
        }
    }
    let shim = glia_shim_bytes(home)?;
    let shim_path = root.join(GLIA_SHIM);
    parents(home, &shim_path)?;
    if shim_present(&shim_path, &shim)? {
        paths.push(shim_path.clone());
    }
    // Validate all metadata before changing lifecycle state or software.
    Baseline::read(&root)?;
    for name in [
        "installation.json",
        "installed-release.json",
        "host-upgrade-retained.json",
        "uninstalled-software.json",
    ] {
        durable::read_record(&root.join(name))?;
    }
    let service = remove_service(lock, check)?;
    if !check {
        let _ = migrate(&root, &state)?;
        durable::write_record(&root.join("uninstalled-software.json"), &state.encode()?)?;
        archive_uninstalled_native_retention(&root)?;
        for (name, hash) in state.fhs_hashes().rev() {
            let path = root.join(name);
            if let Some(bytes) = read_regular(&path)? {
                ensure!(digest(&bytes) == *hash, "{}", incompatible(&path));
                durable::remove(&path)?;
            }
        }
        if shim_present(&shim_path, &shim)? {
            durable::remove(&shim_path)?;
        }
        durable::remove(&root.join(proof::ACTIVE))?;
        durable::remove(&root.join("installed-release.json"))?;
        durable::remove(&root.join("installation.json"))?;
        // The tombstone above is usable ownership for a retry after metadata
        // cleanup. Delete the runnable retry entrypoint only as the last step.
        let native = root.join(EXECUTABLE);
        if let Some(bytes) = read_regular(&native)? {
            ensure!(
                digest(&bytes) == state.hashes[0],
                "{}",
                incompatible(&native)
            );
            durable::remove(&native)?;
        }
    }
    Ok(Report { version:1,operation:"uninstall",changed_paths:paths,target:root,release:None,fhs:None,previous_fhs:None,activation:false,check,recovery:None,warnings:vec!["Identity, namespaces, keys, application data, logs, signed state, and recovery evidence were preserved.".into()],service:Some(service) })
}

fn archive_uninstalled_native_retention(root: &Path) -> Result<()> {
    let active = root.join("host-upgrade-retained.json");
    let Some(bytes) = durable::read_record(&active)? else {
        return Ok(());
    };
    let archive = root.join(format!(
        "uninstalled-native-retention-{}.json",
        digest(&bytes)
    ));
    match durable::read_record(&archive)? {
        Some(previous) => ensure!(
            previous == bytes,
            "uninstalled native evidence archive differs"
        ),
        None => durable::write_record(&archive, &bytes)?,
    }
    // The archive is durable before detaching the old installation's active
    // record. Retained executables and proofs remain available to the operator.
    durable::remove(&active)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recover_image(root: &Path, check: bool) -> Result<Option<ImageRecovery>> {
        super::recover_image(
            root,
            check,
            &ReleaseArgs {
                release: None,
                ipfs_url: None,
                ipns_routing_url: None,
                trusted_release_keys: None,
            },
        )
    }

    #[test]
    fn image_heading_uses_default_foreground_and_terminal_only_markers() {
        use super::super::update_heading;

        assert_eq!(
            update_heading("Image upgrade available", true, true, true, true),
            "\x1b[1m◇ Image upgrade available\x1b[0m"
        );
        assert_eq!(
            update_heading("Image upgraded", false, true, true, false),
            "✓ Image upgraded"
        );
        assert_eq!(
            update_heading("Already up to date", true, false, true, false),
            "Already up to date"
        );
        assert_eq!(
            update_heading("Image upgraded", false, true, false, true),
            "Image upgraded"
        );
    }

    #[test]
    fn image_summary_shows_only_changed_files() {
        let (_home, before, _) = fixture();
        let mut after = before.clone();
        after.additional.insert(WELCOME.into(), digest(b"welcome"));
        let (heading, lines) = image_summary(&before, &after, true);
        assert_eq!(heading, "Image upgrade available");
        assert_eq!(lines, ["Would add bin/welcome.wasm", "No files installed."]);
        let (heading, lines) = image_summary(&before, &after, false);
        assert_eq!(heading, "Image upgraded");
        assert_eq!(
            lines,
            [
                "Added bin/welcome.wasm",
                "Restart the Host to activate the updated image."
            ]
        );
        after.hashes[1] = digest(b"another kernel");
        let (_, lines) = image_summary(&after, &before, true);
        assert_eq!(
            lines,
            [
                "Would remove bin/welcome.wasm",
                "Would update boot/kernel.wasm",
                "No files installed."
            ]
        );
        assert_eq!(
            image_summary(&before, &before, false),
            ("Already up to date", vec![])
        );
    }

    fn fixture() -> (tempfile::TempDir, Receipt, Receipt) {
        recovery_fixture(None)
    }

    fn recovery_fixture(welcome: Option<&[u8]>) -> (tempfile::TempDir, Receipt, Receipt) {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".ww");
        std::fs::create_dir_all(root.join(".fhs-recovery")).unwrap();
        let mut before = Receipt {
            additional: Default::default(),
            version: 2,
            hashes: std::array::from_fn(|_| digest(b"legacy")),
            previous: None,
            complete: true,
        };
        let mut after = before.clone();
        for (index, (old, new)) in [
            (b"old kernel".as_slice(), b"new kernel".as_slice()),
            (b"old status".as_slice(), b"new status".as_slice()),
        ]
        .iter()
        .enumerate()
        {
            before.hashes[index + 1] = digest(old);
            after.hashes[index + 1] = digest(new);
            atomic_write(&root.join(SOFTWARE[index + 1]), old, false).unwrap();
            atomic_write(&image_store(&root, &digest(old)).unwrap(), old, false).unwrap();
            atomic_write(&image_store(&root, &digest(new)).unwrap(), new, false).unwrap();
        }
        atomic_write(&root.join("identity"), b"private identity sentinel", false).unwrap();
        atomic_write(
            &root.join("etc/ns/ww"),
            b"operator namespace sentinel",
            false,
        )
        .unwrap();
        atomic_write(
            &root.join("ipns-watermark"),
            b"authoritative state sentinel",
            false,
        )
        .unwrap();
        if let Some(bytes) = welcome {
            let hash = digest(bytes);
            atomic_write(&image_store(&root, &hash).unwrap(), bytes, false).unwrap();
            after.additional.insert(WELCOME.into(), hash);
        }
        let journal = ImageJournal {
            version: 1,
            proofs: None,
            before: before.encode().unwrap(),
            after: after.encode().unwrap(),
            release: "authenticated-release-sentinel".into(),
        };
        durable::write_record(&root.join("installation.json"), &before.encode().unwrap()).unwrap();
        durable::write_record(
            &root.join("image-update.json"),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();
        (home, before, after)
    }

    #[test]
    fn image_recovery_rejects_lost_or_foreign_proof_bindings_before_writing() {
        let (home, before, _) = fixture();
        let root = home.path().join(".ww");
        let pending = root.join("image-update.json");
        let mut journal: ImageJournal =
            serde_json::from_slice(&std::fs::read(&pending).unwrap()).unwrap();
        let reference = |tag: u8| ww::upgrade::provenance::ProofReference {
            root: cid::Cid::new_v1(
                0x70,
                cid::multihash::Multihash::wrap(0x12, &[tag; 32]).unwrap(),
            )
            .to_string(),
            size: 1,
            sha256: "00".repeat(32),
        };
        let reject = |journal: &ImageJournal, expected: &str| {
            let bytes = serde_json::to_vec(journal).unwrap();
            durable::write_record(&pending, &bytes).unwrap();
            let error = recover_image(&root, false).err().unwrap();
            assert!(error.to_string().contains(expected), "{error:#}");
            assert_eq!(std::fs::read(&pending).unwrap(), bytes);
            assert_eq!(Receipt::load(&root).unwrap().hashes, before.hashes);
            assert_eq!(
                std::fs::read(root.join(KERNEL_PATH)).unwrap(),
                b"old kernel"
            );
        };
        let prior = Baseline::Signed(reference(1));
        prior.publish(&root).unwrap();
        reject(&journal, "legacy journal");
        journal.version = 2;
        reject(&journal, "unsupported FHS recovery journal");
        journal.proofs = Some(proof::Transition {
            before: prior,
            after: reference(2),
        });
        reject(&journal, "proof differs from journal release");
        journal.release = reference(2).root;
        for binding in [Baseline::Unbound, Baseline::Signed(reference(3))] {
            binding.publish(&root).unwrap();
            reject(&journal, "proof changed outside");
            assert_eq!(Baseline::read(&root).unwrap(), binding);
        }
    }

    #[test]
    fn large_inventory_recovery_validates_paths_and_preserves_receipt_limits() {
        let (home, before, mut after) = fixture();
        let root = home.path().join(".ww");
        let hash = digest(b"data");
        atomic_write(&image_store(&root, &hash).unwrap(), b"data", false).unwrap();
        for index in 0..126 {
            after.additional.insert(
                format!("fhs/share/{index:03}-{}", "x".repeat(220)),
                hash.clone(),
            );
        }
        let journal = ImageJournal {
            version: 1,
            proofs: None,
            before: before.encode().unwrap(),
            after: after.encode().unwrap(),
            release: "test".into(),
        };
        let bytes = serde_json::to_vec(&journal).unwrap();
        assert!(bytes.len() > 65536);
        assert!(durable::write_record(&root.join("installation.json"), &bytes).is_err());
        durable::write_record(&root.join("image-update.json"), &bytes).unwrap();
        recover_image(&root, false).unwrap();
        installed_fhs(&root).unwrap();
        assert_eq!(Receipt::load(&root).unwrap().additional, after.additional);
        after.additional.clear();
        after.additional.insert("fhs/../identity".into(), hash);
        assert!(Receipt::decode(&after.encode().unwrap()).is_err());
    }

    #[test]
    fn welcome_recovery_adds_replaces_and_removes_only_owned_bytes() {
        for (old, new) in [
            (None, Some(b"new".as_slice())),
            (Some(b"old".as_slice()), Some(b"new".as_slice())),
            (Some(b"old".as_slice()), None),
        ] {
            for rollback in [false, true] {
                let (home, mut before, mut after) = fixture();
                let root = home.path().join(".ww");
                before.additional = old
                    .map(|b| (WELCOME.into(), digest(b)))
                    .into_iter()
                    .collect();
                after.additional = new
                    .map(|b| (WELCOME.into(), digest(b)))
                    .into_iter()
                    .collect();
                for bytes in old.into_iter().chain(new) {
                    atomic_write(&image_store(&root, &digest(bytes)).unwrap(), bytes, false)
                        .unwrap();
                }
                durable::write_record(&root.join("installation.json"), &before.encode().unwrap())
                    .unwrap();
                let journal = ImageJournal {
                    version: 1,
                    proofs: None,
                    before: before.encode().unwrap(),
                    after: after.encode().unwrap(),
                    release: "test".into(),
                };
                durable::write_record(
                    &root.join("image-update.json"),
                    &serde_json::to_vec(&journal).unwrap(),
                )
                .unwrap();
                let path = root.join(WELCOME);
                atomic_write(&path, b"operator file", false).unwrap();
                assert!(recover_image(&root, false).is_err());
                assert_eq!(std::fs::read(&path).unwrap(), b"operator file");
                durable::remove(&path).unwrap();
                if let Some(bytes) = if rollback { new } else { old } {
                    atomic_write(&path, bytes, false).unwrap();
                }
                if rollback {
                    durable::remove(&image_store(&root, &after.hashes[1]).unwrap()).unwrap();
                }
                recover_image(&root, false).unwrap();
                let expected = if rollback { old } else { new };
                assert_eq!(read_regular(&path).unwrap().as_deref(), expected);
                assert_eq!(
                    Receipt::load(&root)
                        .unwrap()
                        .additional
                        .get(WELCOME)
                        .cloned(),
                    expected.map(digest)
                );
                installed_fhs(&root).unwrap();
            }
        }
    }

    #[test]
    fn every_partial_fhs_generation_recovers_without_touching_private_state() {
        for written in 0..8 {
            for receipt_committed in [false, true] {
                let (home, _, after) = recovery_fixture(Some(b"new welcome"));
                let root = home.path().join(".ww");
                let unmanaged = root.join("fhs/bin/local.wasm");
                atomic_write(&unmanaged, b"local", false).unwrap();
                for (index, (name, hash)) in after.fhs_hashes().enumerate() {
                    if written & (1 << index) != 0 {
                        let new = std::fs::read(image_store(&root, hash).unwrap()).unwrap();
                        atomic_write(&root.join(name), &new, false).unwrap();
                    }
                }
                if receipt_committed {
                    durable::write_record(
                        &root.join("installation.json"),
                        &after.encode().unwrap(),
                    )
                    .unwrap();
                }
                assert!(installed_fhs(&root).is_err());
                let recovered = recover_image(&root, false).unwrap().unwrap();
                assert_eq!(recovered.action, "completed recorded FHS update");
                assert_eq!(
                    recovered.release.as_deref(),
                    Some("authenticated-release-sentinel")
                );
                assert_eq!(recovered.fhs, (&after).into());
                installed_fhs(&root).unwrap();
                assert_eq!(
                    Receipt::load(&root).unwrap().encode().unwrap(),
                    after.encode().unwrap()
                );
                assert_eq!(std::fs::read(&unmanaged).unwrap(), b"local");
                assert_eq!(std::fs::read(root.join(WELCOME)).unwrap(), b"new welcome");
                assert_eq!(
                    std::fs::read(root.join("identity")).unwrap(),
                    b"private identity sentinel"
                );
                assert_eq!(
                    std::fs::read(root.join("etc/ns/ww")).unwrap(),
                    b"operator namespace sentinel"
                );
                assert_eq!(
                    std::fs::read(root.join("ipns-watermark")).unwrap(),
                    b"authoritative state sentinel"
                );
                assert!(root.join("image-update-retained.json").is_file());
                assert!(recover_image(&root, false).unwrap().is_none());
            }
        }
    }

    #[test]
    fn corrupt_retained_welcome_rolls_back_the_entire_generation() {
        let (home, before, after) = recovery_fixture(Some(b"new welcome"));
        let root = home.path().join(".ww");
        let unmanaged = root.join("fhs/bin/local.wasm");
        atomic_write(&unmanaged, b"local", false).unwrap();
        for (name, data) in image_generation(&root, &after).unwrap() {
            atomic_write(&root.join(name), &data, false).unwrap();
        }
        let retained = image_store(&root, after.additional.get(WELCOME).unwrap()).unwrap();
        atomic_write(&retained, b"bad welcome", false).unwrap();
        let recovered = recover_image(&root, false).unwrap().unwrap();
        assert_eq!(recovered.fhs, (&before).into());
        assert!(recovered.release.is_none());
        assert!(!root.join(WELCOME).exists());
        assert_eq!(std::fs::read(unmanaged).unwrap(), b"local");
        installed_fhs(&root).unwrap();
    }

    #[test]
    fn missing_target_restores_the_complete_previous_baseline() {
        let (home, before, after) = fixture();
        let root = home.path().join(".ww");
        durable::remove(&image_store(&root, &after.hashes[1]).unwrap()).unwrap();
        let new_status = read_regular(&image_store(&root, &after.hashes[2]).unwrap())
            .unwrap()
            .unwrap();
        atomic_write(&root.join(SOFTWARE[2]), &new_status, false).unwrap();
        let recovered = recover_image(&root, false).unwrap().unwrap();
        assert_eq!(recovered.action, "restored previous FHS baseline");
        assert_eq!(recovered.release, None);
        assert_eq!(recovered.fhs, (&before).into());
        assert_eq!(Receipt::load(&root).unwrap().hashes, before.hashes);
        installed_fhs(&root).unwrap();
    }

    #[test]
    fn unavailable_generations_leave_managed_startup_closed() {
        let (home, before, after) = fixture();
        let root = home.path().join(".ww");
        for state in [&before, &after] {
            durable::remove(&image_store(&root, &state.hashes[1]).unwrap()).unwrap();
        }
        assert!(recover_image(&root, false).is_err());
        assert!(root.join("image-update.json").is_file());
        assert!(installed_fhs(&root).is_err());
    }

    #[test]
    fn recovery_preflight_and_unknown_collisions_never_replace_files() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        let old = std::fs::read(root.join(SOFTWARE[1])).unwrap();
        recover_image(&root, true).unwrap();
        assert_eq!(std::fs::read(root.join(SOFTWARE[1])).unwrap(), old);
        assert!(root.join("image-update.json").exists());
        atomic_write(&root.join(SOFTWARE[2]), b"operator changed status", false).unwrap();
        assert!(recover_image(&root, false).is_err());
        assert_eq!(std::fs::read(root.join(SOFTWARE[1])).unwrap(), old);
        assert_eq!(
            std::fs::read(root.join(SOFTWARE[2])).unwrap(),
            b"operator changed status"
        );
    }

    #[test]
    fn recovery_rejects_receipt_changes_outside_its_scope() {
        let (home, mut before, _) = fixture();
        let root = home.path().join(".ww");
        before.hashes[0] = digest(b"different native Host");
        durable::write_record(&root.join("installation.json"), &before.encode().unwrap()).unwrap();
        assert!(recover_image(&root, false).is_err());
        assert_eq!(Receipt::load(&root).unwrap().hashes, before.hashes);
    }

    #[test]
    fn native_journal_damage_does_not_block_valid_fhs_capture() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        durable::write_record(&root.join("host-upgrade.json"), b"damaged native journal").unwrap();
        let baseline = ww::cell::mount::Mount {
            source: root.join("fhs").to_str().unwrap().into(),
            target: ww::cell::image::GuestTarget::root(),
        };
        let captured = startup_guard_at(home.path(), std::slice::from_ref(&baseline));
        assert!(
            captured.is_ok(),
            "native journal vetoed ordinary startup: {:?}",
            captured.as_ref().err()
        );
        assert_eq!(
            std::fs::read(root.join("host-upgrade.json")).unwrap(),
            b"damaged native journal"
        );
    }

    #[test]
    fn updater_mutation_lock_does_not_block_valid_fhs_capture() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        let _updater = MutationLock::acquire(home.path()).unwrap();
        let baseline = ww::cell::mount::Mount {
            source: root.join("fhs").to_str().unwrap().into(),
            target: ww::cell::image::GuestTarget::root(),
        };
        assert!(startup_guard_at(home.path(), std::slice::from_ref(&baseline)).is_ok());
    }

    #[test]
    fn startup_guard_excludes_updates_until_capture_finishes() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        let baseline = ww::cell::mount::Mount {
            source: root.join("fhs").to_str().unwrap().into(),
            target: ww::cell::image::GuestTarget::root(),
        };
        assert!(startup_guard_at(home.path(), std::slice::from_ref(&baseline)).is_err());
        let mut alias = baseline.clone();
        alias.source = root.join("fhs/../fhs").to_str().unwrap().into();
        assert!(startup_guard_at(home.path(), std::slice::from_ref(&alias)).is_err());
        recover_image(&root, false).unwrap();
        let guard = startup_guard_at(home.path(), std::slice::from_ref(&baseline))
            .unwrap()
            .unwrap();
        let mutation = MutationLock::acquire(home.path()).unwrap();
        assert!(mutation.exclusive_fhs().is_err());
        let second_reader = startup_guard_at(home.path(), std::slice::from_ref(&baseline)).unwrap();
        drop(guard);
        assert!(mutation.exclusive_fhs().is_err());
        drop(second_reader);
        let writer = mutation.exclusive_fhs().unwrap();
        assert!(startup_guard_at(home.path(), std::slice::from_ref(&baseline)).is_err());
        drop(writer);
        assert!(startup_guard_at(home.path(), std::slice::from_ref(&baseline)).is_ok());
    }

    #[test]
    fn managed_startup_rejects_pending_image_but_ignores_native_journal_without_receipt() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        durable::remove(&root.join("installation.json")).unwrap();
        let baseline = ww::cell::mount::Mount {
            source: root.join("fhs").to_str().unwrap().into(),
            target: ww::cell::image::GuestTarget::root(),
        };
        assert!(startup_guard_at(home.path(), std::slice::from_ref(&baseline)).is_err());
        assert!(recover_image(&root, false).is_err());
        durable::remove(&root.join("image-update.json")).unwrap();
        durable::write_record(&root.join("host-upgrade.json"), b"pending").unwrap();
        assert!(
            startup_guard_at(home.path(), std::slice::from_ref(&baseline))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn explicit_local_mounts_and_ancestors_hold_managed_fhs_capture_guard() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        for source in [
            root.clone(),
            root.join("fhs"),
            root.join("fhs/boot/kernel.wasm"),
        ] {
            let mounts = [ww::cell::mount::Mount {
                source: source.to_str().unwrap().into(),
                target: ww::cell::image::GuestTarget::root(),
            }];
            let reader = startup_guard_at(home.path(), &mounts).unwrap().unwrap();
            let mutation = MutationLock::acquire(home.path()).unwrap();
            assert!(mutation.exclusive_fhs().is_err());
            drop(reader);
            assert!(mutation.exclusive_fhs().is_ok());
        }
    }

    #[test]
    fn external_baseline_does_not_require_a_managed_fhs() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        let external = home.path().join("external-fhs");
        std::fs::rename(root.join("fhs"), &external).unwrap();
        let baseline = ww::cell::mount::Mount {
            source: external.to_str().unwrap().into(),
            target: ww::cell::image::GuestTarget::root(),
        };
        assert!(
            startup_guard_at(home.path(), std::slice::from_ref(&baseline))
                .unwrap()
                .is_none()
        );
    }

    fn absent_service(
        lock: &MutationLock,
        check: bool,
    ) -> Result<super::super::daemon_cmd::RemovalReport> {
        Ok(super::super::daemon_cmd::RemovalReport {
            changed: false,
            checked: check,
            path: service_path(lock.home()),
            backup: None,
            registered: false,
            running: false,
            enabled: false,
        })
    }

    #[test]
    fn uninstall_archives_old_native_generation_before_reinstallation() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        atomic_write(&root.join(EXECUTABLE), b"legacy", true).unwrap();
        let retained = b"retained historical native generation";
        durable::write_record(&root.join("host-upgrade-retained.json"), retained).unwrap();
        let store = root.join("bin/.ww-host-upgrade");
        std::fs::create_dir(&store).unwrap();
        std::fs::write(store.join("retained-executable"), b"preserved rollback").unwrap();
        let lock = MutationLock::acquire(home.path()).unwrap();
        uninstall_with(&lock, false, absent_service).unwrap();
        assert!(!root.join("host-upgrade-retained.json").exists());
        assert_eq!(
            std::fs::read(root.join(format!(
                "uninstalled-native-retention-{}.json",
                digest(retained)
            )))
            .unwrap(),
            retained
        );
        assert_eq!(
            std::fs::read(store.join("retained-executable")).unwrap(),
            b"preserved rollback"
        );
        assert!(Receipt::read(&root).unwrap().is_none());
        // Retry cannot replace the archived evidence or restore active metadata.
        uninstall_with(&lock, false, absent_service).unwrap();
        assert!(!root.join("host-upgrade-retained.json").exists());
    }

    #[test]
    fn software_removal_preserves_state_unknown_files_and_retry_evidence() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        atomic_write(&root.join(EXECUTABLE), b"legacy", true).unwrap();
        atomic_write(
            &root.join("fhs/custom.wasm"),
            b"unknown operator content",
            false,
        )
        .unwrap();
        let lock = MutationLock::acquire(home.path()).unwrap();
        uninstall_with(&lock, true, absent_service).unwrap();
        assert!(root.join(EXECUTABLE).exists());
        uninstall_with(&lock, false, absent_service).unwrap();
        for path in SOFTWARE {
            assert!(!root.join(path).exists());
        }
        assert!(!root.join("installation.json").exists());
        assert!(root.join("uninstalled-software.json").exists());
        assert_eq!(
            std::fs::read(root.join("fhs/custom.wasm")).unwrap(),
            b"unknown operator content"
        );
        assert_eq!(
            std::fs::read(root.join("identity")).unwrap(),
            b"private identity sentinel"
        );
        assert_eq!(
            std::fs::read(root.join("etc/ns/ww")).unwrap(),
            b"operator namespace sentinel"
        );
        assert_eq!(
            std::fs::read(root.join("ipns-watermark")).unwrap(),
            b"authoritative state sentinel"
        );
        assert!(uninstall_with(&lock, false, absent_service)
            .unwrap()
            .changed_paths
            .is_empty());
    }

    #[test]
    fn removal_failure_retains_the_executable_for_retry() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        atomic_write(&root.join(EXECUTABLE), b"legacy", true).unwrap();
        let lock = MutationLock::acquire(home.path()).unwrap();
        let boot = root.join("fhs/boot");
        std::fs::set_permissions(&boot, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = uninstall_with(&lock, false, absent_service);
        std::fs::set_permissions(&boot, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert!(!root.join(SOFTWARE[2]).exists());
        assert_eq!(std::fs::read(root.join(EXECUTABLE)).unwrap(), b"legacy");
        uninstall_with(&lock, false, absent_service).unwrap();
        assert!(!root.join(EXECUTABLE).exists());
    }

    #[test]
    fn removal_validates_locator_before_service_effects() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        atomic_write(&root.join(EXECUTABLE), b"legacy", true).unwrap();
        std::os::unix::fs::symlink(root.join("identity"), root.join("installed-release.json"))
            .unwrap();
        let lock = MutationLock::acquire(home.path()).unwrap();
        assert!(uninstall_with(&lock, false, |_, _| panic!(
            "invalid locator must refuse before lifecycle mutation"
        ))
        .is_err());
        assert!(root.join(EXECUTABLE).exists());
    }

    #[test]
    fn repeat_install_preserves_accepted_locator_for_equivalent_release() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let release = |byte| {
            cid::Cid::new_v1(
                0x70,
                cid::multihash::Multihash::wrap(0x12, &[byte; 32]).unwrap(),
            )
            .to_string()
        };
        let accepted = release(1);
        let selected = release(2);
        let bytes = serde_json::to_vec(&upgrade_cmd::InstalledRelease {
            version: 1,
            release: accepted.clone(),
        })
        .unwrap();
        std::fs::write(root.join("installed-release.json"), &bytes).unwrap();
        assert_eq!(
            installation_release(root, true, Some(selected.clone())).unwrap(),
            Some(accepted)
        );
        assert_eq!(
            std::fs::read(root.join("installed-release.json")).unwrap(),
            bytes
        );
        assert_eq!(
            installation_release(root, false, Some(selected.clone())).unwrap(),
            Some(selected)
        );
        std::fs::remove_file(root.join("installed-release.json")).unwrap();
        assert!(installation_release(root, true, Some(release(3)))
            .unwrap()
            .is_none());
    }

    #[test]
    fn receipt_migration_retains_legacy_provenance_and_original_bytes() {
        let (home, mut before, _) = fixture();
        let root = home.path().join(".ww");
        before.version = 1;
        let original = before.encode().unwrap();
        let scoped = migrate(&root, &before).unwrap();
        assert_eq!(scoped.version, 2);
        assert_eq!(scoped.hashes, before.hashes);
        assert_eq!(
            std::fs::read(root.join("installation-v1.json")).unwrap(),
            original
        );
        let json: serde_json::Value = serde_json::from_slice(&scoped.encode().unwrap()).unwrap();
        assert_eq!(json["legacy"]["namespace"], before.hashes[3]);
        assert_eq!(json["fhs"]["kernel"], before.hashes[1]);
        before.complete = false;
        assert!(migrate(&root, &before).is_err());
    }

    #[test]
    fn recovery_refuses_symlinked_store_and_identity_creation_never_overwrites() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        let moved = root.join("retained-store");
        std::fs::rename(root.join(".fhs-recovery"), &moved).unwrap();
        std::os::unix::fs::symlink(&moved, root.join(".fhs-recovery")).unwrap();
        assert!(recover_image(&root, false).is_err());
        let identity = root.join("identity");
        assert!(persist_identity(&identity, &ww::keys::generate().unwrap()).is_err());
        assert_eq!(
            std::fs::read(identity).unwrap(),
            b"private identity sentinel"
        );
    }

    #[test]
    fn glia_shim_is_absolute_regular_forwarder_without_path_lookup() {
        let home = Path::new("/tmp/home 'quote\" $space");
        let bytes = glia_shim_bytes(home).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.starts_with("#!/bin/sh\n"));
        assert!(
            text.contains("ww='/tmp/home '\\''quote\" $space/.ww/bin/ww'\n"),
            "{text}"
        );
        assert!(text.contains("exec \"$ww\" glia \"$@\"\n"), "{text}");
        assert!(text.contains(">&2\n"), "{text}");
        assert!(!text.contains("PATH"));
        assert!(!text.contains("command -v"));
        let unusual = glia_shim_bytes(Path::new("/tmp/home\nline\u{1}")).unwrap();
        let unusual = std::str::from_utf8(&unusual).unwrap();
        let diagnostic = unusual
            .lines()
            .find(|line| line.contains("glia: installed ww is missing"))
            .unwrap();
        assert!(diagnostic.contains("\\nline\\u{1}"), "{diagnostic}");
        assert!(!diagnostic.chars().any(char::is_control), "{diagnostic}");
        let long = glia_shim_bytes(Path::new(&format!("/tmp/{}", "a".repeat(4096)))).unwrap();
        let long = std::str::from_utf8(&long).unwrap();
        let diagnostic = long
            .lines()
            .find(|line| line.contains("glia: installed ww is missing"))
            .unwrap();
        assert!(diagnostic.contains("..."), "{diagnostic}");
        assert!(diagnostic.len() <= 600, "{}", diagnostic.len());
        assert!(!diagnostic.chars().any(char::is_control), "{diagnostic}");
    }

    #[test]
    fn glia_shim_missing_host_diagnostic_is_single_line_and_bounded() {
        use std::os::unix::fs::PermissionsExt;
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home\nwith\u{1}control");
        std::fs::create_dir(&home).unwrap();
        let home = home.canonicalize().unwrap();
        ensure_glia_shim(&home, true).unwrap();
        let shim = home.join(".ww/bin/glia");
        assert_eq!(
            std::fs::metadata(&shim).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let output = std::process::Command::new(&shim)
            .args(["compile", "--help"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(127));
        assert!(output.stdout.is_empty(), "{:?}", output.stdout);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.matches('\n').count(), 1, "{stderr:?}");
        let line = stderr.strip_suffix('\n').unwrap();
        assert!(!line.chars().any(char::is_control), "{line:?}");
        assert!(line.contains("\\nwith\\u{1}control"), "{line:?}");
        assert!(line.len() <= 600, "{}", line.len());
    }

    #[test]
    fn shim_ownership_rejects_hardlinks() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let path = home.join(".ww/bin/glia");
        let expected = glia_shim_bytes(&home).unwrap();
        atomic_write(&path, &expected, true).unwrap();
        let alias = home.join(".ww/bin/glia-alias");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(shim_requires_write(&path, &expected).is_err());
        assert!(shim_present(&path, &expected).is_err());
        assert_eq!(std::fs::read(&alias).unwrap(), expected);
        std::fs::remove_file(&alias).unwrap();
        assert!(!shim_requires_write(&path, &expected).unwrap());
    }

    #[test]
    fn shim_ownership_requires_exact_regular_bytes_and_executable_mode() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let path = home.join(".ww/bin/glia");
        let expected = glia_shim_bytes(&home).unwrap();
        assert!(shim_requires_write(&path, &expected).unwrap());
        assert!(!shim_present(&path, &expected).unwrap());
        atomic_write(&path, &expected, true).unwrap();
        assert!(!shim_requires_write(&path, &expected).unwrap());
        assert!(shim_present(&path, &expected).unwrap());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o755
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(shim_requires_write(&path, &expected).unwrap());
        std::fs::write(&path, b"operator content").unwrap();
        let error = shim_requires_write(&path, &expected).unwrap_err();
        assert!(error
            .to_string()
            .contains("unrecognized or altered installation file"));
        assert_eq!(std::fs::read(&path).unwrap(), b"operator content");
        std::fs::remove_file(&path).unwrap();
        let outside = home.join("operator-ww");
        std::fs::write(&outside, b"operator").unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(shim_requires_write(&path, &expected).is_err());
        assert!(shim_present(&path, &expected).is_err());
        assert!(path.is_symlink());
        assert_eq!(std::fs::read(outside).unwrap(), b"operator");
    }

    #[test]
    fn uninstall_removes_owned_glia_shim_and_refuses_altered_or_symlinked_shim() {
        let (home, _, _) = fixture();
        let root = home.path().join(".ww");
        recover_image(&root, false).unwrap();
        atomic_write(&root.join(EXECUTABLE), b"legacy", true).unwrap();
        let expected = glia_shim_bytes(home.path()).unwrap();
        atomic_write(&root.join(GLIA_SHIM), &expected, true).unwrap();
        let unrelated = root.join("bin/other");
        atomic_write(&unrelated, b"operator data", false).unwrap();
        let lock = MutationLock::acquire(home.path()).unwrap();
        let checked = uninstall_with(&lock, true, absent_service).unwrap();
        assert!(checked.changed_paths.contains(&root.join(GLIA_SHIM)));
        assert!(root.join(GLIA_SHIM).exists());
        uninstall_with(&lock, false, absent_service).unwrap();
        assert!(!root.join(GLIA_SHIM).exists());
        assert!(!root.join(EXECUTABLE).exists());
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"operator data");

        for symlink in [false, true] {
            let (home, _, _) = fixture();
            let root = home.path().join(".ww");
            recover_image(&root, false).unwrap();
            atomic_write(&root.join(EXECUTABLE), b"legacy", true).unwrap();
            let shim_path = root.join(GLIA_SHIM);
            let outside = home.path().join("operator-target");
            std::fs::write(&outside, b"operator target").unwrap();
            if symlink {
                std::os::unix::fs::symlink(&outside, &shim_path).unwrap();
            } else {
                atomic_write(&shim_path, b"altered shim", true).unwrap();
            }
            let lock = MutationLock::acquire(home.path()).unwrap();
            assert!(uninstall_with(&lock, false, absent_service).is_err());
            assert!(root.join(EXECUTABLE).exists());
            if symlink {
                assert!(shim_path.is_symlink());
            } else {
                assert_eq!(std::fs::read(&shim_path).unwrap(), b"altered shim");
            }
            assert_eq!(std::fs::read(&outside).unwrap(), b"operator target");
        }
    }
}
