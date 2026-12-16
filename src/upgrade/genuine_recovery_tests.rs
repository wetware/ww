//! Explicit authenticated recovery from a restarting candidate in a disposable manager.
use super::tests::{signed_candidate, signed_generation};
use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn end() -> Instant {
    Instant::now() + Duration::from_secs(120)
}
fn home() -> Result<PathBuf> {
    let home = PathBuf::from(
        std::env::var_os("WW_CONTAINMENT_TEST_HOME").context("fixture home missing")?,
    );
    ensure!(
        home == Path::new("/home/probe739"),
        "disposable fixture home required"
    );
    Ok(home)
}
fn bytes(name: &str) -> Result<Vec<u8>> {
    Ok(std::fs::read(
        std::env::var_os(name).context("fixture executable missing")?,
    )?)
}
fn manager(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "fixture systemctl failed: {:?}",
        output
    );
    Ok(String::from_utf8(output.stdout)?)
}
fn setup(home: &Path, old: &[u8], executable_gid: Option<u32>) -> Result<()> {
    manager(&["stop", "ww.service"])?;
    let ww = home.join(".ww");
    if ww.exists() {
        std::fs::remove_dir_all(&ww)?;
    }
    for sub in ["bin", "fhs/bin", "fhs/boot"] {
        std::fs::create_dir_all(ww.join(sub))?;
    }
    let kernel = bytes("WW_RECOVERY_KERNEL")?;
    let status = bytes("WW_RECOVERY_STATUS")?;
    for (file, data) in [
        ("bin/ww", old),
        ("fhs/bin/status.wasm", status.as_slice()),
        ("fhs/boot/kernel.wasm", kernel.as_slice()),
    ] {
        std::fs::write(ww.join(file), data)?;
    }
    let executable = ww.join("bin/ww");
    let mode = if let Some(gid) = executable_gid {
        std::os::unix::fs::chown(&executable, None, Some(gid))?;
        0o700
    } else {
        0o755
    };
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(mode))?;
    let identity = Command::new(ww.join("bin/ww")).arg("keygen").output()?;
    ensure!(
        identity.status.success(),
        "fixture identity creation failed"
    );
    std::fs::write(ww.join("identity"), identity.stdout)?;
    std::fs::set_permissions(ww.join("identity"), std::fs::Permissions::from_mode(0o600))?;
    let receipt = Receipt {
        additional: Default::default(),
        version: 2,
        hashes: [
            blake3::hash(old).to_hex().to_string(),
            blake3::hash(&kernel).to_hex().to_string(),
            blake3::hash(&status).to_hex().to_string(),
            String::new(),
            String::new(),
        ],
        previous: None,
        complete: true,
    };
    storage::write_record(&ww.join("installation.json"), &receipt.encode()?)?;
    UpgradeCoordinator::open(home)?
        .initialize_completed_installation(&signed_generation(old, 1))?;
    manager(&["reset-failed", "ww.service"])?;
    let mut service = service::NativeService::new(home);
    let before = service.snapshot(end())?;
    let lock = MutationLock::acquire(home)?;
    service
        .start_ready(&before, &lock, end())
        .context("fixture setup: start healthy previous executable")?;
    Ok(())
}

