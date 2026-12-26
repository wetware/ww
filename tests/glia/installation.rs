//! Synthetic installation and scoped compiler delegation. No generated program execution.
use super::isolated_kubo::Kubo;
use super::*;
use anyhow::{Context, Result};
use release::{auth::TrustedKeys, package};
use std::fs;
use std::time::Duration;

#[path = "admission.rs"]
mod admission;
#[path = "admission_tests.rs"]
mod admission_tests;
#[path = "fhs_proof.rs"]
mod fhs_proof;
#[path = "pipes.rs"]
mod pipes;
#[path = "stdlib_installation.rs"]
mod stdlib_installation;

use admission::{Pool, Role};
const TOOLS: [(Role, &str); 3] = [
    (Role::Driver, "driver"),
    (Role::Frontend, "tool"),
    (Role::Assembler, "assembler"),
];

// Extend a disposable copy of the producer manifest. The existing transport
// fixture stands in for the frontend. A custom section distinguishes builds
// without changing behavior or length, including for the real assembler.
fn package(legacy: &Fixture, generation: u8) -> Result<Fixture> {
    package_with_files(
        legacy,
        generation,
        generation,
        (generation == 1).then(|| Path::new(env!("CARGO_BIN_EXE_ww"))),
        &[],
    )
}

fn package_with_files(
    legacy: &Fixture,
    generation: u8,
    tool_marker: u8,
    host_source: Option<&Path>,
    extra_files: &[(&str, &[u8])],
) -> Result<Fixture> {
    let dir = tempfile::tempdir()?;
    let tree = dir.path().join("tree");
    let spool = dir.path().join("spool");
    let sources = dir.path().join("sources.json");
    let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read("fhs-sources.json")?)?;
    let files = manifest["files"].as_array_mut().unwrap();
    for (role, name) in TOOLS {
        let path = role.path();
        let source = dir.path().join(name);
        let mut bytes = fs::read(format!("target/glia/{name}.wasm"))?;
        bytes.extend([0, 3, 1, b'g', tool_marker]);
        fs::write(&source, bytes)?;
        files.push(serde_json::json!({"path":path, "source":source}));
    }
    for (index, (path, bytes)) in extra_files.iter().enumerate() {
        let source = dir.path().join(format!("extra-{index}"));
        fs::write(&source, bytes)?;
        files.push(serde_json::json!({"path":path, "source":source}));
    }
    files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    fs::write(&sources, serde_json::to_vec(&manifest)?)?;
    let host = tree.join(platform_path(platform())?);
    fs::create_dir_all(host.parent().unwrap())?;
    if let Some(source) = host_source {
        fs::copy(source, host)?;
    } else {
        // The FHS-only update must not request the new native artifact.
        fs::write(host, b"unused replacement Host")?;
    }
    let source = legacy.descriptor.source.clone();
    fs::write(tree.join("REVISION"), format!("{}\n", source.revision))?;
    fs::write(tree.join("VERSION"), "0.1.1\n")?;
    ww::packaging::stage_fhs(
        &sources,
        &tree.join("fhs-inventory.json"),
        &tree.join("fhs"),
    )?;
    let descriptor = package::prepare(
        &tree,
        &spool,
        package::Metadata {
            channel: legacy.descriptor.channel.clone(),
            sequence: legacy.descriptor.sequence + u64::from(generation),
            version: "0.1.1".into(),
            hosts: BTreeMap::from([(platform().into(), source.clone())]),
            source,
        },
    )?;
    let key = legacy.key.clone();
    let signature = key.sign(&fs::read(tree.join("CHECKSUMS.txt"))?);
    fs::write(tree.join("CHECKSUMS.txt.sig"), signature.to_bytes())?;
    let keys = TrustedKeys::from_bytes(&keyring(&key))?;
    let package = package::finalize(&tree, &spool, &keys)?;
    let root = package.root();

    // Serve only the image-upgrade requests. Never serve a replacement Host.
    let mut routes = BTreeMap::new();
    for name in ["CHECKSUMS.txt", "CHECKSUMS.txt.sig", "RELEASE-DESCRIPTOR"] {
        routes.insert(
            format!("cat:/ipfs/{root}/{name}"),
            fs::read(tree.join(name))?,
        );
    }
    for cid in [root, descriptor.cid()?] {
        routes.insert(format!("block/get:{cid}"), package.read_block(&cid)?);
    }
    let deployment = &descriptor.deployment;
    let mut pending = vec![("fhs/".to_owned(), deployment.root)];
    while let Some((prefix, cid)) = pending.pop() {
        let block = package.read_block(&cid)?;
        pending.extend(deployment.verify_directory(&prefix, cid, &block)?);
        routes.insert(format!("block/get:{cid}"), block);
    }
    for artifact in deployment.artifacts() {
        routes.insert(
            format!("cat:/ipfs/{}", artifact.root),
            fs::read(tree.join(&artifact.path))?,
        );
    }
    Ok(Fixture {
        key,
        root,
        routes,
        descriptor,
    })
}

