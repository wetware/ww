//! Executable image-check contracts. Real backend cases require
//! WW_TEST_REQUIRE_KUBO=1, Kubo 0.43.2, std/kernel/bin/main.wasm, and for the
//! discovery-component case std/discovery/bin/discovery.wasm.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use cell::image::{inspect_source, FrozenLayer, FrozenMount, GuestTarget};
use cid::Cid;
use serde_json::Value;
use tokio::io::AsyncReadExt;

#[path = "support/isolated_kubo.rs"]
mod isolated_kubo;
use isolated_kubo::{success, Kubo};

#[path = "image_check/materialize.rs"]
mod materialize;

impl Kubo {
    fn client(&self) -> ww::ipfs::BootClient {
        ww::ipfs::BootClient::one_attempt(
            ww::ipfs::HttpClient::new(self.url.clone()),
            Duration::from_secs(20),
        )
    }

    async fn add(&self, directory: &Path) -> Cid {
        String::from_utf8(self.bytes(&[
            "add",
            "-Qr",
            "--cid-version=1",
            "--raw-leaves=true",
            "--hash=sha2-256",
            "--chunker=size-262144",
            directory.to_str().unwrap(),
        ]))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
    }
}

fn write(root: &Path, name: &str, bytes: &[u8]) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn put_whiteout(kubo: &Kubo, payload: Option<Cid>, paths: &[&str]) -> Cid {
    let (cid, bytes) = cell::image::encode_whiteout_layer(payload, paths).unwrap();
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), bytes).unwrap();
    let stored = kubo.bytes(&[
        "block",
        "put",
        "--cid-codec=dag-cbor",
        file.path().to_str().unwrap(),
    ]);
    assert_eq!(String::from_utf8(stored).unwrap().trim(), cid.to_string());
    cid
}

// Resolve macOS /var once in fixture setup; production must reject symlink traversal.
fn real_path(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().canonicalize().unwrap()
}

fn kernel() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("std/kernel/bin/main.wasm"))
        .expect("build std/kernel/bin/main.wasm before required image-check tests")
}

fn discovery() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("std/discovery/bin/discovery.wasm"))
        .expect("build std/discovery/bin/discovery.wasm before required image-check tests")
}

fn command(home: &Path, api: &str, baseline: Option<&Path>) -> tokio::process::Command {
    command_format(home, api, baseline, true)
}

fn command_format(
    home: &Path,
    api: &str,
    baseline: Option<&Path>,
    json: bool,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .args(["image", "check", "--ipfs-url", api])
        .env("HOME", home)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("RUST_LOG", "info")
        .env_remove("WW_FHS_ROOT")
        .env_remove("WW_IDENTITY")
        .env_remove("IPFS_ROUTING_API")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if json {
        command.arg("--json");
    }
    if let Some(baseline) = baseline {
        command.env("WW_FHS_ROOT", baseline);
    }
    command
}

async fn run(command: &mut tokio::process::Command) -> Output {
    tokio::time::timeout(Duration::from_secs(90), command.output())
        .await
        .expect("image check timed out")
        .unwrap()
}

