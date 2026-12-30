//! OCI spec construction, per-Cell overlay mounts, and libcontainer lifecycle.

use anyhow::{anyhow, bail, Context, Result};
use libcontainer::container::builder::ContainerBuilder;
use libcontainer::container::Container;
use libcontainer::signal::Signal as YoukiSignal;
use libcontainer::syscall::syscall::SyscallType;
use serde_json::{json, Value};
use std::ffi::CString;
use std::fs;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

fn sigkill() -> YoukiSignal {
    YoukiSignal::try_from("SIGKILL").expect("SIGKILL is a valid signal")
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub memory_bytes: u64,
    pub pids_max: u64,
    pub cpu_quota_micros: u64,
    pub cpu_period_micros: u64,
    pub nofile: u64,
    pub wall_millis: u64,
}

#[derive(Clone, Debug)]
pub struct SpecConfig {
    pub rootfs: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub cwd: String,
    pub host_uid: u32,
    pub host_gid: u32,
    pub limits: Limits,
    pub adapter_dir: PathBuf,
    /// Absolute cgroup2 path relative to /sys/fs/cgroup, for example
    /// `/user.slice/user-501.slice/user@501.service/wwc-123-0`.
    pub cgroups_path: String,
}

/// A per-Cell filesystem root mounted in the supervisor's mount namespace.
pub struct RootMount {
    base_dir: PathBuf,
    merged: PathBuf,
}

impl RootMount {
    pub fn private_tmpfs(base_dir: PathBuf) -> Result<Self> {
        fs::create_dir(&base_dir)?;
        let merged = base_dir.join("merged");
        fs::create_dir(&merged)?;
        let target = CString::new(merged.as_os_str().as_bytes())?;
        // SAFETY: target and mount strings remain live through the syscall.
        if unsafe {
            libc::mount(
                c"tmpfs".as_ptr(),
                target.as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                c"size=2560m,nr_inodes=131072,mode=0755".as_ptr().cast(),
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error()).context("mount Cell tmpfs");
        }
        Ok(Self { base_dir, merged })
    }

    pub fn merged(&self) -> &Path {
        &self.merged
    }

    pub fn cleanup(&self) -> Result<()> {
        if self.merged.try_exists()? {
            let target = CString::new(self.merged.as_os_str().as_bytes())?;
            // Lazy detach would hide a busy mount from post-cleanup inspection.
            // SAFETY: target owns the terminated path for the duration of the call.
            if unsafe { libc::umount2(target.as_ptr(), libc::UMOUNT_NOFOLLOW) } != 0 {
                return Err(std::io::Error::last_os_error()).context("unmount Cell root");
            }
        }
        if self.base_dir.try_exists()? {
            fs::remove_dir_all(&self.base_dir).context("remove Cell root files")?;
        }
        verify_absent(&self.base_dir)
    }
}

