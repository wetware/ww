//! Explicit native replacement for a receipt-owned per-user LaunchAgent.
//! The owned plist survives bootout. Bootout cancels KeepAlive without changing
//! login enablement. Only a previously running job is bootstrapped again.
use super::service::{
    action_until, launchd_enabled, launchd_fields, observe_until, EnabledState, RunningState,
    ServiceSnapshot,
};
use super::storage;
use crate::installation_state::MutationLock;
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod process;
const LABEL: &str = "io.wetware.ww";
const LAUNCHCTL: &str = "/bin/launchctl";
const PLIST: &str = "Library/LaunchAgents/io.wetware.ww.plist";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    version: u8,
    digest: String,
    phase: String,
    #[serde(rename = "prior_enabled")]
    _prior_enabled: EnabledState,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Definition {
    label: String,
    disabled: bool,
    program_arguments: Vec<String>,
    keep_alive: bool,
    standard_out_path: PathBuf,
    standard_error_path: PathBuf,
    soft_resource_limits: BTreeMap<String, u32>,
}

struct Agent {
    snapshot: ServiceSnapshot,
    loaded: bool,
    previous_failure: bool,
    runs: u64,
    address: Option<SocketAddr>,
}

fn check_deadline(end: Instant) -> Result<()> {
    ensure!(Instant::now() < end, "launchd operation deadline expired");
    Ok(())
}

fn wait(end: Instant) -> Result<()> {
    check_deadline(end)?;
    std::thread::sleep(
        Duration::from_millis(25).min(end.saturating_duration_since(Instant::now())),
    );
    Ok(())
}

fn domain() -> String {
    // SAFETY: geteuid takes no pointers.
    format!("gui/{}", unsafe { libc::geteuid() })
}

fn check_home(home: &Path) -> Result<()> {
    // SAFETY: UID accessors take no pointers; getpwuid_r owns no output storage.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        uid != 0 && uid == unsafe { libc::getuid() },
        "launchd upgrades require a non-root login user"
    );
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0u8; 65536];
    let mut result = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    ensure!(
        rc == 0 && !result.is_null(),
        "launchd login account lookup failed"
    );
    let entry = unsafe { entry.assume_init() };
    ensure!(!entry.pw_dir.is_null(), "launchd account HOME is missing");
    let actual = unsafe { CStr::from_ptr(entry.pw_dir) }.to_bytes();
    ensure!(
        home.as_os_str().as_encoded_bytes() == actual && home.canonicalize()? == home,
        "launchd installation HOME must match the account HOME"
    );
    for path in [
        home.to_path_buf(),
        home.join("Library"),
        home.join("Library/LaunchAgents"),
        home.join(".ww"),
        home.join(".ww/bin"),
    ] {
        storage::directory(&path)?;
    }
    Ok(())
}

// The generated plist adds no environment. Reject a different loaded job
// that supplies overrides despite using the expected path and ProgramArguments.
fn check_loaded_settings(fields: &BTreeMap<String, String>, log: &Path) -> Result<()> {
    let properties = fields
        .get("properties")
        .context("missing launchd job properties")?;
    ensure!(properties.split(" | ").any(|p| p == "keepalive")
            && properties.split(" | ").all(|p| matches!(p, "keepalive" | "inferred program" | "system service" | "tle system"))
            && fields.get("resource limits").map(String::as_str) == Some("{\n\t\tmaxfiles (soft) => 4096\n\t}")
            && fields.get("stdout path").map(Path::new) == Some(log)
            && fields.get("stderr path").map(Path::new) == Some(log)
            && ![
                "root directory",
                "working directory",
                "stdin path",
                "sockets",
                "mach services"
            ]
            .iter()
            .any(|key| fields.contains_key(*key)),
        "loaded launchd properties, resource limits or I/O settings differ from generated configuration"
    );
    for section in [
        "environment",
        "default environment",
        "inherited environment",
    ] {
        if let Some(block) = fields.get(section) {
            let entries = block
                .strip_prefix("{\n")
                .and_then(|s| s.strip_suffix("\t}"))
                .context("malformed launchd environment block")?;
            for line in entries.lines() {
                let (name, value) = line
                    .strip_prefix("\t\t")
                    .and_then(|s| s.split_once(" => "))
                    .context("malformed launchd environment entry")?;
                let allowed = match (section, name) {
                    ("environment", "XPC_SERVICE_NAME") => value == LABEL,
                    ("environment", "OSLogRateLimit") => value.parse::<u32>().is_ok(),
                    ("default environment", "PATH") => value == "/usr/bin:/bin:/usr/sbin:/sbin",
                    ("inherited environment", "SSH_AUTH_SOCK") => {
                        ["/var/run/", "/private/tmp/", "/tmp/"]
                            .iter()
                            .any(|prefix| {
                                value
                                    .strip_prefix(prefix)
                                    .and_then(|path| path.strip_prefix("com.apple.launchd."))
                                    .and_then(|path| path.strip_suffix("/Listeners"))
                                    .is_some_and(|id| {
                                        !id.is_empty()
                                            && id.bytes().all(|b| b.is_ascii_alphanumeric())
                                    })
                            })
                    }
                    _ => false,
                };
                ensure!(allowed, "launchd environment override is unsupported");
            }
        }
    }
    Ok(())
}