fn wait_for(mut predicate: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = end();
    while !predicate()? {
        ensure!(Instant::now() < deadline, "fixture observation timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
#[ignore = "worker for disposable explicit recovery test"]
fn disposable_upgrade_worker() -> Result<()> {
    let home = home()?;
    let old = bytes("WW_CONTAINMENT_OLD_ELF")?;
    let candidate = bytes("WW_RECOVERY_CANDIDATE_ELF")?;
    let mut owner = UpgradeCoordinator::open(&home)?;
    let mut service = service::NativeService::new(&home);
    if std::env::var_os("WW_TEST_EXIT_BEFORE_STOP").is_some() {
        storage::faults::exit_on("native.phase.Ready");
    } else if std::env::var_os("WW_TEST_EXIT_AFTER_EXECUTABLE_RENAME").is_some() {
        storage::faults::exit_on("native.executable.renamed");
    }
    owner.operator_upgrade_until(&mut service, end(), || {
        Ok(UpgradeRequest {
            installed: signed_generation(&old, 1),
            candidate: signed_candidate(&candidate, 2),
            bytes: candidate.as_slice(),
        })
    })?;
    anyhow::bail!("failing candidate unexpectedly committed")
}

/// B must be the CLI built from the source under test. The interrupted worker
/// uses the real coordinator and manager. Both recovery commands use bin/ww.
#[test]
#[ignore = "requires disposable GNU ARM64 systemd and authenticated ELF fixtures"]
fn disposable_recover_after_executable_rename() -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let home = home()?;
    let root = home.join(".ww");
    let executable = root.join("bin/ww");
    let journal = root.join("host-upgrade.json");
    let old = bytes("WW_CONTAINMENT_OLD_ELF")?;
    let candidate = bytes("WW_RECOVERY_CANDIDATE_ELF")?;
    assert_ne!(old, candidate);
    let before = signed_generation(&old, 1);
    let after = signed_generation(&candidate, 2);
    let records = || -> std::io::Result<Vec<Vec<u8>>> {
        [
            "installation.json",
            "host-upgrade-retained.json",
            "installed-release.json",
            "identity",
        ]
        .iter()
        .map(|p| std::fs::read(root.join(p)))
        .collect()
    };
    let unit = home.join(".config/systemd/user/ww.service");
    let definition = std::fs::read(&unit)?;
    let gid: u32 = std::env::var("WW_REPLACEMENT_TEST_GID")
        .context("fixture requires a supplementary group for the installed executable")?
        .parse()?;
    for running in [true, false] {
        setup(&home, &old, Some(gid))?;
        if !running {
            manager(&["stop", "ww.service"])?;
        }
        let mut service = service::NativeService::new(&home);
        let original = service.snapshot(end())?;
        let ownership = std::fs::metadata(&executable)?;
        assert_ne!(ownership.uid(), 0, "fixture must run as an ordinary user");
        assert_eq!((ownership.gid(), ownership.mode() & 0o7777), (gid, 0o700));
        let store_gid = std::fs::metadata(root.join("bin/.ww-host-upgrade"))?.gid();
        assert_ne!(gid, store_gid, "fixture requires a distinct store group");
        println!(
            "original A uid={} gid={gid} mode=0700 store_gid={store_gid}",
            ownership.uid()
        );
        let metadata_before = records()?;
        let active_since = || {
            manager(&[
                "show",
                "ww.service",
                "-p",
                "ActiveEnterTimestampMonotonic",
                "--value",
            ])
        };
        let last_activation = active_since()?;
        let retained_path = UpgradeCoordinator::open(&home)?
            .paths
            .artifact(before.artifact());
        let status = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "upgrade::genuine_recovery_tests::disposable_upgrade_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("WW_TEST_EXIT_AFTER_EXECUTABLE_RENAME", "1")
            .status()?;
        ensure!(
            status.code() == Some(86),
            "worker missed executable rename: {status}"
        );

        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&journal)?)?;
        let tx = &value["work"]["transaction"];
        assert_eq!(value["version"], 3);
        assert_eq!(tx["phase"], "Replacing");
        assert_eq!(tx["stop_intent"], true);
        assert_eq!(tx["service"], serde_json::to_value(&original)?);
        assert_eq!(
            tx["before"]["generation"],
            serde_json::to_value(before.record())?
        );
        assert_eq!(
            tx["after"]["generation"],
            serde_json::to_value(after.record())?
        );
        storage::verify(&retained_path, before.artifact())?;
        storage::verify(&executable, after.artifact())?;
        let visible = std::fs::symlink_metadata(&executable)?;
        assert_eq!(
            (visible.uid(), visible.gid(), visible.mode()),
            (ownership.uid(), ownership.gid(), ownership.mode())
        );
        assert!(!root.join("bin/.ww-host-upgrade/replacement").try_exists()?);
        assert_eq!(records()?, metadata_before);
        let quiesced = service.snapshot(end())?;
        assert_eq!(quiesced.running, RunningState::Stopped);
        assert_eq!(tx["quiesced"], serde_json::to_value(quiesced)?);
        assert_eq!(active_since()?, last_activation);
        println!(
            "worker exit=86 phase=Replacing installed={} retained={} original={original:?}",
            after.artifact().digest,
            before.artifact().digest
        );

        let cli = Command::new(&executable)
            .args([
                "upgrade",
                "--release",
                &after.record().transport_root,
                "--timeout-secs",
                "120",
                "--json",
            ])
            .output()?;
        println!(
            "installed B recovery: {}",
            String::from_utf8_lossy(&cli.stdout)
        );
        ensure!(cli.status.success(), "installed B recovery failed: {cli:?}");
        let result: serde_json::Value = serde_json::from_slice(&cli.stdout)?;
        assert_eq!(result["outcome"]["action"], "restored-previous");
        assert_eq!(
            result["outcome"]["artifact"],
            serde_json::to_value(before.artifact())?
        );
        assert_eq!(result["outcome"]["live_ready"], running);
        assert!(result["selected_artifact"].is_null());
        assert!(!journal.try_exists()?);
        let restored = service.snapshot(end())?;
        assert_eq!(restored.enabled, original.enabled);
        assert_eq!(
            restored.configuration_identity,
            original.configuration_identity
        );
        assert_eq!(std::fs::read(&unit)?, definition);
        assert_eq!(records()?, metadata_before);
        assert_eq!(std::fs::read(&executable)?, old);
        let md = std::fs::symlink_metadata(&executable)?;
        assert!(md.is_file() && md.nlink() == 1);
        assert_eq!(
            (md.uid(), md.gid(), md.mode()),
            (ownership.uid(), ownership.gid(), ownership.mode())
        );
        if running {
            service.verify_ready(&restored, end())?;
            let RunningState::Running { pid } = restored.running else {
                anyhow::bail!("restored A is stopped")
            };
            let process = std::fs::metadata(format!("/proc/{pid}/exe"))?;
            assert_eq!((md.dev(), md.ino()), (process.dev(), process.ino()));
        } else {
            assert_eq!(restored.running, RunningState::Stopped);
            assert_eq!(active_since()?, last_activation);
        }
        let retry = Command::new(&executable)
            .args([
                "upgrade",
                "--recover-only",
                "--release",
                &before.record().transport_root,
                "--timeout-secs",
                "120",
                "--json",
            ])
            .output()?;
        let refused: serde_json::Value = serde_json::from_slice(&retry.stdout)?;
        assert_eq!(retry.status.code(), Some(1));
        assert!(refused["error"]
            .as_str()
            .unwrap_or("")
            .contains("no pending native transaction"));
        assert!(!journal.try_exists()?);
        assert_eq!(std::fs::metadata(&executable)?.ino(), md.ino());
        assert_eq!(service.snapshot(end())?, restored);
        assert_eq!(records()?, metadata_before);
        assert_eq!(
            UpgradeCoordinator::open(&home)?
                .current_generation()?
                .record(),
            before.record()
        );
        println!(
            "installed A retry: {}restored={restored:?} uid={} gid={} mode={:o} inode={}",
            String::from_utf8_lossy(&retry.stdout),
            md.uid(),
            md.gid(),
            md.mode(),
            md.ino()
        );
    }
    Ok(())
}

