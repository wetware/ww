use super::tests::{signed_candidate, signed_generation, signed_proof, FIXTURE_TARGET, NEW, OLD};
use super::*;
use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
struct Managed {
    state: ServiceSnapshot,
    stop_fails: bool,
    ready_fails: bool,
    #[serde(default)]
    first_start_fails: bool,
    unsupported: bool,
    stop_unconfirmed: bool,
    stop_count: usize,
    start_count: usize,
    turnover_after_ready: bool,
    ready_observed: bool,
    #[serde(default)]
    persistent_path: Option<PathBuf>,
}
impl Managed {
    fn persist(&self) -> Result<()> {
        if let Some(path) = &self.persistent_path {
            std::fs::write(path, serde_json::to_vec(self)?)?;
        }
        Ok(())
    }
}
impl ServiceControl for Managed {
    fn snapshot(&mut self, _: Instant) -> Result<ServiceSnapshot> {
        if self.ready_observed && self.turnover_after_ready {
            self.state.running = RunningState::Running { pid: 999 };
            self.turnover_after_ready = false;
        }
        Ok(self.state.clone())
    }
    fn preflight(&mut self, _: &ServiceSnapshot, _: Instant) -> Result<()> {
        ensure!(!self.unsupported, "unsupported readiness configuration");
        Ok(())
    }
    fn quiesce(
        &mut self,
        before: &ServiceSnapshot,
        _: &MutationLock,
        _: Instant,
    ) -> Result<ServiceSnapshot> {
        same_configuration(before, &self.state)?;
        self.stop_count += 1;
        ensure!(!self.stop_fails, "stop failed");
        if !self.stop_unconfirmed {
            self.state.running = RunningState::Stopped;
        }
        self.persist()?;
        Ok(self.state.clone())
    }
    fn verify_ready(&mut self, before: &ServiceSnapshot, _: Instant) -> Result<ServiceSnapshot> {
        same_configuration(before, &self.state)?;
        ensure!(
            !self.state.failed && !self.ready_fails,
            "service is not ready"
        );
        ensure!(
            matches!(self.state.running, RunningState::Running { .. }),
            "service is not running"
        );
        Ok(self.state.clone())
    }
    fn start_ready(
        &mut self,
        before: &ServiceSnapshot,
        _: &MutationLock,
        _: Instant,
    ) -> Result<ServiceSnapshot> {
        same_configuration(before, &self.state)?;
        assert_eq!(self.state.running, RunningState::Stopped);
        self.start_count += 1;
        self.ready_observed = true;
        self.state.running = RunningState::Running {
            pid: 500 + self.start_count as u32,
        };
        self.persist()?;
        ensure!(
            !self.ready_fails && !(self.first_start_fails && self.start_count == 1),
            "readiness failed"
        );
        Ok(self.state.clone())
    }
}
fn setup(running: bool) -> (tempfile::TempDir, UpgradeCoordinator, Managed) {
    storage::faults::configure(None);
    let home = tempfile::tempdir().unwrap();
    for sub in [".ww/bin", ".ww/fhs/bin", ".ww/fhs/boot"] {
        std::fs::create_dir_all(home.path().join(sub)).unwrap();
    }
    for (file, bytes) in [
        ("bin/ww", OLD),
        ("fhs/bin/status.wasm", b"status".as_slice()),
        ("fhs/boot/kernel.wasm", b"kernel".as_slice()),
    ] {
        std::fs::write(home.path().join(".ww").join(file), bytes).unwrap();
    }
    std::fs::set_permissions(
        home.path().join(".ww/bin/ww"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let receipt = Receipt {
        additional: Default::default(),
        version: 2,
        hashes: [
            blake3::hash(OLD).to_hex().to_string(),
            blake3::hash(b"kernel").to_hex().to_string(),
            blake3::hash(b"status").to_hex().to_string(),
            String::new(),
            String::new(),
        ],
        previous: None,
        complete: true,
    };
    storage::write_record(
        &home.path().join(".ww/installation.json"),
        &receipt.encode().unwrap(),
    )
    .unwrap();
    let mut owner = UpgradeCoordinator::open(home.path()).unwrap();
    owner
        .initialize_completed_installation(&signed_generation(OLD, 1))
        .unwrap();
    let service = Managed {
        state: ServiceSnapshot {
            registered: true,
            enabled: EnabledState::Disabled,
            running: if running {
                RunningState::Running { pid: 400 }
            } else {
                RunningState::Stopped
            },
            failed: false,
            executable: Some(home.path().join(".ww/bin/ww")),
            configuration_identity: "unchanged custom unit".into(),
        },
        stop_fails: false,
        ready_fails: false,
        first_start_fails: false,
        unsupported: false,
        stop_unconfirmed: false,
        stop_count: 0,
        start_count: 0,
        turnover_after_ready: false,
        ready_observed: false,
        persistent_path: None,
    };
    (home, owner, service)
}
fn request() -> UpgradeRequest<&'static [u8]> {
    UpgradeRequest {
        installed: signed_generation(OLD, 1),
        candidate: signed_candidate(NEW, 2),
        bytes: NEW,
    }
}
fn end() -> Instant {
    Instant::now() + Duration::from_secs(30)
}
fn upgrade(owner: &mut UpgradeCoordinator, service: &mut Managed) -> Result<Outcome> {
    owner.operator_upgrade_until(service, end(), || Ok(request()))
}

#[test]
fn completed_installer_does_not_create_startup_authority() {
    let (_home, owner, _) = setup(false);
    assert!(!owner.paths.store.join("startup-state.json").exists());
    assert!(!owner.paths.store.join("startup-contract.json").exists());
    assert_eq!(
        owner.current_generation().unwrap().record(),
        signed_generation(OLD, 1).record()
    );
}
#[test]
fn reduced_forward_rollback_preserve_stopped_and_disabled_running_dispositions() {
    for running in [false, true] {
        let (_home, mut owner, mut service) = setup(running);
        assert_eq!(
            upgrade(&mut owner, &mut service).unwrap(),
            Outcome::Installed {
                live_ready: running
            }
        );
        assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), NEW);
        assert_eq!(service.state.enabled, EnabledState::Disabled);
        assert_eq!(
            owner.operator_rollback_until(&mut service, end()).unwrap(),
            Outcome::Installed {
                live_ready: running
            }
        );
        assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
        assert_eq!(service.start_count, if running { 2 } else { 0 });
        assert!(!owner.paths.journal.exists());
    }
}
#[test]
fn native_upgrade_rollback_and_recovery_reconcile_glia_shim() -> Result<()> {
    let (home, mut owner, mut service) = setup(true);
    let shim = home.path().join(".ww/bin/glia");
    let expected = crate::installation_state::glia_shim_bytes(home.path())?;
    let assert_shim = || -> Result<()> {
        assert_eq!(std::fs::read(&shim)?, expected);
        assert_eq!(
            std::fs::metadata(&shim)?.permissions().mode() & 0o777,
            0o755
        );
        Ok(())
    };

    std::fs::remove_file(&shim)?;
    assert_eq!(
        owner.operator_upgrade_until(&mut service, end(), || Ok(UpgradeRequest {
            installed: signed_generation(OLD, 1),
            candidate: signed_candidate(OLD, 9),
            bytes: OLD,
        }))?,
        Outcome::AlreadyInstalled
    );
    assert_shim()?;

    std::fs::remove_file(&shim)?;
    assert_eq!(
        upgrade(&mut owner, &mut service)?,
        Outcome::Installed { live_ready: true }
    );
    assert_shim()?;
    assert_eq!(std::fs::read(&owner.paths.executable)?, NEW);

    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o644))?;
    assert_eq!(
        owner.operator_rollback_until(&mut service, end())?,
        Outcome::Installed { live_ready: true }
    );
    assert_shim()?;
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);

    service.ready_fails = true;
    assert!(upgrade(&mut owner, &mut service).is_err());
    assert!(owner.paths.journal.exists());
    std::fs::remove_file(&shim)?;
    service.ready_fails = false;
    assert!(matches!(
        owner.recover_until(&mut service, end())?,
        Outcome::Recovered {
            action: RecoveryAction::RestoredPrevious,
            live_ready: true,
            ..
        }
    ));
    assert_shim()?;
    assert!(!owner.paths.journal.exists());

    let alias = home.path().join(".ww/bin/glia-alias");
    std::fs::hard_link(&shim, &alias)?;
    let error = upgrade(&mut owner, &mut service).unwrap_err();
    assert!(format!("{error:#}").contains("hardlinks"), "{error:#}");
    assert_shim()?;
    assert_eq!(std::fs::read(&alias)?, expected);
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
    assert!(!owner.paths.journal.exists());
    std::fs::remove_file(&alias)?;

    std::fs::write(&shim, b"altered")?;
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))?;
    let error = upgrade(&mut owner, &mut service).unwrap_err();
    assert!(
        format!("{error:#}").contains("unrecognized or altered installation file"),
        "{error:#}"
    );
    assert_eq!(std::fs::read(&shim)?, b"altered");
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
    assert!(!owner.paths.journal.exists());
    Ok(())
}

