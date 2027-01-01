#![cfg(feature = "native-pull")]
//! End-to-end OCI acquisition from a disposable local Kubo instance.

use native_oci::verify_cached;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

const INDEX: &str = "application/vnd.oci.image.index.v1+json";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const TAR: &str = "application/vnd.oci.image.layer.v1.tar";
const ARM_LAYER: &[u8] = &[0; 1024];

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn descriptor(media: &str, bytes: &[u8], platform: Option<&str>) -> Value {
    let mut value = json!({"mediaType": media, "digest": digest(bytes), "size": bytes.len()});
    if let Some(platform) = platform {
        let (os, architecture) = platform.split_once('/').unwrap();
        value["platform"] = json!({"os": os, "architecture": architecture});
    }
    value
}

struct Kubo {
    child: Child,
    _repository: tempfile::TempDir,
    api: String,
    pub url: String,
}

impl Drop for Kubo {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Kubo {
    fn command(repository: &Path) -> Command {
        let mut command = Command::new("ipfs");
        command.env("IPFS_PATH", repository);
        command
    }

    fn command_api(&self) -> Command {
        let mut command = Self::command(self._repository.path());
        command.arg(format!("--api={}", self.api));
        command
    }

    fn start() -> Option<Self> {
        let version = Command::new("ipfs").args(["version", "--number"]).output();
        let Ok(version) = version else {
            assert!(
                std::env::var_os("WW_TEST_REQUIRE_KUBO").is_none(),
                "WW_TEST_REQUIRE_KUBO requires ipfs on PATH"
            );
            eprintln!("skipping IPFS OCI test: ipfs is unavailable");
            return None;
        };
        assert!(
            version.status.success(),
            "ipfs version failed: {}",
            String::from_utf8_lossy(&version.stderr)
        );
        eprintln!(
            "IPFS OCI test Kubo {}",
            String::from_utf8_lossy(&version.stdout).trim()
        );
        let repository = tempfile::tempdir().unwrap();
        let init = Self::command(repository.path())
            .args(["init", "--profile=test"])
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "ipfs init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let config_path = repository.path().join("config");
        let mut config: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        config["Addresses"]["API"] = json!("/ip4/127.0.0.1/tcp/0");
        config["Addresses"]["Gateway"] = json!("/ip4/127.0.0.1/tcp/0");
        config["Addresses"]["Swarm"] = json!([]);
        config["Bootstrap"] = json!([]);
        config["Discovery"]["MDNS"]["Enabled"] = json!(false);
        fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let child = Self::command(repository.path())
            .args(["daemon", "--offline"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut kubo = Self {
            child,
            _repository: repository,
            api: String::new(),
            url: String::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(api) = fs::read_to_string(kubo._repository.path().join("api")) {
                kubo.api = api.trim().to_owned();
                if kubo
                    .command_api()
                    .arg("id")
                    .output()
                    .is_ok_and(|output| output.status.success())
                {
                    let parts: Vec<_> = kubo.api.split('/').collect();
                    kubo.url = format!("http://{}:{}", parts[2], parts[4]);
                    return Some(kubo);
                }
            }
            if let Ok(Some(status)) = kubo.child.try_wait() {
                panic!("Kubo exited during startup: {status}");
            }
            assert!(Instant::now() < deadline, "Kubo startup timed out");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn add_dir(&self, path: &Path) -> String {
        let output = self
            .command_api()
            .args(["add", "-Q", "-r"])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ipfs add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines().last().unwrap().trim().to_owned()
    }

    fn add_file(&self, path: &Path) -> String {
        let output = self
            .command_api()
            .args(["add", "-Q"])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ipfs add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}

fn write_layout(root: &Path, version: &[u8], index: &[u8], blobs: &[(String, Vec<u8>)]) {
    let blobs_dir = root.join("blobs/sha256");
    fs::create_dir_all(&blobs_dir).unwrap();
    fs::write(root.join("oci-layout"), version).unwrap();
    fs::write(root.join("index.json"), index).unwrap();
    for (name, bytes) in blobs {
        fs::write(blobs_dir.join(name), bytes).unwrap();
    }
}

struct Image {
    layer: Vec<u8>,
    config: Vec<u8>,
    manifest: Vec<u8>,
}

impl Image {
    fn new(architecture: &str, layer: Vec<u8>) -> Self {
        let config = json!({
            "architecture": architecture,
            "os": "linux",
            "config": {"Cmd": ["/bin/sh"]},
            "rootfs": {"type": "layers", "diff_ids": [digest(&layer)]}
        })
        .to_string()
        .into_bytes();
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "config": descriptor(CONFIG, &config, None),
            "layers": [descriptor(TAR, &layer, None)]
        })
        .to_string()
        .into_bytes();
        Self {
            layer,
            config,
            manifest,
        }
    }

    fn objects(&self) -> Vec<(String, Vec<u8>)> {
        vec![
            (
                digest(&self.manifest)[7..].to_owned(),
                self.manifest.clone(),
            ),
            (digest(&self.config)[7..].to_owned(), self.config.clone()),
            (digest(&self.layer)[7..].to_owned(), self.layer.clone()),
        ]
    }
}

struct MultiPlatform {
    root: tempfile::TempDir,
    index_digest: String,
    manifest_digest: String,
    arm: Image,
    amd: Image,
}

impl MultiPlatform {
    fn new() -> Self {
        let arm = Image::new("arm64", ARM_LAYER.to_vec());
        let amd = Image::new("amd64", vec![1; 1024]);
        let image_index = json!({
            "schemaVersion": 2,
            "mediaType": INDEX,
            "manifests": [
                descriptor(MANIFEST, &arm.manifest, Some("linux/arm64")),
                descriptor(MANIFEST, &amd.manifest, Some("linux/amd64"))
            ]
        })
        .to_string()
        .into_bytes();
        let layout_index = json!({
            "schemaVersion": 2,
            "manifests": [descriptor(INDEX, &image_index, None)]
        })
        .to_string()
        .into_bytes();
        let root = tempfile::tempdir().unwrap();
        let mut blobs = vec![(digest(&image_index)[7..].to_owned(), image_index.clone())];
        blobs.extend(arm.objects());
        blobs.extend(amd.objects());
        write_layout(
            root.path(),
            br#"{"imageLayoutVersion":"1.0.0"}"#,
            &layout_index,
            &blobs,
        );
        Self {
            root,
            index_digest: digest(&image_index),
            manifest_digest: digest(&arm.manifest),
            arm,
            amd,
        }
    }

    fn reference(&self, cid: &str) -> String {
        format!(
            "ipfs/{}@{}",
            hex::encode(cid::Cid::try_from(cid).unwrap().to_bytes()),
            self.index_digest
        )
    }
}

fn ww_pull(kubo: &Kubo, layout: &Path, cid: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ww"))
        .args([
            "pull",
            "--ipfs-url",
            &kubo.url,
            "--container",
            &format!("/ipfs/{cid}"),
        ])
        .env("WW_OCI_LAYOUT", layout)
        .env_remove("WW_DEFAULT_REGISTRY")
        .env_remove("WW_REGISTRY_ENDPOINT")
        .output()
        .unwrap()
}

fn success(output: &Output) -> String {
    assert!(
        output.status.success(),
        "ww pull failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn plain_layout(root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
}

fn assert_not_selectable(layout: &Path, reference: &str) {
    if layout.exists() {
        if let Ok(text) = fs::read_to_string(layout.join("index.json")) {
            assert!(!text.contains(reference.split_once('@').unwrap().1));
        }
        assert!(verify_cached(layout, reference, "linux/arm64").is_err());
    }
}

fn fresh_layout(parent: &Path, name: &str) -> PathBuf {
    let layout = parent.join(name);
    plain_layout(&layout);
    layout
}

fn reference_for(cid: &str, pin: &str) -> String {
    format!(
        "ipfs/{}@{pin}",
        hex::encode(cid::Cid::try_from(cid).unwrap().to_bytes())
    )
}

fn check_identities(stdout: &str, directory: &str, root_digest: &str, manifest_digest: &str) {
    let root = native_oci::digest_cid(root_digest).unwrap();
    let manifest = native_oci::digest_cid(manifest_digest).unwrap();
    assert_ne!(root, directory.parse::<cid::Cid>().unwrap());
    for line in [
        format!("Root CID: {root}"),
        format!("Manifest CID: {manifest}"),
        format!("Manifest: {manifest_digest}"),
    ] {
        assert!(stdout.lines().any(|actual| actual == line), "{stdout}");
    }
}

#[test]
fn flat_layout_preserves_index_bytes_without_unselected_blobs() {
    let Some(kubo) = Kubo::start() else {
        return;
    };
    let work = tempfile::tempdir().unwrap();
    let arm = Image::new("arm64", ARM_LAYER.to_vec());
    let amd = Image::new("amd64", vec![1; 1024]);
    let selected = descriptor(MANIFEST, &arm.manifest, Some("linux/arm64"));
    let manifest_digest = digest(&arm.manifest);
    for multi in [true, false] {
        let mut manifests = vec![selected.clone()];
        if multi {
            manifests.push(descriptor(MANIFEST, &amd.manifest, Some("linux/amd64")));
        }
        // Whitespace is part of the OCI identity. Only the selected branch
        // exists in the source directory, with no index blob under blobs/.
        let index = serde_json::to_vec_pretty(&json!({
            "schemaVersion": 2, "mediaType": INDEX, "manifests": manifests
        }))
        .unwrap();
        let root = tempfile::tempdir().unwrap();
        write_layout(
            root.path(),
            br#"{"imageLayoutVersion":"1.0.0"}"#,
            &index,
            &arm.objects(),
        );
        let cid = kubo.add_dir(root.path());
        let layout = fresh_layout(work.path(), if multi { "flat" } else { "single" });
        let stdout = success(&ww_pull(&kubo, &layout, &cid));
        let pin = if multi {
            digest(&index)
        } else {
            manifest_digest.clone()
        };
        check_identities(&stdout, &cid, &pin, &manifest_digest);
        let reference = reference_for(&cid, &pin);
        let verified = verify_cached(&layout, &reference, "linux/arm64").unwrap();
        assert_eq!(verified.manifest_digest, manifest_digest);
        if multi {
            assert_eq!(
                fs::read(layout.join("blobs/sha256").join(&pin[7..])).unwrap(),
                index
            );
        }
    }
}

#[test]
fn ipfs_round_trip_selective_dependencies_reuse_and_interrupted_recovery() {
    let Some(kubo) = Kubo::start() else {
        return;
    };
    let fixture = MultiPlatform::new();
    let cid = kubo.add_dir(fixture.root.path());
    let reference = fixture.reference(&cid);
    let work = tempfile::tempdir().unwrap();
    let layout = fresh_layout(work.path(), "oci");

    let stdout = success(&ww_pull(&kubo, &layout, &cid));
    assert!(stdout.contains(&format!("Pulled: {reference}")), "{stdout}");
    check_identities(
        &stdout,
        &cid,
        &fixture.index_digest,
        &fixture.manifest_digest,
    );
    let verified = verify_cached(&layout, &reference, "linux/arm64").unwrap();
    assert_eq!(verified.manifest_digest, fixture.manifest_digest);
    let blobs = layout.join("blobs/sha256");
    assert_eq!(
        fs::read(blobs.join(&digest(&fixture.arm.layer)[7..])).unwrap(),
        fixture.arm.layer
    );
    for digest in [
        digest(&fixture.amd.manifest),
        digest(&fixture.amd.config),
        digest(&fixture.amd.layer),
    ] {
        assert!(
            !blobs.join(&digest[7..]).exists(),
            "unselected platform blob stored: {digest}"
        );
    }

    let reused = success(&ww_pull(&kubo, &layout, &cid));
    let reused_bytes = reused
        .lines()
        .find_map(|line| line.strip_prefix("Reused: "))
        .and_then(|value| value.strip_suffix(" bytes"))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap();
    assert!(reused_bytes > 0, "{reused}");
    verify_cached(&layout, &reference, "linux/arm64").unwrap();

    // Simulate a killed writer: one verified layer survived, a partial object
    // was left behind, and no index entry was published.
    let interrupted = fresh_layout(work.path(), "interrupted");
    let blobs_dir = interrupted.join("blobs/sha256");
    fs::create_dir_all(&blobs_dir).unwrap();
    fs::write(
        blobs_dir.join(&digest(&fixture.arm.layer)[7..]),
        &fixture.arm.layer,
    )
    .unwrap();
    fs::write(interrupted.join(".ww-oci-partial"), b"incomplete").unwrap();
    let recovered = success(&ww_pull(&kubo, &interrupted, &cid));
    let recovered_reused = recovered
        .lines()
        .find_map(|line| line.strip_prefix("Reused: "))
        .and_then(|value| value.strip_suffix(" bytes"))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap();
    assert!(recovered_reused >= fixture.arm.layer.len() as u64);
    assert!(!interrupted.join(".ww-oci-partial").exists());
    verify_cached(&interrupted, &reference, "linux/arm64").unwrap();
}

#[test]
fn ipfs_rejects_malformed_layouts_and_integrity_failures_without_publication() {
    let Some(kubo) = Kubo::start() else {
        return;
    };
    let work = tempfile::tempdir().unwrap();
    let mut cases = Vec::new();
    let arm = Image::new("arm64", ARM_LAYER.to_vec());
    let manifest_platform = json!({"os": "linux", "architecture": "arm64"});

    let mut descriptor_with_platform = descriptor(MANIFEST, &arm.manifest, Some("linux/arm64"));
    descriptor_with_platform["platform"] = manifest_platform.clone();
    let valid_index = json!({
        "schemaVersion": 2,
        "manifests": [descriptor_with_platform.clone()]
    })
    .to_string()
    .into_bytes();

    // Missing oci-layout.
    let root = tempfile::tempdir().unwrap();
    write_layout(root.path(), b"", &valid_index, &[]);
    fs::remove_file(root.path().join("oci-layout")).unwrap();
    cases.push(("missing oci-layout", root, "read OCI layout version"));

    // Unsupported layout version.
    let root = tempfile::tempdir().unwrap();
    write_layout(
        root.path(),
        br#"{"imageLayoutVersion":"2.0.0"}"#,
        &valid_index,
        &[],
    );
    cases.push(("bad oci-layout", root, "unsupported OCI layout"));

    // Malformed index JSON.
    let root = tempfile::tempdir().unwrap();
    write_layout(
        root.path(),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
        b"{not json",
        &[],
    );
    cases.push(("malformed index", root, "parse OCI layout index"));

    // Wrong platform.
    let wrong_platform = json!({
        "schemaVersion": 2,
        "manifests": [descriptor(MANIFEST, &arm.manifest, Some("linux/amd64"))]
    })
    .to_string()
    .into_bytes();
    let root = tempfile::tempdir().unwrap();
    write_layout(
        root.path(),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
        &wrong_platform,
        &[],
    );
    cases.push(("wrong platform", root, "missing platform"));

    // Ambiguous platform.
    let ambiguous = json!({
        "schemaVersion": 2,
        "manifests": [descriptor_with_platform.clone(), descriptor_with_platform.clone()]
    })
    .to_string()
    .into_bytes();
    let root = tempfile::tempdir().unwrap();
    write_layout(
        root.path(),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
        &ambiguous,
        &[],
    );
    cases.push(("ambiguous platform", root, "ambiguous platform"));

    // Missing layer blob while metadata is present: streaming fails and the
    // reserved partial file is removed.
    let root = tempfile::tempdir().unwrap();
    write_layout(
        root.path(),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
        &valid_index,
        &[
            (digest(&arm.manifest)[7..].to_owned(), arm.manifest.clone()),
            (digest(&arm.config)[7..].to_owned(), arm.config.clone()),
        ],
    );
    cases.push(("missing layer", root, "from Kubo"));

    // Altered layer bytes under the expected digest pathname.
    let mut altered = arm.layer.clone();
    altered[0] ^= 1;
    let root = tempfile::tempdir().unwrap();
    write_layout(
        root.path(),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
        &valid_index,
        &[
            (digest(&arm.manifest)[7..].to_owned(), arm.manifest.clone()),
            (digest(&arm.config)[7..].to_owned(), arm.config.clone()),
            (digest(&arm.layer)[7..].to_owned(), altered),
        ],
    );
    cases.push(("altered layer", root, "download digest mismatch"));

    // Valid bytes with an inconsistent config diff ID.
    let bad_config = json!({
        "architecture": "arm64",
        "os": "linux",
        "config": {"Cmd": ["/bin/sh"]},
        "rootfs": {"type": "layers", "diff_ids": [digest(b"wrong")]}
    })
    .to_string()
    .into_bytes();
    let bad_manifest = json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": descriptor(CONFIG, &bad_config, None),
        "layers": [descriptor(TAR, &arm.layer, None)]
    })
    .to_string()
    .into_bytes();
    let bad_index = json!({
        "schemaVersion": 2,
        "manifests": [descriptor(MANIFEST, &bad_manifest, Some("linux/arm64"))]
    })
    .to_string()
    .into_bytes();
    let root = tempfile::tempdir().unwrap();
    write_layout(
        root.path(),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
        &bad_index,
        &[
            (digest(&bad_manifest)[7..].to_owned(), bad_manifest.clone()),
            (digest(&bad_config)[7..].to_owned(), bad_config.clone()),
            (digest(&arm.layer)[7..].to_owned(), arm.layer.clone()),
        ],
    );
    cases.push(("bad diff id", root, "layer diff ID mismatch"));

    for (name, root, expected) in cases {
        let cid = kubo.add_dir(root.path());
        let layout = fresh_layout(work.path(), name.replace(' ', "-").as_str());
        let output = ww_pull(&kubo, &layout, &cid);
        assert!(
            !output.status.success(),
            "{name} unexpectedly succeeded: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{name}: {stderr}");
        assert_not_selectable(&layout, &reference_for(&cid, &digest(&arm.manifest)));
        assert!(!layout.join(".ww-oci-partial").exists(), "{name}");
    }

    // A regular file root is not a UnixFS OCI layout directory.
    let file = work.path().join("not-a-directory");
    fs::write(&file, b"file").unwrap();
    let cid = kubo.add_file(&file);
    let layout = fresh_layout(work.path(), "file-root");
    let output = ww_pull(&kubo, &layout, &cid);
    assert!(!output.status.success());
    assert_not_selectable(&layout, &reference_for(&cid, &digest(b"file")));
}