fn report(output: &Output) -> Value {
    success(output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "success stdout must contain only JSON: {error}\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["static_validation"], "PASS");
    assert!(matches!(
        report["composer_profile"].as_str(),
        Some(cell::image::COMPOSER_PROFILE | cell::image::WHITEOUT_PROFILE)
    ));
    assert_eq!(report["hash_algorithm"], "sha2-256");
    assert_eq!(
        report["stages"],
        serde_json::json!([
            "source-resolution",
            "filesystem-composition",
            "kernel-selection",
            "verified-component-bytes",
            "production-p3-static-validation",
        ])
    );
    report
}

async fn frozen(kubo: &Kubo, root: Cid, target: &str) -> FrozenLayer {
    let (_sender, mut cancel) = tokio::sync::watch::channel(false);
    FrozenMount::new(
        inspect_source(root, &kubo.client(), &mut cancel)
            .await
            .unwrap(),
        GuestTarget::new(target).unwrap(),
    )
    .unwrap()
    .into()
}

async fn compare_preparation(
    kubo: &Kubo,
    report: &Value,
    baseline: Option<&FrozenLayer>,
    mounts: &[FrozenLayer],
    bytes: &[u8],
) {
    let (_sender, mut cancel) = tokio::sync::watch::channel(false);
    let root = ww::image::compose_root(None, baseline, mounts, &kubo.client(), &mut cancel)
        .await
        .unwrap();
    let (runtime, _clock) = cell::engine::runtime_engine().unwrap();
    let prepared = ww::image::prepare_kernel(
        root,
        &kubo.client(),
        runtime,
        &ww::kernel::Compilation::default(),
        &mut cancel,
    )
    .await
    .unwrap();
    assert_eq!(report["effective_root"], root.to_string());
    assert_eq!(report["kernel_source"], prepared.source_file().to_string());
    assert_eq!(report["kernel_runtime"], prepared.runtime_cid().to_string());
    assert_eq!(prepared.runtime_cid(), ww::kernel::runtime_cid(bytes));
    assert_ne!(prepared.source_file(), prepared.runtime_cid());
}

#[tokio::test]
async fn installed_local_cid_and_targeted_inputs_match_boot_preparation_and_preserve_pins() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join(".ww/fhs");
    let bytes = kernel();
    write(&baseline, "boot/kernel.wasm", &bytes);
    write(&baseline, "etc/original", b"installed baseline");
    let baseline_cid = kubo.add(&baseline).await;
    let baseline_mount = frozen(&kubo, baseline_cid, "/").await;

    // Default discovery must select HOME/.ww/fhs, without explicit mounts.
    // Namespace configuration contributes an overlay only when selected explicitly.
    write(&home, ".ww/etc/ns/ignored", b"bootstrap=not-a-cid\n");
    let installed = report(&run(&mut command(&home, &kubo.url, None)).await);
    compare_preparation(&kubo, &installed, Some(&baseline_mount), &[], &bytes).await;

    let overlay = home.join("overlay");
    write(&overlay, "etc/original", b"CLI override");
    let overlay_cid = kubo.add(&overlay).await;
    let overlay_mount = frozen(&kubo, overlay_cid, "/").await;
    let local = report(&run(command(&home, &kubo.url, Some(&baseline)).arg(&overlay)).await);
    // Check ownership before direct preparation can acquire the same root pin.
    kubo.bytes(&["repo", "gc"]);
    for root in [baseline_cid, overlay_cid] {
        kubo.bytes(&["pin", "ls", "--type=recursive", &root.to_string()]);
    }
    compare_preparation(
        &kubo,
        &local,
        Some(&baseline_mount),
        std::slice::from_ref(&overlay_mount),
        &bytes,
    )
    .await;
    let immutable = report(
        &run(command(&home, &kubo.url, Some(&baseline)).arg(format!("/ipfs/{overlay_cid}"))).await,
    );
    assert_eq!(local["effective_root"], immutable["effective_root"]);
    assert_eq!(local["kernel_source"], immutable["kernel_source"]);

    // The positional file overrides the bad baseline kernel at its exact target.
    let bad = home.join("bad-baseline");
    write(&bad, "boot/kernel.wasm", b"invalid baseline component");
    let replacement = home.join("replacement.wasm");
    std::fs::write(&replacement, &bytes).unwrap();
    let override_report = report(
        &run(command(&home, &kubo.url, Some(&bad))
            .arg(format!("{}:/boot/kernel.wasm", replacement.display())))
        .await,
    );
    assert_eq!(
        override_report["kernel_runtime"],
        installed["kernel_runtime"]
    );
    let human = run(&mut command_format(
        &home,
        &kubo.url,
        Some(&baseline),
        false,
    ))
    .await;
    success(&human);
    let text = String::from_utf8(human.stdout).unwrap();
    for expected in [
        "Effective root:",
        "Kernel source:",
        "Kernel runtime:",
        "Static validation: PASS",
        "does not establish runtime readiness",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }

    // Check existing pins before invoking the shared seam again or adding another owner.
    kubo.bytes(&["repo", "gc"]);
    for root in [
        baseline_cid.to_string(),
        overlay_cid.to_string(),
        local["effective_root"].as_str().unwrap().to_owned(),
    ] {
        kubo.bytes(&["pin", "ls", "--type=recursive", &root]);
        kubo.bytes(&["block", "get", &root]);
    }
    assert_eq!(
        kubo.bytes(&[
            "cat",
            &format!(
                "/ipfs/{}/etc/original",
                local["effective_root"].as_str().unwrap()
            )
        ]),
        b"CLI override"
    );
    assert!(!home.join(".ww/host.key").exists());
    assert!(!home.join(".ww/ipns").exists());
}