#[test]
fn dev_install_preserves_signed_history_and_service_disposition_on_rerun() -> Result<()> {
    for running in [false, true] {
        let (_home, mut owner, mut service) = setup(running);
        upgrade(&mut owner, &mut service)?;
        let signed: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&owner.paths.retained)?)?;
        let locator = std::fs::read(&owner.paths.locator)?;
        let starts = service.start_count;
        let bytes = b"local bytes";
        assert_eq!(
            owner.install_dev_until(&mut service, end(), bytes, "local-revision")?,
            Outcome::Installed {
                live_ready: running
            }
        );
        assert_eq!(service.start_count, starts + usize::from(running));
        assert_eq!(service.state.running == RunningState::Stopped, !running);
        assert_eq!(std::fs::read(&owner.paths.executable)?, bytes);
        assert_eq!(std::fs::read(&owner.paths.locator)?, locator);
        let (baseline, local) = owner.signed_baseline()?;
        assert!(local);
        assert_eq!(baseline.record(), signed_generation(NEW, 2).record());
        assert!(owner.current_generation().is_err());
        let retained = std::fs::read(&owner.paths.retained)?;
        let record: serde_json::Value = serde_json::from_slice(&retained)?;
        assert_eq!(record["current"], signed["current"]);
        assert_eq!(record["previous"], signed["previous"]);
        assert_eq!(record["local_build"]["revision"], "local-revision");
        let artifact: ArtifactIdentity =
            serde_json::from_value(record["local_build"]["artifact"].clone())?;
        let receipt = Receipt::decode(&std::fs::read(&owner.paths.receipt)?)?;
        assert_eq!(
            storage::verify(&owner.paths.executable, &artifact)?,
            receipt.executable_digest()
        );

        let counts = (service.start_count, service.stop_count);
        assert_eq!(
            owner.install_dev_until(&mut service, end(), bytes, "local-revision")?,
            Outcome::AlreadyInstalled
        );
        assert_eq!((service.start_count, service.stop_count), counts);
        assert_eq!(std::fs::read(&owner.paths.retained)?, retained);
        assert!(!owner.paths.journal.exists());
    }
    Ok(())
}