fn observe(home: &Path, end: Instant) -> Result<Agent> {
    check_deadline(end)?;
    check_home(home)?;
    let dir = domain();
    let target = format!("{dir}/{LABEL}");
    let plist = home.join(PLIST);
    let path = plist.to_str().context("launchd path is not UTF-8")?;
    let receipt = home.join(".ww/daemon.json");
    let ownership = storage::read_private_record(&receipt)?
        .context("managed launchd registration receipt is missing")?;
    let record: Registration = serde_json::from_slice(&ownership)?;
    let definition = storage::read_record(&plist)?.context("owned launchd plist is missing")?;
    ensure!(
        record.version == 1
            && record.phase == "Registered"
            && record.digest == blake3::hash(&definition).to_hex().as_str(),
        "launchd registration does not own the current plist"
    );
    let converted = observe_until(
        "/usr/bin/plutil",
        &["-convert", "json", "-o", "-", "--", path],
        end,
    )?;
    ensure!(
        converted.status.success(),
        "failed to read owned launchd plist"
    );
    let config: Definition = serde_json::from_str(&converted.stdout)?;
    let binary = home.join(".ww/bin/ww");
    let log = home.join(".ww/logs/ww.log");
    let argv = &config.program_arguments;
    ensure!(
        config.label == LABEL
            && config.disabled
            && config.keep_alive
            && config.standard_out_path == log
            && config.standard_error_path == log
            && config.soft_resource_limits.len() == 1
            && config.soft_resource_limits.get("NumberOfFiles") == Some(&4096)
            && argv.first().map(Path::new) == Some(binary.as_path())
            && argv.get(1).map(String::as_str) == Some("boot")
            && argv
                .iter()
                .all(|v| !v.is_empty() && v.trim() == v && !v.chars().any(char::is_control)),
        "launchd upgrade requires the generated direct ww boot definition"
    );
    let mut endpoints = argv
        .windows(2)
        .filter(|args| args[0] == "--with-http-admin");
    let address = endpoints
        .next()
        .and_then(|args| args[1].parse::<SocketAddr>().ok())
        .filter(|addr| addr.ip().is_loopback() && addr.port() != 0);
    ensure!(
        endpoints.next().is_none(),
        "duplicate launchd admin endpoint"
    );
    let overrides = observe_until(LAUNCHCTL, &["print-disabled", &dir], end)?;
    ensure!(
        overrides.status.success(),
        "launchd GUI domain is unavailable"
    );
    let enabled = match launchd_enabled(&overrides.stdout)? {
        EnabledState::Unknown => EnabledState::Disabled, // The owned plist has Disabled=true.
        state => state,
    };
    let print = observe_until(LAUNCHCTL, &["print", &target], end)?;
    let loaded = print.status.success();
    let (running, failed, runs) = if loaded {
        ensure!(
            print.stdout.lines().next() == Some(format!("{target} = {{").as_str()),
            "launchd returned a different job"
        );
        let fields = launchd_fields(&print.stdout)?;
        ensure!(
            fields.get("path").map(Path::new) == Some(plist.as_path())
                && fields.get("program").map(Path::new) == Some(binary.as_path())
                && fields.get("type").map(String::as_str) == Some("LaunchAgent"),
            "launchd loaded a different definition or executable"
        );
        check_loaded_settings(&fields, &log)?;
        let args = fields
            .get("arguments")
            .context("launchd effective argv missing")?;
        let expected = format!(
            "{{\n{}\n\t}}",
            argv.iter()
                .map(|s| format!("\t\t{s}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        ensure!(
            args == &expected,
            "launchd effective argv differs from the owned plist"
        );
        let pid = fields
            .get("pid")
            .map(|p| p.parse::<u32>())
            .transpose()?
            .unwrap_or(0);
        let state = match (fields.get("state").map(String::as_str), pid) {
            (Some("running"), 1..) => RunningState::Running { pid },
            // A loaded KeepAlive job can relaunch at any moment. Only bootout
            // establishes quiescence. Allow containment to cancel a queued run.
            (Some("not running" | "waiting" | "spawn scheduled"), 0) => RunningState::Unknown,
            _ => bail!("launchd reported an ambiguous job state"),
        };
        let failed = fields
            .get("last exit code")
            .filter(|v| v.as_str() != "(never exited)")
            .map(|v| v.parse::<i32>())
            .transpose()?
            .is_some_and(|v| v != 0)
            || fields.contains_key("last terminating signal");
        (
            state,
            failed,
            fields
                .get("runs")
                .context("missing launchd invocation count")?
                .parse::<u64>()?,
        )
    } else {
        let uid = unsafe { libc::geteuid() };
        let absent = format!(
            "Bad request.\nCould not find service \"{LABEL}\" in domain for user gui: {uid}\n"
        );
        ensure!(
            print.status.code() == Some(113) && print.stdout.is_empty() && print.stderr == absent,
            "launchd job absence could not be verified"
        );
        (RunningState::Stopped, false, 0)
    };
    ensure!(
        storage::read_record(&plist)?.as_ref() == Some(&definition)
            && storage::read_private_record(&receipt)?.as_ref() == Some(&ownership),
        "launchd configuration changed during observation"
    );
    let identity = super::service::fingerprint(&[
        b"wetware.launchd.owned.v1",
        dir.as_bytes(),
        path.as_bytes(),
        &ownership,
        &definition,
    ]);
    Ok(Agent {
        loaded,
        previous_failure: failed,
        runs,
        address,
        snapshot: ServiceSnapshot {
            registered: true,
            failed: failed && !matches!(running, RunningState::Running { .. }),
            running,
            enabled,
            executable: Some(binary),
            configuration_identity: identity,
        },
    })
}

pub(super) fn snapshot(home: &Path, end: Instant) -> Result<ServiceSnapshot> {
    Ok(observe(home, end)?.snapshot)
}

pub(super) fn preflight(home: &Path, before: &ServiceSnapshot, end: Instant) -> Result<()> {
    let agent = observe(home, end)?;
    ensure!(
        agent.snapshot == *before,
        "launchd job changed during preflight"
    );
    if matches!(before.running, RunningState::Running { .. }) {
        ensure!(
            before.enabled == EnabledState::Enabled && !before.failed && agent.address.is_some(),
            "running launchd upgrade requires an enabled job with fixed loopback readiness"
        );
        verify_ready(home, before, end)?;
    } else {
        ensure!(
            !agent.loaded && before.running == RunningState::Stopped,
            "stop the loaded launchd service explicitly"
        );
    }
    Ok(())
}

fn checked_action(args: &[&str], home: &Path, lock: &MutationLock, end: Instant) -> Result<()> {
    ensure!(
        lock.home() == home,
        "launchd mutation lock belongs to a different installation"
    );
    let out = action_until(LAUNCHCTL, args, lock, end)?;
    ensure!(
        out.status.success(),
        "launchctl {} failed: {}",
        args[0],
        out.stderr.trim()
    );
    Ok(())
}

// A previous coordinator can exit after bootout and before the old PID exits.
// Hold an open descriptor as a positive control: empty or partial lsof output
// cannot establish quiescence. lsof selects by device and inode; other CLI
// processes using this Host can delay replacement until they finish.
fn other_text_mapping(executable: &Path, end: Instant) -> Result<bool> {
    let anchor = storage::open_read(executable)?;
    let metadata = anchor.metadata()?;
    let dev = format!("D0x{:x}", metadata.dev());
    let inode = format!("i{}", metadata.ino());
    let fd = format!("f{}", anchor.as_raw_fd());
    let output = observe_until(
        "/usr/sbin/lsof",
        &[
            "-nP",
            "-a",
            "-u",
            &unsafe { libc::geteuid() }.to_string(),
            "-F0pfDi",
            "--",
            executable.to_str().context("installed path is not UTF-8")?,
        ],
        end,
    )?;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "cannot inspect users of installed Host vnode"
    );
    let mut owner = None;
    let mut saw_anchor = false;
    let mut other = false;
    for record in output.stdout.split_terminator("\0\n") {
        if let Some(value) = record.strip_prefix('p') {
            owner = Some(value.parse::<u32>()?);
            continue;
        }
        let pid = owner.context("lsof file without process")?;
        let fields = record.split('\0').collect::<Vec<_>>();
        ensure!(
            fields.len() == 3
                && fields[0].starts_with('f')
                && fields.contains(&dev.as_str())
                && fields.contains(&inode.as_str()),
            "ambiguous installed vnode observation"
        );
        if pid == std::process::id() {
            saw_anchor |= fields[0] == fd;
        } else if fields[0] == "ftxt" {
            other = true;
        }
    }
    ensure!(
        saw_anchor,
        "lsof did not observe the installed vnode control descriptor"
    );
    let named = std::fs::symlink_metadata(executable)?;
    ensure!(
        named.is_file() && named.dev() == metadata.dev() && named.ino() == metadata.ino(),
        "installed vnode changed during quiescence observation"
    );
    Ok(other)
}

pub(super) fn quiesce(
    home: &Path,
    before: &ServiceSnapshot,
    lock: &MutationLock,
    end: Instant,
) -> Result<ServiceSnapshot> {
    let now = observe(home, end)?;
    super::same_configuration(before, &now.snapshot)?;
    ensure!(
        before.running != RunningState::Stopped || !now.loaded,
        "previously stopped LaunchAgent was loaded during native replacement"
    );
    let previous = match now.snapshot.running {
        RunningState::Running { pid } => {
            let token =
                process::incarnation(pid)?.context("launchd PID disappeared before stop")?;
            process::verify_image(pid, &home.join(".ww/bin/ww"), end)?;
            let again = observe(home, end)?;
            ensure!(
                again.snapshot == now.snapshot && process::incarnation(pid)? == Some(token),
                "launchd process changed before bootout"
            );
            Some((pid, token))
        }
        _ => None,
    };
    if now.loaded {
        checked_action(
            &["bootout", &format!("{}/{LABEL}", domain())],
            home,
            lock,
            end,
        )?;
    }
    loop {
        let after = observe(home, end)?;
        super::same_configuration(before, &after.snapshot)?;
        let exited = match previous {
            Some((pid, token)) => process::incarnation(pid)? != Some(token),
            None => true,
        };
        if !after.loaded && exited && !other_text_mapping(&home.join(".ww/bin/ww"), end)? {
            let confirmed = observe(home, end)?;
            ensure!(
                !confirmed.loaded && confirmed.snapshot == after.snapshot,
                "launchd job changed during quiescence observation"
            );
            return Ok(confirmed.snapshot);
        }
        wait(end)?;
    }
}

pub(super) fn reset_failed(
    home: &Path,
    before: &ServiceSnapshot,
    _: &MutationLock,
    end: Instant,
) -> Result<()> {
    let agent = observe(home, end)?;
    super::same_configuration(before, &agent.snapshot)?;
    ensure!(
        !agent.loaded && !agent.previous_failure,
        "launchd bootout did not clear failed service state"
    );
    Ok(())
}

pub(super) fn verify_ready(
    home: &Path,
    before: &ServiceSnapshot,
    end: Instant,
) -> Result<ServiceSnapshot> {
    let agent = observe(home, end)?;
    super::same_configuration(before, &agent.snapshot)?;
    let RunningState::Running { pid } = agent.snapshot.running else {
        bail!("launchd Host is not running")
    };
    ensure!(
        !agent.snapshot.failed,
        "launchd Host reported previous failure"
    );
    let token = process::incarnation(pid)?.context("launchd Host exited before readiness")?;
    let executable = home.join(".ww/bin/ww");
    process::verify_image(pid, &executable, end)?;
    process::probe_ready(
        pid,
        agent
            .address
            .context("launchd admin listener unavailable")?,
        end,
    )?;
    let after = observe(home, end)?;
    ensure!(
        after.snapshot == agent.snapshot && process::incarnation(pid)? == Some(token),
        "launchd Host changed during readiness"
    );
    process::verify_image(pid, &executable, end)?;
    Ok(after.snapshot)
}

pub(super) fn start_ready(
    home: &Path,
    before: &ServiceSnapshot,
    lock: &MutationLock,
    end: Instant,
) -> Result<ServiceSnapshot> {
    let agent = observe(home, end)?;
    super::same_configuration(before, &agent.snapshot)?;
    ensure!(
        !agent.loaded
            && before.enabled == EnabledState::Enabled
            && matches!(before.running, RunningState::Running { .. }),
        "launchd restart requires a previously running enabled service and completed bootout"
    );
    let plist = home.join(PLIST);
    checked_action(
        &[
            "bootstrap",
            &domain(),
            plist.to_str().context("invalid plist path")?,
        ],
        home,
        lock,
        end,
    )?;
    let mut first_process = None;
    loop {
        let agent = observe(home, end)?;
        super::same_configuration(before, &agent.snapshot)?;
        ensure!(
            agent.loaded && agent.runs <= 1 && !agent.previous_failure,
            "launchd candidate exited, relaunched or failed"
        );
        if let RunningState::Running { pid } = agent.snapshot.running {
            ensure!(agent.runs == 1, "ambiguous launchd candidate invocation");
            let token =
                process::incarnation(pid)?.context("candidate process exited during startup")?;
            ensure!(
                *first_process.get_or_insert((pid, token)) == (pid, token),
                "launchd replaced the candidate process during startup"
            );
            if let Ok(ready) = verify_ready(home, before, end) {
                let confirmed = observe(home, end)?;
                ensure!(
                    confirmed.snapshot == ready
                        && ready.running == agent.snapshot.running
                        && confirmed.runs == 1
                        && !confirmed.previous_failure
                        && process::incarnation(pid)? == Some(token),
                    "launchd candidate changed or failed during startup"
                );
                return Ok(ready);
            }
        }
        wait(end)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchd_quiescence_checks_the_installed_vnode_after_job_removal() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bin = temp.path().canonicalize()?.join("ww");
        std::fs::copy("/bin/sleep", &bin)?;
        let end = Instant::now() + Duration::from_secs(15);
        assert!(!other_text_mapping(&bin, end)?);
        let mut child = std::process::Command::new(&bin).arg("30").spawn()?;
        let active = other_text_mapping(&bin, end);
        child.kill()?;
        child.wait()?;
        assert!(active?);
        assert!(!other_text_mapping(&bin, end)?);
        Ok(())
    }

    #[test]
    fn launchd_rejects_stale_loaded_settings_at_the_owned_path() -> Result<()> {
        let log = Path::new("/Users/fixture/.ww/logs/ww.log");
        let fields = BTreeMap::from([
            (
                "properties".into(),
                "keepalive | inferred program | system service | tle system".into(),
            ),
            (
                "inherited environment".into(),
                "{\n\t\tSSH_AUTH_SOCK => /var/run/com.apple.launchd.S6zYXOdCyw/Listeners\n\t}"
                    .into(),
            ),
            (
                "resource limits".into(),
                "{\n\t\tmaxfiles (soft) => 4096\n\t}".into(),
            ),
            ("stdout path".into(), log.display().to_string()),
            ("stderr path".into(), log.display().to_string()),
            (
                "environment".into(),
                "{\n\t\tXPC_SERVICE_NAME => io.wetware.ww\n\t}".into(),
            ),
            (
                "default environment".into(),
                "{\n\t\tPATH => /usr/bin:/bin:/usr/sbin:/sbin\n\t}".into(),
            ),
        ]);
        check_loaded_settings(&fields, log)?;
        for (name, value) in [
            ("properties", "inferred program"),
            ("properties", "keepalive | supports transactions"),
            ("resource limits", "{\n\t\tmaxfiles (soft) => 1024\n\t}"),
            ("stdout path", "/tmp/redirect"),
            ("stderr path", "/tmp/redirect"),
            ("working directory", "/tmp"),
            ("root directory", "/tmp"),
            ("sockets", "{\n\t}"),
            ("environment", "{\n\t\tWW_HTTP_ADMIN => off\n\t}"),
            (
                "inherited environment",
                "{\n\t\tDYLD_LIBRARY_PATH => /tmp\n\t}",
            ),
            ("default environment", "{\n\t\tPATH => /tmp\n\t}"),
        ] {
            let mut stale = fields.clone();
            stale.insert(name.into(), value.into());
            assert!(check_loaded_settings(&stale, log).is_err(), "{name}");
        }
        Ok(())
    }
}
