//! Linux namespaces, PID 1 mount setup and cgroup v2 admission.
use crate::container::Limits;
use anyhow::{bail, Context, Result};
use std::{ffi::CString, fs, path::Path};
pub(crate) fn is_in_new_userns() -> bool {
    fs::read_to_string("/proc/self/uid_map")
        .map(|text| !text.contains("4294967295"))
        .unwrap_or(false)
}

pub(crate) fn verify_cgroup(cgroups_path: &str, limits: &Limits, init_pid: i32) -> Result<()> {
    let host = Path::new("/sys/fs/cgroup").join(cgroups_path.trim_start_matches('/'));
    if !host.is_dir() {
        bail!(
            "expected cgroup {} was not created; supervisor is not in a writable delegated cgroup",
            host.display()
        );
    }
    let read_value = |name: &str| -> Result<String> {
        fs::read_to_string(host.join(name))
            .map(|s| s.trim().to_string())
            .with_context(|| format!("read {}/{}", host.display(), name))
    };
    if limits.memory_bytes > 0 {
        let max = read_value("memory.max")?;
        if max != limits.memory_bytes.to_string() {
            bail!(
                "cgroup {} memory.max={max:?}, expected {}",
                host.display(),
                limits.memory_bytes
            );
        }
        let swap = read_value("memory.swap.max")?;
        if swap != "0" {
            bail!(
                "cgroup {} memory.swap.max={swap:?}, expected 0",
                host.display()
            );
        }
    }
    if limits.pids_max > 0 {
        let max = read_value("pids.max")?;
        if max != limits.pids_max.to_string() {
            bail!(
                "cgroup {} pids.max={max:?}, expected {}",
                host.display(),
                limits.pids_max
            );
        }
    }
    if limits.cpu_quota_micros > 0 && limits.cpu_period_micros > 0 {
        let max = read_value("cpu.max")?;
        let expected = format!("{} {}", limits.cpu_quota_micros, limits.cpu_period_micros);
        if max != expected {
            bail!(
                "cgroup {} cpu.max={max:?}, expected {expected:?}",
                host.display()
            );
        }
    }
    let limits_text = fs::read_to_string(format!("/proc/{init_pid}/limits"))?;
    let fields = limits_text
        .lines()
        .find_map(|line| line.strip_prefix("Max open files"))
        .context("missing RLIMIT_NOFILE")?
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>();
    let n = limits.nofile.to_string();
    anyhow::ensure!(fields == [n.as_str(), n.as_str()], "RLIMIT_NOFILE mismatch");
    let procs = read_value("cgroup.procs")?;
    if !procs
        .lines()
        .any(|line| line.trim() == init_pid.to_string())
    {
        bail!(
            "container init pid {init_pid} is not in {} (procs: {procs:?})",
            host.join("cgroup.procs").display()
        );
    }
    Ok(())
}

pub(crate) fn resolve_cgroup_base(raw: &str) -> Result<String> {
    let mut base = raw.trim().to_string();
    if !base.starts_with('/') || base.split('/').any(|c| c == "..") {
        bail!("--cgroup-base must be an absolute cgroup v2 path without '..': {base:?}");
    }
    while base.len() > 1 && base.ends_with('/') {
        base.pop();
    }
    let host = Path::new("/sys/fs/cgroup").join(base.trim_start_matches('/'));
    if !host.is_dir() {
        bail!(
            "cgroup base {base:?} is missing at {}; start the supervisor in a delegated writable cgroup or pass --cgroup-base",
            host.display()
        );
    }
    Ok(base)
}