impl Drop for RootMount {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn base_mounts() -> Vec<Value> {
    vec![
        json!({"destination": "/proc", "type": "proc", "source": "proc"}),
        json!({"destination": "/dev", "type": "tmpfs", "source": "tmpfs",
               "options": ["nosuid", "strictatime", "mode=755", "size=65536k"]}),
        json!({"destination": "/dev/pts", "type": "devpts", "source": "devpts",
               "options": ["nosuid", "noexec", "newinstance", "ptmxmode=0666", "mode=0620"]}),
        json!({"destination": "/dev/shm", "type": "tmpfs", "source": "shm",
               "options": ["nosuid", "noexec", "nodev", "mode=1777", "size=65536k"]}),
        json!({"destination": "/dev/mqueue", "type": "mqueue", "source": "mqueue",
               "options": ["nosuid", "noexec", "nodev"]}),
        // A private mount point for cgroup2. No host sysfs metadata.
        json!({"destination": "/sys", "type": "tmpfs", "source": "tmpfs",
               "options": ["nosuid", "noexec", "nodev", "mode=0755", "size=1m"]}),
        json!({"destination": "/sys/fs/cgroup", "type": "cgroup", "source": "cgroup",
               "options": ["nosuid", "noexec", "nodev", "relatime", "ro"]}),
        // A private writable /tmp independent of the shared image lower layer.
        json!({"destination": "/tmp", "type": "tmpfs", "source": "tmpfs",
               "options": ["nosuid", "nodev", "mode=1777", "size=256m"]}),
    ]
}

const MASKED_PATHS: &[&str] = &[
    "/proc/acpi",
    "/proc/asound",
    "/proc/kcore",
    "/proc/keys",
    "/proc/latency_stats",
    "/proc/timer_list",
    "/proc/timer_stats",
    "/proc/sched_debug",
    "/proc/scsi",
    "/sys/firmware",
    "/sys/devices/virtual/powercap",
];

const READONLY_PATHS: &[&str] = &[
    "/proc/bus",
    "/proc/fs",
    "/proc/irq",
    "/proc/sys",
    "/proc/sysrq-trigger",
];

/// Baseline native-Cell seccomp policy: allow normal computation and return
/// EPERM for administration, kernel-module, tracing, keyring, and namespace
/// syscalls that a Cell must not use. It is not a complete runc profile.
fn seccomp_profile() -> Value {
    let denied = [
        "acct",
        "add_key",
        "adjtimex",
        "bpf",
        "chroot",
        "clock_adjtime",
        "clock_settime",
        "delete_module",
        "finit_module",
        "init_module",
        "kexec_file_load",
        "kexec_load",
        "keyctl",
        "mknod",
        "mknodat",
        "mount",
        "name_to_handle_at",
        "open_by_handle_at",
        "perf_event_open",
        "personality",
        "pivot_root",
        "ptrace",
        "quotactl",
        "reboot",
        "request_key",
        "setns",
        "settimeofday",
        "swapoff",
        "swapon",
        "syslog",
        "umount2",
        "unshare",
        "userfaultfd",
        "vhangup",
    ];
    let mut profile = json!({
        "defaultAction": "SCMP_ACT_ALLOW",
        "architectures": ["SCMP_ARCH_AARCH64"],
        "syscalls": [{
            "names": denied.to_vec(),
            "action": "SCMP_ACT_ERRNO",
            "errnoRet": 1
        }]
    });
    // On arm64 clone flags are argument zero. Seccomp cannot inspect the
    // struct passed to clone3. ENOSYS lets libc retry with filtered clone.
    let rules = profile["syscalls"].as_array_mut().unwrap();
    rules.push(json!({
        "names": ["clone"], "action": "SCMP_ACT_ERRNO", "errnoRet": libc::EPERM,
        "args": [{"index": 0, "op": "SCMP_CMP_MASKED_EQ",
                  "value": libc::CLONE_NEWUSER, "valueTwo": libc::CLONE_NEWUSER}]
    }));
    rules.push(json!({
        "names": ["clone3"], "action": "SCMP_ACT_ERRNO", "errnoRet": libc::ENOSYS
    }));
    profile
}

fn build_config_json(cfg: &SpecConfig, userns: Option<&fs::File>) -> Result<Value> {
    let rootfs = fs::canonicalize(&cfg.rootfs)
        .with_context(|| format!("canonicalize rootfs {}", cfg.rootfs.display()))?;
    if cfg.args.is_empty() {
        bail!("container args must not be empty");
    }
    if cfg.args.iter().any(|a| a.contains('\0')) {
        bail!("container arg contains NUL");
    }
    if cfg.env.iter().any(|e| !e.contains('=') || e.contains('\0')) {
        bail!("container environment entries must be KEY=VALUE without NUL");
    }
    if cfg.cwd.contains('\0') {
        bail!("cwd contains NUL");
    }
    if !cfg.cgroups_path.starts_with('/') || cfg.cgroups_path.split('/').any(|c| c == "..") {
        bail!(
            "cgroupsPath must be absolute without '..': {:?}",
            cfg.cgroups_path
        );
    }

    let mut mounts = base_mounts();
    // The operator's adapter is the only bind. A workspace would need a
    // separate held lease with verified ownership, target, mode and quota.
    let adapter = &cfg.adapter_dir;
    mounts.push(json!({
        "destination": "/opt/ww",
        "type": "bind",
        "source": adapter,
        "options": ["bind", "nosuid", "nodev", "ro"],
    }));

    let mut process = serde_json::Map::new();
    process.insert("terminal".into(), json!(false));
    process.insert("user".into(), json!({"uid": 0, "gid": 0}));
    process.insert("args".into(), json!(cfg.args));
    process.insert("env".into(), json!(cfg.env));
    process.insert("cwd".into(), json!(cfg.cwd));
    process.insert(
        "capabilities".into(),
        json!({"ambient": [], "bounding": [], "effective": [], "inheritable": [], "permitted": []}),
    );
    process.insert("noNewPrivileges".into(), json!(true));
    if cfg.limits.nofile > 0 {
        process.insert(
            "rlimits".into(),
            json!([{
                "type": "RLIMIT_NOFILE",
                "soft": cfg.limits.nofile,
                "hard": cfg.limits.nofile,
            }]),
        );
    }

    let mut linux = serde_json::Map::new();
    let mut namespaces: Vec<_> = ["pid", "network", "ipc", "uts", "mount", "cgroup"]
        .into_iter()
        .map(|t| json!({"type":t}))
        .collect();
    if let Some(fd) = userns {
        // Youki opens this inherited, close-on-exec fd before setns.
        namespaces.push(json!({"type":"user","path":format!("/proc/self/fd/{}",fd.as_raw_fd())}));
    } else {
        namespaces.push(json!({"type":"user"}));
        linux.insert(
            "uidMappings".into(),
            json!([{"containerID": 0, "hostID": cfg.host_uid, "size": crate::idmap::IDS}]),
        );
        linux.insert(
            "gidMappings".into(),
            json!([{"containerID": 0, "hostID": cfg.host_gid, "size": crate::idmap::IDS}]),
        );
    }
    linux.insert("namespaces".into(), Value::Array(namespaces));
    linux.insert("maskedPaths".into(), json!(MASKED_PATHS));
    linux.insert("readonlyPaths".into(), json!(READONLY_PATHS));
    linux.insert("cgroupsPath".into(), json!(cfg.cgroups_path));
    linux.insert("seccomp".into(), seccomp_profile());

    let mut resources = serde_json::Map::new();
    if cfg.limits.memory_bytes > 0 {
        // OCI memory.swap is the combined memory+swap ceiling. Setting it
        // equal to the memory limit disables swap so memory.max is a hard
        // ceiling even on hosts with swap enabled.
        resources.insert(
            "memory".into(),
            json!({
                "limit": cfg.limits.memory_bytes,
                "swap": cfg.limits.memory_bytes,
            }),
        );
    }
    if cfg.limits.pids_max > 0 {
        resources.insert("pids".into(), json!({"limit": cfg.limits.pids_max}));
    }
    if cfg.limits.cpu_quota_micros > 0 && cfg.limits.cpu_period_micros > 0 {
        resources.insert(
            "cpu".into(),
            json!({
                "quota": cfg.limits.cpu_quota_micros,
                "period": cfg.limits.cpu_period_micros,
            }),
        );
    }
    if !resources.is_empty() {
        linux.insert("resources".into(), Value::Object(resources));
    }

    let spec = json!({
        "ociVersion": "1.0.2",
        "process": Value::Object(process),
        "root": {"path": rootfs, "readonly": false},
        "hostname": "native-cell",
        "mounts": mounts,
        "linux": Value::Object(linux),
    });
    Ok(spec)
}

pub struct ContainerHandle {
    id: String,
    pid: i32,
    bundle_dir: PathBuf,
    state_dir: PathBuf,
    cgroup: PathBuf,
    container: Option<Container>,
    overlay: Option<RootMount>,
}

impl ContainerHandle {
    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn start(&mut self) -> Result<()> {
        let container = self
            .container
            .as_mut()
            .ok_or_else(|| anyhow!("container already deleted"))?;
        container
            .start()
            .map_err(|e| anyhow!("libcontainer start: {e}"))
    }

