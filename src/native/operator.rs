//! An operator profile lives outside the mounted FHS. Its only guest-visible
//! fields are the policy route and the selected binary manifest identity.
use super::{sha256, Job, Limits};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    os::unix::{fs::MetadataExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Semaphore;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Route {
    Runtime,
    Direct,
    Once,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    route: Route,
    reference: String,
    manifest_digest: String,
    config_digest: String,
    argv: Vec<String>,
    limits: Limits,
    state: PathBuf,
    store: PathBuf,
    fhs: PathBuf,
    cache: PathBuf,
    inventory_sha256: String,
    supervisor_sha256: String,
    adapter_sha256: String,
    archive_sha256: String,
    #[cfg(target_os = "linux")]
    cgroup_base: String,
    #[cfg(target_os = "macos")]
    domain: String,
}

/// Immutable approval and one reservation shared by every generation.
pub struct Operator {
    profile: Profile,
    pub(crate) job: Job,
    pub(super) slot: Arc<Semaphore>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    assets: ww_native_macos_assets::LinuxAssets,
}

fn private(meta: &std::fs::Metadata, mode: u32) -> bool {
    // SAFETY: geteuid has no arguments.
    meta.mode() & 0o7777 == mode && meta.uid() == unsafe { libc::geteuid() }
}

fn pin(s: &str) -> Result<[u8; 32]> {
    ensure!(sha256(s), "expected 64 lowercase SHA-256 digits");
    let mut bytes = [0; 32];
    hex::decode_to_slice(s, &mut bytes)?;
    Ok(bytes)
}

impl Profile {
    fn read(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "use an absolute native profile path");
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .context("open native profile")?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && private(&meta, 0o600) && meta.len() <= 65536,
            "native profile must be an owned mode 0600 regular file up to 64 KiB"
        );
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 65536, "oversized native profile");
        serde_json::from_slice(&bytes).context("parse native profile")
    }

    fn validate(&self) -> Result<Job> {
        for s in [
            &self.inventory_sha256,
            &self.supervisor_sha256,
            &self.archive_sha256,
            &self.adapter_sha256,
        ] {
            pin(s)?;
        }
        #[cfg(target_os = "macos")]
        pin(&self.domain).context("invalid trust domain")?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        ensure!(
            self.limits.wall_millis <= ww_native_macos_assets::MAX_WALL_MILLIS,
            "macOS native wall_millis exceeds {}",
            ww_native_macos_assets::MAX_WALL_MILLIS
        );
        #[cfg(target_os = "linux")]
        ensure!(
            self.cgroup_base.starts_with('/'),
            "expected absolute cgroup_base"
        );
        for dir in [&self.state, &self.cache, &self.store, &self.fhs] {
            ensure!(
                dir.is_absolute() && dir.symlink_metadata()?.is_dir(),
                "expected absolute directory {}",
                dir.display()
            );
        }
        for dir in [&self.state, &self.cache] {
            ensure!(
                private(&dir.symlink_metadata()?, 0o700),
                "expected owned mode 0700 directory {}",
                dir.display()
            );
        }
        for entry in std::fs::read_dir(&self.state)
            .with_context(|| format!("inspect native state {}", self.state.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let guest = name.starts_with(".guest-");
            if guest || name.starts_with("cell-") {
                let path = entry.path();
                let empty = !guest
                    && std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir())
                    && std::fs::read_dir(&path)
                        .map(|mut entries| entries.next().is_none())
                        .unwrap_or(false);
                ensure!(
                    empty,
                    "quarantined native state {}; inspect residual processes, cgroups and mounts before reuse",
                    path.display()
                );
            }
        }
        let job = Job::fixed(
            self.reference.clone(),
            self.manifest_digest.clone(),
            self.config_digest.clone(),
            self.adapter_sha256.clone(),
            self.argv.clone(),
            self.limits,
        );
        job.validate()?;
        Ok(job)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn guest(&self) -> Result<ww_native_macos_assets::Guest> {
        Ok(ww_native_macos_assets::Guest {
            fhs: self.fhs.clone(),
            cache: self.cache.clone(),
            state: self.state.clone(),
            store: self.store.clone(),
            console: self
                .state
                .join(format!("console-{}.log", rand::random::<u128>())),
            image: self.reference.clone(),
            domain: self.domain.clone(),
            inventory: pin(&self.inventory_sha256)?,
            supervisor: pin(&self.supervisor_sha256)?,
            adapter: pin(&self.adapter_sha256)?,
            archive: pin(&self.archive_sha256)?,
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn linux(&self) -> Result<ww_native_macos_assets::LinuxAssets> {
        let findings = native_protocol::doctor::check(&self.cgroup_base, false);
        ensure!(
            findings.is_empty(),
            "native prerequisites failed: {}",
            findings
                .iter()
                .map(|f| format!("{} {}", f.code, f.message))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut archive = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.store.join("store.tar"))?;
        let meta = archive.metadata()?;
        ensure!(
            meta.is_file() && (1..=1792 << 20).contains(&meta.len()),
            "invalid native archive"
        );
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 128 << 10];
        loop {
            let count = archive.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        ensure!(
            hex::encode(hash.finalize()) == self.archive_sha256,
            "archive pin mismatch"
        );
        Ok(ww_native_macos_assets::install_linux(
            &self.fhs,
            &self.cache,
            pin(&self.inventory_sha256)?,
            pin(&self.supervisor_sha256)?,
            pin(&self.adapter_sha256)?,
        )?)
    }
}

impl Operator {
    pub(super) fn state(&self) -> &Path {
        &self.profile.state
    }

    /// Verify private operator inputs on a blocking worker, without launching.
    pub async fn load(path: PathBuf) -> Result<Arc<Self>> {
        tokio::task::spawn_blocking(move || Self::open(&path)).await?
    }

    fn open(path: &Path) -> Result<Arc<Self>> {
        ensure!(
            cfg!(target_arch = "aarch64"),
            "native lending requires ARM64"
        );
        let profile = Profile::read(path)?;
        let job = profile.validate()?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        ww_native_macos_assets::verify_guest(&profile.guest()?)
            .context("verify native guest assets")?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let assets = profile.linux().context("verify native Linux inputs")?;
        Ok(Arc::new(Self {
            profile,
            job,
            slot: Arc::new(Semaphore::new(1)),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assets,
        }))
    }

    pub(crate) fn selection(&self) -> Result<String> {
        let route = match self.profile.route {
            Route::Runtime => "runtime",
            Route::Direct => "direct",
            Route::Once => "once",
        };
        Ok(format!(
            "WW_NATIVE_PROFILE={route}:{}",
            hex::encode(self.job.identity()?.to_bytes())
        ))
    }

    pub(crate) fn runtime(&self) -> bool {
        self.profile.route == Route::Runtime
    }

    pub(super) fn once(&self) -> bool {
        self.profile.route == Route::Once
    }

    pub(super) async fn run<F: std::future::Future<Output = Result<()>>>(
        self: Arc<Self>,
        job: Job,
        run: impl FnOnce(super::Allocation) -> F,
    ) -> Result<()> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            use tokio_util::compat::TokioAsyncReadCompatExt;
            let mut guest = self.profile.guest()?;
            if let Some(log) = &job.receipt {
                guest.console = guest.state.join(format!("console-{}.log", log.id));
            }
            ww_native_macos_assets::run_guest(&guest, move |rpc, control| {
                job.run_controlled(rpc.compat(), control, run)
            })
            .await?
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use std::os::unix::fs::PermissionsExt;
            let state = tempfile::Builder::new()
                .permissions(std::fs::Permissions::from_mode(0o700))
                .prefix("cell-")
                .tempdir_in(&self.profile.state)?
                .keep();
            let config = super::launcher::Config {
                supervisor: self.assets.supervisor.clone(),
                cell_binary: self.assets.cell_binary.clone(),
                store: self.profile.store.clone(),
                state_dir: state.clone(),
                image: job.reference.clone(),
                cgroup_base: self.profile.cgroup_base.clone(),
            };
            job.run_linux(
                config,
                self.profile.supervisor_sha256.clone(),
                self.profile.archive_sha256.clone(),
                run,
            )
            .await?;
            // Never recursively delete an uncertain execution tree.
            std::fs::remove_dir(state).context("native state directory not empty")?;
            Ok(())
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = (job, run);
            anyhow::bail!("native lending requires ARM64")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::Trial;
    use serde_json::json;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn template(dir: &Path) -> serde_json::Value {
        let image = Trial::ALPINE;
        let mut profile = json!({
            "route":"runtime",
            "reference":image.reference, "manifest_digest":image.manifest_digest,
            "config_digest":image.config_digest, "argv":["/bin/true"],
            "supervisor_sha256":Trial::SUPERVISOR_SHA256, "adapter_sha256":Trial::ADAPTER_SHA256,
            "archive_sha256":image.store_sha256, "inventory_sha256":"c".repeat(64),
            "state":dir, "cache":dir, "store":dir, "fhs":dir,
            "limits":{"memory_bytes":67108864,"pids_max":16,"cpu_quota_micros":50000,
                "cpu_period_micros":100000,"nofile":128,"wall_millis":10000}
        });
        #[cfg(target_os = "linux")]
        {
            profile["cgroup_base"] = json!("/user.slice/test");
        }
        #[cfg(target_os = "macos")]
        {
            profile["domain"] = json!("d".repeat(64));
        }
        profile
    }

    #[test]
    fn private_profile_rejects_ambiguous_or_unpinned_inputs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profile.json");
        let template = template(dir.path());
        let mode = std::fs::Permissions::from_mode;
        std::fs::set_permissions(dir.path(), mode(0o700))?;
        std::fs::write(&path, template.to_string())?;
        std::fs::set_permissions(&path, mode(0o644))?;
        assert!(Profile::read(&path).is_err());
        std::fs::set_permissions(&path, mode(0o600))?;
        let link = dir.path().join("link");
        symlink(&path, &link)?;
        assert!(Profile::read(&link).is_err());
        let job = Profile::read(&path)?.validate()?;
        assert!(job.fixed_command);
        assert_eq!(job.identity()?, Trial::job().identity()?);
        for (field, invalid) in [
            ("route", json!("both")),
            ("acquire", json!(true)),
            ("argv", json!(["sh"])),
            ("manifest_digest", json!("latest")),
            ("reference", json!("alpine:latest")),
            ("adapter_sha256", json!("A".repeat(64))),
            ("kernel_sha256", json!("a".repeat(64))),
            ("policy_sha256", json!("b".repeat(64))),
            ("cache", json!(".")),
        ] {
            let mut profile = template.clone();
            profile[field] = invalid;
            std::fs::write(&path, profile.to_string())?;
            assert!(
                Profile::read(&path).and_then(|p| p.validate()).is_err(),
                "{field}"
            );
        }
        let mut profile = template;
        profile["limits"]["wall_millis"] = json!(0);
        std::fs::write(&path, profile.to_string())?;
        assert!(Profile::read(&path)?.validate().is_err());
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            profile["limits"]["wall_millis"] = json!(90001);
            std::fs::write(&path, profile.to_string())?;
            assert!(Profile::read(&path)?.validate().is_err());
        }
        profile["limits"]["wall_millis"] = json!(10000);
        std::fs::write(&path, profile.to_string())?;
        let empty = dir.path().join("cell-empty");
        std::fs::create_dir(&empty)?;
        assert!(Profile::read(&path)?.validate().is_ok());
        let stale = dir.path().join("cell-stale");
        std::fs::create_dir(&stale)?;
        std::fs::write(stale.join("state"), b"retained")?;
        let error = Profile::read(&path)?.validate().err().unwrap().to_string();
        assert!(error.contains("quarantined native state"), "{error}");
        std::fs::remove_dir_all(&stale)?;
        let guest = dir.path().join(".guest-stale");
        std::fs::create_dir(&guest)?;
        std::fs::write(guest.join("store.tar"), b"retained")?;
        let error = Profile::read(&path)?.validate().err().unwrap().to_string();
        assert!(error.contains("quarantined native state"), "{error}");
        std::fs::remove_dir_all(&guest)?;
        std::fs::remove_dir(&empty)?;
        std::fs::write(&path, profile.to_string())?;
        Ok(())
    }
}
