//! Opt-in checks against pre-provisioned public layouts. Never fetch images.
use anyhow::{Context, Result};
use native_oci::{prepare_to, verify_cached, verify_store};
use std::fs::{File, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn check(
    variable: &'static str,
    reference: &str,
    manifest: &str,
    config: &str,
    store: &str,
    size: u64,
) -> Result<()> {
    let layout = PathBuf::from(std::env::var_os(variable).context(variable)?);
    let image = verify_cached(&layout, reference, "linux/arm64")?;
    assert_eq!(image.root_digest, native_oci::pinned(reference)?.1);
    assert_ne!(image.root_digest, image.manifest_digest);
    assert_eq!(image.manifest_digest, manifest);
    assert_eq!(image.config_digest, config);
    let executable = image.container_image()?;
    assert_eq!(executable.platform(), "linux/arm64");
    assert_eq!(
        hex::encode(executable.manifest().to_bytes()),
        format!("01551220{}", manifest.strip_prefix("sha256:").unwrap())
    );
    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let path = dir.path().join("store.tar");
    assert_eq!(prepare_to(&layout, reference, "linux/arm64", &path)?, store);
    verify_store(File::open(path)?, size, store)?;
    eprintln!("{variable} {manifest} {size} {store}");
    Ok(())
}

#[test]
#[ignore = "requires WW_OCI_ALPINE_LAYOUT"]
fn original_alpine() -> Result<()> {
    check(
        "WW_OCI_ALPINE_LAYOUT",
        "docker.io/library/alpine@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f",
        "sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e",
        "sha256:062964a69725bb96611dae2ac911a5a1ab3f8d32fe6f096f267d77f09e55a99c",
        "sha256:c2fd2d92094a5bae298f9420c88b873a9318064faaa58948b1fa7517d703bc1c",
        8_824_832,
    )
}

#[test]
#[ignore = "requires WW_OCI_RUST_LAYOUT and 3 GiB staging space"]
fn original_rust_bookworm() -> Result<()> {
    check(
        "WW_OCI_RUST_LAYOUT",
        "docker.io/library/rust@sha256:2c873f08f668851095c2df73442a1a3097ba696d5a3ad46b05b52b69cf6b2e19",
        "sha256:6a95e4eeb07e591f7f06854107c1a03023ed8f6ee4dc1cb6135beecbe5362f2f",
        "sha256:f81ee763abb49ed0a3f4ff2ac17c09dac0986d84d9724beda82e0e629d198391",
        "sha256:c29b7534f21b6e2e62768812d9c29c2570165b48ff453225611ddfb3f857aba9",
        1_476_502_528,
    )
}