/// Run this and the resume test on opposite sides of a guest reboot. The
/// disposable account needs a lingering user manager and an enabled ww.service.
#[test]
#[ignore = "first half of the disposable GNU ARM64 systemd reboot qualification"]
fn disposable_prepare_pre_stop_reboot() -> Result<()> {
    let home = home()?;
    setup(&home, &bytes("WW_CONTAINMENT_OLD_ELF")?, None)?;
    std::fs::write(
        home.join("original-boot-id"),
        std::fs::read("/proc/sys/kernel/random/boot_id")?,
    )?;
    let status = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "upgrade::genuine_recovery_tests::disposable_upgrade_worker",
            "--ignored",
            "--nocapture",
        ])
        .env("WW_TEST_EXIT_BEFORE_STOP", "1")
        .status()?;
    ensure!(status.code() == Some(86), "worker missed Ready: {status}");
    Ok(())
}

#[test]
#[ignore = "requires the interrupted fixture after a real GNU ARM64 guest reboot"]
fn disposable_recover_pre_stop_after_reboot() -> Result<()> {
    let home = home()?;
    assert_ne!(
        std::fs::read(home.join("original-boot-id"))?,
        std::fs::read("/proc/sys/kernel/random/boot_id")?,
        "reboot the disposable guest before running this test"
    );
    let mut owner = UpgradeCoordinator::open(&home)?;
    let mut service = service::NativeService::new(&home);
    let journal: serde_json::Value = serde_json::from_slice(&std::fs::read(&owner.paths.journal)?)?;
    let pending = &journal["work"]["transaction"];
    assert_eq!(pending["phase"], "Ready");
    assert_eq!(pending["stop_intent"], false);
    let old = bytes("WW_CONTAINMENT_OLD_ELF")?;
    let expected = signed_generation(&old, 1);
    let snapshot = service.snapshot(end())?;
    let original: ServiceSnapshot = serde_json::from_value(pending["service"].clone())?;
    ensure!(
        matches!(
            (&original.running, &snapshot.running),
            (RunningState::Running { pid: old }, RunningState::Running { pid: new }) if old != new
        ),
        "fixture requires a different running PID after reboot"
    );
    service.verify_ready(&snapshot, end())?;
    let invocation = manager(&["show", "ww.service", "-p", "InvocationID", "--value"])?;
    assert!(matches!(
        owner.recover_until(&mut service, end())?,
        Outcome::Recovered {
            artifact,
            action: RecoveryAction::AbortedBeforeReplacement,
            live_ready: false,
        } if &artifact == expected.artifact()
    ));
    assert!(!owner.paths.journal.exists());
    assert_eq!(owner.current_generation()?.record(), expected.record());
    assert_eq!(std::fs::read(&owner.paths.executable)?, old);
    storage::verify(
        &owner.paths.artifact(expected.artifact()),
        expected.artifact(),
    )?;
    assert_eq!(service.verify_ready(&snapshot, end())?, snapshot);
    assert_eq!(
        manager(&["show", "ww.service", "-p", "InvocationID", "--value"])?,
        invocation
    );
    assert!(matches!(
        owner.recover_until(&mut service, end())?,
        Outcome::NoPendingTransaction
    ));
    Ok(())
}

