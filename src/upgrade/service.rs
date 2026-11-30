//! Service evidence for native Host replacement.
//!
//! Native mutation requires a managed GNU ARM64 Linux service or an ARM64 macOS LaunchAgent.
//! Successful service-manager calls alone never establish live-upgrade readiness.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use super::native_darwin as managed;
#[cfg(not(target_os = "macos"))]
use super::native_linux as managed;

use crate::installation_state::MutationLock;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use super::ArtifactIdentity;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum EnabledState {
    Enabled,
    Disabled,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RunningState {
    Stopped,
    Running { pid: u32 },
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSnapshot {
    pub registered: bool,
    pub enabled: EnabledState,
    pub running: RunningState,
    pub failed: bool,
    pub executable: Option<PathBuf>,
    pub configuration_identity: String,
}

/// Canonical identities of the actual captured inputs consumed by startup.
/// These are observations, not authorization to alter deployment authority.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartupIdentity {
    /// Effective startup configuration, including the configured authoritative
    /// source identity, but excluding that source's moving head value.
    pub configuration: String,
    /// Captured installed/explicit FHS baseline. None means no baseline.
    /// This never includes the followed authoritative deployment head.
    pub fhs_baseline: Option<String>,
    /// Ordered captured namespace and local-source identities.
    pub frozen_sources: String,
    pub publisher_target: Option<String>,
}

/// Evidence that child startup enforces the checked inputs before effects.
/// The native adapter cannot currently construct this admission.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LegacyRestartAdmission {
    pub(crate) startup: StartupIdentity,
    pub(crate) configuration_identity: String,
    pub(crate) prior_pid: u32,
}

