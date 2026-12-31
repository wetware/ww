use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let manifest_path = Path::new(&manifest_dir);
    let target_dir = resolve_target_dir(manifest_path);

    // Embed the source revision in every host binary. CI supplies the exact
    // workflow revision; local builds fall back to the checked-out commit.
    // Keeping this in build.rs makes `/version` useful outside containers too.
    println!("cargo:rerun-if-env-changed=WW_BUILD_GIT_SHA");
    emit_git_rerun_paths(manifest_path);
    let git_sha = env::var("WW_BUILD_GIT_SHA")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "--verify", "HEAD"])
                .current_dir(manifest_path)
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok())
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=WW_BUILD_GIT_SHA={git_sha}");
    emit_git_commit(manifest_path);

    println!("cargo:rustc-check-cfg=cfg(native_cells)");
    println!("cargo:rustc-check-cfg=cfg(native_pull)");
    if env::var_os("CARGO_FEATURE_NATIVE_PULL").is_some()
        && matches!(
            env::var("CARGO_CFG_TARGET_OS").as_deref(),
            Ok("linux" | "macos")
        )
    {
        println!("cargo:rustc-cfg=native_pull");
    }
    if env::var_os("CARGO_FEATURE_NATIVE_CELLS").is_some()
        && matches!(
            env::var("CARGO_CFG_TARGET_OS").as_deref(),
            Ok("linux" | "macos")
        )
    {
        println!("cargo:rustc-cfg=native_cells");
        println!("cargo:rerun-if-changed=capnp/native.capnp");
        capnpc::CompilerCommand::new()
            .src_prefix("capnp")
            .crate_provides("authority", [0xbf5147b78c0e6a2f])
            .file("capnp/native.capnp")
            .run()
            .expect("compile private native supervisor schema");
    }

    // Compile example schemas so integration tests get typed access.
    let greeter_schema = manifest_path.join("examples/discovery/greeter.capnp");
    if greeter_schema.exists() {
        capnpc::CompilerCommand::new()
            .src_prefix(manifest_path.join("examples/discovery"))
            .file(&greeter_schema)
            .run()
            .expect("failed to compile greeter.capnp");
        println!("cargo:rerun-if-changed={}", greeter_schema.display());
    }

    println!("cargo:rerun-if-changed=src/kernel/registration.capnp");
    capnpc::CompilerCommand::new()
        .src_prefix("src/kernel")
        .import_path("capnp")
        .crate_provides("authority", [0xbf5147b78c0e6a2f])
        .file("src/kernel/registration.capnp")
        .run()
        .expect("compile private PID0 registration schema");

    let policy_fixture = manifest_path.join("tests/fixtures/policy-cell");
    let schema = policy_fixture.join("fixture.capnp");
    if schema.exists() {
        capnpc::CompilerCommand::new()
            .src_prefix(&policy_fixture)
            .import_path(manifest_path.join("capnp"))
            .crate_provides("authority", [0xbf5147b78c0e6a2f])
            .file(&schema)
            .run()
            .expect("compile policy Cell test schema");
    }
    println!("cargo:rerun-if-changed={}", schema.display());
    println!("cargo:rerun-if-changed=capnp/system.capnp");

    let legacy_executor = manifest_path.join("tests/fixtures/legacy-executor.capnp");
    if legacy_executor.exists() {
        capnpc::CompilerCommand::new()
            .src_prefix(manifest_path.join("tests/fixtures"))
            .file(&legacy_executor)
            .run()
            .expect("compile legacy Executor test fixture");
    }
    println!("cargo:rerun-if-changed={}", legacy_executor.display());

    let cid_file = target_dir.join("default-config.cid");

    // Read CID from the generated .cid file in target directory
    let cid_value = if cid_file.exists() {
        match fs::read_to_string(&cid_file) {
            Ok(content) => {
                let cid = content.trim();
                if cid.is_empty() {
                    String::new()
                } else {
                    format!("/ipfs/{cid}")
                }
            }
            Err(_) => {
                // Failed to read file - use empty CID
                String::new()
            }
        }
    } else {
        // File doesn't exist - this is expected on first build or when IPFS is unavailable
        // Use empty string as default (will be empty CID at runtime)
        // The Makefile will generate this file as part of 'make all' or 'make default-config'
        // Ensure target directory exists for when Makefile creates the file
        let _ = fs::create_dir_all(&target_dir);
        String::new()
    };

    // Set the environment variable for use in Rust code
    println!("cargo:rustc-env=DEFAULT_KERNEL_CID={cid_value}");
    println!("cargo:rerun-if-changed={}", cid_file.display());

    // Read the std namespace CID (same pattern as above).
    // Written by `make publish-std` in CI; absent for local builds.
    let std_cid_file = target_dir.join("std-namespace.cid");
    let std_cid_value = if std_cid_file.exists() {
        match fs::read_to_string(&std_cid_file) {
            Ok(content) => {
                let cid = content.trim();
                if cid.is_empty() {
                    String::new()
                } else {
                    format!("/ipfs/{cid}")
                }
            }
            Err(_) => String::new(),
        }
    } else {
        String::new()
    };
    println!("cargo:rustc-env=WW_STD_CID={std_cid_value}");
    println!("cargo:rerun-if-changed={}", std_cid_file.display());
}

fn emit_git_commit(manifest_path: &Path) {
    let commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(manifest_path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|| env::var("GIT_COMMIT").unwrap_or_else(|_| "unknown".to_string()));
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(manifest_path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| !output.stdout.is_empty());
    let suffix = if dirty { "+dirty" } else { "" };

    println!("cargo:rustc-env=GIT_COMMIT={commit}{suffix}");
}

fn emit_git_rerun_paths(manifest_path: &Path) {
    let git_path = |name: &str| {
        Command::new("git")
            .args(["rev-parse", "--git-path", name])
            .current_dir(manifest_path)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|path| PathBuf::from(path.trim()))
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    manifest_path.join(path)
                }
            })
    };

    if let Some(head) = git_path("HEAD") {
        println!("cargo:rerun-if-changed={}", head.display());
    }
    let symbolic_ref = Command::new("git")
        .args(["symbolic-ref", "-q", "HEAD"])
        .current_dir(manifest_path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Some(symbolic_ref) = symbolic_ref {
        if let Some(reference) = git_path(&symbolic_ref) {
            println!("cargo:rerun-if-changed={}", reference.display());
        }
    }
}

fn resolve_target_dir(manifest_path: &Path) -> PathBuf {
    match env::var("CARGO_TARGET_DIR") {
        Ok(raw) if !raw.trim().is_empty() => {
            let configured = PathBuf::from(raw);
            if configured.is_absolute() {
                configured
            } else {
                manifest_path.join(configured)
            }
        }
        _ => manifest_path.join("target"),
    }
}