#[tokio::test]
async fn explicit_root_preserves_identity_without_inspecting_the_installed_image() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    write(&home, ".ww/fhs", b"invalid installed FHS");
    let image = home.join("image");
    write(&image, "boot/kernel.wasm", &kernel());
    let cid = kubo.add(&image).await;

    let checked =
        report(&run(command(&home, &kubo.url, None).args(["--root-cid", &cid.to_string()])).await);
    assert_eq!(checked["effective_root"], cid.to_string());
    assert_eq!(
        checked["retained_roots"],
        serde_json::json!([cid.to_string()])
    );

    let output = run(command(&home, &kubo.url, None).args([
        "--root-cid",
        &cid.to_string(),
        "--fhs-root",
        image.to_str().unwrap(),
    ]))
    .await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());

    let descriptor = put_whiteout(&kubo, Some(cid), &["/unused"]);
    let output =
        run(command(&home, &kubo.url, None).args(["--root-cid", &descriptor.to_string()])).await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostic.contains("materialized UnixFS"), "{diagnostic}");
}

#[tokio::test]
async fn frozen_namespace_is_below_positional_override() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join("baseline");
    let bytes = kernel();
    write(&baseline, "boot/kernel.wasm", &bytes);
    let namespace = home.join("namespace");
    write(&namespace, "etc/value", b"namespace");
    let namespace_cid = kubo.add(&namespace).await;
    let config = home.join("config");
    write(
        &config,
        "etc/ns/application",
        format!("bootstrap=/ipfs/{namespace_cid}\n").as_bytes(),
    );
    let override_file = home.join("override");
    std::fs::write(&override_file, b"positional").unwrap();
    let output = run(command(&home, &kubo.url, Some(&baseline))
        .arg("--namespace-root")
        .arg(&config)
        .arg(format!("{}:/etc/value", override_file.display())))
    .await;
    let checked = report(&output);
    let root = checked["effective_root"].as_str().unwrap();
    assert_eq!(
        kubo.bytes(&["cat", &format!("/ipfs/{root}/etc/value")]),
        b"positional"
    );
    assert_eq!(
        checked["kernel_runtime"],
        ww::kernel::runtime_cid(&bytes).to_string()
    );
}

#[tokio::test]
async fn static_check_does_not_execute_trapping_guest_start() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let image = home.join("image");
    let wat = include_str!("../crates/cell/tests/fixtures/kernel-command.wat").replace(
        "(func (export \"run\")",
        "(func $trap unreachable) (start $trap) (func (export \"run\")",
    );
    let bytes = wat::parse_str(wat).unwrap();
    write(&image, "boot/kernel.wasm", &bytes);
    let checked = report(&run(&mut command(&home, &kubo.url, Some(&image))).await);
    assert_eq!(
        checked["kernel_runtime"],
        ww::kernel::runtime_cid(&bytes).to_string()
    );
}

