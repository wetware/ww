//! Read-only diagnostic adapter for a trusted Linux operator.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    let base = std::env::args()
        .nth(1)
        .expect("expected delegated cgroup path");
    let findings = native_protocol::doctor::check(&base, true);
    for f in &findings {
        eprintln!("{}\t{}", f.code, f.message);
    }
    if findings.is_empty() {
        println!("Prerequisites detected. Verify effective limits and teardown at launch.");
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("requires Linux")
}
