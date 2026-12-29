//! Packaged user-Terminal command acceptance through the owner policy.
#![cfg(unix)]

mod support;

#[path = "support/booted_command.rs"]
mod booted_command;

use std::process::Output;
use std::time::Duration;

const DEADLINE: Duration = Duration::from_secs(45);

fn assert_refused(output: Output, diagnostic: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}
