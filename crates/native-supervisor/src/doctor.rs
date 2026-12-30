//! Host-side prerequisites for the prepared archive launcher. Run on a
//! blocking worker under the Host's startup deadline, never from an RPC
//! reactor. No controller writes, package installs or identity provisioning.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub code: &'static str,
    pub message: String,
}

fn issue(code: &'static str, message: impl Into<String>) -> Finding {
    Finding {
        code,
        message: message.into(),
    }
}

fn first_range(file: &str, uid: u32, name: Option<&str>, primary: u32) -> bool {
    let numeric = uid.to_string();
    for line in file.lines() {
        let mut fields = line.split(':');
        let Some(owner) = fields.next() else { continue };
        if owner != numeric && Some(owner) != name {
            continue;
        }
        let mut next = || fields.next()?.parse::<u32>().ok();
        let (Some(start), Some(count)) = (next(), next()) else {
            return false;
        };
        return fields.next().is_none()
            && start > 0
            && count >= 65536
            && start
                .checked_add(count)
                .is_some_and(|end| !(start..end).contains(&primary));
    }
    false
}

fn controllers(base: &Path, findings: &mut Vec<Finding>) {
    let Ok(all) = fs::read_to_string(base.join("cgroup.controllers")) else {
        findings.push(issue(
            "cgroup.v2",
            "Select an existing, accessible cgroup v2 delegation.",
        ));
        return;
    };
    let enabled = fs::read_to_string(base.join("cgroup.subtree_control")).unwrap_or_default();
    for (name, code) in [
        ("cpu", "cgroup.cpu"),
        ("memory", "cgroup.memory"),
        ("pids", "cgroup.pids"),
    ] {
        if ![&all, &enabled]
            .iter()
            .all(|s| s.split_whitespace().any(|c| c == name))
        {
            findings.push(issue(
                code,
                format!("Request a delegation with {name} available and enabled for children."),
            ));
        }
    }
}

fn unshare(args: &[&str]) -> bool {
    Command::new("/usr/bin/unshare")
        .args(args)
        .args(["--", "/usr/bin/true"])
        .env_clear()
        .env("PATH", "/usr/bin")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Check the calling account, not a workload-supplied identity. The optional
/// functional probe runs a short-lived user namespace using the same helpers
/// as the launcher. An empty list is never authorization or proof of isolation.
pub fn check(delegation: &str, functional: bool) -> Vec<Finding> {
    let mut findings = Vec::new();
    // SAFETY: Linux credential getters have no arguments.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    if uid == 0 {
        findings.push(issue(
            "account.root",
            "Run the Host as the provisioned ordinary account.",
        ));
    }
    let mut tools = true;
    for (name, code) in [
        ("unshare", "helper.unshare"),
        ("newuidmap", "helper.newuidmap"),
        ("newgidmap", "helper.newgidmap"),
    ] {
        let path = format!("/usr/bin/{name}");
        if !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
            tools = false;
            findings.push(issue(
                code,
                format!(
                    "Missing or non-executable {path}. Select a machine with OS mapping helpers."
                ),
            ));
        }
    }
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let name = passwd
        .lines()
        .find(|line| line.split(':').nth(2).and_then(|v| v.parse().ok()) == Some(uid))
        .and_then(|line| line.split(':').next());
    for (file, primary) in [("subuid", uid), ("subgid", gid)] {
        let path = format!("/etc/{file}");
        if !fs::read_to_string(&path).is_ok_and(|s| first_range(&s, uid, name, primary)) {
            findings.push(issue(
                file,
                format!("Cannot verify a first range of 65536 IDs for UID {uid} in {path}. Check the account's existing subordinate-ID source."),
            ));
        }
    }
    let disabled = [
        "/proc/sys/user/max_user_namespaces",
        "/proc/sys/kernel/unprivileged_userns_clone",
    ]
    .iter()
    .any(|p| fs::read_to_string(p).is_ok_and(|v| v.trim() == "0"));
    if disabled {
        findings.push(issue(
            "userns.disabled",
            "Select a Linux environment that allows unprivileged user namespaces.",
        ));
    } else if functional && uid != 0 && Path::new("/usr/bin/unshare").is_file() {
        if !unshare(&["--user"]) {
            findings.push(issue(
                "userns.probe",
                "User namespace creation failed. Check kernel policy and util-linux availability for the Host account.",
            ));
        } else if tools && !unshare(&["--user", "--map-auto", "--map-root-user"]) {
            findings.push(issue(
                "userns.mapping",
                "Mapped namespace creation failed. Check helper permissions, account ranges and util-linux map support.",
            ));
        }
    }
    match delegation.strip_prefix('/') {
        Some(rel) if rel.split('/').all(|c| !matches!(c, "" | "." | "..")) => {
            controllers(&Path::new("/sys/fs/cgroup").join(rel), &mut findings)
        }
        _ => findings.push(issue(
            "cgroup.path",
            "Provide an absolute delegated path below /sys/fs/cgroup, excluding the mount prefix.",
        )),
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_account_range_must_cover_the_profile() {
        let valid = |s| first_range(s, 1000, Some("user"), 1001);
        assert!(valid("user:524288:65536"));
        assert!(valid("1000:65536:65536"));
        for bad in [
            "",
            "other:524288:65536",
            "user:1:65536",
            "user:4294960000:65536",
            "user:65536:65535\nuser:131072:65536",
            "user:1:x",
        ] {
            assert!(!valid(bad), "{bad}");
        }
    }
    #[test]
    fn reports_disabled_and_unavailable_controllers() {
        let path = std::env::temp_dir().join(format!("ww-controllers-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let mut out = vec![];
        controllers(&path, &mut out);
        assert_eq!(out[0].code, "cgroup.v2");
        fs::write(path.join("cgroup.controllers"), "cpu memory").unwrap();
        fs::write(path.join("cgroup.subtree_control"), "cpu").unwrap();
        out.clear();
        controllers(&path, &mut out);
        assert_eq!(
            out.iter().map(|f| f.code).collect::<Vec<_>>(),
            ["cgroup.memory", "cgroup.pids"]
        );
        fs::remove_dir_all(path).unwrap();
    }
}