struct Host {
    child: tokio::process::Child,
    admin: String,
}

impl Host {
    async fn boot(home: &Path, kubo: &Kubo, overlay: Option<&str>) -> Result<Self> {
        let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let child = tokio::process::Command::new(home.join(".ww/bin/ww"))
            .env_clear()
            .env("HOME", home)
            .env("IPFS_API", &kubo.url)
            .current_dir(home)
            .args([
                "boot",
                "--listen",
                "/ip4/127.0.0.1/tcp/0",
                "--with-http-admin",
            ])
            .arg(addr.to_string())
            .args(overlay)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut host = Self {
            child,
            admin: format!("http://{addr}"),
        };
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                assert!(
                    host.child.try_wait().unwrap().is_none(),
                    "Host exited before readiness"
                );
                if reqwest::get(format!("{}/readyz", host.admin))
                    .await
                    .is_ok_and(|r| r.status().is_success())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await?;
        Ok(host)
    }

    async fn root(&self) -> Result<cid::Cid> {
        let version: serde_json::Value = reqwest::get(format!("{}/version", self.admin))
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(version["kernel_effective_root"]
            .as_str()
            .context("missing active root")?
            .parse()?)
    }
}

// Fixture oracle only. Pin one effective root and check every role against
// the same signed release. A path or local ownership receipt cannot authorize it.
async fn select(client: &ipfs::HttpClient, root: cid::Cid, release: &Fixture) -> Result<()> {
    for (role, _) in TOOLS {
        let path = role.path();
        let image = release
            .descriptor
            .deployment
            .artifacts()
            .find(|a| a.path.strip_prefix("fhs/") == Some(path))
            .with_context(|| format!("no signed tool {path}"))?;
        let bytes = cell::image::read_verified_path(client, root, path).await?;
        image.verify(&bytes)?;
    }
    Ok(())
}