#[test]
#[ignore = "requires disposable GNU ARM64 systemd and authenticated ELF fixtures"]
fn disposable_explicit_recovery_from_restarting_candidate() -> Result<()> {
    interrupted_candidate(false)
}

#[test]
#[ignore = "requires disposable GNU ARM64 systemd with legacy ww.service restart settings"]
fn disposable_legacy_restart_policy_refuses_upgrade() -> Result<()> {
    check_policy_refusal("StartLimitIntervalSec=infinity")
}

#[test]
#[ignore = "requires disposable GNU ARM64 systemd with an inactive SuccessAction=exit unit"]
fn disposable_success_action_refuses_upgrade() -> Result<()> {
    ensure!(
        manager(&["show", "ww.service", "-p", "ActiveState", "--value"])?.trim() == "inactive",
        "start with an inactive fixture before setup requests StopUnit"
    );
    check_policy_refusal("SuccessAction=none")
}

fn check_policy_refusal(expected: &str) -> Result<()> {
    let home = home()?;
    let old = bytes("WW_CONTAINMENT_OLD_ELF")?;
    let candidate = bytes("WW_RECOVERY_CANDIDATE_ELF")?;
    setup(&home, &old, None)?;
    let mut owner = UpgradeCoordinator::open(&home)?;
    let mut service = service::NativeService::new(&home);
    let running = service.snapshot(end())?;
    let refusal = owner
        .operator_upgrade_until(&mut service, end(), || {
            Ok(UpgradeRequest {
                installed: signed_generation(&old, 1),
                candidate: signed_candidate(&candidate, 2),
                bytes: candidate.as_slice(),
            })
        })
        .unwrap_err();
    assert!(format!("{refusal:#}").contains(expected), "{refusal:#}");
    assert_eq!(service.verify_ready(&running, end())?, running);
    assert_eq!(std::fs::read(&owner.paths.executable)?, old);
    assert!(!owner.paths.journal.exists());
    println!("refused unit policy before stopping A: {refusal:#}");
    Ok(())
}

#[test]
#[ignore = "requires disposable GNU ARM64 systemd with the generated three-start policy"]
fn disposable_candidate_start_budget() -> Result<()> {
    interrupted_candidate(true)
}

