//! Authenticated image-update execution against canonical FHS payloads.
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use ww::installation_state::{glia_shim_bytes, Receipt};
use ww::release::descriptor::{
    platform_path, Artifact, DeploymentArtifact, Descriptor, HostArtifact, Provenance,
    COMPATIBILITY_PROFILE, SOURCE_REPOSITORY,
};

fn cid(codec: u64, bytes: &[u8]) -> cid::Cid {
    cid::Cid::new_v1(
        codec,
        cid::multihash::Multihash::wrap(0x12, &Sha256::digest(bytes)).unwrap(),
    )
}

fn file(path: &str, bytes: &[u8]) -> Artifact {
    let root = cid(0x55, bytes);
    Artifact {
        path: path.into(),
        root,
        sha256: root.hash().digest().try_into().unwrap(),
        size: bytes.len() as u64,
    }
}

fn dag_pb_link(name: &str, target: cid::Cid) -> Vec<u8> {
    let raw = target.to_bytes();
    assert!(raw.len() < 128 && name.len() < 128);
    let mut link = vec![0x0a, raw.len() as u8];
    link.extend(raw);
    link.push(0x12);
    link.push(name.len() as u8);
    link.extend(name.as_bytes());
    link
}

fn dag_pb_directory(links: &[(&str, cid::Cid)]) -> Vec<u8> {
    let mut bytes = vec![0x0a, 2, 8, 1];
    for (name, target) in links {
        let link = dag_pb_link(name, *target);
        assert!(link.len() < 128);
        bytes.push(0x12);
        bytes.push(link.len() as u8);
        bytes.extend(link);
    }
    bytes
}

