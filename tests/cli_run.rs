//! Native CLI admission rejects retired command configuration and exercises
//! packaged user-Terminal execution through the owner policy.
#![cfg(unix)]

mod support;

#[path = "support/booted_command.rs"]
mod booted_command;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(45);
const OBSOLETE_ENVIRONMENT: [&str; 5] = [
    "WW_EXECUTOR_FD",
    "WW_COMMAND_RECIPIENT",
    "WW_COMMAND_IMAGE",
    "WW_COMMAND_HOST",
    "WW_COMMAND_IDENTITY",
];
const OBSOLETE_FILES: [&str; 4] = [
    "welcome-grant.json",
    "command-host",
    "command-identity",
    "command-recipient",
];

fn assert_refused(output: Output, diagnostic: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}

fn clean_command(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .args(args)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in OBSOLETE_ENVIRONMENT {
        command.env_remove(name);
    }
    command.env_remove("IPFS_API");
    command.env_remove("IPFS_ROUTING_API");
    command
}

fn assert_obsolete_environment(output: Output, name: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(name), "{stderr}");
    assert!(stderr.contains("obsolete"), "{stderr}");
    assert!(stderr.contains("unset it"), "{stderr}");
}

fn assert_obsolete_file(output: Output, path: &Path) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&path.display().to_string()), "{stderr}");
    assert!(
        stderr.contains("obsolete legacy command configuration"),
        "{stderr}"
    );
    assert!(stderr.contains("preserved"), "{stderr}");
}

#[test]
fn obsolete_command_environment_fails_closed_without_contacting_the_legacy_host() {
    for name in OBSOLETE_ENVIRONMENT {
        let home = tempfile::tempdir().unwrap();
        let legacy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        legacy.set_nonblocking(true).unwrap();
        let port = legacy.local_addr().unwrap().port().to_string();
        for args in [
            vec!["run", "--port", &port, "welcome"],
            vec!["run", "--port", &port, "./program.wasm"],
            vec!["auth", "check", "--port", &port],
        ] {
            let output = clean_command(home.path(), &args)
                .env(name, "invalid")
                .output()
                .unwrap();
            assert_obsolete_environment(output, name);
            assert!(legacy.accept().is_err(), "{name} contacted the legacy Host");
        }
        let output = clean_command(home.path(), &["run", "--port", &port, "welcome"])
            .env(name, "invalid")
            .env("WW_PATH", "")
            .output()
            .unwrap();
        assert_obsolete_environment(output, name);
        assert!(legacy.accept().is_err(), "{name} contacted the legacy Host");
        let output = clean_command(home.path(), &["boot", "--insecure-ephemeral"])
            .env(name, "invalid")
            .output()
            .unwrap();
        assert_obsolete_environment(output, name);
        assert!(legacy.accept().is_err(), "{name} started legacy Boot");
    }
}

#[test]
fn obsolete_command_files_are_rejected_and_preserved() {
    for file in OBSOLETE_FILES {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".ww");
        std::fs::create_dir(&root).unwrap();
        let path = root.join(file);
        let original = b"operator-owned legacy bytes\n";
        std::fs::write(&path, original).unwrap();
        for args in [
            &["run", "--port", "1", "welcome"][..],
            &["auth", "check", "--port", "1"][..],
            &["boot", "--insecure-ephemeral"][..],
        ] {
            if args[0] == "boot" && file != "welcome-grant.json" {
                continue;
            }
            let output = clean_command(home.path(), args).output().unwrap();
            assert_obsolete_file(output, &path);
            assert_eq!(
                std::fs::read(&path).unwrap(),
                original,
                "{}",
                path.display()
            );
        }
    }
}
