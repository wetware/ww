//! CLI error output and identity creation are public automation contracts.
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::process::Command;

#[path = "support/lifecycle_effects.rs"]
mod lifecycle_effects;

fn ww(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ww"));
    command.env("HOME", home).current_dir(home);
    command
}

#[test]
fn version_reports_host_package_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_ww"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        concat!("ww ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
}

#[test]
fn keygen_relative_filename_is_private_and_never_replaced() {
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
    for relative in ["identity", "new-parent/nested/identity"] {
        let generate = || {
            let mut command = ww(home.path());
            command.args(["keygen", "--output", relative]);
            // SAFETY: umask is async-signal-safe and affects only this child.
            unsafe {
                command.pre_exec(|| {
                    libc::umask(0);
                    Ok(())
                });
            }
            command.output().unwrap()
        };
        let output = generate();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        let path = home.path().join(relative);
        let original = std::fs::read(&path).unwrap();
        assert!(!output.stderr.windows(original.len()).any(|w| w == original));
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        for parent in path
            .parent()
            .unwrap()
            .ancestors()
            .take_while(|p| *p != home.path())
        {
            assert_eq!(std::fs::metadata(parent).unwrap().mode() & 0o777, 0o700);
        }
        let again = generate();
        assert!(!again.status.success());
        assert!(std::fs::read(path).unwrap() == original);
        assert_eq!(
            std::fs::metadata(home.path()).unwrap().mode() & 0o777,
            0o770
        );
    }
}

#[test]
fn image_upgrade_is_canonical_and_update_is_only_an_image_alias() {
    let home = tempfile::tempdir().unwrap();
    let help = |args: &[&str]| {
        let output = ww(home.path()).args(args).arg("--help").output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let image = help(&["image"]);
    assert!(image
        .lines()
        .any(|line| line.trim_start().starts_with("upgrade ")));
    assert!(!image
        .lines()
        .any(|line| line.trim_start().starts_with("update ")));
    let upgrade = help(&["image", "upgrade"]);
    assert!(upgrade.contains("ww image upgrade"));
    assert_eq!(help(&["image", "update"]), upgrade);
    assert!(upgrade.contains("--check"));
    assert!(help(&["upgrade"]).contains("--check"));
    let output = ww(home.path()).args(["update", "--help"]).output().unwrap();
    assert!(!output.status.success());
}

#[test]
fn lifecycle_operational_failures_emit_one_json_result() {
    for args in [
        vec!["install"],
        vec!["image", "upgrade"],
        vec!["image", "update"],
        vec!["uninstall"],
        vec!["daemon", "install"],
    ] {
        let home = tempfile::tempdir().unwrap();
        let output = ww(home.path()).args(&args).arg("--json").output().unwrap();
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["version"], 1);
        assert_eq!(result["status"], "failed");
        if args[0] == "image" {
            assert_eq!(result["operation"], "image update");
        }
        assert!(result["error"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(result["activation"].is_null());
        assert!(result["recovery"].is_object());
    }
}

#[test]
fn normal_startup_reaches_listener_with_damaged_native_metadata() {
    use lifecycle_effects::bounded_output;
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().canonicalize().unwrap();
    let bin = home.join(".ww/bin");
    std::fs::create_dir_all(&bin).unwrap();
    // The listener must fail before importing the baseline. Never mount HOME.
    std::fs::create_dir(home.join(".ww/fhs")).unwrap();
    let installed = bin.join("ww");
    std::fs::copy(env!("CARGO_BIN_EXE_ww"), &installed).unwrap();
    let admin = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    for damaged in [false, true] {
        if damaged {
            std::fs::write(home.join(".ww/host-upgrade.json"), b"damaged transaction").unwrap();
            std::fs::write(
                home.join(".ww/host-upgrade-retained.json"),
                b"damaged retention",
            )
            .unwrap();
        }
        let mut command = Command::new(&installed);
        command
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("WW_COMPILE_WORKERS", "1")
            .env("WW_EXECUTOR_THREADS", "1")
            .current_dir(&home)
            .args([
                "boot",
                "--insecure-ephemeral",
                "--with-http-admin",
                &admin.local_addr().unwrap().to_string(),
                "--listen",
                "/ip4/127.0.0.1/tcp/0",
                "--ipfs-url",
                "http://127.0.0.1:1",
            ]);
        let (status, _, stderr) = bounded_output(&mut command, &home);
        assert!(!status.success());
        assert!(
            stderr.contains("bind")
                && (stderr.contains("Address already in use") || stderr.contains("address in use")),
            "ordinary startup did not reach listener (damaged={damaged}): {stderr}"
        );
        assert!(
            !stderr.contains("ww::listener"),
            "occupied admin port announced: {stderr}"
        );
        if damaged {
            assert_eq!(
                std::fs::read(home.join(".ww/host-upgrade.json")).unwrap(),
                b"damaged transaction"
            );
            assert_eq!(
                std::fs::read(home.join(".ww/host-upgrade-retained.json")).unwrap(),
                b"damaged retention"
            );
        }
    }
}