fn interrupted_candidate(exhaust_budget: bool) -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let home = home()?;
    let old = bytes("WW_CONTAINMENT_OLD_ELF")?;
    let candidate = bytes("WW_RECOVERY_CANDIDATE_ELF")?;
    let unit = home.join(".config/systemd/user/ww.service");
    let original = std::fs::read(&unit)?;
    let previous_generation = signed_generation(&old, 1);
    let candidate_generation = signed_generation(&candidate, 2);
    let unrelated_before = manager(&[
        "show",
        "unrelated-running.service",
        "-p",
        "MainPID",
        "-p",
        "InvocationID",
    ])?;
    let failed_before = manager(&[
        "show",
        "unrelated-failed.service",
        "-p",
        "ActiveState",
        "-p",
        "Result",
    ])?;
    setup(&home, &old, None)?;
    let metadata = || -> std::io::Result<Vec<_>> {
        [
            "host-upgrade-retained.json",
            "installed-release.json",
            "installation.json",
        ]
        .iter()
        .map(|name| std::fs::read(home.join(".ww").join(name)))
        .collect()
    };
    let original_metadata = metadata()?;
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "upgrade::genuine_recovery_tests::disposable_upgrade_worker",
            "--ignored",
            "--nocapture",
        ])
        .spawn()?;
    // The test controls only processes identified as the installed candidate.
    // SIGSTOP leaves the real manager running while the updater is killed.
    let result = (|| -> Result<()> {
        wait_for(|| {
            ensure!(
                child.try_wait()?.is_none(),
                "updater exited before candidate observation"
            );
            let journal = home.join(".ww/host-upgrade.json");
            let Ok(raw) = std::fs::read(journal) else {
                return Ok(false);
            };
            let value: serde_json::Value = serde_json::from_slice(&raw)?;
            Ok(value["work"]["transaction"]["phase"] == "Starting")
        })?;
        let first = candidate_process(&home, 0, &candidate, Some(&mut child))?;
        ensure!(
            child.try_wait()?.is_none(),
            "updater exited before candidate signal"
        );
        first.signal(libc::SIGSTOP)?;
        ensure!(
            unsafe { libc::kill(child.id() as i32, libc::SIGSTOP) } == 0,
            "updater SIGSTOP failed"
        );
        ensure!(
            std::fs::read(home.join(".ww/bin/ww"))? == candidate,
            "candidate bytes differ"
        );
        ensure!(
            unsafe { libc::kill(child.id() as i32, libc::SIGKILL) } == 0,
            "updater SIGKILL failed"
        );
        ensure!(
            child.wait()?.signal() == Some(libc::SIGKILL),
            "updater did not die by SIGKILL"
        );
        let mut owner = UpgradeCoordinator::open(&home)?;
        let journal_bytes = std::fs::read(&owner.paths.journal)?;
        let journal: serde_json::Value = serde_json::from_slice(&journal_bytes)?;
        ensure!(
            journal["work"]["transaction"]["phase"] == "Starting",
            "interruption did not retain Starting journal"
        );
        ensure!(
            std::fs::read(home.join(".ww/bin/ww"))? == candidate,
            "installed candidate bytes changed"
        );
        storage::verify(&owner.paths.executable, candidate_generation.artifact())?;
        let rollback = owner.paths.artifact(previous_generation.artifact());
        ensure!(
            std::fs::read(&rollback)? == old,
            "exact rollback bytes not retained"
        );
        storage::verify(&rollback, previous_generation.artifact())?;
        ensure!(
            std::fs::read(&unit)? == original,
            "operator unit changed before recovery"
        );
        ensure!(
            manager(&["show", "ww.service", "-p", "Restart", "--value"])?.trim() == "on-failure",
            "restart policy changed"
        );
        first.signal(libc::SIGKILL)?;
        if exhaust_budget {
            manager(&["daemon-reload"])?;
        }
        let mut last_pid = first.pid;
        for _ in 0..2 {
            let process = candidate_process(&home, last_pid, &candidate, None)?;
            ensure!(
                process.pid != last_pid,
                "manager did not create a new candidate process"
            );
            process.signal(libc::SIGSTOP)?;
            process.signal(libc::SIGKILL)?;
            last_pid = process.pid;
        }
        let restarts = manager(&["show", "ww.service", "-p", "NRestarts", "--value"])?;
        ensure!(
            restarts.trim().parse::<u64>()? >= 2,
            "candidate did not restart twice"
        );
        println!(
            "genuine Wetware candidate failed three times by identity-bound SIGKILL; updater killed; NRestarts={}",
            restarts.trim()
        );

        let mut service = service::NativeService::new(&home);
        if exhaust_budget {
            assert_terminal_budget()?;
            assert_eq!(std::fs::read(&owner.paths.journal)?, journal_bytes);
            assert_eq!(metadata()?, original_metadata);
            assert_eq!(std::fs::read(&owner.paths.executable)?, candidate);
            assert_eq!(std::fs::read(&rollback)?, old);
            // Use the installed CLI to acquire the lock and recover the recorded generation.
            drop(owner);
            let cli = Command::new(home.join(".ww/bin/ww"))
                .args(["upgrade", "--timeout-secs", "120", "--json"])
                .output()?;
            println!(
                "explicit recovery: {}",
                String::from_utf8_lossy(&cli.stdout)
            );
            ensure!(cli.status.success(), "installed B recovery failed: {cli:?}");
            let recovered: serde_json::Value = serde_json::from_slice(&cli.stdout)?;
            assert!(recovered["selected_artifact"].is_null());
            assert_eq!(recovered["outcome"]["action"], "restored-previous");
            assert_eq!(
                recovered["outcome"]["artifact"],
                serde_json::to_value(previous_generation.artifact())?
            );
            assert_eq!(recovered["outcome"]["live_ready"], true);
            owner = UpgradeCoordinator::open(&home)?;
        } else {
            wait_for(|| {
                Ok(
                    manager(&["show", "ww.service", "-p", "SubState", "--value"])?.trim()
                        == "auto-restart",
                )
            })?;
            owner.validate_recovery_executable(&previous_generation)?;
            owner.recover_until(&mut service, end())?;
        }
        ensure!(!owner.paths.journal.exists(), "recovery left journal");
        ensure!(
            std::fs::read(home.join(".ww/bin/ww"))? == old,
            "recovery did not restore exact previous bytes"
        );
        storage::verify(
            &owner.paths.executable,
            owner.current_generation()?.artifact(),
        )?;
        let current = service.snapshot(end())?;
        service.verify_ready(&current, end())?;
        ensure!(
            std::fs::read(&unit)? == original,
            "operator unit changed after recovery"
        );
        ensure!(
            manager(&[
                "show",
                "unrelated-running.service",
                "-p",
                "MainPID",
                "-p",
                "InvocationID"
            ])? == unrelated_before,
            "unrelated running unit changed"
        );
        ensure!(
            manager(&[
                "show",
                "unrelated-failed.service",
                "-p",
                "ActiveState",
                "-p",
                "Result"
            ])? == failed_before,
            "unrelated failed unit changed"
        );
        if exhaust_budget {
            assert_eq!(
                owner.current_generation()?.record(),
                previous_generation.record()
            );
            let outcome = owner.operator_upgrade_until(&mut service, end(), || {
                Ok(UpgradeRequest {
                    installed: signed_generation(&old, 1),
                    candidate: signed_candidate(&candidate, 2),
                    bytes: candidate.as_slice(),
                })
            })?;
            assert_eq!(outcome, Outcome::Installed { live_ready: true });
            let after = service.snapshot(end())?;
            service.verify_ready(&after, end())?;
            assert_eq!(
                owner.current_generation()?.record(),
                candidate_generation.record()
            );
            assert_eq!(std::fs::read(&rollback)?, old);
            assert!(!owner.paths.journal.exists());
            println!("fresh operator upgrade committed ready B after recovery, retained exact A");
        }
        println!(
            "PASS: exact rollback bytes, running executable identity, readiness, journal removal, operator configuration, unrelated running/failed units"
        );
        Ok(())
    })();
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    result
}