#[test]
fn signed_upgrade_from_dev_keeps_the_last_signed_rollback() -> Result<()> {
    let (_home, mut owner, mut service) = setup(false);
    owner.install_dev_until(&mut service, end(), b"dev", "local-revision")?;
    storage::faults::fail_on("native.phase.Installed");
    let error = upgrade(&mut owner, &mut service).unwrap_err();
    storage::faults::configure(None);
    assert!(format!("{error:#}").contains("native.phase.Installed"));
    assert_eq!(std::fs::read(&owner.paths.executable)?, b"dev");
    assert!(owner.signed_baseline()?.1);
    assert!(!owner.paths.journal.exists());

    upgrade(&mut owner, &mut service)?;
    assert_eq!(std::fs::read(&owner.paths.executable)?, NEW);
    owner.operator_rollback_until(&mut service, end())?;
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
    assert_eq!(
        owner.current_generation()?.record(),
        signed_generation(OLD, 1).record()
    );
    Ok(())
}

#[test]
fn failed_dev_restart_restores_signed_or_local_installation() -> Result<()> {
    for local in [false, true] {
        let (_home, mut owner, mut service) = setup(!local);
        if local {
            owner.install_dev_until(&mut service, end(), b"first build", "first-revision")?;
            service.state.running = RunningState::Running { pid: 400 };
        }
        let snapshot = |owner: &UpgradeCoordinator| {
            let paths = &owner.paths;
            [
                &paths.executable,
                &paths.receipt,
                &paths.retained,
                &paths.locator,
            ]
            .map(|path| std::fs::read(path).unwrap())
        };
        let before = snapshot(&owner);
        service.first_start_fails = true;
        let error = owner
            .install_dev_until(&mut service, end(), b"local bytes", "local-revision")
            .unwrap_err();
        assert!(format!("{error:#}").contains("readiness failed"));
        assert_eq!(service.start_count, 2);
        assert!(matches!(
            service.state.running,
            RunningState::Running { .. }
        ));
        assert_eq!(snapshot(&owner), before);
        assert_eq!(owner.signed_baseline()?.1, local);
        assert!(!owner.paths.journal.exists());
    }
    Ok(())
}

#[test]
fn rotated_trust_rejects_new_old_key_candidate_and_recovers_exact_retained_generation() -> Result<()>
{
    use provenance::{IndependentTrustSource, NewUpgradeCandidate};

    let (home, mut owner, mut service) = setup(true);
    let installed = owner.current_generation()?;
    let retained_r1 = installed.record().clone();
    let (old_key_proof, k1) = signed_proof(NEW, 2, [7; 32]);
    let (new_key_proof, k2) = signed_proof(NEW, 2, [8; 32]);
    let path = home.path().join("release-keys");
    std::fs::write(&path, k1)?;
    let trust = IndependentTrustSource::from_path(&path)?;
    std::fs::write(&path, k2)?;

    assert!(NewUpgradeCandidate::from_proof(old_key_proof, &trust, FIXTURE_TARGET).is_err());
    let select = || {
        let candidate =
            NewUpgradeCandidate::from_proof(new_key_proof.clone(), &trust, FIXTURE_TARGET)?;
        Ok(UpgradeRequest {
            installed: signed_generation(OLD, 1),
            candidate,
            bytes: NEW,
        })
    };
    service.first_start_fails = true;
    let error = owner
        .operator_upgrade_until(&mut service, end(), select)
        .unwrap_err();
    assert!(format!("{error:#}").contains("readiness failed"));
    assert_eq!(owner.current_generation()?.record(), &retained_r1);
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
    assert!(!owner.paths.journal.exists());

    let outcome = owner.operator_upgrade_until(&mut service, end(), select)?;
    assert_eq!(outcome, Outcome::Installed { live_ready: true });
    assert_eq!(std::fs::read(&owner.paths.executable)?, NEW);

    let outcome = owner.operator_rollback_until(&mut service, end())?;
    assert_eq!(outcome, Outcome::Installed { live_ready: true });
    assert_eq!(owner.current_generation()?.record(), &retained_r1);
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
    Ok(())
}