pub(crate) fn validate_cgroup_base(base: &str) -> Result<()> {
    let host = Path::new("/sys/fs/cgroup").join(base.trim_start_matches('/'));
    let controllers = fs::read_to_string(host.join("cgroup.controllers"))
        .with_context(|| format!("read {}/cgroup.controllers", host.display()))?;
    let available: Vec<&str> = controllers.split_whitespace().collect();
    for needed in ["memory", "cpu", "pids"] {
        if !available.contains(&needed) {
            bail!(
                "cgroup base {base:?} lacks controller {needed:?} (available: {available:?}); delegate cgroup v2 controllers",
            );
        }
    }
    let subtree = fs::read_to_string(host.join("cgroup.subtree_control")).unwrap_or_default();
    let missing: Vec<&str> = ["memory", "cpu", "pids"]
        .into_iter()
        .filter(|needed| {
            !subtree
                .split_whitespace()
                .any(|entry| entry.trim_start_matches('+') == *needed)
        })
        .collect();
    if !missing.is_empty() {
        if std::process::id() != 1 {
            bail!("enable {missing:?} in the delegated cgroup before launch");
        }
        let value = format!(
            "{}\n",
            missing
                .iter()
                .map(|c| format!("+{c}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        fs::write(host.join("cgroup.subtree_control"), value).with_context(|| {
            format!(
                "enable controllers {} in {}/cgroup.subtree_control",
                missing.join(","),
                host.display()
            )
        })?;
    }
    let probe = host.join(format!(".ww-native-probe-{}", std::process::id()));
    fs::create_dir(&probe).with_context(|| {
        format!(
            "create cgroup probe {} (cgroup base must be writable by the supervisor)",
            probe.display()
        )
    })?;
    let validation = validate_cgroup_probe(&probe, base);
    let removed = fs::remove_dir(&probe).context("remove cgroup probe");
    validation?;
    removed?;
    Ok(())
}

fn validate_cgroup_probe(probe: &Path, base: &str) -> Result<()> {
    for control in [
        "cgroup.procs",
        "cgroup.events",
        "cgroup.kill",
        "memory.max",
        "memory.swap.max",
        "pids.max",
        "cpu.max",
    ] {
        let path = probe.join(control);
        if !path.try_exists()? {
            bail!(
                "cgroup base {base:?} lacks required control {control} at {}",
                path.display()
            );
        }
    }
    // Exercise the atomic kill operation on the empty probe before any Cell
    // starts. A writable file is not enough if the delegated kernel rejects
    // the operation.
    fs::write(probe.join("cgroup.kill"), b"1")
        .with_context(|| format!("exercise cgroup.kill on {}", probe.display()))?;
    let events =
        fs::read_to_string(probe.join("cgroup.events")).context("read cgroup probe events")?;
    anyhow::ensure!(
        events.lines().any(|line| line == "populated 0"),
        "cgroup probe {} is not empty",
        probe.display()
    );
    let procs =
        fs::read_to_string(probe.join("cgroup.procs")).context("read cgroup probe membership")?;
    anyhow::ensure!(
        procs.trim().is_empty(),
        "cgroup probe {} has unexpected members",
        probe.display()
    );
    Ok(())
}

pub(crate) fn enter_supervisor_namespaces() -> Result<()> {
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        bail!(
            "unshare(CLONE_NEWNS) for overlay mode failed: {}",
            std::io::Error::last_os_error()
        );
    }
    let root = CString::new("/").expect("no NUL");
    if unsafe {
        libc::mount(
            std::ptr::null(),
            root.as_ptr(),
            std::ptr::null(),
            (libc::MS_REC | libc::MS_PRIVATE) as libc::c_ulong,
            std::ptr::null(),
        )
    } != 0
    {
        bail!(
            "make supervisor mount namespace private: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn mount_fs(
    source: &str,
    target: &str,
    fstype: &str,
    flags: libc::c_ulong,
    data: Option<&str>,
    required: bool,
) -> Result<()> {
    fs::create_dir_all(target).with_context(|| format!("create mount point {target}"))?;
    let source_c = CString::new(source).expect("no NUL");
    let target_c = CString::new(target).expect("no NUL");
    let fstype_c = CString::new(fstype).expect("no NUL");
    let data_c = data.map(|d| CString::new(d).expect("no NUL"));
    let data_ptr = data_c
        .as_ref()
        .map(|d| d.as_ptr() as *const libc::c_void)
        .unwrap_or(std::ptr::null());
    let rc = unsafe {
        libc::mount(
            source_c.as_ptr(),
            target_c.as_ptr(),
            fstype_c.as_ptr(),
            flags,
            data_ptr,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EBUSY) {
            return Ok(());
        }
        if required {
            bail!("mount {fstype} on {target}: {err}");
        }
        eprintln!("ww-native-supervisor: optional mount {fstype} on {target} failed: {err}");
    }
    Ok(())
}

pub(crate) fn ensure_pid1_mounts() -> Result<()> {
    if unsafe { libc::getpid() } != 1 {
        return Ok(());
    }
    let nosuid = libc::MS_NOSUID as libc::c_ulong;
    let nodev = libc::MS_NODEV as libc::c_ulong;
    let noexec = libc::MS_NOEXEC as libc::c_ulong;
    for dir in ["/proc", "/sys", "/dev", "/tmp", "/run", "/sys/fs/cgroup"] {
        fs::create_dir_all(dir).with_context(|| format!("create PID 1 mount point {dir}"))?;
    }
    mount_fs("proc", "/proc", "proc", nosuid | nodev | noexec, None, true)?;
    mount_fs(
        "sysfs",
        "/sys",
        "sysfs",
        nosuid | nodev | noexec,
        None,
        true,
    )?;
    let dev_mounted = mount_fs(
        "devtmpfs",
        "/dev",
        "devtmpfs",
        nosuid | noexec,
        Some("mode=0755"),
        false,
    )
    .is_ok()
        && fs::File::open("/dev/null").is_ok();
    if !dev_mounted {
        mount_fs(
            "tmpfs",
            "/dev",
            "tmpfs",
            nosuid | noexec,
            Some("mode=0755"),
            true,
        )?;
        for (name, major, minor) in [
            ("null", 1, 3),
            ("zero", 1, 5),
            ("full", 1, 7),
            ("tty", 5, 0),
            ("random", 1, 8),
            ("urandom", 1, 9),
        ] {
            let path = format!("/dev/{name}");
            if !Path::new(&path).exists() {
                let dev = libc::makedev(major, minor);
                let path_c = CString::new(path.clone()).expect("no NUL");
                if unsafe { libc::mknod(path_c.as_ptr(), libc::S_IFCHR | 0o666, dev) } != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() != Some(libc::EEXIST) {
                        bail!("mknod {path}: {err}");
                    }
                }
            }
        }
    }
    mount_fs(
        "devpts",
        "/dev/pts",
        "devpts",
        nosuid | noexec,
        Some("newinstance,ptmxmode=0666,mode=0620"),
        false,
    )?;
    mount_fs(
        "tmpfs",
        "/dev/shm",
        "tmpfs",
        nosuid | nodev | noexec,
        Some("mode=1777"),
        false,
    )?;
    mount_fs(
        "tmpfs",
        "/tmp",
        "tmpfs",
        nosuid | nodev,
        Some("mode=1777,size=256m"),
        false,
    )?;
    mount_fs(
        "tmpfs",
        "/run",
        "tmpfs",
        nosuid | nodev,
        Some("mode=0755"),
        false,
    )?;
    mount_fs(
        "cgroup2",
        "/sys/fs/cgroup",
        "cgroup2",
        nosuid | nodev | noexec,
        None,
        true,
    )?;
    Ok(())
}

/// The outer namespace is delegated by the launcher. Guest PID 1 already
/// owns its disposable kernel's ID space. Neither path edits host accounts.
pub fn require_mapped_parent(guest: bool) -> Result<()> {
    anyhow::ensure!(
        guest || is_in_new_userns(),
        "ordinary archive launch requires a delegated user namespace"
    );
    for name in ["uid_map", "gid_map"] {
        let map = fs::read_to_string(format!("/proc/self/{name}"))?;
        crate::idmap::identity(&map, false).with_context(|| format!("insufficient {name}"))?;
    }
    // SAFETY: getters have no arguments.
    anyhow::ensure!(
        unsafe { libc::geteuid() == 0 && libc::getegid() == 0 },
        "expected namespace root"
    );
    // Account groups may survive entry into a user namespace. Discard
    // them here, before Youki can disable setgroups in the child namespace.
    // SAFETY: count zero requires no array. This process is single-threaded.
    if unsafe { libc::setgroups(0, std::ptr::null()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("clear supplementary groups");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("ww-cgroup-probe-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        for control in [
            "cgroup.procs",
            "cgroup.events",
            "cgroup.kill",
            "memory.max",
            "memory.swap.max",
            "pids.max",
            "cpu.max",
        ] {
            fs::write(path.join(control), b"").unwrap();
        }
        fs::write(path.join("cgroup.events"), b"populated 0\nfrozen 0\n").unwrap();
        path
    }

    #[test]
    fn probe_accepts_complete_controls_and_reports_missing_ones() {
        let path = probe("complete");
        validate_cgroup_probe(&path, "/delegated").unwrap();
        fs::remove_file(path.join("cgroup.kill")).unwrap();
        let error = validate_cgroup_probe(&path, "/delegated")
            .unwrap_err()
            .to_string();
        assert!(error.contains("cgroup.kill"), "{error}");
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn probe_rejects_populated_or_unexpected_membership() {
        let path = probe("populated");
        fs::write(path.join("cgroup.events"), b"populated 1\n").unwrap();
        assert!(validate_cgroup_probe(&path, "/delegated").is_err());
        fs::write(path.join("cgroup.events"), b"populated 0\n").unwrap();
        fs::write(path.join("cgroup.procs"), b"42\n").unwrap();
        assert!(validate_cgroup_probe(&path, "/delegated").is_err());
        fs::remove_dir_all(path).unwrap();
    }
}