#[tokio::test]
async fn invalid_images_fail_without_success_output() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    for case in ["missing", "directory", "invalid", "ancestor", "symlink"] {
        let image = home.join(case);
        std::fs::create_dir_all(&image).unwrap();
        match case {
            "missing" => write(&image, "etc/config", b"no kernel"),
            "directory" => std::fs::create_dir_all(image.join("boot/kernel.wasm")).unwrap(),
            "invalid" => write(&image, "boot/kernel.wasm", b"not a wasm component"),
            "ancestor" => write(&image, "boot", b"obstruction"),
            "symlink" => {
                write(&image, "real-kernel", &kernel());
                std::fs::create_dir_all(image.join("boot")).unwrap();
                #[cfg(unix)]
                std::os::unix::fs::symlink("../real-kernel", image.join("boot/kernel.wasm"))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let output = run(&mut command(&home, &kubo.url, Some(&image))).await;
        assert!(!output.status.success(), "{case} unexpectedly passed");
        assert!(output.stdout.is_empty(), "{case} printed success output");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(
            diagnostic.contains("kernel") || diagnostic.contains("symlink"),
            "{case}: {diagnostic}"
        );
        // Freeze the same invalid filesystem once, then compare immutable
        // CLI input with the actual boot preparation seam.
        let cid = kubo.add(&image).await;
        let immutable =
            run(command(&home, &kubo.url, None).args(["--root-cid", &cid.to_string()])).await;
        assert!(
            !immutable.status.success(),
            "immutable {case} unexpectedly passed"
        );
        assert!(immutable.stdout.is_empty());
        let (_sender, mut cancel) = tokio::sync::watch::channel(false);
        let root = ww::image::compose_root(Some(cid), None, &[], &kubo.client(), &mut cancel).await;
        if let Ok(root) = root {
            let (runtime, _clock) = cell::engine::runtime_engine().unwrap();
            assert!(
                ww::image::prepare_kernel(
                    root,
                    &kubo.client(),
                    runtime,
                    &ww::kernel::Compilation::default(),
                    &mut cancel,
                )
                .await
                .is_err(),
                "boot accepted immutable {case} rejected by check"
            );
        }
    }
}

#[tokio::test]
async fn invalid_authoritative_ipns_head_never_falls_back_to_valid_baseline() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join(".ww/fhs");
    write(&baseline, "boot/kernel.wasm", &kernel());
    let key = libp2p::identity::Keypair::generate_ed25519();
    let name = key.public().to_peer_id();
    let raw = rust_ipns::Record::new(
        &key,
        "/ipns/not-a-deployment",
        chrono::Utc::now() + chrono::Duration::hours(1),
        3,
        ww::ipns::RECORD_TTL,
    )
    .unwrap()
    .encode()
    .unwrap();
    let watermark = ww::ipns::RecordStore::follower(&home.join(".ww"), name);
    watermark.persist(&raw).unwrap();
    let output = run(command(&home, &kubo.url, None).args([
        "--ipns-stem",
        &name.to_string(),
        "--ipns-routing-url",
        "http://127.0.0.1:1",
    ]))
    .await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid authoritative head"));
    assert_eq!(std::fs::read(watermark.path()).unwrap(), raw);
}