#[test]
fn failed_or_unconfirmed_stop_never_replaces_executable() {
    for failed in [false, true] {
        let (_home, mut owner, mut service) = setup(true);
        service.stop_fails = failed;
        service.stop_unconfirmed = !failed;
        assert!(upgrade(&mut owner, &mut service).is_err());
        assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
        assert!(owner.paths.journal.exists());
        service.stop_fails = false;
        service.stop_unconfirmed = false;
        assert!(matches!(
            owner.recover_until(&mut service, end()).unwrap(),
            Outcome::Recovered {
                action: RecoveryAction::RestoredPrevious,
                live_ready: true,
                ..
            }
        ));
    }
}
#[test]
fn unsupported_readiness_or_unmanaged_service_refuses_before_journal_or_candidate_stage() {
    for unmanaged in [false, true] {
        let (_home, mut owner, mut service) = setup(true);
        service.unsupported = !unmanaged;
        if unmanaged {
            service.state.registered = false;
            service.state.running = RunningState::Stopped;
            service.state.executable = None;
        }
        assert!(upgrade(&mut owner, &mut service).is_err());
        assert!(!owner.paths.journal.exists());
        assert!(!owner
            .paths
            .artifact(signed_generation(NEW, 2).artifact())
            .exists());
        assert_eq!(service.stop_count, 0);
    }
}
#[test]
fn failed_rollback_retains_journal_for_explicit_recovery() {
    let (_home, mut owner, mut service) = setup(true);
    service.ready_fails = true;
    assert!(upgrade(&mut owner, &mut service).is_err());
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
    assert_eq!(service.state.running, RunningState::Stopped);
    assert!(owner.recover_until(&mut service, end()).is_err());
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
    assert!(owner.paths.journal.exists());
    service.ready_fails = false;
    assert!(matches!(
        owner.recover_until(&mut service, end()).unwrap(),
        Outcome::Recovered {
            action: RecoveryAction::RestoredPrevious,
            live_ready: true,
            ..
        }
    ));
    assert!(!owner.paths.journal.exists());
}
#[test]
fn corrupt_retained_rollback_refuses_before_replacement() {
    let (_home, mut owner, mut service) = setup(false);
    upgrade(&mut owner, &mut service).unwrap();
    std::fs::write(
        owner.paths.artifact(signed_generation(OLD, 1).artifact()),
        b"corrupt",
    )
    .unwrap();
    assert!(owner.operator_rollback_until(&mut service, end()).is_err());
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), NEW);
    assert!(!owner.paths.journal.exists());
}
#[test]
fn exact_artifact_noop_keeps_provenance_service_and_previous_generation() {
    let (_home, mut owner, mut service) = setup(true);
    let before = std::fs::read(&owner.paths.retained).unwrap();
    assert_eq!(
        owner
            .operator_upgrade_until(&mut service, end(), || Ok(UpgradeRequest {
                installed: signed_generation(OLD, 1),
                candidate: signed_candidate(OLD, 9),
                bytes: OLD
            }))
            .unwrap(),
        Outcome::AlreadyInstalled
    );
    assert_eq!(std::fs::read(&owner.paths.retained).unwrap(), before);
    assert_eq!((service.start_count, service.stop_count), (0, 0));
}
#[test]
fn damaged_journal_repair_authenticates_existing_bytes_archives_evidence_and_requires_ack() {
    let (_home, mut owner, mut service) = setup(true);
    storage::write_record(&owner.paths.journal, b"{broken").unwrap();
    assert!(upgrade(&mut owner, &mut service).is_err());
    assert!(owner
        .repair_baseline_until(end(), &signed_generation(NEW, 2), true)
        .is_err());
    assert!(owner
        .repair_baseline_until(end(), &signed_generation(OLD, 1), false)
        .is_err());
    let repair = owner
        .repair_baseline_until(end(), &signed_generation(OLD, 1), true)
        .unwrap();
    assert_eq!(
        std::fs::read(repair.archive.join("journal")).unwrap(),
        b"{broken"
    );
    assert!(repair.archive.join("manifest.json").exists());
    assert!(!repair.historical_rollback_available && !repair.live_ready);
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
    assert_eq!((service.start_count, service.stop_count), (0, 0));
    upgrade(&mut owner, &mut service).unwrap();
    owner.operator_rollback_until(&mut service, end()).unwrap();
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
}
#[test]
fn repair_preserves_authenticated_previous_generation_and_all_other_artifacts() {
    let (_home, mut owner, mut service) = setup(false);
    upgrade(&mut owner, &mut service).unwrap();
    let unrelated = owner.paths.store.join("preserve-unknown-artifact");
    std::fs::write(&unrelated, b"historical evidence").unwrap();
    storage::write_record(&owner.paths.journal, b"{\"version\":99}").unwrap();
    let result = owner
        .repair_baseline_until(end(), &signed_generation(NEW, 2), false)
        .unwrap();
    assert!(result.historical_rollback_available);
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"historical evidence");
    owner.operator_rollback_until(&mut service, end()).unwrap();
}
#[test]
fn candidate_copy_checks_size_digest_and_keeps_installed_bytes() {
    for bytes in [
        b"bad".as_slice(),
        b"new native bytes x".as_slice(),
        b"new native byteX".as_slice(),
    ] {
        let (_home, mut owner, mut service) = setup(false);
        assert!(owner
            .operator_upgrade_until(&mut service, end(), || Ok(UpgradeRequest {
                installed: signed_generation(OLD, 1),
                candidate: signed_candidate(NEW, 2),
                bytes
            }))
            .is_err());
        assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
        assert!(!owner.paths.journal.exists());
    }
}
#[test]
fn native_faults_at_every_durable_boundary_recover_idempotently() {
    for running in [false, true] {
        let (_home, mut owner, mut service) = setup(running);
        storage::faults::configure(None);
        upgrade(&mut owner, &mut service).unwrap();
        let trace = storage::faults::trace();
        for (point, label) in trace.iter().enumerate() {
            let (_home, mut owner, mut service) = setup(running);
            storage::faults::configure(Some(point + 1));
            let _ = upgrade(&mut owner, &mut service);
            storage::faults::configure(None);
            owner
                .recover_until(&mut service, end())
                .unwrap_or_else(|e| panic!("running={running} point={point} {label}: {e:#}"));
            assert_eq!(
                owner.recover_until(&mut service, end()).unwrap(),
                Outcome::NoPendingTransaction
            );
            let bytes = std::fs::read(&owner.paths.executable).unwrap();
            assert!(bytes == OLD || bytes == NEW);
            owner.current_generation().unwrap();
        }
    }
}
#[test]
fn early_recovery_accepts_a_new_ready_process_of_the_original_generation() -> Result<()> {
    for label in ["native.staging", "native.phase.Ready"] {
        let (home, mut owner, mut service) = setup(true);
        let original = owner.current_generation()?.record().clone();
        let retained = std::fs::read(&owner.paths.retained)?;
        storage::faults::fail_on(label);
        let error = upgrade(&mut owner, &mut service).unwrap_err();
        assert!(format!("{error:#}").contains(label));
        storage::faults::configure(None);
        drop(owner);

        let mut owner = UpgradeCoordinator::open(home.path())?;
        let journal = std::fs::read(&owner.paths.journal)?;
        // A reused PID alone cannot identify a ready Host after reboot.
        service.ready_fails = true;
        assert!(owner.recover_until(&mut service, end()).is_err());
        service.ready_fails = false;
        service.state.running = RunningState::Stopped;
        assert!(owner.recover_until(&mut service, end()).is_err());
        service.state.running = RunningState::Running { pid: 987 };
        service.state.enabled = EnabledState::Enabled;
        assert!(owner.recover_until(&mut service, end()).is_err());
        assert_eq!(std::fs::read(&owner.paths.journal)?, journal);

        service.state.enabled = EnabledState::Disabled;
        let recovered = owner.recover_until(&mut service, end())?;
        assert_eq!(
            recovered,
            Outcome::Recovered {
                artifact: original.artifact.clone(),
                action: RecoveryAction::AbortedBeforeReplacement,
                live_ready: false,
            }
        );
        assert_eq!(service.state.running, RunningState::Running { pid: 987 });
        assert_eq!((service.stop_count, service.start_count), (0, 0));
        assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
        assert_eq!(std::fs::read(&owner.paths.retained)?, retained);
        assert_eq!(owner.current_generation()?.record(), &original);
        assert!(!owner.paths.journal.exists());
        assert_eq!(
            owner.recover_until(&mut service, end())?,
            Outcome::NoPendingTransaction
        );
    }
    Ok(())
}