fn installed(root: &Path, release: &Fixture) -> Result<()> {
    let receipt = Receipt::load(root)?;
    for image in release.descriptor.deployment.artifacts() {
        let bytes = fs::read(root.join(&image.path))?;
        image.verify(&bytes)?;
        assert!(receipt
            .fhs_hashes()
            .any(|(path, hash)| path == image.path
                && *hash == blake3::hash(&bytes).to_hex().as_str()));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires make test-glia-installation"]
async fn signed_tools_follow_the_running_host_root() -> Result<()> {
    let pool = Pool::new(5);
    admission_tests::controls(&pool).await?;
    admission_tests::controlled_launches(&pool).await?;
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let client = ipfs::HttpClient::new(kubo.url.clone());
    // Managed boot rejects symlink traversal, including macOS /var.
    let temp = tempfile::tempdir()?;
    let home = &temp.path().canonicalize()?;
    let root = home.join(".ww");
    let host = file(
        platform_path(platform())?,
        &fs::read(env!("CARGO_BIN_EXE_ww"))?,
    );
    let policy = fs::read("target/owner-policy.wasm")?;
    let legacy = Fixture::new(
        &host,
        &fs::read("std/kernel/bin/main.wasm")?,
        &fs::read("std/status/bin/status.wasm")?,
        None,
        Some(&policy),
    );
    let first = package(&legacy, 1)?;
    let next = package(&legacy, 2)?;
    let fresh = tempfile::tempdir()?;
    let server = Server::start(first.routes.clone()).await;
    let fresh_home = fresh.path().canonicalize()?;
    install_payload(&fresh_home, &first, Some(&server)).await;
    let prior = fhs_proof::retained(&fresh_home, &first)?;
    install(home, &legacy).await;
    let mut running = Host::boot(home, &kubo, None).await?;
    let old = running.root().await?;
    assert!(select(&client, old, &legacy)
        .await
        .unwrap_err()
        .to_string()
        .contains("no signed tool bin/glia/driver.wasm"));
    assert_eq!(
        update(home, &server, &first, false).await["activation"],
        false
    );
    assert_eq!(fhs_proof::retained(home, &first)?, prior);
    assert_eq!(running.root().await?, old);
    assert!(select(&client, old, &first).await.is_err());
    running.child.kill().await?;

    let mut running = Host::boot(home, &kubo, None).await?;
    let active = running.root().await?;
    assert_ne!(old, active);
    select(&client, active, &first).await?;
    let before = fs::read(root.join("installation.json"))?;
    let driver = "fhs/bin/glia/driver.wasm";
    let previous = fs::read(root.join(driver))?;
    let old_assembler = String::from_utf8(kubo.bytes(&[
        "add",
        "-Q",
        root.join("fhs/bin/glia/assembler.wasm").to_str().unwrap(),
    ]))?;
    let target = next
        .descriptor
        .deployment
        .artifacts()
        .find(|a| a.path == driver)
        .unwrap();
    let route = format!("cat:/ipfs/{}", target.root);
    let mut damaged = next.routes[&route].clone();
    damaged[0] ^= 1;
    assert_eq!(previous.len(), damaged.len());
    for bytes in [None, Some(damaged), Some(previous.clone())] {
        let mut routes = next.routes.clone();
        let present = bytes.is_some();
        if let Some(bytes) = bytes {
            routes.insert(route.clone(), bytes);
        } else {
            routes.remove(&route);
        }
        let bad = Server::start(routes).await;
        let error = try_update(home, &bad, &next, false).await.unwrap_err();
        if present {
            assert!(
                error.contains("SHA-256 mismatch: fhs/bin/glia/driver.wasm"),
                "{error}"
            );
        }
        assert!(bad.requests.lock().unwrap().contains(&route), "{error}");
        assert_eq!(fs::read(root.join("installation.json"))?, before);
        assert!(!root.join("image-update.json").exists());
        installed(&root, &first)?;
    }
    let install_next = async {
        let server = Server::start(next.routes.clone()).await;
        assert_eq!(
            update(home, &server, &next, false).await["activation"],
            false
        );
        installed(&root, &next)?;

        // Reconstruct a crash with a pending journal and mixed files, then
        // require local recovery without consulting the requested older release.
        fs::copy(
            root.join("image-update-retained.json"),
            root.join("image-update.json"),
        )?;
        fs::write(root.join("installation.json"), before)?;
        fs::write(root.join("fhs-release.json"), &prior)?;
        fs::write(root.join(driver), previous)?;
        let count = server.requests.lock().unwrap().len();
        let recovery = update(home, &server, &first, false).await;
        assert_eq!(recovery["release"], next.root.to_string());
        assert_eq!(server.requests.lock().unwrap().len(), count);
        assert!(!root.join("image-update.json").exists());
        fhs_proof::retained(home, &next)?;
        host.verify(&fs::read(root.join("bin/ww"))?)?;
        assert_eq!(running.root().await?, active);
        select(&client, active, &first).await?;
        assert!(select(&client, active, &next).await.is_err());
        Ok(())
    };
    let keys = TrustedKeys::from_bytes(&keyring(&legacy.key))?;
    tokio::task::LocalSet::new()
        .run_until(admission_tests::running_generation(
            &pool,
            &client,
            active,
            &keys,
            &first,
            &next,
            install_next,
        ))
        .await?;
    running.child.kill().await?;

    let mut running = Host::boot(home, &kubo, None).await?;
    let activated = running.root().await?;
    assert_ne!(active, activated);
    select(&client, activated, &next).await?;
    assert!(select(&client, activated, &first).await.is_err());
    running.child.kill().await?;

    // A valid older assembler overlaid onto the new driver and frontend
    // must not pass as either signed toolchain.
    let overlay = format!("/ipfs/{}:/bin/glia/assembler.wasm", old_assembler.trim());
    let mut running = Host::boot(home, &kubo, Some(&overlay)).await?;
    let mixed = running.root().await?;
    for (release, path) in [(&first, driver), (&next, "fhs/bin/glia/assembler.wasm")] {
        let error = select(&client, mixed, release).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("release artifact SHA-256 mismatch: {path}")
        );
    }
    tokio::task::LocalSet::new()
        .run_until(admission_tests::mixed_overlay(
            &pool, &client, mixed, &keys, &first, &next,
        ))
        .await?;
    running.child.kill().await?;
    fhs_proof::recovery(home, &first, &prior, &next).await
}