    /// Prefer the atomic v2 operation. Youki can also signal individual
    /// processes if the delegated kernel lacks cgroup.kill.
    pub fn kill_all(&mut self) -> (crate::diagnostics::Kill, Result<()>) {
        use crate::diagnostics::Kill;
        let mut outcome = Kill {
            cgroup_errno: None,
            fallback_ok: None,
            ok: true,
        };
        let Some(container) = self.container.as_mut() else {
            return (outcome, Ok(()));
        };
        let result = fs::write(self.cgroup.join("cgroup.kill"), b"1").or_else(|err| {
            outcome.cgroup_errno = err.raw_os_error();
            let result = container
                .kill(sigkill(), true)
                .map_err(|e| anyhow!("cgroup.kill: {err}, libcontainer kill(all): {e}"));
            outcome.fallback_ok = Some(result.is_ok());
            result
        });
        outcome.ok = result.is_ok();
        (outcome, result)
    }

    pub fn cgroup(&self) -> &Path {
        &self.cgroup
    }

    pub fn empty(&self) -> Result<bool> {
        let events = fs::read_to_string(self.cgroup.join("cgroup.events"))
            .context("read Cell cgroup.events")?;
        let procs = fs::read_to_string(self.cgroup.join("cgroup.procs"))
            .context("read Cell cgroup.procs")?;
        cgroup_empty(&events, &procs)
    }