#[test]
fn terminal_recovery_requires_recorded_disposition() {
    let (_home, mut owner, mut service) = setup(true);
    storage::faults::configure(None);
    upgrade(&mut owner, &mut service).unwrap();
    let point = storage::faults::trace()
        .iter()
        .position(|label| label == "native.phase.Committed")
        .unwrap()
        + 1;
    for running in [false, true] {
        let (_home, mut owner, mut service) = setup(running);
        // The stopped path has fewer checkpoints; locate its own commit point.
        storage::faults::configure(None);
        upgrade(&mut owner, &mut service).unwrap();
        let commit = if running {
            point
        } else {
            storage::faults::trace()
                .iter()
                .position(|label| label == "native.phase.Committed")
                .unwrap()
                + 1
        };
        let (_home, mut owner, mut service) = setup(running);
        storage::faults::configure(Some(commit));
        assert!(upgrade(&mut owner, &mut service).is_err());
        storage::faults::configure(None);
        let journal = std::fs::read(&owner.paths.journal).unwrap();
        if running {
            service.ready_fails = true;
        } else {
            service.state.running = RunningState::Running { pid: 987 };
        }
        assert!(owner.recover_until(&mut service, end()).is_err());
        assert_eq!(std::fs::read(&owner.paths.journal).unwrap(), journal);
        assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), NEW);
    }
}
#[test]
fn baseline_repair_faults_preserve_damaged_evidence_and_resume() {
    let (_home, mut owner, _) = setup(false);
    storage::write_record(&owner.paths.journal, b"damaged").unwrap();
    storage::faults::configure(None);
    owner
        .repair_baseline_until(end(), &signed_generation(OLD, 1), true)
        .unwrap();
    let trace = storage::faults::trace();
    for (point, label) in trace.iter().enumerate() {
        let (_home, mut owner, _) = setup(false);
        storage::write_record(&owner.paths.journal, b"damaged").unwrap();
        storage::faults::configure(Some(point + 1));
        let _ = owner.repair_baseline_until(end(), &signed_generation(OLD, 1), true);
        storage::faults::configure(None);
        owner
            .repair_baseline_until(end(), &signed_generation(OLD, 1), true)
            .unwrap_or_else(|e| panic!("repair point={point} {label}: {e:#}"));
        assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
        owner.current_generation().unwrap();
        assert!(std::fs::read_dir(&owner.paths.store)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| std::fs::read(e.path().join("journal")).ok().as_deref()
                == Some(b"damaged".as_slice())));
    }
}

#[test]
fn baseline_repair_cannot_discard_a_known_recoverable_transaction() {
    let (_home, mut owner, mut service) = setup(true);
    service.ready_fails = true;
    assert!(upgrade(&mut owner, &mut service).is_err());
    let journal = std::fs::read(&owner.paths.journal).unwrap();
    assert!(owner
        .repair_baseline_until(end(), &signed_generation(NEW, 2), true)
        .is_err());
    assert_eq!(std::fs::read(&owner.paths.journal).unwrap(), journal);
}
#[test]
fn baseline_repair_preserves_oversized_damaged_records_without_parsing_them() {
    let (_home, mut owner, _) = setup(false);
    let damaged = vec![b'x'; storage::MAX_RECORD + 1];
    std::fs::write(&owner.paths.retained, &damaged).unwrap();
    let repair = owner
        .repair_baseline_until(end(), &signed_generation(OLD, 1), true)
        .unwrap();
    assert_eq!(
        std::fs::read(repair.archive.join("retained")).unwrap(),
        damaged
    );
}

