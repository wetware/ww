//! `make package-check` builds the real P3 producers before running these tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ww::packaging::{
    read_payload, stage_fhs, validate_files, verify_inventory, DISCOVERY_PATH, KERNEL_PATH,
    STATUS_PATH,
};

const WELCOME_PATH: &str = "bin/welcome.wasm";

fn validate_payload(kernel: &[u8], status: &[u8], welcome: Option<&[u8]>) -> anyhow::Result<()> {
    let mut files = BTreeMap::from([
        (KERNEL_PATH.into(), kernel.to_vec()),
        (STATUS_PATH.into(), status.to_vec()),
    ]);
    if let Some(bytes) = welcome {
        files.insert(WELCOME_PATH.into(), bytes.to_vec());
    }
    validate_files(&files)
}

fn payloads() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    (
        read_payload(Path::new("std/kernel/bin/main.wasm")).expect("run make std"),
        read_payload(Path::new("std/status/bin/status.wasm")).expect("run make std"),
        read_payload(Path::new("examples/welcome/bin/welcome.wasm")).expect("run make fhs"),
    )
}

#[test]
fn stock_manifest_omits_discovery_component() {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read("fhs-sources.json").unwrap()).unwrap();
    let paths: Vec<&str> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(!paths.contains(&"boot/discovery.wasm"));
    assert!(paths.contains(&"boot/kernel.wasm"));

    let opt_in: serde_json::Value =
        serde_json::from_slice(&fs::read("std/discovery/fhs-sources.json").unwrap()).unwrap();
    let discovery = opt_in["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "boot/discovery.wasm")
        .expect("opt-in manifest selects discovery");
    assert_eq!(discovery["build"], "discovery-cell");
    assert_eq!(discovery["source"], "std/discovery/bin/discovery.wasm");
}

#[test]
fn missing_and_empty_payloads_fail() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("payload.wasm");
    assert!(read_payload(&path).is_err());
    fs::write(&path, []).unwrap();
    assert!(read_payload(&path).is_err());
    assert!(validate_payload(&[], b"status", None).is_err());
    assert!(validate_payload(b"kernel", &[], None).is_err());
}

#[test]
#[ignore = "requires canonical P3 producers; run make package-check"]
fn canonical_payloads_stage_exact_bytes_and_reject_invalid_packages() {
    let (kernel, status, welcome) = payloads();
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("fhs");
    let inventory = temporary.path().join("fhs-inventory.json");
    let sources = Path::new("fhs-sources.json");
    stage_fhs(sources, &inventory, &root).unwrap();
    assert_eq!(fs::read(root.join(KERNEL_PATH)).unwrap(), kernel);
    assert_eq!(fs::read(root.join(STATUS_PATH)).unwrap(), status);
    verify_inventory(&inventory, &root).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(root.join(KERNEL_PATH))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
    }

    assert_eq!(fs::read(root.join(WELCOME_PATH)).unwrap(), welcome);
    assert!(validate_payload(&kernel, &status, Some(&status)).is_err());
    assert!(validate_payload(&kernel, &status, Some(b"corrupt welcome")).is_err());
    fs::write(root.join(WELCOME_PATH), b"stale").unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    fs::remove_file(root.join(WELCOME_PATH)).unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    stage_fhs(sources, &inventory, &root).unwrap();

    // The package requires a boot export and a distinct status payload.
    assert!(validate_payload(&status, &status, None).is_err());
    assert!(validate_payload(&kernel, &kernel, None).is_err());
    assert!(validate_payload(b"corrupt kernel", &status, None).is_err());
    assert!(validate_payload(&kernel, b"corrupt status", None).is_err());

    fs::write(root.join(STATUS_PATH), b"stale").unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    fs::remove_file(root.join(STATUS_PATH)).unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    // Rerunning staging repairs an incomplete package.
    stage_fhs(sources, &inventory, &root).unwrap();
    fs::write(root.join("identity.key"), b"private sentinel").unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    assert!(stage_fhs(sources, &inventory, &root).is_err());
    assert_eq!(
        fs::read(root.join("identity.key")).unwrap(),
        b"private sentinel"
    );
}