    /// Youki can return success when its config is missing. Require independent
    /// absence checks before acknowledging cleanup to the Process observer.
    pub fn delete(&mut self) -> Result<()> {
        if let Some(container) = self.container.as_mut() {
            container
                .delete(true)
                .map_err(|e| anyhow!("libcontainer delete: {e}"))?;
            self.container = None;
        }
        verify_absent(&self.cgroup)?;
        verify_absent(&self.state_dir)?;
        if let Some(overlay) = self.overlay.take() {
            overlay.cleanup()?;
        }
        if self.bundle_dir.try_exists()? {
            fs::remove_dir_all(&self.bundle_dir).context("remove Cell bundle")?;
        }
        verify_absent(&self.bundle_dir)
    }
}

fn verify_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("inspect {}", path.display())),
        Ok(_) => bail!("unexpected residual state: {}", path.display()),
    }
}

fn cgroup_empty(events: &str, procs: &str) -> Result<bool> {
    // populated includes descendants. cgroup.procs covers direct membership.
    match events
        .lines()
        .find_map(|line| line.strip_prefix("populated "))
    {
        Some("0") => Ok(procs.trim().is_empty()),
        Some("1") => Ok(false),
        _ => bail!("missing or invalid cgroup population"),
    }
}

pub fn create_container(
    id: &str,
    containers_root: &Path,
    bundle_dir: &Path,
    cfg: &SpecConfig,
    [stdin, stdout, stderr]: [OwnedFd; 3],
    overlay: RootMount,
) -> Result<ContainerHandle> {
    let userns = crate::userns::split_namespace()?;
    let config = build_config_json(cfg, userns.as_ref())?;
    let cgroup = Path::new("/sys/fs/cgroup").join(cfg.cgroups_path.trim_start_matches('/'));
    let state_dir = containers_root.join(id);
    verify_absent(&cgroup)?;
    verify_absent(&state_dir)?;
    fs::create_dir(bundle_dir).context("allocate new Cell bundle")?;
    let result = (|| {
        fs::write(bundle_dir.join("config.json"), serde_json::to_vec(&config)?)
            .context("write Cell config")?;
        let builder = ContainerBuilder::new(id.to_string(), SyscallType::default())
            .with_root_path(containers_root)?
            // fd 3 carries the private adapter status.
            .with_preserved_fds(1)
            .with_stdin(stdin)
            .with_stdout(stdout)
            .with_stderr(stderr);
        // The cgroupsPath is absolute, so libcgroups selects the ordinary cgroup
        // v2 manager regardless of this flag and regardless of a user namespace.
        let init = builder
            .as_init(bundle_dir)
            .with_systemd(false)
            .with_detach(true);
        let (mut container, _foreground_pty) = init
            .build()
            .map_err(|err| anyhow!("libcontainer build container {id}: {err}"))?;
        let Some(pid) = container.pid().map(|p| p.as_raw()) else {
            container
                .delete(true)
                .map_err(|err| anyhow!("delete pidless container: {err}"))?;
            bail!("libcontainer returned no container pid");
        };
        Ok((container, pid))
    })();
    let (container, pid) = match result {
        Ok(pair) => pair,
        Err(err) => {
            // Never remove unverified runtime state recursively on a partial
            // create. Preserve it for recovery and return an admission error.
            let cleanup = (|| -> Result<()> {
                if cgroup.try_exists()? {
                    fs::write(cgroup.join("cgroup.kill"), b"1")?;
                    fs::remove_dir(&cgroup)?;
                }
                overlay.cleanup()?;
                fs::remove_dir_all(bundle_dir)?;
                verify_absent(&state_dir)
            })();
            if let Err(cleanup_err) = cleanup {
                return Err(err.context(format!("partial create cleanup failed: {cleanup_err:#}")));
            }
            return Err(err);
        }
    };
    Ok(ContainerHandle {
        id: id.to_string(),
        pid,
        bundle_dir: bundle_dir.to_path_buf(),
        state_dir,
        cgroup,
        container: Some(container),
        overlay: Some(overlay),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_requires_both_empty_membership_and_an_empty_subtree() {
        assert!(cgroup_empty("populated 0\nfrozen 0\n", "").unwrap());
        assert!(!cgroup_empty("populated 1\n", "").unwrap());
        assert!(!cgroup_empty("populated 0\n", "42\n").unwrap());
        assert!(cgroup_empty("frozen 0\n", "").is_err());
        assert!(cgroup_empty("populated ?\n", "").is_err());
    }
}