fn crash_action(owner: &mut UpgradeCoordinator, service: &mut Managed, action: &str) -> Result<()> {
    match action {
        "upgrade" => {
            upgrade(owner, service)?;
        }
        "rollback" => {
            owner.operator_rollback_until(service, end())?;
        }
        "recover" => {
            owner.recover_until(service, end())?;
        }
        "repair" => {
            owner.repair_baseline_until(end(), &signed_generation(OLD, 1), true)?;
        }
        _ => panic!("unknown reduced crash action"),
    }
    Ok(())
}
fn crash_setup(action: &str) -> (tempfile::TempDir, UpgradeCoordinator, Managed) {
    let (home, mut owner, mut service) = setup(true);
    if action == "upgrade" {
        // Exercise the reported GID where this user is permitted to assign it.
        if let Err(error) = chown(&owner.paths.executable, None, Some(204)) {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        }
        std::fs::set_permissions(
            &owner.paths.executable,
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    if action == "rollback" {
        upgrade(&mut owner, &mut service).unwrap();
    }
    if action == "recover" {
        service.ready_fails = true;
        assert!(upgrade(&mut owner, &mut service).is_err());
        service.ready_fails = false;
    }
    if action == "repair" {
        storage::write_record(&owner.paths.journal, b"damaged").unwrap();
    }
    std::fs::write(
        home.path().join("service-fixture.json"),
        serde_json::to_vec(&service).unwrap(),
    )
    .unwrap();
    (home, owner, service)
}
#[test]
#[ignore = "subprocess fixture used by reduced crash matrix"]
fn reduced_crash_worker() {
    let home = PathBuf::from(std::env::var_os("WW_REDUCED_CRASH_HOME").unwrap());
    let mut owner = UpgradeCoordinator::open(&home).unwrap();
    let mut service: Managed =
        serde_json::from_slice(&std::fs::read(home.join("service-fixture.json")).unwrap()).unwrap();
    service.persistent_path = Some(home.join("service-fixture.json"));
    let point: usize = std::env::var("WW_REDUCED_CRASH_POINT")
        .unwrap()
        .parse()
        .unwrap();
    storage::faults::exit_at(point);
    crash_action(
        &mut owner,
        &mut service,
        &std::env::var("WW_REDUCED_CRASH_ACTION").unwrap(),
    )
    .unwrap();
    panic!("crash point not reached");
}
#[test]
fn reduced_process_exit_covers_each_phase_and_durable_operation_kind() {
    super::tests::run_isolated_crash_matrix(
        "upgrade::reduced_tests::reduced_crash_matrix_worker",
        &[
            "post-rename recovery verified",
            "reduced crash matrix complete",
        ],
        Duration::from_secs(300),
    );
}
#[test]
#[ignore = "isolated matrix worker bounds all subprocess diagnostics and execution"]
fn reduced_crash_matrix_worker() {
    for action in ["upgrade", "rollback", "recover", "repair"] {
        let (_home, mut owner, mut service) = crash_setup(action);
        storage::faults::configure(None);
        crash_action(&mut owner, &mut service, action).unwrap();
        let trace = storage::faults::trace();
        let mut labels = std::collections::BTreeSet::new();
        for (point, label) in trace.iter().enumerate() {
            // Every distinct durable filesystem boundary and every transaction
            // phase gets a real process exit. The fault matrix covers repeated
            // occurrences at each metadata destination as well.
            if !labels.insert(label.clone()) {
                continue;
            }
            let (home, owner, _service) = crash_setup(action);
            let original = std::fs::metadata(&owner.paths.executable).unwrap();
            drop(owner);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "upgrade::reduced_tests::reduced_crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("WW_REDUCED_CRASH_HOME", home.path())
                .env("WW_REDUCED_CRASH_POINT", (point + 1).to_string())
                .env("WW_REDUCED_CRASH_ACTION", action)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(86),
                "{action} {label}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            storage::faults::configure(None);
            let mut service: Managed = serde_json::from_slice(
                &std::fs::read(home.path().join("service-fixture.json")).unwrap(),
            )
            .unwrap();
            let mut owner = UpgradeCoordinator::open(home.path()).unwrap();
            if action == "upgrade" && label == "native.executable.renamed" {
                check_interrupted_replacement(&mut owner, &mut service, &original).unwrap();
                eprintln!("post-rename recovery verified");
            } else if action == "repair" {
                owner
                    .repair_baseline_until(end(), &signed_generation(OLD, 1), true)
                    .unwrap_or_else(|e| panic!("{action} {label}: {e:#}"));
            } else {
                if action == "upgrade" && label == "native.phase.Replacing" {
                    check_replacement_before_rename(&mut owner, &mut service).unwrap();
                }
                if action == "upgrade" && label == "native.phase.Verified" {
                    check_recovery_containment(&mut owner, &mut service).unwrap();
                }
                if action == "recover" && label == "native.phase.Restored" {
                    let journal = std::fs::read(&owner.paths.journal).unwrap();
                    let actions = (service.stop_count, service.start_count);
                    let original = std::fs::metadata(&owner.paths.executable)
                        .unwrap()
                        .permissions();
                    std::fs::set_permissions(
                        &owner.paths.executable,
                        std::fs::Permissions::from_mode(original.mode() ^ 0o040),
                    )
                    .unwrap();
                    assert!(owner.recover_until(&mut service, end()).is_err());
                    assert_eq!(std::fs::read(&owner.paths.journal).unwrap(), journal);
                    assert_eq!((service.stop_count, service.start_count), actions);
                    std::fs::set_permissions(&owner.paths.executable, original).unwrap();
                }
                owner
                    .recover_until(&mut service, end())
                    .unwrap_or_else(|e| panic!("{action} {label}: {e:#}"));
            }
            assert!(!owner.paths.journal.exists(), "{action} {label}");
            owner
                .current_generation()
                .unwrap_or_else(|e| panic!("{action} {label}: {e:#}"));
            assert_eq!(
                owner.recover_until(&mut service, end()).unwrap(),
                Outcome::NoPendingTransaction
            );
        }
        eprintln!(
            "{action}: {} distinct real process-exit boundaries",
            labels.len()
        );
    }
    eprintln!("reduced crash matrix complete");
}

fn check_recovery_containment(owner: &mut UpgradeCoordinator, service: &mut Managed) -> Result<()> {
    let journal = std::fs::read(&owner.paths.journal)?;
    let running = service.state.clone();
    assert!(matches!(running.running, RunningState::Running { .. }));
    let actions = (service.stop_count, service.start_count);
    let mut missing: serde_json::Value = serde_json::from_slice(&journal)?;
    missing["work"]["transaction"]
        .as_object_mut()
        .unwrap()
        .remove("executable_metadata");
    let missing = serde_json::to_vec(&missing)?;
    std::fs::write(&owner.paths.journal, &missing)?;
    for deadline in [Instant::now(), end()] {
        assert!(owner.recover_until(service, deadline).is_err());
        assert_eq!(service.state, running);
        assert_eq!((service.stop_count, service.start_count), actions);
        assert_eq!(std::fs::read(&owner.paths.journal)?, missing);
    }
    std::fs::write(&owner.paths.journal, &journal)?;

    let cached = owner.paths.artifact(signed_generation(OLD, 1).artifact());
    std::fs::set_permissions(&cached, std::fs::Permissions::from_mode(0o755))?;
    assert!(owner.recover_until(service, end()).is_err());
    assert_eq!(service.state, running);
    assert_eq!((service.stop_count, service.start_count), actions);
    assert_eq!(std::fs::read(&owner.paths.journal)?, journal);
    std::fs::set_permissions(cached, std::fs::Permissions::from_mode(0o700))?;

    // Other recovery I/O failures still contain an already-running candidate.
    storage::faults::fail_on("stage.write.after");
    let error = owner.recover_until(service, end()).unwrap_err();
    storage::faults::configure(None);
    assert!(format!("{error:#}").contains("stage.write.after"));
    assert_eq!(service.state.running, RunningState::Stopped);
    assert_eq!(
        (service.stop_count, service.start_count),
        (actions.0 + 1, actions.1)
    );
    let contained: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&owner.paths.journal)?)?;
    assert_eq!(contained["work"]["transaction"]["phase"], "Containing");
    assert_eq!(std::fs::read(&owner.paths.executable)?, NEW);
    Ok(())
}