impl LegacyRestartAdmission {
    pub fn validate(&self, before: &ServiceSnapshot) -> Result<()> {
        self.startup.validate()?;
        ensure!(
            before.registered,
            "restart requires a registered managed service"
        );
        ensure!(
            before.enabled != EnabledState::Unknown,
            "automatic-start state is unknown"
        );
        ensure!(
            !before.failed,
            "running service has failed state; stop it explicitly before upgrade"
        );
        ensure!(
            before.running
                == RunningState::Running {
                    pid: self.prior_pid
                }
                && self.prior_pid != 0,
            "restart admission does not match the previously running service"
        );
        ensure!(
            !self.configuration_identity.is_empty()
                && self.configuration_identity.len() <= MAX_IDENTITY_BYTES
                && before.configuration_identity == self.configuration_identity,
            "effective service configuration changed before restart"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub(super) struct LegacyRunningEvidence {
    pub pid: u32,
    pub artifact: ArtifactIdentity,
    pub startup: StartupIdentity,
    pub serving_ready: bool,
}

#[cfg(test)]
impl LegacyRunningEvidence {
    pub fn verify(
        &self,
        admission: &LegacyRestartAdmission,
        artifact: &ArtifactIdentity,
    ) -> Result<()> {
        admission.startup.validate()?;
        self.startup.validate()?;
        ensure!(
            self.pid != 0 && self.pid != admission.prior_pid,
            "service did not establish a new process identity"
        );
        ensure!(
            &self.artifact == artifact,
            "running native artifact differs from the installed candidate"
        );
        ensure!(
            self.startup == admission.startup,
            "restarted Host accepted different startup inputs"
        );
        ensure!(
            self.serving_ready,
            "restarted Host has not reached serving readiness"
        );
        Ok(())
    }
}

/// Bounded operations under a trusted service manager. No method grants launch authority.
// Test-only legacy hooks keep the original V1 fixture machinery local; no
// production method exposes the private historical admission record types.
#[cfg_attr(test, allow(private_interfaces))]
pub trait ServiceControl {
    fn snapshot(&mut self, deadline: Instant) -> Result<ServiceSnapshot>;
    fn reset_failed(
        &mut self,
        _before: &ServiceSnapshot,
        _mutation: &MutationLock,
        _deadline: Instant,
    ) -> Result<()> {
        Ok(())
    }

    /// Observe exact running executable identity and readiness without starting it.
    fn verify_ready(
        &mut self,
        _before: &ServiceSnapshot,
        _deadline: Instant,
    ) -> Result<ServiceSnapshot> {
        bail!("managed native readiness observation is not supported")
    }
    /// Historical V1 journals use the ordinary lifecycle configuration format.
    fn legacy_snapshot(&mut self, deadline: Instant) -> Result<ServiceSnapshot> {
        self.snapshot(deadline)
    }
    /// Refuse unsupported configuration/readiness before any transaction writes.
    fn preflight(&mut self, _before: &ServiceSnapshot, _deadline: Instant) -> Result<()> {
        bail!("managed native replacement is not supported")
    }
    /// Return only after manager stop and exit of the observed process are confirmed.
    fn quiesce(
        &mut self,
        _before: &ServiceSnapshot,
        _mutation: &MutationLock,
        _deadline: Instant,
    ) -> Result<ServiceSnapshot> {
        bail!("managed native quiescence is not supported")
    }
    /// Start a previously running service and confirm its serving readiness.
    fn start_ready(
        &mut self,
        _before: &ServiceSnapshot,
        _mutation: &MutationLock,
        _deadline: Instant,
    ) -> Result<ServiceSnapshot> {
        bail!("managed native readiness is not supported")
    }
    fn stop(
        &mut self,
        before: &ServiceSnapshot,
        mutation: &MutationLock,
        deadline: Instant,
    ) -> Result<()> {
        self.quiesce(before, mutation, deadline).map(|_| ())
    }
    #[cfg(test)]
    fn legacy_admit_restart(&mut self, _: &ServiceSnapshot) -> Result<LegacyRestartAdmission> {
        bail!("legacy fixture only")
    }
    #[cfg(test)]
    fn legacy_revalidate_restart(&mut self, _: &LegacyRestartAdmission) -> Result<()> {
        bail!("legacy fixture only")
    }
    #[cfg(test)]
    fn legacy_restart(
        &mut self,
        _: &LegacyRestartAdmission,
        _: &ArtifactIdentity,
        _: Instant,
    ) -> Result<LegacyRunningEvidence> {
        bail!("legacy fixture only")
    }
    #[cfg(test)]
    fn legacy_stop(&mut self, _: Instant) -> Result<()> {
        bail!("legacy fixture only")
    }
    #[cfg(test)]
    fn legacy_compatible(&mut self, _: &ArtifactIdentity, _: &Path) -> Result<()> {
        bail!("legacy fixture only")
    }
}

pub struct NativeService {
    home: PathBuf,
}
impl NativeService {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }
    fn supported(&self) -> Result<()> {
        ensure!(
            cfg!(all(target_os = "macos", target_arch = "aarch64")) || cfg!(all(
                target_os = "linux",
                target_arch = "aarch64",
                target_env = "gnu"
            )),
            "automatic native replacement requires managed GNU ARM64 Linux/systemd or ARM64 macOS GUI launchd"
        );
        Ok(())
    }
}
impl ServiceControl for NativeService {
    fn reset_failed(
        &mut self,
        before: &ServiceSnapshot,
        mutation: &MutationLock,
        deadline: Instant,
    ) -> Result<()> {
        self.supported()?;
        managed::reset_failed(&self.home, before, mutation, deadline)
    }

    fn verify_ready(
        &mut self,
        before: &ServiceSnapshot,
        deadline: Instant,
    ) -> Result<ServiceSnapshot> {
        self.supported()?;
        managed::verify_ready(&self.home, before, deadline)
    }

    fn snapshot(&mut self, deadline: Instant) -> Result<ServiceSnapshot> {
        if self.supported().is_ok() {
            return managed::snapshot(&self.home, deadline);
        }
        lifecycle_snapshot(&self.home, deadline)
    }

    fn legacy_snapshot(&mut self, deadline: Instant) -> Result<ServiceSnapshot> {
        lifecycle_snapshot(&self.home, deadline)
    }
    fn preflight(&mut self, before: &ServiceSnapshot, deadline: Instant) -> Result<()> {
        self.supported()?;
        managed::preflight(&self.home, before, deadline)
    }
    fn quiesce(
        &mut self,
        before: &ServiceSnapshot,
        mutation: &MutationLock,
        deadline: Instant,
    ) -> Result<ServiceSnapshot> {
        self.supported()?;
        managed::quiesce(&self.home, before, mutation, deadline)
    }
    fn start_ready(
        &mut self,
        before: &ServiceSnapshot,
        mutation: &MutationLock,
        deadline: Instant,
    ) -> Result<ServiceSnapshot> {
        self.supported()?;
        managed::start_ready(&self.home, before, mutation, deadline)
    }
}
const MAX_OBSERVATION_BYTES: usize = 64 * 1024;
const MAX_IDENTITY_BYTES: usize = 4096;
impl StartupIdentity {
    pub(crate) fn validate(&self) -> Result<()> {
        for value in [
            Some(self.configuration.as_str()),
            self.fhs_baseline.as_deref(),
            Some(self.frozen_sources.as_str()),
            self.publisher_target.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                !value.trim().is_empty()
                    && value.len() <= MAX_IDENTITY_BYTES
                    && !value.contains('\0'),
                "missing or oversized captured startup identity"
            );
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Observation {
    pub(super) status: ExitStatus,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

pub(super) fn observe_until(
    program: &str,
    args: &[&str],
    deadline: Instant,
) -> Result<Observation> {
    observe_command(program, args, deadline, None)
}

pub(super) fn action_until(
    program: &str,
    args: &[&str],
    mutation: &MutationLock,
    deadline: Instant,
) -> Result<Observation> {
    observe_command(program, args, deadline, Some(mutation))
}

fn observe_command(
    program: &str,
    args: &[&str],
    deadline: Instant,
    mutation: Option<&MutationLock>,
) -> Result<Observation> {
    ensure!(
        Instant::now() < deadline,
        "native service query exceeded deadline before spawn"
    );
    let mut command = Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(mutation) = mutation {
        mutation.inherit_to(&mut command)?;
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("start native service query {program}"))?;
    let result = (|| {
        let mut stdout = child
            .stdout
            .take()
            .context("native query stdout unavailable")?;
        let mut stderr = child
            .stderr
            .take()
            .context("native query stderr unavailable")?;
        for descriptor in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
            // SAFETY: descriptors are owned by the live ChildStdout/ChildStderr
            // values. fcntl reads/changes descriptor flags without pointers.
            let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
            ensure!(flags >= 0, "read native query pipe flags");
            ensure!(
                unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0,
                "set native query pipe nonblocking"
            );
        }
        let mut out = Vec::new();
        let mut err = Vec::new();
        loop {
            ensure!(
                Instant::now() < deadline,
                "native service query exceeded deadline"
            );
            read_available(&mut stdout, &mut out, deadline)?;
            read_available(&mut stderr, &mut err, deadline)?;
            if let Some(status) = child.try_wait().context("inspect native query process")? {
                // The final kernel pipe buffers may have filled after the
                // previous read and before process exit.
                read_available(&mut stdout, &mut out, deadline)?;
                read_available(&mut stderr, &mut err, deadline)?;
                return Ok(Observation {
                    status,
                    stdout: String::from_utf8(out).context("native query stdout is not UTF-8")?,
                    stderr: String::from_utf8(err).context("native query stderr is not UTF-8")?,
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn read_available(reader: &mut impl Read, bytes: &mut Vec<u8>, deadline: Instant) -> Result<()> {
    let mut buffer = [0u8; 4096];
    loop {
        ensure!(
            Instant::now() < deadline,
            "native service query exceeded deadline"
        );
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(size) => {
                ensure!(
                    bytes.len() + size <= MAX_OBSERVATION_BYTES,
                    "native service query exceeded output bound"
                );
                bytes.extend_from_slice(&buffer[..size]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => (),
            Err(error) => return Err(error).context("read native service query"),
        }
    }
}

pub(super) fn fingerprint(parts: &[&[u8]]) -> String {
    let mut hash = blake3::Hasher::new();
    for part in parts {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hash.finalize().to_hex().to_string()
}

fn absent(configuration: &[u8]) -> ServiceSnapshot {
    ServiceSnapshot {
        registered: false,
        enabled: EnabledState::Disabled,
        running: RunningState::Stopped,
        failed: false,
        executable: None,
        configuration_identity: fingerprint(&[configuration]),
    }
}

fn systemd_snapshot(show: &str, configuration: &[u8]) -> Result<ServiceSnapshot> {
    ensure!(
        show.len() <= MAX_OBSERVATION_BYTES && configuration.len() <= MAX_OBSERVATION_BYTES,
        "service observation exceeds bound"
    );
    let mut properties = BTreeMap::new();
    for line in show.lines() {
        let (name, value) = line.split_once('=').context("malformed systemd property")?;
        ensure!(
            properties.insert(name, value).is_none(),
            "duplicate systemd property {name}"
        );
    }
    let property = |key| {
        properties
            .get(key)
            .copied()
            .with_context(|| format!("missing systemd property {key}"))
    };
    let load = property("LoadState")?;
    let active = property("ActiveState")?;
    let sub = property("SubState")?;
    let pid: u32 = property("MainPID")?
        .parse()
        .context("invalid systemd MainPID")?;
    ensure!(
        property("NeedDaemonReload")? == "no",
        "service has pending configuration; activate or revert it explicitly before upgrade"
    );
    if load == "not-found" {
        ensure!(
            active == "inactive"
                && sub == "dead"
                && pid == 0
                && property("FragmentPath")?.is_empty()
                // systemctl omits an empty ExecStart array for an absent unit,
                // including with --all. Nonempty command evidence still fails.
                && properties.get("ExecStart").is_none_or(|value| value.is_empty())
                && property("DropInPaths")?.is_empty()
                && configuration.is_empty(),
            "systemd absence conflicts with loaded service evidence"
        );
        return Ok(absent(show.as_bytes()));
    }
    ensure!(
        load == "loaded",
        "systemd service load state is unknown or unsupported: {load}"
    );
    let enabled = match property("UnitFileState")? {
        "enabled" | "enabled-runtime" => EnabledState::Enabled,
        "disabled" | "masked" | "masked-runtime" => EnabledState::Disabled,
        value => bail!("systemd automatic-start state is unknown or unsupported: {value}"),
    };
    let running = match (active, sub, pid) {
        ("active", "running", 1..) => RunningState::Running { pid },
        ("inactive", "dead", 0) | ("failed", "failed", 0) => RunningState::Stopped,
        _ => bail!("systemd service state is transitional or ambiguous: {active}/{sub}, PID {pid}"),
    };
    let start = property("ExecStart")?;
    let after_path = start
        .strip_prefix("{ path=")
        .context("unsupported systemd ExecStart")?;
    let (path, _) = after_path
        .split_once(" ; argv[]=")
        .context("unsupported systemd ExecStart arguments")?;
    ensure!(
        Path::new(path).is_absolute()
            && !path.contains(['\\', '\0', '\n'])
            && start.matches("{ path=").count() == 1,
        "ambiguous systemd executable path"
    );
    // ExecStart also contains process status and timestamps. Those are evidence
    // of activity, not part of the effective command configuration.
    let start_configuration = start
        .split(" ; start_time=")
        .next()
        .context("missing ExecStart configuration")?;
    let mut parts = vec![configuration, start_configuration.as_bytes()];
    for key in [
        "Environment",
        "EnvironmentFiles",
        "FragmentPath",
        "DropInPaths",
    ] {
        // systemctl omits the EnvironmentFiles array when no files are
        // configured. Keep its empty identity slot; configured files remain
        // part of the fingerprint.
        let value = if key == "EnvironmentFiles" {
            properties.get(key).copied().unwrap_or_default()
        } else {
            property(key)?
        };
        parts.push(value.as_bytes());
    }
    Ok(ServiceSnapshot {
        registered: true,
        enabled,
        running,
        failed: active == "failed" || property("Result")? != "success",
        executable: Some(PathBuf::from(path)),
        configuration_identity: fingerprint(&parts),
    })
}

/// Read top-level fields without confusing nested environment/argument values
/// with the service's state. Unknown output shapes fail closed.
pub(super) fn launchd_fields(print: &str) -> Result<BTreeMap<String, String>> {
    ensure!(
        print.len() <= MAX_OBSERVATION_BYTES,
        "launchd observation exceeds bound"
    );
    let mut lines = print.lines();
    let header = lines.next().context("empty launchd observation")?;
    ensure!(
        header.starts_with("gui/") && header.ends_with("/io.wetware.ww = {"),
        "unexpected launchd service target"
    );
    let mut properties = BTreeMap::new();
    let mut closed = false;
    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "}" {
            closed = true;
            ensure!(
                lines.all(|line| line.trim().is_empty()),
                "trailing launchd observation"
            );
            break;
        }
        let (name, value) = line.split_once(" = ").context("malformed launchd field")?;
        let mut value = value.to_owned();
        if value == "{" {
            let mut depth = 1usize;
            for nested in lines.by_ref() {
                value.push('\n');
                value.push_str(nested);
                if nested.trim().ends_with(" = {") {
                    depth += 1;
                }
                if nested.trim() == "}" {
                    depth -= 1;
                }
                if depth == 0 {
                    break;
                }
            }
            ensure!(depth == 0, "unterminated launchd field");
        }
        ensure!(
            properties.insert(name.to_owned(), value).is_none(),
            "duplicate launchd field {name}"
        );
    }
    ensure!(closed, "unterminated launchd observation");
    Ok(properties)
}

pub(super) fn launchd_enabled(output: &str) -> Result<EnabledState> {
    ensure!(
        output.len() <= MAX_OBSERVATION_BYTES,
        "launchd disable observation exceeds bound"
    );
    let mut lines = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    ensure!(
        lines.next() == Some("disabled services = {"),
        "invalid launchd disable observation"
    );
    let mut enabled = None;
    let mut closed = false;
    for line in lines.by_ref() {
        if line == "}" {
            closed = true;
            break;
        }
        let (label, value) = line
            .split_once(" => ")
            .context("malformed launchd disable entry")?;
        ensure!(
            label.starts_with('"')
                && label.ends_with('"')
                && matches!(value, "true" | "false" | "enabled" | "disabled"),
            "invalid launchd disable entry"
        );
        if label == "\"io.wetware.ww\"" {
            ensure!(enabled.is_none(), "duplicate launchd disable entry");
            enabled = Some(if matches!(value, "true" | "disabled") {
                EnabledState::Disabled
            } else {
                EnabledState::Enabled
            });
        }
    }
    ensure!(
        closed && lines.next().is_none(),
        "unterminated launchd disable observation"
    );
    // No override is not proof of the job's default Disabled property.
    Ok(enabled.unwrap_or(EnabledState::Unknown))
}

fn launchd_snapshot(print: &str, enabled: &str, definition: &[u8]) -> Result<ServiceSnapshot> {
    ensure!(
        definition.len() <= MAX_OBSERVATION_BYTES,
        "launchd definition exceeds bound"
    );
    let fields = launchd_fields(print)?;
    let state = fields.get("state").context("missing launchd state")?;
    let pid = fields
        .get("pid")
        .map(|pid| pid.parse::<u32>())
        .transpose()
        .context("invalid launchd PID")?
        .unwrap_or(0);
    let running = match (state.as_str(), pid) {
        ("running", 1..) => RunningState::Running { pid },
        ("not running", 0) => RunningState::Stopped,
        _ => bail!("launchd service state is transitional or ambiguous: {state}, PID {pid}"),
    };
    let program = fields.get("program").context("missing launchd program")?;
    ensure!(
        Path::new(program).is_absolute() && !program.contains('\0'),
        "invalid launchd executable path"
    );
    ensure!(
        fields.contains_key("arguments"),
        "missing effective launchd arguments"
    );
    let failed = fields
        .get("last exit code")
        .filter(|value| value.as_str() != "(never exited)")
        .map(|value| value.parse::<i32>())
        .transpose()
        .context("invalid launchd last exit code")?
        .is_some_and(|value| value != 0)
        || fields.contains_key("last terminating signal");
    let mut parts = vec![definition];
    for (name, value) in &fields {
        if !matches!(
            name.as_str(),
            "active count"
                | "state"
                | "pid"
                | "runs"
                | "last exit code"
                | "last terminating signal"
        ) {
            parts.push(name.as_bytes());
            parts.push(value.as_bytes());
        }
    }
    Ok(ServiceSnapshot {
        registered: true,
        enabled: launchd_enabled(enabled)?,
        running,
        failed,
        executable: Some(PathBuf::from(program)),
        configuration_identity: fingerprint(&parts),
    })
}

fn read_definition(path: &Path) -> Result<Option<Vec<u8>>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).context("read native service definition without following symlinks")
        }
    };
    ensure!(
        file.metadata()?.is_file(),
        "native service definition must be a regular file"
    );
    let mut bytes = Vec::new();
    file.take(MAX_OBSERVATION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_OBSERVATION_BYTES,
        "native service definition exceeds bound"
    );
    Ok(Some(bytes))
}

fn plist_settings(path: &Path, deadline: Instant) -> Result<(PathBuf, EnabledState)> {
    let path = path
        .to_str()
        .context("launchd definition path is not UTF-8")?;
    let output = observe_until(
        "/usr/bin/plutil",
        &["-convert", "json", "-o", "-", "--", path],
        deadline,
    )?;
    ensure!(
        output.status.success(),
        "cannot read launchd plist settings: {}",
        output.stderr.trim()
    );
    let value: serde_json::Value =
        serde_json::from_str(&output.stdout).context("invalid launchd plist JSON")?;
    let program = value
        .get("Program")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            value
                .get("ProgramArguments")
                .and_then(serde_json::Value::as_array)
                .and_then(|arguments| arguments.first())
                .and_then(serde_json::Value::as_str)
        })
        .context("launchd definition has no executable")?;
    ensure!(
        Path::new(program).is_absolute(),
        "launchd executable must be absolute"
    );
    let disabled = value
        .get("Disabled")
        .map(|value| value.as_bool().context("invalid launchd Disabled setting"))
        .transpose()?
        .unwrap_or(false);
    Ok((
        PathBuf::from(program),
        if disabled {
            EnabledState::Disabled
        } else {
            EnabledState::Enabled
        },
    ))
}

#[cfg(test)]
fn observe(program: &str, args: &[&str], timeout: Duration) -> Result<Observation> {
    ensure!(
        !timeout.is_zero(),
        "native observation deadline must be positive"
    );
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("native observation deadline overflow")?;
    observe_until(program, args, deadline)
}

#[cfg(test)]
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
mod tests {
    use super::*;

    const SYSTEMD: &str = "LoadState=loaded\nUnitFileState=enabled\nActiveState=active\nSubState=running\nMainPID=321\nResult=success\nExecStart={ path=/tmp/ww ; argv[]=/tmp/ww boot --identity /private/key ; ignore_errors=no ; start_time=[n/a] ; stop_time=[n/a] ; pid=321 ; code=(null) ; status=0/0 }\nEnvironment=IPFS_API=http://localhost:5001\nEnvironmentFiles=\nFragmentPath=/tmp/ww.service\nDropInPaths=/tmp/custom.conf\nNeedDaemonReload=no\n";
    const LAUNCHD: &str = "gui/501/io.wetware.ww = {\n\tactive count = 1\n\tpath = /tmp/ww.plist\n\ttype = LaunchAgent\n\tstate = running\n\tprogram = /tmp/ww\n\targuments = {\n\t\t/tmp/ww\n\t\tboot\n\t\t--identity\n\t\t/private/key\n\t}\n\tpid = 321\n\tlast exit code = 0\n}\n";
    const ENABLED: &str = "disabled services = {\n\t\"io.wetware.ww\" => false\n}\n";

    #[test]
    fn systemd_running_and_enabled_are_independent() {
        let running_disabled = SYSTEMD.replace("UnitFileState=enabled", "UnitFileState=disabled");
        let observed =
            systemd_snapshot(&running_disabled, b"operator-owned configuration").unwrap();
        assert_eq!(observed.running, RunningState::Running { pid: 321 });
        assert_eq!(observed.enabled, EnabledState::Disabled);
        assert_eq!(observed.executable, Some(PathBuf::from("/tmp/ww")));
        let stopped = SYSTEMD
            .replace("ActiveState=active", "ActiveState=inactive")
            .replace("SubState=running", "SubState=dead")
            .replace("MainPID=321", "MainPID=0");
        let observed = systemd_snapshot(&stopped, b"operator-owned configuration").unwrap();
        assert_eq!(observed.running, RunningState::Stopped);
        assert_eq!(observed.enabled, EnabledState::Enabled);
    }

    #[test]
    fn systemd_failed_without_pid_remains_stopped() {
        let failed = SYSTEMD
            .replace("ActiveState=active", "ActiveState=failed")
            .replace("SubState=running", "SubState=failed")
            .replace("MainPID=321", "MainPID=0")
            .replace("Result=success", "Result=exit-code");
        let observed = systemd_snapshot(&failed, b"custom").unwrap();
        assert_eq!(observed.running, RunningState::Stopped);
        assert!(observed.failed);
    }

    #[test]
    fn systemd_absent_requires_explicit_manager_evidence() {
        let absent = "LoadState=not-found\nUnitFileState=\nActiveState=inactive\nSubState=dead\nMainPID=0\nResult=success\nExecStart=\nEnvironment=\nEnvironmentFiles=\nFragmentPath=\nDropInPaths=\nNeedDaemonReload=no\n";
        let observed = systemd_snapshot(absent, b"").unwrap();
        assert!(!observed.registered);
        assert_eq!(observed.running, RunningState::Stopped);
        assert!(systemd_snapshot("", b"").is_err());
        assert!(systemd_snapshot(&absent.replace("MainPID=0", "MainPID=7"), b"").is_err());
    }

    #[test]
    fn systemd_absent_accepts_omitted_empty_execstart_but_rejects_command_evidence() {
        // Actual systemd 255 output for a nonexistent unit. --all also omits
        // the empty ExecStart and EnvironmentFiles array properties.
        let absent = "MainPID=0\nResult=success\nEnvironment=\nLoadState=not-found\nActiveState=inactive\nSubState=dead\nFragmentPath=\nDropInPaths=\nUnitFileState=\nNeedDaemonReload=no\n";
        let observed = systemd_snapshot(absent, b"").unwrap();
        assert!(!observed.registered);
        assert_eq!(observed.running, RunningState::Stopped);
        assert!(systemd_snapshot(&format!("{absent}ExecStart=/bin/sleep 300\n"), b"").is_err());
        assert!(systemd_snapshot(
            &absent.replace("ActiveState=inactive", "ActiveState=active"),
            b""
        )
        .is_err());
    }

    #[test]
    fn systemd_omitted_empty_environment_files_preserves_configuration_identity() {
        let omitted = SYSTEMD.replace("EnvironmentFiles=\n", "");
        let before = systemd_snapshot(SYSTEMD, b"unit bytes").unwrap();
        let after = systemd_snapshot(&omitted, b"unit bytes").unwrap();
        assert_eq!(before.configuration_identity, after.configuration_identity);
        let configured =
            format!("{omitted}EnvironmentFiles=/home/testww/probe.env (ignore_errors=yes)\n");
        let changed = systemd_snapshot(&configured, b"unit bytes").unwrap();
        assert_ne!(
            before.configuration_identity,
            changed.configuration_identity
        );
        let missing_command = omitted
            .lines()
            .filter(|line| !line.starts_with("ExecStart="))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(systemd_snapshot(&missing_command, b"unit bytes").is_err());
    }

    #[test]
    fn systemd_rejects_ambiguous_and_malformed_states() {
        for invalid in [
            SYSTEMD.replace("ActiveState=active", "ActiveState=activating"),
            SYSTEMD.replace("MainPID=321", "MainPID=0"),
            SYSTEMD.replace("UnitFileState=enabled", "UnitFileState=unexpected"),
            SYSTEMD.replace("LoadState=loaded", "LoadState=error"),
            SYSTEMD.replace("NeedDaemonReload=no", "NeedDaemonReload=yes"),
            format!("{SYSTEMD}MainPID=456\n"),
        ] {
            assert!(systemd_snapshot(&invalid, b"custom").is_err(), "{invalid}");
        }
    }

    #[test]
    fn configuration_evidence_detects_custom_dropin_changes() {
        let before = systemd_snapshot(SYSTEMD, b"[Service]\nEnvironment=CUSTOM=before").unwrap();
        let after = systemd_snapshot(SYSTEMD, b"[Service]\nEnvironment=CUSTOM=after").unwrap();
        assert_ne!(before.configuration_identity, after.configuration_identity);
    }

    #[test]
    fn launchd_running_disabled_and_stopped_enabled_are_distinct() {
        let disabled = ENABLED.replace("false", "true");
        let observed = launchd_snapshot(LAUNCHD, &disabled, b"custom plist").unwrap();
        assert_eq!(observed.running, RunningState::Running { pid: 321 });
        assert_eq!(observed.enabled, EnabledState::Disabled);
        let stopped = LAUNCHD
            .replace("state = running", "state = not running")
            .replace("\tpid = 321\n", "");
        let observed = launchd_snapshot(&stopped, ENABLED, b"custom plist").unwrap();
        assert_eq!(observed.running, RunningState::Stopped);
        assert_eq!(observed.enabled, EnabledState::Enabled);
    }

    #[test]
    fn launchd_first_run_has_no_previous_exit_failure() {
        let fresh = LAUNCHD.replace("last exit code = 0", "last exit code = (never exited)");
        let observed = launchd_snapshot(&fresh, ENABLED, b"custom plist").unwrap();
        assert_eq!(observed.running, RunningState::Running { pid: 321 });
        assert!(!observed.failed);
    }

    #[test]
    fn launchd_rejects_missing_ambiguous_and_duplicate_evidence() {
        for invalid in [
            String::new(),
            LAUNCHD.replace("state = running", "state = waiting"),
            LAUNCHD.replace("last exit code = 0", "last exit code = unknown"),
            LAUNCHD.replace("\tpid = 321\n", ""),
            LAUNCHD.replace("\tpid = 321\n", "\tpid = 321\n\tpid = 456\n"),
        ] {
            assert!(launchd_snapshot(&invalid, ENABLED, b"custom").is_err());
        }
        assert!(launchd_snapshot(LAUNCHD, "manager error", b"custom").is_err());
    }

    fn before() -> ServiceSnapshot {
        ServiceSnapshot {
            registered: true,
            enabled: EnabledState::Enabled,
            running: RunningState::Running { pid: 321 },
            failed: false,
            executable: Some(PathBuf::from("/tmp/ww")),
            configuration_identity: "captured-service".into(),
        }
    }

    fn admission() -> LegacyRestartAdmission {
        LegacyRestartAdmission {
            prior_pid: 321,
            configuration_identity: "captured-service".into(),
            startup: StartupIdentity {
                configuration: "captured-configuration".into(),
                fhs_baseline: Some("captured-fhs-baseline".into()),
                frozen_sources: "captured-sources".into(),
                publisher_target: Some("captured-publisher-target".into()),
            },
        }
    }

    #[test]
    fn admission_requires_known_running_service_and_matching_inputs() {
        let admitted = admission();
        assert!(admitted.validate(&before()).is_ok());
        let mut changed = before();
        changed.configuration_identity.push_str("-pending");
        assert!(admitted.validate(&changed).is_err());
        changed = before();
        changed.running = RunningState::Stopped;
        assert!(admitted.validate(&changed).is_err());
        changed = before();
        changed.enabled = EnabledState::Unknown;
        assert!(admitted.validate(&changed).is_err());
    }
    fn artifact() -> ArtifactIdentity {
        ArtifactIdentity {
            algorithm: super::super::DigestAlgorithm::Sha256,
            digest: "11".repeat(32),
            size: 42,
        }
    }

    #[test]
    fn running_evidence_requires_exact_artifact_startup_and_readiness() {
        let admitted = admission();
        let expected = artifact();
        let good = LegacyRunningEvidence {
            pid: 322,
            artifact: expected.clone(),
            startup: admitted.startup.clone(),
            serving_ready: true,
        };
        assert!(good.verify(&admitted, &expected).is_ok());
        let mut wrong = good.clone();
        wrong.artifact.digest = "22".repeat(32);
        assert!(wrong.verify(&admitted, &expected).is_err());
        wrong = good.clone();
        wrong.pid = admitted.prior_pid;
        assert!(wrong.verify(&admitted, &expected).is_err());
        wrong = good.clone();
        wrong.serving_ready = false;
        assert!(wrong.verify(&admitted, &expected).is_err());
        for pending in [
            "configuration",
            "fhs_baseline",
            "frozen_sources",
            "publisher_target",
        ] {
            wrong = good.clone();
            match pending {
                "configuration" => wrong.startup.configuration.push_str("-pending"),
                "fhs_baseline" => wrong.startup.fhs_baseline = Some("pending-fhs-baseline".into()),
                "frozen_sources" => wrong.startup.frozen_sources.push_str("-pending"),
                _ => wrong.startup.publisher_target = Some("pending-publisher".into()),
            }
            assert!(wrong.verify(&admitted, &expected).is_err(), "{pending}");
        }
    }

    #[test]
    fn observations_capture_output_and_bound_time_and_bytes() {
        let output = observe(
            "/bin/sh",
            &["-c", "printf observed"],
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, "observed");
        let started = Instant::now();
        let timeout = observe(
            "/bin/sh",
            &["-c", "exec sleep 5"],
            Duration::from_millis(25),
        )
        .unwrap_err();
        assert!(timeout.to_string().contains("deadline"));
        assert!(started.elapsed() < Duration::from_secs(2));
        let too_large =
            observe("/bin/sh", &["-c", "exec yes x"], Duration::from_secs(1)).unwrap_err();
        assert!(too_large.to_string().contains("bound"));
    }

    #[test]
    fn launchd_failed_stopped_and_unknown_enablement_remain_distinct() {
        let stopped = LAUNCHD
            .replace("state = running", "state = not running")
            .replace("\tpid = 321\n", "")
            .replace("last exit code = 0", "last exit code = 78");
        let observed = launchd_snapshot(&stopped, "disabled services = {\n}\n", b"custom").unwrap();
        assert_eq!(observed.running, RunningState::Stopped);
        assert_eq!(observed.enabled, EnabledState::Unknown);
        assert!(observed.failed);
    }

    #[test]
    fn service_definition_is_bounded_and_symlinks_are_refused() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("custom.plist");
        let link = root.path().join("link.plist");
        std::fs::write(&file, b"operator-owned bytes").unwrap();
        symlink(&file, &link).unwrap();
        assert!(read_definition(&link).is_err());
        assert_eq!(
            read_definition(&file).unwrap().unwrap(),
            b"operator-owned bytes"
        );
        std::fs::write(&file, vec![b'x'; MAX_OBSERVATION_BYTES + 1]).unwrap();
        assert!(read_definition(&file).is_err());
        assert!(read_definition(&root.path().join("absent"))
            .unwrap()
            .is_none());
    }

    #[test]
    #[ignore = "reads the real per-user manager; run explicitly for platform evidence"]
    fn native_manager_observation() {
        let home = dirs::home_dir().unwrap();
        let mut service = NativeService::new(home);
        let observed = service
            .snapshot(Instant::now() + COMMAND_TIMEOUT)
            .expect("native manager read-only observation");
        eprintln!(
            "registered={} enabled={:?} running={:?} failed={} executable={:?}",
            observed.registered,
            observed.enabled,
            observed.running,
            observed.failed,
            observed.executable
        );
    }
    #[test]
    fn launchd_accepts_current_manager_enablement_words() {
        assert_eq!(
            launchd_enabled("\n\tdisabled services = {\n\t\t\"io.wetware.ww\" => enabled\n\t}\n")
                .unwrap(),
            EnabledState::Enabled
        );
        assert_eq!(
            launchd_enabled("disabled services = {\n\"io.wetware.ww\" => disabled\n}\n").unwrap(),
            EnabledState::Disabled
        );
    }
    #[test]
    fn service_definition_refuses_fifo_without_waiting_for_a_writer() {
        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("service.plist");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: name is a live NUL-terminated pathname. The directory is
        // test-owned and the mode is a valid permission mask.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(read_definition(&fifo).is_err());
    }
}

/// Ordinary daemon lifecycle observation. This accepts the existing supported
/// development/package invocations without granting native replacement support.
pub fn lifecycle_snapshot(home: &Path, deadline: Instant) -> Result<ServiceSnapshot> {
    if cfg!(target_os = "linux") {
        let show = observe_until("/usr/bin/systemctl", &[
                "--user", "show", "ww.service", "--no-pager",
                "--property=LoadState,UnitFileState,ActiveState,SubState,MainPID,Result,ExecStart,Environment,EnvironmentFiles,FragmentPath,DropInPaths,NeedDaemonReload",
            ], deadline)?;
        ensure!(
            show.status.success(),
            "systemd query failed: {}",
            show.stderr.trim()
        );
        let initial = systemd_snapshot(&show.stdout, &[])?;
        if !initial.registered {
            return Ok(initial);
        }
        let configuration = observe_until(
            "/usr/bin/systemctl",
            &["--user", "cat", "ww.service", "--no-pager"],
            deadline,
        )?;
        ensure!(
            configuration.status.success(),
            "cannot read effective systemd configuration: {}",
            configuration.stderr.trim()
        );
        systemd_snapshot(&show.stdout, configuration.stdout.as_bytes())
    } else if cfg!(target_os = "macos") {
        // SAFETY: geteuid has no pointer arguments or preconditions.
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        let target = format!("{domain}/io.wetware.ww");
        let print = observe_until("/bin/launchctl", &["print", &target], deadline)?;
        let disabled = observe_until("/bin/launchctl", &["print-disabled", &domain], deadline)?;
        ensure!(
            disabled.status.success(),
            "launchd domain state is unavailable: {}",
            disabled.stderr.trim()
        );
        let enabled = launchd_enabled(&disabled.stdout)?;
        let definition_path = home.join("Library/LaunchAgents/io.wetware.ww.plist");
        let definition = read_definition(&definition_path)?;
        if !print.status.success() {
            // Missing domains and failed manager queries must never be
            // interpreted as proof that a service is absent.
            let uid = domain.strip_prefix("gui/").expect("constructed domain");
            let absent_message = format!("Bad request.\nCould not find service \"io.wetware.ww\" in domain for user gui: {uid}\n");
            ensure!(
                print.status.code() == Some(113)
                    && print.stdout.is_empty()
                    && print.stderr == absent_message,
                "launchd service state is unknown: {}",
                print.stderr.trim()
            );
            let Some(definition) = definition else {
                return Ok(absent(disabled.stdout.as_bytes()));
            };
            let (executable, default_enabled) = plist_settings(&definition_path, deadline)?;
            return Ok(ServiceSnapshot {
                registered: false,
                enabled: if enabled == EnabledState::Unknown {
                    default_enabled
                } else {
                    enabled
                },
                running: RunningState::Stopped,
                failed: false,
                executable: Some(executable),
                configuration_identity: fingerprint(&[&definition]),
            });
        }
        let definition = definition.context(
            "loaded launchd service has no recognized definition; service state is ambiguous",
        )?;
        let fields = launchd_fields(&print.stdout)?;
        ensure!(
            fields.get("path").map(Path::new) == Some(definition_path.as_path()),
            "loaded launchd service uses a different definition path"
        );
        let (executable, default_enabled) = plist_settings(&definition_path, deadline)?;
        let mut snapshot = launchd_snapshot(&print.stdout, &disabled.stdout, &definition)?;
        ensure!(
            snapshot.executable.as_ref() == Some(&executable),
            "launchd program differs from the pending service definition"
        );
        if snapshot.enabled == EnabledState::Unknown {
            snapshot.enabled = default_enabled;
        }
        Ok(snapshot)
    } else {
        bail!("native service observation supports only per-user systemd and launchd")
    }
}

#[cfg(test)]
mod manager_lock_tests {
    use super::*;
    use crate::installation_state::MutationLock;
    #[test]
    #[ignore = "worker for managed-command owner crash test"]
    fn command_owner_worker() {
        let home = PathBuf::from(std::env::var_os("WW_COMMAND_LOCK_HOME").unwrap());
        let mutation = MutationLock::acquire(&home).unwrap();
        let script="printf ready > \"$1/ready\"; n=0; while [ ! -f \"$1/release\" ] && [ $n -lt 400 ]; do sleep 0.01; n=$((n+1)); done; printf effect > \"$1/effect\"";
        action_until(
            "/bin/sh",
            &["-c", script, "fixture", home.to_str().unwrap()],
            &mutation,
            Instant::now() + Duration::from_secs(8),
        )
        .unwrap();
    }
    #[test]
    fn pending_manager_command_retains_mutation_lock_after_owner_crash() {
        let home = tempfile::tempdir().unwrap();
        let mut owner = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "upgrade::service::manager_lock_tests::command_owner_worker",
                "--ignored",
            ])
            .env("WW_COMMAND_LOCK_HOME", home.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !home.path().join("ready").exists() {
            assert!(owner.try_wait().unwrap().is_none());
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        owner.kill().unwrap();
        owner.wait().unwrap();
        let still_owned = MutationLock::acquire(home.path()).is_err();
        std::fs::write(home.path().join("release"), b"release").unwrap();
        while !home.path().join("effect").exists() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        while MutationLock::acquire(home.path()).is_err() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            still_owned,
            "a late manager request must exclude a second mutation owner after parent crash"
        );
    }
}