fn keyring(key: &SigningKey) -> Vec<u8> {
    // Release trust uses one base64-encoded Ed25519 SPKI DER key per line.
    let mut der = vec![
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    der.extend_from_slice(key.verifying_key().as_bytes());
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = Vec::new();
    for block in der.chunks(3) {
        let value = (u32::from(block[0]) << 16)
            | (u32::from(*block.get(1).unwrap_or(&0)) << 8)
            | u32::from(*block.get(2).unwrap_or(&0));
        encoded.extend([
            ALPHABET[(value >> 18) as usize],
            ALPHABET[((value >> 12) & 63) as usize],
            if block.len() > 1 {
                ALPHABET[((value >> 6) & 63) as usize]
            } else {
                b'='
            },
            if block.len() > 2 {
                ALPHABET[(value & 63) as usize]
            } else {
                b'='
            },
        ]);
    }
    encoded.push(b'\n');
    encoded
}

struct Fixture {
    key: SigningKey,
    root: cid::Cid,
    routes: BTreeMap<String, Vec<u8>>,
    descriptor: Descriptor,
}

impl Fixture {
    fn manifest(descriptor: &Descriptor) -> (Vec<u8>, Vec<u8>) {
        let binding = descriptor.binding().unwrap();
        let mut manifest = format!(
            "# sha256\n{}  RELEASE-DESCRIPTOR\n",
            hex::encode(Sha256::digest(&binding))
        );
        for artifact in descriptor
            .hosts
            .iter()
            .map(|h| &h.artifact)
            .chain(descriptor.deployment.artifacts())
        {
            manifest.push_str(&format!(
                "{}  {}\n",
                hex::encode(artifact.sha256),
                artifact.path
            ));
        }
        (binding, manifest.into_bytes())
    }

    fn new(
        host: &Artifact,
        kernel_bytes: &[u8],
        status_bytes: &[u8],
        welcome_bytes: Option<&[u8]>,
        auth_bytes: Option<&[u8]>,
    ) -> Self {
        Self::new_optional(
            host,
            kernel_bytes,
            status_bytes,
            welcome_bytes,
            auth_bytes,
            None,
        )
    }

    fn new_with_discovery(
        host: &Artifact,
        kernel_bytes: &[u8],
        status_bytes: &[u8],
        welcome_bytes: Option<&[u8]>,
        auth_bytes: Option<&[u8]>,
        discovery_bytes: &[u8],
    ) -> Self {
        Self::new_optional(
            host,
            kernel_bytes,
            status_bytes,
            welcome_bytes,
            auth_bytes,
            Some(discovery_bytes),
        )
    }

    fn new_optional(
        host: &Artifact,
        kernel_bytes: &[u8],
        status_bytes: &[u8],
        welcome_bytes: Option<&[u8]>,
        auth_bytes: Option<&[u8]>,
        discovery_bytes: Option<&[u8]>,
    ) -> Self {
        let key = SigningKey::from_bytes(&[7; 32]);
        let name = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id();
        let provenance = Provenance {
            repository: SOURCE_REPOSITORY.into(),
            revision: "a".repeat(40),
            builder: "test".into(),
        };
        let welcome = welcome_bytes.map(|bytes| file("fhs/bin/welcome.wasm", bytes));
        let auth = auth_bytes.map(|bytes| file("fhs/boot/auth.wasm", bytes));
        let discovery = discovery_bytes.map(|bytes| file("fhs/boot/discovery.wasm", bytes));
        let kernel = file("fhs/boot/kernel.wasm", kernel_bytes);
        let status = file("fhs/bin/status.wasm", status_bytes);
        let mut files: Vec<Artifact> = [
            Some(status.clone()),
            welcome.clone(),
            auth.clone(),
            discovery.clone(),
            Some(kernel.clone()),
        ]
        .into_iter()
        .flatten()
        .collect();
        files.sort_by(|left, right| left.path.cmp(&right.path));

        let mut bin_links = vec![("status.wasm", status.root)];
        if let Some(file) = &welcome {
            bin_links.push(("welcome.wasm", file.root));
        }
        let bin_bytes = dag_pb_directory(&bin_links);
        let bin_root = cid(0x70, &bin_bytes);
        let mut boot_links = Vec::new();
        if let Some(file) = &auth {
            boot_links.push(("auth.wasm", file.root));
        }
        if let Some(file) = &discovery {
            boot_links.push(("discovery.wasm", file.root));
        }
        boot_links.push(("kernel.wasm", kernel.root));
        let boot_bytes = dag_pb_directory(&boot_links);
        let boot_root = cid(0x70, &boot_bytes);
        let fhs_bytes = dag_pb_directory(&[("bin", bin_root), ("boot", boot_root)]);
        let fhs_root = cid(0x70, &fhs_bytes);

        let schema = if auth.is_some() { 2 } else { 1 };
        let deployment_root = if schema == 1 {
            cid(0x70, b"FHS graph")
        } else {
            fhs_root
        };
        let descriptor = Descriptor {
            channel: ww::ipns::canonical_name(name),
            sequence: 3,
            version: "0.1.1".into(),
            source: provenance.clone(),
            hosts: vec![HostArtifact {
                target: platform().into(),
                artifact: host.clone(),
                provenance,
                compatibility: COMPATIBILITY_PROFILE.into(),
            }],
            deployment: DeploymentArtifact {
                root: deployment_root,
                schema,
                files,
                compatibility: COMPATIBILITY_PROFILE.into(),
            },
        };
        let (binding, manifest) = Self::manifest(&descriptor);
        let descriptor_cid = descriptor.cid().unwrap();
        let root_bytes =
            dag_pb_directory(&[("fhs", fhs_root), ("release-descriptor", descriptor_cid)]);
        let root = cid(0x70, &root_bytes);
        let mut routes = BTreeMap::from([
            (format!("cat:/ipfs/{root}/CHECKSUMS.txt"), manifest.clone()),
            (
                format!("cat:/ipfs/{root}/CHECKSUMS.txt.sig"),
                key.sign(&manifest).to_bytes().to_vec(),
            ),
            (format!("cat:/ipfs/{root}/RELEASE-DESCRIPTOR"), binding),
            (
                format!("block/get:{descriptor_cid}"),
                descriptor.encode().unwrap(),
            ),
            (format!("block/get:{root}"), root_bytes),
            (format!("block/get:{fhs_root}"), fhs_bytes),
            (format!("block/get:{bin_root}"), bin_bytes),
            (format!("block/get:{boot_root}"), boot_bytes),
            (format!("cat:/ipfs/{}", kernel.root), kernel_bytes.to_vec()),
            (format!("cat:/ipfs/{}", status.root), status_bytes.to_vec()),
        ]);
        for (artifact, bytes) in welcome
            .iter()
            .zip(welcome_bytes)
            .chain(auth.iter().zip(auth_bytes))
            .chain(discovery.iter().zip(discovery_bytes))
        {
            routes.insert(format!("cat:/ipfs/{}", artifact.root), bytes.to_vec());
        }
        Self {
            key,
            root,
            routes,
            descriptor,
        }
    }
}

struct Server {
    endpoint: String,
    requests: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

fn platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("linux", "x86_64") if cfg!(target_env = "musl") => "x86_64-unknown-linux-musl",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        _ => panic!("unsupported release test platform"),
    }
}