fn check_replacement_before_rename(
    owner: &mut UpgradeCoordinator,
    service: &mut Managed,
) -> Result<()> {
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
    let replacement = owner.paths.store.join("replacement");
    assert_eq!(std::fs::read(&replacement)?, NEW);
    let saved = owner.paths.store.join("saved-fixture");
    std::fs::rename(&replacement, &saved)?;
    assert_replacing_refusal(owner, service)?;
    std::fs::rename(saved, &replacement)?;

    std::fs::write(&replacement, OLD)?;
    assert_replacing_refusal(owner, service)?;
    assert_eq!(std::fs::read(&replacement)?, OLD);
    std::fs::write(&replacement, NEW)?;

    std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o755))?;
    assert_replacing_refusal(owner, service)?;
    std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

// The existing subprocess matrix exits at this checkpoint before either directory sync.
fn check_interrupted_replacement(
    owner: &mut UpgradeCoordinator,
    service: &mut Managed,
    original: &std::fs::Metadata,
) -> Result<()> {
    let old = signed_generation(OLD, 1);
    let new = signed_generation(NEW, 2);
    let journal = std::fs::read(&owner.paths.journal)?;
    let mut record: serde_json::Value = serde_json::from_slice(&journal)?;
    let j = &mut record["work"]["transaction"];
    assert_eq!(j["phase"], "Replacing");
    assert_eq!(j["stop_intent"], true);
    assert_eq!(std::fs::read(&owner.paths.executable)?, NEW);
    assert_eq!(service.state.running, RunningState::Stopped);
    assert_eq!((service.stop_count, service.start_count), (1, 0));

    assert_eq!(
        j["executable_metadata"],
        serde_json::json!({"uid": original.uid(), "gid": original.gid(), "mode": 0o700})
    );
    let old_proof = owner.paths.proof(&old.record().proof)?;
    let new_proof = owner.paths.proof(&new.record().proof)?;
    for (path, inconsistent) in [
        (old_proof, new.proof_bytes().to_vec()),
        (new_proof, old.proof_bytes().to_vec()),
        (owner.paths.artifact(old.artifact()), NEW.to_vec()),
        (owner.paths.executable.clone(), b"unknown".to_vec()),
        (
            owner.paths.receipt.clone(),
            serde_json::from_value(j["after"]["receipt"].clone())?,
        ),
        (
            owner.paths.locator.clone(),
            serde_json::from_value(j["after"]["locator"].clone())?,
        ),
        (
            owner.paths.retained.clone(),
            serde_json::from_value(j["retained_after"].clone())?,
        ),
    ] {
        let original = std::fs::read(&path)?;
        std::fs::write(&path, &inconsistent)?;
        assert_replacing_refusal(owner, service)?;
        assert_eq!(std::fs::read(&path)?, inconsistent);
        std::fs::write(path, original)?;
    }
    for name in ["stage", "replacement"] {
        let path = owner.paths.store.join(name);
        assert!(!storage::exists(&path)?);
        std::fs::write(&path, b"foreign")?;
        assert_replacing_refusal(owner, service)?;
        assert_eq!(std::fs::read(&path)?, b"foreign");
        std::fs::remove_file(path)?;
    }
    let moved = owner.paths.store.join("moved-proofs");
    std::fs::rename(&owner.paths.proofs, &moved)?;
    std::os::unix::fs::symlink(&moved, &owner.paths.proofs)?;
    assert_replacing_refusal(owner, service)?;
    std::fs::remove_file(&owner.paths.proofs)?;
    std::fs::rename(moved, &owner.paths.proofs)?;

    // Even canonical, journal-owned receipt bytes must bind the authenticated artifact.
    let receipt = std::fs::read(&owner.paths.receipt)?;
    let wrong = Receipt::decode(&receipt)?
        .with_executable_digest(blake3::hash(b"unrelated").to_hex().to_string())
        .encode()?;
    for side in ["before", "after"] {
        let mut inconsistent = record.clone();
        inconsistent["work"]["transaction"][side]["receipt"] = serde_json::to_value(&wrong)?;
        if side == "before" {
            std::fs::write(&owner.paths.receipt, &wrong)?;
        }
        std::fs::write(&owner.paths.journal, serde_json::to_vec(&inconsistent)?)?;
        assert_replacing_refusal(owner, service)?;
        std::fs::write(&owner.paths.receipt, &receipt)?;
    }
    // An old Replacing journal without metadata cannot identify the original permissions.
    let mut missing = record.clone();
    missing["work"]["transaction"]
        .as_object_mut()
        .unwrap()
        .remove("executable_metadata");
    std::fs::write(&owner.paths.journal, serde_json::to_vec(&missing)?)?;
    assert_replacing_refusal(owner, service)?;

    // The signed proof binds bytes. The journal and protected cache must agree on local metadata.
    for (field, wrong) in [
        ("uid", original.uid() ^ 1),
        ("gid", original.gid() ^ 1),
        ("mode", 0o755),
    ] {
        let mut changed = record.clone();
        changed["work"]["transaction"]["executable_metadata"][field] = wrong.into();
        std::fs::write(&owner.paths.journal, serde_json::to_vec(&changed)?)?;
        assert_replacing_refusal(owner, service)?;
    }

    record["work"]["transaction"]["service"]["running"] =
        serde_json::to_value(RunningState::Unknown)?;
    std::fs::write(&owner.paths.journal, serde_json::to_vec(&record)?)?;
    assert_replacing_refusal(owner, service)?;
    std::fs::write(&owner.paths.journal, &journal)?;

    for path in [
        owner.paths.artifact(old.artifact()),
        owner.paths.executable.clone(),
    ] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        assert_replacing_refusal(owner, service)?;
        assert_eq!(std::fs::metadata(&path)?.mode() & 0o7777, 0o755);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }

    // An error while preparing the exact restoration inode must precede another stop.
    storage::faults::fail_on("stage.sync.after");
    assert_replacing_refusal(owner, service)?;
    assert!(storage::faults::trace()
        .iter()
        .any(|label| label == "stage.sync.after"));
    storage::faults::configure(None);

    let identity = std::mem::replace(
        &mut service.state.configuration_identity,
        "edited unit".into(),
    );
    assert_replacing_refusal(owner, service)?;
    service.state.configuration_identity = identity;
    assert_eq!(
        owner.recover_until(service, end())?,
        Outcome::Recovered {
            artifact: old.artifact().clone(),
            action: RecoveryAction::RestoredPrevious,
            live_ready: true,
        }
    );
    assert_eq!(std::fs::read(&owner.paths.executable)?, OLD);
    let restored = std::fs::metadata(&owner.paths.executable)?;
    assert_eq!(
        (restored.uid(), restored.gid(), restored.mode() & 0o7777),
        (original.uid(), original.gid(), 0o700)
    );
    assert_eq!(owner.current_generation()?.record(), old.record());
    assert_eq!(service.start_count, 1);
    assert_eq!(service.state.enabled, EnabledState::Disabled);
    assert!(matches!(
        service.state.running,
        RunningState::Running { .. }
    ));
    Ok(())
}