#[test]
#[ignore = "requires canonical P3 producers; run make package-check"]
fn opt_in_manifest_stages_validated_discovery_component() {
    let discovery = read_payload(Path::new("std/discovery/bin/discovery.wasm"))
        .expect("run make discovery-cell");
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("fhs-discovery");
    let inventory = temporary.path().join("fhs-discovery-inventory.json");
    let sources = Path::new("std/discovery/fhs-sources.json");
    stage_fhs(sources, &inventory, &root).unwrap();
    assert_eq!(fs::read(root.join(DISCOVERY_PATH)).unwrap(), discovery);
    let files = verify_inventory(&inventory, &root).unwrap();
    assert_eq!(files[DISCOVERY_PATH], discovery);
    let mut invalid = files.clone();
    invalid.insert(DISCOVERY_PATH.into(), b"not a wasm component".to_vec());
    assert!(validate_files(&invalid).is_err());

    let default_root = temporary.path().join("fhs-stock");
    let default_inventory = temporary.path().join("fhs-stock-inventory.json");
    stage_fhs(
        Path::new("fhs-sources.json"),
        &default_inventory,
        &default_root,
    )
    .unwrap();
    let default_files = verify_inventory(&default_inventory, &default_root).unwrap();
    assert!(!default_files.contains_key(DISCOVERY_PATH));
}

#[cfg(unix)]
#[test]
#[ignore = "requires canonical P3 producers; run make package-check"]
fn package_symlinks_fail_without_mutating_their_targets() {
    use std::os::unix::fs::symlink;
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("fhs");
    let inventory = temporary.path().join("fhs-inventory.json");
    let sources = Path::new("fhs-sources.json");
    stage_fhs(sources, &inventory, &root).unwrap();
    let sentinel = temporary.path().join("private");
    fs::write(&sentinel, b"preserve").unwrap();
    fs::remove_file(root.join(KERNEL_PATH)).unwrap();
    symlink(&sentinel, root.join(KERNEL_PATH)).unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    assert!(stage_fhs(sources, &inventory, &root).is_err());
    assert_eq!(fs::read(sentinel).unwrap(), b"preserve");
}

#[test]
#[ignore = "requires canonical P3 producers; run make package-check"]
fn source_manifest_alone_selects_additional_files() {
    let temporary = tempfile::tempdir().unwrap();
    let dir = temporary.path();
    let root = dir.join("fhs");
    let inventory = dir.join("fhs-inventory.json");
    let sources = dir.join("sources.json");
    let extra = dir.join("version.txt");
    fs::write(&extra, "test version").unwrap();
    let mut source: serde_json::Value =
        serde_json::from_slice(&fs::read("fhs-sources.json").unwrap()).unwrap();
    let entries = source["files"].as_array_mut().unwrap();
    entries.push(serde_json::json!({"path":"share/version.txt", "source":extra}));
    entries.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    fs::write(&sources, serde_json::to_vec(&source).unwrap()).unwrap();
    stage_fhs(&sources, &inventory, &root).unwrap();
    let files = verify_inventory(&inventory, &root).unwrap();
    assert_eq!(files["share/version.txt"], b"test version");
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(&inventory).unwrap()).unwrap();
    for (field, invalid) in [
        ("path", serde_json::json!("../escape")),
        ("size", serde_json::json!(0)),
        ("size", serde_json::json!(1 << 29)),
        ("sha256", serde_json::json!("0".repeat(64))),
    ] {
        let mut bad = receipt.clone();
        bad["files"][0][field] = invalid;
        fs::write(&inventory, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(verify_inventory(&inventory, &root).is_err());
    }
    let mut bad = receipt.clone();
    bad["files"][1] = receipt["files"][0].clone();
    fs::write(&inventory, serde_json::to_vec(&bad).unwrap()).unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    fs::write(&inventory, serde_json::to_vec(&receipt).unwrap()).unwrap();
    fs::write(root.join("share/version.txt"), "fake version").unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
    fs::remove_file(root.join("share/version.txt")).unwrap();
    assert!(verify_inventory(&inventory, &root).is_err());
}