#[cfg(unix)]
#[tokio::test]
async fn sigint_cancels_stalled_source_import_without_success_output() {
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let image = home.join("image");
    write(
        &image,
        "boot/kernel.wasm",
        b"input never reaches compilation",
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (arrived, received) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let count = stream.read(&mut request).await.unwrap();
        assert!(String::from_utf8_lossy(&request[..count]).contains("/api/v0/add"));
        arrived.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let child = command(&home, &url, Some(&image))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .unwrap()
        .unwrap();
    let status = Command::new("kill")
        .args(["-INT", &child.id().unwrap().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("SIGINT must interrupt source import and finish local cleanup")
        .unwrap();
    server.abort();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostic.contains("cancel"));
    assert!(
        diagnostic.contains("publication outcome is uncertain"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("may have left blocks or pins"),
        "{diagnostic}"
    );
    assert!(!home.join(".ww/ipns").exists());
}

#[tokio::test]
async fn host_owned_namespace_mismatch_fails_without_publication() {
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join("baseline");
    write(
        &baseline,
        "boot/kernel.wasm",
        b"must never reach compilation",
    );
    let key = ww::keys::generate().unwrap();
    let name = ww::keys::to_libp2p(&key).unwrap().public().to_peer_id();
    let identity = home.join("identity.key");
    ww::keys::save(&key, &identity).unwrap();
    let key_before = std::fs::read(&identity).unwrap();
    let expected = Cid::new_v1(
        0x55,
        cid::multihash::Multihash::<64>::wrap(0, b"expected").unwrap(),
    );
    let observed = Cid::new_v1(
        0x55,
        cid::multihash::Multihash::<64>::wrap(0, b"observed").unwrap(),
    );
    let config = home.join("config");
    write(
        &config,
        "etc/ns/ww",
        format!("ipns={name}\nbootstrap=/ipfs/{expected}\n").as_bytes(),
    );
    let signed = rust_ipns::Record::new(
        &ww::keys::to_libp2p(&key).unwrap(),
        format!("/ipfs/{observed}").as_bytes(),
        chrono::Utc::now() + chrono::Duration::hours(1),
        1,
        ww::ipns::RECORD_TTL,
    )
    .unwrap()
    .encode()
    .unwrap();
    let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed_requests = requests.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let requests = observed_requests.clone();
        let body = signed.clone();
        async move {
            requests.lock().unwrap().push(uri.path().to_owned());
            (
                [(
                    axum::http::header::CONTENT_TYPE,
                    ww::ipns::IPNS_RECORD_MEDIA_TYPE,
                )],
                body,
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let output = run(command(&home, &url, Some(&baseline))
        .args(["--ipns-routing-url", &url])
        .arg("--namespace-root")
        .arg(&config)
        .arg("--identity")
        .arg(&identity))
    .await;
    server.abort();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("host-owned ww namespace does not resolve"));
    assert_eq!(
        *requests.lock().unwrap(),
        [format!(
            "/routing/v1/ipns/{}",
            ww::ipns::canonical_name(name)
        )]
    );
    assert_eq!(std::fs::read(identity).unwrap(), key_before);
    assert!(!home.join(".ww/ipns").exists());
}

#[tokio::test]
async fn unavailable_namespace_cannot_succeed_with_baseline_only() {
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join("baseline");
    write(
        &baseline,
        "boot/kernel.wasm",
        b"must never reach compilation",
    );
    let name = libp2p::identity::Keypair::generate_ed25519()
        .public()
        .to_peer_id();
    let config = home.join("config");
    write(
        &config,
        "etc/ns/application",
        format!("ipns={name}\n").as_bytes(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(|| async {
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "routing unavailable",
        )
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let output = run(command(&home, &url, Some(&baseline))
        .args(["--ipns-routing-url", &url])
        .arg("--namespace-root")
        .arg(&config))
    .await;
    server.abort();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot validate a partial image"));
}

#[tokio::test]
async fn finalized_atom_head_matches_preparation_and_invalid_head_cannot_fall_back() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join(".ww/fhs");
    let bytes = kernel();
    write(&baseline, "boot/kernel.wasm", &bytes);
    write(&baseline, "etc/inherited", b"baseline");
    let head = home.join("head");
    write(&head, "etc/selected", b"finalized Atom head");
    let incomplete = kubo.add(&head).await;
    write(&head, "boot/kernel.wasm", &bytes);
    let head_cid = kubo.add(&head).await;
    let whiteout = put_whiteout(&kubo, Some(head_cid), &["/etc/inherited"]);
    for (selected, expected_error) in [
        (head_cid.to_bytes(), None),
        (incomplete.to_bytes(), Some("MissingPath")),
        (whiteout.to_bytes(), Some("materialized UnixFS")),
        (b"not-a-cid".to_vec(), Some("invalid authoritative head")),
    ] {
        let mut encoded = vec![0_u8; 96 + selected.len().div_ceil(32) * 32];
        encoded[31] = 9; // Atom revision.
        encoded[63] = 64; // Dynamic CID bytes offset.
        encoded[88..96].copy_from_slice(&(selected.len() as u64).to_be_bytes());
        encoded[96..96 + selected.len()].copy_from_slice(&selected);
        let encoded = format!("0x{}", hex::encode(encoded));
        const BLOCK_HASH: &str =
            "0xabababababababababababababababababababababababababababababababab";
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = requests.clone();
        let app = axum::Router::new().fallback(move |axum::Json(request): axum::Json<Value>| {
            let encoded = encoded.clone();
            let observed = observed.clone();
            async move {
                observed.lock().unwrap().push(request.clone());
                let result = match request["method"].as_str().unwrap() {
                    "eth_chainId" => serde_json::json!("0x1"),
                    "eth_getBlockByNumber" => {
                        assert_eq!(request["params"], serde_json::json!(["finalized", false]));
                        serde_json::json!({"hash": BLOCK_HASH})
                    }
                    "eth_call" => {
                        assert_eq!(
                            request["params"][1],
                            serde_json::json!({"blockHash": BLOCK_HASH, "requireCanonical": true})
                        );
                        serde_json::json!(encoded)
                    }
                    method => panic!("unexpected Atom request {method}"),
                };
                axum::Json(
                    serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
                )
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rpc = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let output = run(command(&home, &kubo.url, None).args([
            "--stem",
            "0x1111111111111111111111111111111111111111",
            "--chain-id",
            "1",
            "--rpc-url",
            &rpc,
        ]))
        .await;
        server.abort();
        assert_eq!(
            requests.lock().unwrap().len(),
            3,
            "check must resolve only one finalized head"
        );
        if let Some(expected_error) = expected_error {
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            assert!(diagnostic.contains(expected_error), "{diagnostic}");
        } else {
            let checked = report(&output);
            assert_eq!(checked["composer_profile"], cell::image::COMPOSER_PROFILE);
            assert_eq!(checked["effective_root"], head_cid.to_string());
            assert_eq!(
                checked["kernel_runtime"],
                ww::kernel::runtime_cid(&bytes).to_string()
            );
            let listing = kubo.bytes(&["ls", &format!("/ipfs/{head_cid}/etc")]);
            assert!(!String::from_utf8(listing).unwrap().contains("inherited"));
        }
    }
}

#[tokio::test]
async fn local_whiteout_overlay_retains_payload_and_masks_kernel() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join("baseline");
    write(&baseline, "boot/kernel.wasm", &kernel());
    write(&baseline, "etc/service/old", b"inherited content");
    let payload = home.join("payload");
    write(&payload, "etc/service/new", b"replacement content");
    let payload = kubo.add(&payload).await;
    let descriptor = put_whiteout(&kubo, Some(payload), &["/etc/service"]);
    kubo.bytes(&["pin", "rm", &payload.to_string()]);

    let selected = format!("/ipfs/{descriptor}");
    let local = report(&run(command(&home, &kubo.url, Some(&baseline)).arg(&selected)).await);
    assert_eq!(local["composer_profile"], cell::image::WHITEOUT_PROFILE);
    let root = local["effective_root"].as_str().unwrap();
    for cid in [descriptor.to_string(), root.to_owned()] {
        kubo.bytes(&["pin", "ls", "--type=recursive", &cid]);
    }
    kubo.bytes(&["repo", "gc"]);
    kubo.bytes(&["pin", "ls", "--type=indirect", &payload.to_string()]);
    assert_eq!(
        kubo.bytes(&["cat", &format!("/ipfs/{payload}/etc/service/new")]),
        b"replacement content"
    );
    let listing = kubo.bytes(&["ls", &format!("/ipfs/{root}/etc/service")]);
    let listing = String::from_utf8(listing).unwrap();
    assert_eq!(listing.lines().count(), 1);
    assert_eq!(listing.split_whitespace().last(), Some("new"));

    let withdrawn = report(&run(&mut command(&home, &kubo.url, Some(&baseline))).await);
    let original = withdrawn["effective_root"].as_str().unwrap();
    assert_ne!(original, root);
    assert_eq!(
        kubo.bytes(&["cat", &format!("/ipfs/{original}/etc/service/old")]),
        b"inherited content"
    );
    for mount in [format!("{selected}:/etc"), format!("{selected}/etc")] {
        let output = run(command(&home, &kubo.url, Some(&baseline)).arg(mount)).await;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("whiteout"), "{diagnostic}");
    }

    let mask_kernel = put_whiteout(&kubo, None, &["/boot/kernel.wasm"]);
    let output = run(command(&home, &kubo.url, Some(&baseline)).arg(mask_kernel.to_string())).await;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("selecting /boot/kernel.wasm"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("MissingPath"), "{diagnostic}");
}

#[tokio::test]
async fn whiteout_masking_discovery_component_restores_on_withdrawal() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join("baseline");
    write(&baseline, "boot/kernel.wasm", &kernel());
    write(&baseline, "boot/discovery.wasm", &discovery());
    let base = kubo.add(&baseline).await;

    // Selected alone, the effective root preserves the base identity and
    // contains the bundled discovery component.
    let plain =
        report(&run(command(&home, &kubo.url, None).args(["--root-cid", &base.to_string()])).await);
    assert_eq!(plain["effective_root"], base.to_string());
    let listing = String::from_utf8(kubo.bytes(&["ls", &format!("/ipfs/{base}/boot")])).unwrap();
    assert!(listing.contains("discovery.wasm"), "{listing}");
    assert!(listing.contains("kernel.wasm"), "{listing}");

    // A whole-root whiteout removes the discovery component and keeps the
    // kernel with its exact bytes.
    let descriptor = put_whiteout(&kubo, None, &["/boot/discovery.wasm"]);
    let masked = report(
        &run(command(&home, &kubo.url, None).args([
            "--root-cid",
            &base.to_string(),
            &format!("/ipfs/{descriptor}"),
        ]))
        .await,
    );
    assert_eq!(masked["composer_profile"], cell::image::WHITEOUT_PROFILE);
    let root = masked["effective_root"].as_str().unwrap();
    assert_ne!(root, base.to_string());
    let listing = String::from_utf8(kubo.bytes(&["ls", &format!("/ipfs/{root}/boot")])).unwrap();
    assert!(!listing.contains("discovery.wasm"), "{listing}");
    assert!(listing.contains("kernel.wasm"), "{listing}");
    assert_eq!(
        kubo.bytes(&["cat", &format!("/ipfs/{root}/boot/kernel.wasm")]),
        kernel()
    );

    // Withdrawing the overlay restores the selected base identity and the
    // discovery component.
    let withdrawn =
        report(&run(command(&home, &kubo.url, None).args(["--root-cid", &base.to_string()])).await);
    assert_eq!(withdrawn["effective_root"], base.to_string());
    let listing = String::from_utf8(kubo.bytes(&["ls", &format!("/ipfs/{base}/boot")])).unwrap();
    assert!(listing.contains("discovery.wasm"), "{listing}");
}

#[tokio::test]
async fn signed_ipns_selects_complete_images_and_rejects_descriptor_heads() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let baseline = home.join(".ww/fhs");
    write(&baseline, "boot/kernel.wasm", &kernel());

    let image = home.join("image");
    write(&image, "boot/kernel.wasm", &kernel());
    write(&image, "etc/generation", b"first");
    let first = kubo.add(&image).await;
    write(&image, "etc/generation", b"second");
    let second = kubo.add(&image).await;
    let descriptor = put_whiteout(&kubo, Some(second), &["/etc/generation"]);
    let key = libp2p::identity::Keypair::generate_ed25519();
    let name = ww::ipns::canonical_name(key.public().to_peer_id());

    for (sequence, cid) in [first, second, descriptor].into_iter().enumerate() {
        let selected = format!("/ipfs/{cid}");
        let record = rust_ipns::Record::new(
            &key,
            selected.as_bytes(),
            chrono::Utc::now() + chrono::Duration::hours(1),
            sequence as u64,
            ww::ipns::RECORD_TTL,
        )
        .unwrap()
        .encode()
        .unwrap();
        let app = axum::Router::new()
            .route(
                "/routing/v1/ipns/not-an-ipns-name",
                axum::routing::get(|| async { axum::http::StatusCode::BAD_REQUEST }),
            )
            .route(
                &format!("/routing/v1/ipns/{name}"),
                axum::routing::get(move || async move {
                    (
                        [(
                            axum::http::header::CONTENT_TYPE,
                            ww::ipns::IPNS_RECORD_MEDIA_TYPE,
                        )],
                        record,
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let routing = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let output = run(command(&home, &kubo.url, None).args([
            "--ipns-stem",
            &name,
            "--ipns-routing-url",
            &routing,
        ]))
        .await;
        server.abort();

        if cid == descriptor {
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            assert!(diagnostic.contains("materialized UnixFS"), "{diagnostic}");
        } else {
            let checked = report(&output);
            assert_eq!(checked["effective_root"], cid.to_string());
            assert_eq!(checked["composer_profile"], cell::image::COMPOSER_PROFILE);
        }
    }
    assert!(!home.join(".ww/ipns").exists());
}

#[tokio::test]
async fn uncertain_pin_and_car_acknowledgements_retain_real_pins_without_unpin_requests() {
    let Some(kubo) = Kubo::start() else { return };
    let home = tempfile::tempdir().unwrap();
    let home = real_path(&home);
    let image = home.join("image");
    write(
        &image,
        "boot/kernel.wasm",
        b"never reaches static validation",
    );
    let root = kubo.add(&image).await;
    for (failed_path, status, malformed) in [
        (
            "/api/v0/pin/add",
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            false,
        ),
        (
            "/api/v0/dag/import",
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            false,
        ),
        ("/api/v0/dag/import", axum::http::StatusCode::OK, true),
    ] {
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = requests.clone();
        let backend = kubo.url.clone();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let app = axum::Router::new().fallback(
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let observed = observed.clone();
                let client = client.clone();
                let backend = backend.clone();
                async move {
                    observed.lock().unwrap().push(uri.path().to_owned());
                    // Unexpected cleanup requests are recorded but never forwarded.
                    if !matches!(uri.path(), "/api/v0/pin/add" | "/api/v0/dag/import") {
                        return (
                            axum::http::StatusCode::BAD_REQUEST,
                            b"unexpected request".to_vec(),
                        );
                    }
                    let mut forward = client
                        .post(format!("{backend}{}", uri.path_and_query().unwrap()))
                        .body(body);
                    if let Some(content_type) = headers.get("content-type") {
                        forward = forward.header("content-type", content_type);
                    }
                    let response = forward.send().await.unwrap();
                    assert!(
                        response.status().is_success(),
                        "real Kubo rejected forwarded request"
                    );
                    let body = response.bytes().await.unwrap().to_vec();
                    if uri.path() == failed_path {
                        // Kubo completed the operation. The CLI receives either a
                        // failure status or an invalid acknowledgement for that pin.
                        (
                            status,
                            if malformed {
                                b"{}\n".to_vec()
                            } else {
                                b"acknowledgement lost after backend completion".to_vec()
                            },
                        )
                    } else {
                        (axum::http::StatusCode::OK, body)
                    }
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let expected = if failed_path == "/api/v0/pin/add" {
            vec!["/api/v0/pin/add"]
        } else {
            vec!["/api/v0/pin/add", "/api/v0/dag/import"]
        };
        for mut invocation in [
            command(&home, &url, None),
            materialize::materialize(&home, &url),
        ] {
            let output = run(invocation.args(["--root-cid", &root.to_string()])).await;
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            assert!(
                diagnostic.contains("publication outcome is uncertain"),
                "{diagnostic}"
            );
            assert!(
                diagnostic.contains("may have left blocks or pins"),
                "{diagnostic}"
            );
            assert_eq!(
                std::mem::take(&mut *requests.lock().unwrap()),
                expected,
                "failed acknowledgement must not trigger pin/rm or retry"
            );
        }
        server.abort();
        kubo.bytes(&["repo", "gc"]);
        kubo.bytes(&["pin", "ls", "--type=recursive", &root.to_string()]);
        assert_eq!(
            kubo.bytes(&["cat", &format!("/ipfs/{root}/boot/kernel.wasm")]),
            b"never reaches static validation"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn sigint_cancels_stalled_head_and_namespace_resolution() {
    for stage in ["head", "namespace"] {
        let home = tempfile::tempdir().unwrap();
        let home = real_path(&home);
        let baseline = home.join("baseline");
        write(&baseline, "boot/kernel.wasm", b"never reaches capture");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (arrived, received) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let count = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..count]);
            if stage == "head" {
                assert!(request.contains("eth_chainId"), "{request}");
            } else {
                assert!(request.starts_with("GET /routing/v1/ipns/"), "{request}");
            }
            arrived.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        let mut check = command(&home, &url, (stage == "namespace").then_some(&baseline));
        if stage == "head" {
            check.args([
                "--stem",
                "0x1111111111111111111111111111111111111111",
                "--chain-id",
                "1",
                "--rpc-url",
                &url,
            ]);
        } else {
            let config = home.join("config");
            let name = libp2p::identity::Keypair::generate_ed25519()
                .public()
                .to_peer_id();
            write(
                &config,
                "etc/ns/application",
                format!("ipns={name}\n").as_bytes(),
            );
            check
                .args(["--ipns-routing-url", &url])
                .arg("--namespace-root")
                .arg(config);
        }
        let child = check
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), received)
            .await
            .unwrap()
            .unwrap();
        assert!(Command::new("kill")
            .args(["-INT", &child.id().unwrap().to_string()])
            .status()
            .unwrap()
            .success());
        let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
            .await
            .expect("SIGINT must interrupt mutable source resolution")
            .unwrap();
        server.abort();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("cancel"), "{stage}: {diagnostic}");
        assert!(
            diagnostic.contains(if stage == "head" {
                "authoritative head resolution"
            } else {
                "namespace resolution"
            }),
            "{stage}: {diagnostic}"
        );
        assert!(
            !home.join(".ww").exists(),
            "resolution cancellation created follower state"
        );
    }
}