/// A rejected restart job may increment NRestarts. Count actual executions through
/// distinct verified candidate PIDs and check that the final activation never changes.
fn assert_terminal_budget() -> Result<()> {
    let property = |name| manager(&["show", "ww.service", "-p", name, "--value"]);
    let activation = property("ActiveEnterTimestampMonotonic")?;
    wait_for(|| Ok(property("SubState")?.trim() == "failed"))?;
    let terminal = || -> Result<()> {
        assert_eq!(property("ActiveState")?.trim(), "failed");
        assert_eq!(property("SubState")?.trim(), "failed");
        assert_eq!(property("MainPID")?.trim(), "0");
        assert_eq!(property("ActiveEnterTimestampMonotonic")?, activation);
        Ok(())
    };
    terminal()?;
    println!(
        "three candidate executions; terminal result={} NRestarts={}",
        property("Result")?.trim(),
        property("NRestarts")?.trim()
    );
    for operation in ["daemon-reload", "daemon-reexec"] {
        manager(&[operation])?;
        terminal()?;
        let status = Command::new("systemctl")
            .args(["--user", "restart", "ww.service"])
            .status()?;
        ensure!(
            !status.success(),
            "exhausted unit accepted restart after {operation}"
        );
        terminal()?;
    }
    std::thread::sleep(Duration::from_secs(11)); // Two 5-second RestartSec intervals.
    terminal()
}