fn assert_replacing_refusal(owner: &mut UpgradeCoordinator, service: &mut Managed) -> Result<()> {
    let journal = std::fs::read(&owner.paths.journal)?;
    let installed = std::fs::read(&owner.paths.executable)?;
    assert!(owner.recover_until(service, end()).is_err());
    assert_eq!(std::fs::read(&owner.paths.executable)?, installed);
    assert_eq!(std::fs::read(&owner.paths.journal)?, journal);
    assert_eq!(service.state.running, RunningState::Stopped);
    assert_eq!((service.stop_count, service.start_count), (1, 0));
    Ok(())
}

#[test]
fn process_turnover_after_ready_prevents_commit_and_rolls_back() {
    let (_home, mut owner, mut service) = setup(true);
    service.turnover_after_ready = true;
    assert!(upgrade(&mut owner, &mut service).is_err());
    assert!(!owner.paths.journal.exists());
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
    assert_eq!(
        owner.current_generation().unwrap().artifact(),
        signed_generation(OLD, 1).artifact()
    );
    assert!(matches!(
        service.state.running,
        RunningState::Running { .. }
    ));
}

#[test]
fn baseline_repair_archives_and_replaces_damaged_proof_from_independent_evidence() {
    let (_home, mut owner, _) = setup(false);
    let selected = signed_generation(OLD, 1);
    let proof = owner.paths.proof(&selected.record().proof).unwrap();
    storage::write_record(&proof, b"damaged signed proof").unwrap();
    let repaired = owner.repair_baseline_until(end(), &selected, true).unwrap();
    assert_eq!(
        std::fs::read(repaired.archive.join("proof")).unwrap(),
        b"damaged signed proof"
    );
    assert_eq!(
        owner.current_generation().unwrap().record(),
        selected.record()
    );
}

#[test]
fn repair_preserves_interrupted_metadata_temporary_files_before_reuse() {
    let (_home, mut owner, _) = setup(false);
    let pending = owner
        .paths
        .journal
        .with_file_name(".host-upgrade.json.pending");
    std::fs::write(&pending, b"interrupted damaged evidence").unwrap();
    let repaired = owner
        .repair_baseline_until(end(), &signed_generation(OLD, 1), true)
        .unwrap();
    assert_eq!(
        std::fs::read(repaired.archive.join("journal-pending")).unwrap(),
        b"interrupted damaged evidence"
    );
}

#[test]
fn live_upgrade_failure_attempts_rollback_before_returning_error() {
    let (_home, mut owner, mut service) = setup(true);
    service.ready_fails = true;
    assert!(upgrade(&mut owner, &mut service).is_err());
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
    assert!(owner.paths.journal.exists()); // Previous startup also fails in this fixture.
}

#[test]
fn live_upgrade_failure_restores_ready_previous_generation_but_returns_error() {
    let (_home, mut owner, mut service) = setup(true);
    service.first_start_fails = true;
    let error = upgrade(&mut owner, &mut service).unwrap_err();
    assert!(format!("{error:#}").contains("readiness failed"));
    assert_eq!(std::fs::read(&owner.paths.executable).unwrap(), OLD);
    assert!(matches!(
        service.state.running,
        RunningState::Running { .. }
    ));
    assert_eq!(service.start_count, 2);
    assert!(!owner.paths.journal.exists());
    assert_eq!(
        owner.current_generation().unwrap().artifact(),
        signed_generation(OLD, 1).artifact()
    );
}