async fn update(home: &Path, server: &Server, fixture: &Fixture, check: bool) -> serde_json::Value {
    try_update(home, server, fixture, check).await.unwrap()
}

async fn install(home: &Path, fixture: &Fixture) -> serde_json::Value {
    install_payload(home, fixture, None).await
}

async fn install_payload(
    home: &Path,
    fixture: &Fixture,
    server: Option<&Server>,
) -> serde_json::Value {
    // Use the installer handoff so the signed Host is the current executable.
    let payload = home.join("fhs");
    for artifact in fixture.descriptor.deployment.artifacts() {
        let path = home.join(&artifact.path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            &fixture.routes[&format!("cat:/ipfs/{}", artifact.root)],
        )
        .unwrap();
    }
    for name in ["CHECKSUMS.txt", "CHECKSUMS.txt.sig"] {
        std::fs::write(
            home.join(name),
            &fixture.routes[&format!("cat:/ipfs/{}/{name}", fixture.root)],
        )
        .unwrap();
    }
    std::fs::write(home.join("release-keys"), keyring(&fixture.key)).unwrap();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .args(["install", "--payload"])
        .arg(payload)
        .arg("--manifest")
        .arg(home.join("CHECKSUMS.txt"))
        .arg("--signature")
        .arg(home.join("CHECKSUMS.txt.sig"));
    if let Some(server) = server {
        command
            .arg("--bootstrap-release")
            .arg(fixture.root.to_string())
            .arg("--ipfs-url")
            .arg(&server.endpoint);
    }
    run(home, command).await.unwrap()
}

async fn try_update(
    home: &Path,
    server: &Server,
    fixture: &Fixture,
    check: bool,
) -> Result<serde_json::Value, String> {
    let mut command = tokio::process::Command::new(home.join(".ww/bin/ww"));
    command
        .args(["image", "upgrade", "--release"])
        .arg(fixture.root.to_string())
        .arg("--ipfs-url")
        .arg(&server.endpoint);
    if check {
        command.arg("--check");
    }
    run(home, command).await
}