struct CandidateProcess {
    pid: u32,
    descriptor: std::os::fd::OwnedFd,
}
impl CandidateProcess {
    fn signal(&self, signal: i32) -> Result<()> {
        use std::os::fd::AsRawFd;
        ensure!(
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    self.descriptor.as_raw_fd(),
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            } == 0,
            "candidate pidfd signal failed"
        );
        Ok(())
    }
}
fn candidate_process(
    home: &Path,
    previous_pid: u32,
    candidate_bytes: &[u8],
    mut updater: Option<&mut std::process::Child>,
) -> Result<CandidateProcess> {
    use std::os::{fd::FromRawFd, unix::fs::MetadataExt};
    let expected_inode = std::fs::metadata(home.join(".ww/bin/ww"))?;
    ensure!(
        std::fs::read(home.join(".ww/bin/ww"))? == candidate_bytes,
        "installed executable no longer equals authenticated candidate bytes before signaling"
    );
    let mut found = None;
    let mut last_mismatch = None;
    wait_for(|| {
        if let Some(child) = updater.as_deref_mut() {
            ensure!(
                child.try_wait()?.is_none(),
                "updater exited while awaiting candidate exec"
            );
        }
        let journal: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.join(".ww/host-upgrade.json"))?)?;
        ensure!(
            journal["work"]["transaction"]["phase"] == "Starting",
            "updater left Starting while awaiting candidate exec: {}",
            journal["work"]["transaction"]["phase"]
        );
        let pid: u32 = manager(&["show", "ww.service", "-p", "MainPID", "--value"])?
            .trim()
            .parse()?;
        if pid == 0 || pid == previous_pid {
            return Ok(false);
        }
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            return Ok(false);
        }
        let descriptor = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) };
        let Ok(running) = std::fs::metadata(format!("/proc/{pid}/exe")) else {
            return Ok(false);
        };
        let installed = std::fs::metadata(home.join(".ww/bin/ww"))?;
        ensure!(
            installed.dev() == expected_inode.dev() && installed.ino() == expected_inode.ino(),
            "installed candidate inode changed while awaiting exec; possible rollback"
        );
        if running.dev() != installed.dev() || running.ino() != installed.ino() {
            // Type=simple publishes MainPID before exec. Observe the process,
            // but never signal an executable other than the installed inode.
            let observation = (
                pid,
                std::fs::read_link(format!("/proc/{pid}/exe")).ok(),
                running.dev(),
                running.ino(),
                installed.dev(),
                installed.ino(),
            );
            if last_mismatch.as_ref() != Some(&observation) {
                println!(
                    "await candidate exec: pid/path/running-dev-ino/installed-dev-ino={observation:?}"
                );
                last_mismatch = Some(observation);
            }
            return Ok(false);
        }
        println!(
            "candidate exec verified: pid={pid} path={:?} dev={} ino={}",
            std::fs::read_link(format!("/proc/{pid}/exe"))?,
            running.dev(),
            running.ino()
        );
        found = Some(CandidateProcess { pid, descriptor });
        Ok(true)
    })?;
    Ok(found.unwrap())
}