async fn run(
    home: &Path,
    mut command: tokio::process::Command,
) -> Result<serde_json::Value, String> {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("WW_") || key.to_string_lossy().starts_with("IPFS_") {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", home)
        .arg("--json")
        .arg("--trusted-release-keys")
        .arg(home.join("release-keys"));
    // SAFETY: umask is async-signal-safe and affects only the spawned Host.
    unsafe {
        command.as_std_mut().pre_exec(|| {
            libc::umask(0o002);
            Ok(())
        });
    }
    command.kill_on_drop(true);
    let limit = std::time::Duration::from_secs(90);
    let output = tokio::time::timeout(limit, command.output())
        .await
        .unwrap_or_else(|_| {
            let args = command.as_std().get_args().collect::<Vec<_>>();
            panic!("release command timed out after {limit:?}: ww {args:?}");
        })
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    if output.status.success() {
        Ok(report)
    } else {
        Err(report["error"].as_str().unwrap().to_owned())
    }
}

#[path = "glia/stdlib_directory.rs"]
mod glia_stdlib_directory;

#[path = "glia/installed_command_imports.rs"]
mod glia_installed_command_imports;

#[path = "glia/installed_cli.rs"]
mod glia_cli;

#[path = "support/isolated_kubo.rs"]
mod isolated_kubo;

// Use a fresh Host for each signed image. Nothing in the parent environment
// may supply authority beyond the installed owner policy and identity.
async fn check_welcome(
    home: &Path,
    kubo: &isolated_kubo::Kubo,
    overlay: Option<&str>,
    expected_error: Option<&str>,
) {
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::time::timeout;

    let ww = || {
        let mut cmd = tokio::process::Command::new(home.join(".ww/bin/ww"));
        cmd.env_clear()
            .env("HOME", home)
            .env("IPFS_API", &kubo.url)
            .current_dir(home)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        cmd
    };
    let admin = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut host = ww()
        .args([
            "boot",
            "--listen",
            "/ip4/127.0.0.1/tcp/0",
            "--with-http-admin",
        ])
        .arg(admin.to_string())
        .args(overlay)
        .stderr(std::fs::File::create(home.join("boot.log")).unwrap())
        .spawn()
        .unwrap();
    let http = reqwest::Client::new();
    timeout(Duration::from_secs(90), async {
        loop {
            assert!(
                host.try_wait().unwrap().is_none(),
                "{}",
                std::fs::read_to_string(home.join("boot.log")).unwrap()
            );
            if http
                .get(format!("http://{admin}/readyz"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("Host readiness");
    let addrs = http
        .get(format!("http://{admin}/host/addrs"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let port: u16 = addrs
        .lines()
        .next()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let port = port.to_string();
    let result = timeout(
        Duration::from_secs(45),
        ww().args(["run", "--port", &port, "welcome"]).output(),
    )
    .await
    .unwrap()
    .unwrap();
    host.kill().await.unwrap();
    if let Some(error) = expected_error {
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(error), "{result:?}: {stderr}");
    } else {
        isolated_kubo::success(&result);
        assert!(String::from_utf8_lossy(&result.stdout).contains("Welcome to Wetware"));
    }
}

#[tokio::test]
async fn signed_image_upgrade_preserves_only_the_original_authorization_policy() {
    let Some(kubo) = isolated_kubo::Kubo::start() else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let kernel = std::fs::read(repo.join("std/kernel/bin/main.wasm")).unwrap();
    let status = std::fs::read(repo.join("std/status/bin/status.wasm")).unwrap();
    let welcome = std::fs::read(repo.join("examples/welcome/bin/welcome.wasm")).unwrap();
    let policy = std::fs::read(repo.join("target/fhs/boot/auth.wasm")).unwrap();
    let host = file(
        platform_path(platform()).unwrap(),
        &std::fs::read(env!("CARGO_BIN_EXE_ww")).unwrap(),
    );
    let original = Fixture::new(&host, &kernel, &status, Some(&welcome), Some(&policy));
    install(&home, &original).await;
    let auth = home.join(".ww/fhs/boot/auth.wasm");
    let issued = std::fs::read(&auth).unwrap();
    assert_eq!(issued, policy);
    check_welcome(&home, &kubo, None, None).await;

    // A release with the same policy may update the other signed baseline bytes.
    let changed = |bytes: &[u8]| [bytes, b"\0\x02\x01x"].concat();
    let next_kernel = changed(&kernel);
    let next_status = changed(&status);
    let next_welcome = changed(&welcome);
    let updated = Fixture::new(
        &host,
        &next_kernel,
        &next_status,
        Some(&next_welcome),
        Some(&policy),
    );
    let server = Server::start(updated.routes.clone()).await;
    let applied = update(&home, &server, &updated, false).await;
    assert!(!applied["changed_paths"].as_array().unwrap().is_empty());
    assert_eq!(std::fs::read(&auth).unwrap(), issued);
    check_welcome(&home, &kubo, None, None).await;

    // A release that changes or omits the installed policy fails closed.
    let next_policy = changed(&policy);
    for replacement in [Some(next_policy.as_slice()), None] {
        let image = Fixture::new(
            &host,
            &next_kernel,
            &next_status,
            Some(&next_welcome),
            replacement,
        );
        let server = Server::start(image.routes.clone()).await;
        let receipt = std::fs::read(home.join(".ww/installation.json")).unwrap();
        let error = try_update(&home, &server, &image, false).await.unwrap_err();
        assert!(error.contains("authorization policy"), "{error}");
        assert_eq!(std::fs::read(&auth).unwrap(), issued);
        assert_eq!(
            std::fs::read(home.join(".ww/installation.json")).unwrap(),
            receipt
        );
        check_welcome(&home, &kubo, None, None).await;
    }
}

#[tokio::test]
async fn signed_image_update_adds_welcome_without_replacing_the_installed_host() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let kernel = std::fs::read(repo.join("std/kernel/bin/main.wasm")).unwrap();
    let status = std::fs::read(repo.join("std/status/bin/status.wasm")).unwrap();
    let welcome = std::fs::read(repo.join("examples/welcome/bin/welcome.wasm"))
        .expect("build canonical payloads with make fhs");
    let policy = std::fs::read(repo.join("target/fhs/boot/auth.wasm")).unwrap();
    let host_bytes = std::fs::read(env!("CARGO_BIN_EXE_ww")).unwrap();
    let host_digest = blake3::hash(&host_bytes);
    let host = file(platform_path(platform()).unwrap(), &host_bytes);
    let host_route = format!("cat:/ipfs/{}", host.root);
    let legacy = Fixture::new(&host, &kernel, &status, None, Some(&policy));
    let expanded = Fixture::new(&host, &kernel, &status, Some(&welcome), Some(&policy));
    drop(host_bytes);
    let server = Server::start(expanded.routes.clone()).await;

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".ww");
    install(home.path(), &legacy).await;
    let installed_host = || blake3::hash(&std::fs::read(root.join("bin/ww")).unwrap());
    assert_eq!(installed_host(), host_digest);
    let path = root.join("fhs/bin/welcome.wasm");
    let auth = root.join("fhs/boot/auth.wasm");
    assert!(!path.exists());
    assert_eq!(std::fs::read(&auth).unwrap(), policy);
    let unmanaged = root.join("fhs/bin/local.wasm");
    std::fs::write(&unmanaged, b"local").unwrap();
    let receipt = std::fs::read(root.join("installation.json")).unwrap();
    let shim = root.join("bin/glia");
    let expected_shim = glia_shim_bytes(home.path()).unwrap();
    assert_eq!(std::fs::read(&shim).unwrap(), expected_shim);
    std::fs::remove_file(&shim).unwrap();

    // Corrupt a same-length payload while retaining the signed descriptor and manifest.
    let mut corrupted = expanded.routes.clone();
    let artifact = expanded
        .descriptor
        .deployment
        .files
        .iter()
        .find(|file| file.path == "fhs/bin/welcome.wasm")
        .unwrap();
    corrupted
        .get_mut(&format!("cat:/ipfs/{}", artifact.root))
        .unwrap()[0] ^= 1;
    let bad_server = Server::start(corrupted).await;
    let error = try_update(home.path(), &bad_server, &expanded, false)
        .await
        .unwrap_err();
    assert!(
        error.contains("SHA-256 mismatch: fhs/bin/welcome.wasm"),
        "{error}"
    );
    assert!(!path.exists());
    assert!(!root.join("image-update.json").exists());
    assert_eq!(
        std::fs::read(root.join("installation.json")).unwrap(),
        receipt
    );
    assert!(!shim.exists());

    let checked = update(home.path(), &server, &expanded, true).await;
    assert_eq!(checked["operation"], "image update");
    assert_eq!(checked["check"], true);
    assert!(!path.exists());
    assert_eq!(
        std::fs::read(root.join("installation.json")).unwrap(),
        receipt
    );
    assert!(!root.join("fhs-release.json").exists());
    assert!(checked["changed_paths"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(shim.to_string_lossy())));
    assert!(!shim.exists());
    let applied = update(home.path(), &server, &expanded, false).await;
    assert_eq!(std::fs::read(&shim).unwrap(), expected_shim);
    assert_eq!(
        std::fs::metadata(&shim).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(applied["activation"], false);
    assert_eq!(applied["fhs"], checked["fhs"]);
    assert_eq!(
        applied["fhs"]["welcome_blake3"],
        blake3::hash(&welcome).to_hex().as_str()
    );
    assert_eq!(installed_host(), host_digest);
    assert!(!server.requests.lock().unwrap().contains(&host_route));
    assert!(!root.join("installed-release.json").exists());
    assert_eq!(std::fs::read(&unmanaged).unwrap(), b"local");
    assert_eq!(std::fs::read(&path).unwrap(), welcome);
    assert_eq!(std::fs::read(&auth).unwrap(), policy);

    // Recreate the interruption after journaling but before installing welcome.
    std::fs::copy(
        root.join("image-update-retained.json"),
        root.join("image-update.json"),
    )
    .unwrap();
    std::fs::write(root.join("installation.json"), receipt).unwrap();
    std::fs::remove_file(&path).unwrap();
    let requests = server.requests.lock().unwrap().len();
    let recovered = update(home.path(), &server, &legacy, false).await;
    assert_eq!(recovered["release"], expanded.root.to_string());
    assert_eq!(recovered["fhs"], applied["fhs"]);
    assert_eq!(server.requests.lock().unwrap().len(), requests);
    assert_eq!(std::fs::read(&unmanaged).unwrap(), b"local");
    assert_eq!(installed_host(), host_digest);

    // A fresh install and an image update must produce the same managed files.
    let fresh = tempfile::tempdir().unwrap();
    let installed = install(fresh.path(), &expanded).await;
    assert_eq!(installed["fhs"], applied["fhs"]);
    // An authenticated selection can bind an identical manifest-only
    // installation without replacing any software or the native locator.
    let active = fresh.path().join(".ww/fhs-release.json");
    update(fresh.path(), &server, &expanded, true).await;
    assert!(!active.exists());
    let bound = update(fresh.path(), &server, &expanded, false).await;
    assert_eq!(bound["changed_paths"], serde_json::json!([]));
    assert_eq!(
        std::fs::read(active).unwrap(),
        std::fs::read(root.join("fhs-release.json")).unwrap()
    );
    assert!(!fresh.path().join(".ww/installed-release.json").exists());
    for (name, bytes) in [
        ("boot/kernel.wasm", &kernel),
        ("boot/auth.wasm", &policy),
        ("bin/status.wasm", &status),
        ("bin/welcome.wasm", &welcome),
    ] {
        for home in [&home, &fresh] {
            assert_eq!(
                &std::fs::read(home.path().join(".ww/fhs").join(name)).unwrap(),
                bytes
            );
        }
    }
}

#[tokio::test]
async fn image_upgrade_never_silently_adds_authorization_policy_to_existing_installation() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let kernel = std::fs::read(repo.join("std/kernel/bin/main.wasm")).unwrap();
    let status = std::fs::read(repo.join("std/status/bin/status.wasm")).unwrap();
    let welcome = std::fs::read(repo.join("examples/welcome/bin/welcome.wasm")).unwrap();
    let policy = std::fs::read(repo.join("target/fhs/boot/auth.wasm")).unwrap();
    let host = file(
        platform_path(platform()).unwrap(),
        &std::fs::read(env!("CARGO_BIN_EXE_ww")).unwrap(),
    );
    let legacy = Fixture::new(&host, &kernel, &status, Some(&welcome), None);
    install(&home, &legacy).await;
    let auth = home.join(".ww/fhs/boot/auth.wasm");
    assert!(!auth.exists());
    let receipt = std::fs::read(home.join(".ww/installation.json")).unwrap();
    let expanded = Fixture::new(&host, &kernel, &status, Some(&welcome), Some(&policy));
    let server = Server::start(expanded.routes.clone()).await;
    let error = try_update(&home, &server, &expanded, false)
        .await
        .unwrap_err();
    assert!(error.contains("adds an authorization policy"), "{error}");
    assert!(!auth.exists());
    assert_eq!(
        std::fs::read(home.join(".ww/installation.json")).unwrap(),
        receipt
    );
}

#[tokio::test]
async fn signed_image_update_changes_only_baseline_and_retains_complete_recovery() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".ww");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let kernel = std::fs::read(repo.join("std/kernel/bin/main.wasm"))
        .expect("build canonical payloads with make fhs");
    let status = std::fs::read(repo.join("std/status/bin/status.wasm")).unwrap();
    let mut next_status = status.clone();
    // Valid component custom section; the resulting artifact has a distinct identity.
    next_status.extend_from_slice(&[0, 4, 3, b'7', b'4', b'0']);
    let host = file(platform_path(platform()).unwrap(), b"authenticated Host");
    let fixture = Fixture::new(&host, &kernel, &next_status, None, None);
    let server = Server::start(fixture.routes.clone()).await;
    std::fs::write(home.path().join("release-keys"), keyring(&fixture.key)).unwrap();
    let software = ["bin/ww", "fhs/boot/kernel.wasm", "fhs/bin/status.wasm"];
    for name in software {
        std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
    }
    std::fs::copy(env!("CARGO_BIN_EXE_ww"), root.join(software[0])).unwrap();
    std::fs::write(root.join(software[1]), &kernel).unwrap();
    std::fs::write(root.join(software[2]), &status).unwrap();
    let private = [
        "identity",
        "etc/ns/ww",
        "ipns-watermark",
        "installed-release.json",
        "data/private",
    ];
    for name in private {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, name.as_bytes()).unwrap();
    }
    let receipt = Receipt {
        additional: Default::default(),
        version: 2,
        complete: true,
        previous: None,
        hashes: std::array::from_fn(|i| {
            if i < 3 {
                blake3::hash(&std::fs::read(root.join(software[i])).unwrap())
                    .to_hex()
                    .to_string()
            } else {
                format!("legacy-provenance-{i}")
            }
        }),
    };
    let original_receipt = receipt.encode().unwrap();
    std::fs::write(root.join("installation.json"), &original_receipt).unwrap();
    let preflight = update(home.path(), &server, &fixture, true).await;
    assert_eq!(preflight["check"], true);
    assert_eq!(preflight["activation"], false);
    let shim = root.join("bin/glia");
    assert!(preflight["changed_paths"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(shim.to_string_lossy())));
    assert!(!shim.exists());
    assert_eq!(std::fs::read(root.join(software[2])).unwrap(), status);
    assert_eq!(
        std::fs::read(root.join("installation.json")).unwrap(),
        original_receipt
    );
    assert!(!root.join("image-update.json").exists());

    let applied = update(home.path(), &server, &fixture, false).await;
    let expected_shim = glia_shim_bytes(home.path()).unwrap();
    assert_eq!(std::fs::read(&shim).unwrap(), expected_shim);
    assert_eq!(
        std::fs::metadata(&shim).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(applied["activation"], false);
    assert_eq!(applied["release"], fixture.root.to_string());
    assert_eq!(applied["previous_fhs"]["status_blake3"], receipt.hashes[2]);
    assert_eq!(
        applied["fhs"]["status_blake3"],
        blake3::hash(&next_status).to_hex().as_str()
    );
    assert_eq!(std::fs::read(root.join(software[1])).unwrap(), kernel);
    assert_eq!(std::fs::read(root.join(software[2])).unwrap(), next_status);
    let after = Receipt::load(&root).unwrap();
    assert_eq!(after.hashes[0], receipt.hashes[0]);
    assert_eq!(after.hashes[3..], receipt.hashes[3..]);
    assert_eq!(
        blake3::hash(&std::fs::read(root.join(software[0])).unwrap())
            .to_hex()
            .as_str(),
        receipt.hashes[0]
    );
    for name in private {
        assert_eq!(std::fs::read(root.join(name)).unwrap(), name.as_bytes());
    }
    assert!(!root.join("daemon.json").exists());
    assert!(!root.join("image-update.json").exists());
    assert!(root.join("image-update-retained.json").is_file());
    assert_eq!(
        std::fs::metadata(root.join(".fhs-recovery"))
            .unwrap()
            .permissions()
            .mode()
            & 0o022,
        0
    );
    for hash in [
        &receipt.hashes[1],
        &receipt.hashes[2],
        &after.hashes[1],
        &after.hashes[2],
    ] {
        assert!(root.join(".fhs-recovery").join(hash).is_file());
    }
    assert!(!server.requests.lock().unwrap().contains(&format!(
        "cat:/ipfs/{}",
        fixture.descriptor.hosts[0].artifact.root
    )));
    assert!(root.join("fhs-release.json").is_file());
    let alias = root.join("bin/glia-alias");
    std::fs::hard_link(&shim, &alias).unwrap();
    let error = try_update(home.path(), &server, &fixture, true)
        .await
        .unwrap_err();
    assert!(error.contains("hardlinks"), "{error}");
    assert_eq!(std::fs::read(&shim).unwrap(), expected_shim);
    assert_eq!(std::fs::read(&alias).unwrap(), expected_shim);
    std::fs::remove_file(&alias).unwrap();
    let repeated = update(home.path(), &server, &fixture, false).await;
    assert_eq!(repeated["changed_paths"], serde_json::json!([]));

    // Replay a durable interrupted transaction with unavailable target bytes.
    // Both preflight and execution must identify the prior generation and must
    // recover before requesting the supplied release again.
    std::fs::copy(
        root.join("image-update-retained.json"),
        root.join("image-update.json"),
    )
    .unwrap();
    std::fs::remove_file(root.join(".fhs-recovery").join(&after.hashes[2])).unwrap();
    let requests_before = server.requests.lock().unwrap().len();
    std::fs::remove_file(&shim).unwrap();
    let recovery_check = update(home.path(), &server, &fixture, true).await;
    assert!(recovery_check["changed_paths"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(shim.to_string_lossy())));
    assert!(!shim.exists());
    assert!(recovery_check["release"].is_null());
    assert_eq!(recovery_check["fhs"]["status_blake3"], receipt.hashes[2]);
    assert_eq!(std::fs::read(root.join(software[2])).unwrap(), next_status);
    let recovered = update(home.path(), &server, &fixture, false).await;
    assert_eq!(std::fs::read(&shim).unwrap(), expected_shim);
    assert_eq!(
        std::fs::metadata(&shim).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(recovered["changed_paths"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(shim.to_string_lossy())));
    assert!(recovered["release"].is_null());
    assert_eq!(recovered["fhs"]["status_blake3"], receipt.hashes[2]);
    assert_eq!(recovered["recovery"], "restored previous FHS baseline");
    assert_eq!(std::fs::read(root.join(software[2])).unwrap(), status);
    assert!(!root.join("fhs-release.json").exists());
    assert_eq!(server.requests.lock().unwrap().len(), requests_before);
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    async fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                loop {
                    let mut buffer = [0; 4096];
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8(request).unwrap();
                let target = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                let url = reqwest::Url::parse(&format!("http://localhost{target}")).unwrap();
                let arg = url
                    .query_pairs()
                    .find(|(key, _)| key == "arg")
                    .unwrap()
                    .1
                    .into_owned();
                let key = format!("{}:{arg}", url.path().strip_prefix("/api/v0/").unwrap());
                recorded.lock().unwrap().push(key.clone());
                let (status, body) = match routes.get(&key) {
                    Some(body) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", &b"missing"[..]),
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                socket.write_all(body).await.unwrap();
            }
        });
        Self {
            endpoint,
            requests,
            task,
        }
    }
}

#[tokio::test]
async fn signed_image_update_adds_and_removes_discovery_without_replacing_the_host() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let kernel = std::fs::read(repo.join("std/kernel/bin/main.wasm")).unwrap();
    let status = std::fs::read(repo.join("std/status/bin/status.wasm")).unwrap();
    let policy = std::fs::read(repo.join("target/fhs/boot/auth.wasm")).unwrap();
    let discovery = std::fs::read(repo.join("std/discovery/bin/discovery.wasm")).unwrap();
    let host_bytes = std::fs::read(env!("CARGO_BIN_EXE_ww")).unwrap();
    let host_digest = blake3::hash(&host_bytes);
    let host = file(platform_path(platform()).unwrap(), &host_bytes);
    drop(host_bytes);
    let legacy = Fixture::new(&host, &kernel, &status, None, Some(&policy));
    let expanded =
        Fixture::new_with_discovery(&host, &kernel, &status, None, Some(&policy), &discovery);
    let server = Server::start(expanded.routes.clone()).await;

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".ww");
    install(home.path(), &legacy).await;
    let installed_host = || blake3::hash(&std::fs::read(root.join("bin/ww")).unwrap());
    let path = root.join("fhs/boot/discovery.wasm");
    assert_eq!(installed_host(), host_digest);
    assert!(!path.exists());

    let checked = update(home.path(), &server, &expanded, true).await;
    assert_eq!(checked["check"], true);
    assert!(!path.exists());
    let applied = update(home.path(), &server, &expanded, false).await;
    assert_eq!(applied["activation"], false);
    assert_eq!(
        applied["fhs"]["files_blake3"]["fhs/boot/discovery.wasm"],
        blake3::hash(&discovery).to_hex().as_str()
    );
    assert_eq!(std::fs::read(&path).unwrap(), discovery);
    assert_eq!(installed_host(), host_digest);

    let legacy_server = Server::start(legacy.routes.clone()).await;
    let removed = update(home.path(), &legacy_server, &legacy, false).await;
    assert_eq!(removed["activation"], false);
    assert!(!path.exists());
    assert_eq!(installed_host(), host_digest);
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "glia/development_package.rs"]
mod glia_development;
#[path = "glia/installation.rs"]
mod glia_installation;
mod support;
