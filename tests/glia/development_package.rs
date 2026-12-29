//! Disposable signed packages. Owner and shell tests boot an isolated Host.
use super::{isolated_kubo::Kubo, keyring, platform, run};
use anyhow::{ensure, Context, Result};
use ed25519_dalek::{Signer, SigningKey};
use release::{
    auth::TrustedKeys,
    descriptor::{platform_path, Descriptor, Provenance, SignedReleaseProof, SOURCE_REPOSITORY},
    package,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};
use ww::{installation_state::Receipt, packaging};

#[path = "personal_package.rs"]
mod personal;

#[derive(Clone, Copy, PartialEq)]
enum Image {
    Stock = 1,
    Glia = 2,
    Personal = 3,
    Shell = 4,
    Library = 5,
}

const POLICY: (&str, &str) = ("boot/auth.wasm", "target/owner-policy.wasm");
const SOURCE_POLICY: (&str, &str) = (POLICY.0, "target/glia/source-policy.wasm");
const SHELL: (&str, &str) = ("bin/glia/shell.wasm", "target/glia/shell.wasm");

// driver.wasm and tool.wasm in target/glia are probes.
const TOOLS: [(&str, &str); 4] = [
    ("bin/glia/assembler.wasm", "target/glia/assembler.wasm"),
    ("bin/glia/driver.wasm", "target/glia/command-driver.wasm"),
    ("bin/glia/frontend.wasm", "target/glia/frontend.wasm"),
    SHELL,
];

const LIBRARY: [(&str, &str); 3] = [
    ("lib/glia/stdlib/Base.glia", "glia/stdlib/Base.glia"),
    ("lib/glia/stdlib/Left.glia", "glia/stdlib/Left.glia"),
    ("lib/glia/stdlib/Right.glia", "glia/stdlib/Right.glia"),
];

fn glia_path(path: &str) -> bool {
    path.starts_with("bin/glia/") || path.starts_with("lib/glia/stdlib/")
}

fn extra_paths() -> Vec<&'static str> {
    let mut paths: Vec<_> = TOOLS
        .iter()
        .map(|&(path, _)| path)
        .chain(LIBRARY.iter().map(|&(path, _)| path))
        .collect();
    paths.sort_unstable();
    paths
}

pub(super) fn production_file_count() -> usize {
    5 + TOOLS.len() + LIBRARY.len()
}

struct Generation {
    root: cid::Cid,
    descriptor: Descriptor,
}

fn build(
    output: &Path,
    host: &Path,
    signer: &SigningKey,
    channel: &str,
    source: Provenance,
    image: Image,
    kubo: &Kubo,
) -> Result<Generation> {
    fs::create_dir(output)?;
    let temp = tempfile::tempdir()?;
    let tree = temp.path().join("tree");
    let spool = temp.path().join("spool");
    let native = tree.join(platform_path(platform())?);
    fs::create_dir_all(native.parent().unwrap())?;
    fs::copy(host, native)?;
    fs::write(tree.join("REVISION"), format!("{}\n", source.revision))?;
    fs::write(tree.join("VERSION"), format!("{}\n", ww::VERSION))?;

    let mut manifest: Value = serde_json::from_slice(&fs::read("fhs-sources.json")?)?;
    let files = manifest["files"]
        .as_array_mut()
        .context("missing stock FHS")?;
    if image == Image::Stock {
        // The legacy baseline preceded the stock production Glia inventory.
        files.retain(|entry| !entry["path"].as_str().is_some_and(glia_path));
    } else if image == Image::Shell {
        // The opt-in shell profile pairs the stock inventory with the signed
        // source policy at boot/auth.wasm.
        files.retain(|entry| entry["path"].as_str() != Some(POLICY.0));
        files.push(json!({"path": SOURCE_POLICY.0, "source": SOURCE_POLICY.1}));
        files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    } else if image == Image::Library {
        // A source-only generation change keeps every tool artifact bytes-equal.
        let library = output.join("library/Right.glia");
        fs::create_dir_all(library.parent().unwrap())?;
        fs::write(&library, "pub let step x = Base::add (Base::add x)\n")?;
        let source = library.to_str().context("library source path")?;
        for entry in files.iter_mut() {
            if entry["path"] == "lib/glia/stdlib/Right.glia" {
                entry["source"] = json!(source);
            }
        }
        files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    }
    let sources = output.join("fhs-sources.json");
    fs::write(&sources, serde_json::to_vec_pretty(&manifest)?)?;
    let inventory = tree.join("fhs-inventory.json");
    packaging::stage_fhs(&sources, &inventory, &tree.join("fhs"))?;
    let descriptor = package::prepare(
        &tree,
        &spool,
        package::Metadata {
            channel: channel.into(),
            sequence: image as u64,
            version: ww::VERSION.into(),
            hosts: BTreeMap::from([(platform().into(), source.clone())]),
            source,
        },
    )?;
    let signature = signer.sign(&fs::read(tree.join("CHECKSUMS.txt"))?);
    fs::write(tree.join("CHECKSUMS.txt.sig"), signature.to_bytes())?;
    let keys = TrustedKeys::from_bytes(&keyring(signer))?;
    let signed = package::finalize(&tree, &spool, &keys)?;
    let car = output.join("release.car");
    package::write_car(&signed, &car)?;
    let imported = package::read_car(&car, &temp.path().join("import"))?;
    let root = imported.root();
    assert_eq!(root, signed.root());
    let release = imported.authenticate(&keys)?;
    assert_eq!(release.descriptor(), &descriptor);
    assert_eq!(descriptor.deployment.schema, 2);
    let proof = SignedReleaseProof::capture(root, &imported.read_block(&root)?, &release)?;
    let evidence = output.join("proof.json");
    fs::write(&evidence, proof.encode()?)?;
    let retained = SignedReleaseProof::decode(&fs::read(evidence)?)?;
    assert_eq!(retained.transport_root(), root);
    assert_eq!(retained.authenticate(&keys)?.descriptor(), &descriptor);
    fs::copy(inventory, output.join("fhs-inventory.json"))?;
    kubo.bytes(&["dag", "import", car.to_str().context("CAR path")?]);
    println!(
        "{} revision={} package={root} descriptor={} baseline={} Host={} bytes sha256={}",
        output.file_name().unwrap().to_string_lossy(),
        descriptor.source.revision,
        descriptor.cid()?,
        descriptor.deployment.root,
        descriptor.hosts[0].artifact.size,
        hex::encode(descriptor.hosts[0].artifact.sha256)
    );
    Ok(Generation { root, descriptor })
}

impl Generation {
    fn installed(&self, home: &Path, host: &Path) -> Result<()> {
        let root = home.join(".ww");
        let receipt = Receipt::load(&root)?;
        let native = fs::read(root.join("bin/ww"))?;
        self.descriptor.hosts[0].artifact.verify(&native)?;
        ensure!(native == fs::read(host)?, "native Host changed");
        assert_eq!(receipt.hashes[0], blake3::hash(&native).to_hex().as_str());
        let deployment = &self.descriptor.deployment;
        assert_eq!(receipt.fhs_hashes().count(), deployment.files.len());
        for artifact in deployment.artifacts() {
            let bytes = fs::read(root.join(&artifact.path))?;
            artifact.verify(&bytes)?;
            assert!(receipt
                .fhs_hashes()
                .any(|(path, hash)| path == artifact.path
                    && *hash == blake3::hash(&bytes).to_hex().as_str()));
        }
        assert!(!root.join("image-update.json").exists());
        assert!(!root.join("daemon.json").exists());
        Ok(())
    }

    async fn command(
        &self,
        home: &Path,
        binary: &Path,
        endpoint: &str,
        args: &[&str],
    ) -> Result<Value> {
        let mut command = tokio::process::Command::new(binary);
        command
            .env_clear()
            .current_dir(home)
            .args(args)
            .arg("--release")
            .arg(self.root.to_string())
            .arg("--ipfs-url")
            .arg(endpoint);
        let report = run(home, command).await.map_err(anyhow::Error::msg)?;
        assert_eq!(report["activation"], false);
        Ok(report)
    }
}

fn measure(stock: &Descriptor, dev: &Descriptor) -> Result<()> {
    assert_eq!(stock.hosts, dev.hosts);
    assert_eq!(
        stock
            .deployment
            .artifacts()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        [
            "fhs/bin/status.wasm",
            "fhs/bin/welcome.wasm",
            "fhs/boot/auth.wasm",
            "fhs/boot/discovery.wasm",
            "fhs/boot/kernel.wasm"
        ]
    );
    assert_eq!(dev.deployment.files.len(), production_file_count());
    for file in stock.deployment.artifacts() {
        assert!(dev.deployment.files.contains(file));
    }
    measure_tools(dev)?;
    measure_library(dev)
}

pub(super) fn measure_library(dev: &Descriptor) -> Result<()> {
    for (path, source) in LIBRARY {
        let file = dev
            .deployment
            .artifacts()
            .find(|f| f.path.strip_prefix("fhs/") == Some(path))
            .context("missing signed library module")?;
        let bytes = fs::read(source)?;
        ensure!(!bytes.is_empty(), "empty library module {path}");
        file.verify(&bytes)?;
        println!(
            "/{path} {} bytes sha256={}",
            file.size,
            hex::encode(file.sha256)
        );
    }
    Ok(())
}

fn measure_tools(dev: &Descriptor) -> Result<()> {
    let mut total = 0;
    for (path, source) in TOOLS {
        let file = dev
            .deployment
            .artifacts()
            .find(|f| f.path.strip_prefix("fhs/") == Some(path))
            .context("missing signed tool")?;
        ensure!(
            file.size <= cell::sched::MAX_COMPONENT_BYTES as u64,
            "oversize {path}"
        );
        let bytes = fs::read(source)?;
        file.verify(&bytes)?;
        total += file.size;
        println!(
            "/{path} {} bytes sha256={} bytecode={} storage={}",
            file.size,
            hex::encode(file.sha256),
            cell::routing_key::derive(&bytes),
            file.root
        );
    }
    ensure!(
        total <= 16 * 1024 * 1024,
        "tool set exceeds one acquisition budget"
    );
    println!("combined tool bytes={total}");
    Ok(())
}

fn build_pair(
    out: &Path,
    host: &Path,
    kubo: &Kubo,
    before: Image,
    after: Image,
) -> Result<(Generation, Generation, Vec<u8>)> {
    let channel = ww::ipns::canonical_name(
        libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id(),
    );
    let signer = SigningKey::from_bytes(&rand::random());
    let trust = keyring(&signer);
    fs::write(out.join("release-keys"), &trust)?;
    let source = Provenance {
        repository: SOURCE_REPOSITORY.into(),
        revision: env!("WW_BUILD_GIT_SHA").into(),
        builder: match after {
            Image::Personal => "glia-personal-package",
            Image::Shell => "glia-shell-package",
            _ => "glia-dev-package",
        }
        .into(),
    };
    let package = |image| {
        let name = match image {
            Image::Stock => "stock",
            Image::Glia => "glia",
            Image::Personal => "personal",
            Image::Shell => "shell",
            Image::Library => "library",
        };
        build(
            &out.join(name),
            host,
            &signer,
            &channel,
            source.clone(),
            image,
            kubo,
        )
    };
    Ok((package(before)?, package(after)?, trust))
}

#[tokio::test]
#[ignore = "make glia-dev-package builds the release Host and real Cells"]
async fn disposable_package() -> Result<()> {
    let host = std::env::var_os("WW_GLIA_DEV_HOST").context("run make glia-dev-package")?;
    let host = Path::new(&host);
    let output = tempfile::Builder::new()
        .prefix("development-")
        .tempdir_in("target/glia")?;
    let out = output.path().canonicalize()?;
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let (stock, dev, trust) = build_pair(&out, host, &kubo, Image::Stock, Image::Glia)?;
    measure(&stock.descriptor, &dev.descriptor)?;

    // Verify a fresh tool-bearing install independently of the update path.
    let clean = tempfile::tempdir()?;
    let keys = clean.path().join("release-keys");
    fs::write(&keys, keyring(&SigningKey::from_bytes(&rand::random())))?;
    let denied = dev
        .command(clean.path(), host, &kubo.url, &["install"])
        .await
        .unwrap_err();
    ensure!(
        denied.to_string().contains("signature"),
        "unexpected refusal: {denied}"
    );
    assert!(!clean.path().join(".ww/installation.json").exists());
    fs::write(keys, &trust)?;
    let installed = dev
        .command(clean.path(), host, &kubo.url, &["install"])
        .await?;
    assert_eq!(installed["release"], dev.root.to_string());
    dev.installed(clean.path(), host)?;
    let installed_driver = clean.path().join(".ww/fhs/bin/glia/driver.wasm");
    let mut changed = fs::read(&installed_driver)?;
    changed[0] ^= 1;
    fs::write(&installed_driver, &changed)?;
    let refused = dev
        .command(
            clean.path(),
            &clean.path().join(".ww/bin/ww"),
            &kubo.url,
            &["image", "upgrade"],
        )
        .await
        .unwrap_err();
    ensure!(
        refused
            .to_string()
            .contains("unrecognized or altered installation file"),
        "unexpected refusal: {refused}"
    );
    ensure!(
        fs::read(installed_driver)? == changed,
        "altered driver overwritten"
    );
    println!("untrusted signer rejected, fresh install verified, altered driver preserved");

    let home = tempfile::tempdir()?;
    let home = home.path();
    fs::write(home.join("release-keys"), &trust)?;
    stock.command(home, host, &kubo.url, &["install"]).await?;
    stock.installed(home, host)?;
    let root = home.join(".ww");
    let binary = root.join("bin/ww");
    let identity = fs::read(root.join("identity"))?;
    let locator = fs::read(root.join("installed-release.json"))?;
    let receipt = root.join("installation.json");
    let before = fs::read(&receipt)?;
    let upgrade = ["image", "upgrade"];
    let driver = root.join("fhs/bin/glia/driver.wasm");
    fs::create_dir(driver.parent().unwrap())?;
    fs::write(&driver, b"unmanaged")?;
    let denied = dev
        .command(home, &binary, &kubo.url, &upgrade)
        .await
        .unwrap_err();
    ensure!(
        denied
            .to_string()
            .contains("unrecognized or altered installation file"),
        "unexpected refusal: {denied}"
    );
    assert_eq!(fs::read(&driver)?, b"unmanaged");
    assert_eq!(fs::read(&receipt)?, before);
    fs::remove_file(&driver)?;
    let applied = dev.command(home, &binary, &kubo.url, &upgrade).await?;
    assert_eq!(applied["release"], dev.root.to_string());
    dev.installed(home, host)?;
    assert_eq!(fs::read(root.join("installed-release.json"))?, locator);
    println!("unmanaged tool preserved, stock upgraded to verified tool set");

    // Recreate a durable interruption after only the first added path was written.
    // Ask for stock while offline. Recovery must finish the recorded Glia update.
    let offline = kubo.url.clone();
    drop(kubo);
    let journal = root.join("image-update.json");
    let retained = root.join("image-update-retained.json");
    fs::copy(&retained, &journal)?;
    fs::write(&receipt, &before)?;
    let extras = extra_paths();
    for path in &extras[1..] {
        fs::remove_file(root.join("fhs").join(path))?;
    }
    let check = stock
        .command(home, &binary, &offline, &["image", "upgrade", "--check"])
        .await?;
    assert_eq!(check["release"], dev.root.to_string());
    assert!(journal.exists() && !driver.exists());
    assert_eq!(fs::read(&receipt)?, before);
    let recovered = stock.command(home, &binary, &offline, &upgrade).await?;
    assert_eq!(recovered["recovery"], "completed recorded FHS update");
    assert_eq!(recovered["release"], dev.root.to_string());
    dev.installed(home, host)?;

    // An unavailable target artifact must restore the previous complete set,
    // including removal of newly owned paths. The old native locator survives.
    fs::copy(&retained, &journal)?;
    let digest = blake3::hash(&fs::read(&driver)?).to_hex();
    fs::remove_file(root.join(".fhs-recovery").join(digest.as_str()))?;
    let rollback = dev.command(home, &binary, &offline, &upgrade).await?;
    assert_eq!(rollback["recovery"], "restored previous FHS baseline");
    assert!(rollback["release"].is_null());
    stock.installed(home, host)?;
    for path in extra_paths() {
        assert!(!root.join("fhs").join(path).exists());
    }
    assert_eq!(fs::read(receipt)?, before);
    ensure!(
        fs::read(root.join("identity"))? == identity,
        "installation identity changed"
    );
    assert_eq!(fs::read(root.join("installed-release.json"))?, locator);
    println!("offline completion and rollback verified, native locator and identity preserved");
    println!("disposable packages: {}", output.keep().display());
    Ok(())
}

#[tokio::test]
#[ignore = "make glia-production-package builds the release Host and real Cells"]
async fn source_only_update() -> Result<()> {
    let host = std::env::var_os("WW_GLIA_DEV_HOST").context("run make glia-production-package")?;
    let host = Path::new(&host);
    let output = tempfile::Builder::new()
        .prefix("source-update-")
        .tempdir_in("target/glia")?;
    let out = output.path().canonicalize()?;
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let (first, next, trust) = build_pair(&out, host, &kubo, Image::Glia, Image::Library)?;
    for (path, _) in TOOLS {
        let before = first
            .descriptor
            .deployment
            .artifacts()
            .find(|f| f.path.strip_prefix("fhs/") == Some(path))
            .context("missing baseline tool")?;
        let after = next
            .descriptor
            .deployment
            .artifacts()
            .find(|f| f.path.strip_prefix("fhs/") == Some(path))
            .context("missing updated tool")?;
        ensure!(before == after, "source-only update changed {path}");
    }
    let changed: Vec<_> = first
        .descriptor
        .deployment
        .artifacts()
        .filter(|artifact| !next.descriptor.deployment.files.contains(artifact))
        .map(|artifact| artifact.path.strip_prefix("fhs/").unwrap())
        .collect();
    ensure!(
        changed == ["lib/glia/stdlib/Right.glia"],
        "unexpected source-only difference: {changed:?}"
    );

    let home = tempfile::tempdir()?;
    let home = home.path().canonicalize()?;
    fs::write(home.join("release-keys"), &trust)?;
    first.command(&home, host, &kubo.url, &["install"]).await?;
    first.installed(&home, host)?;
    let root = home.join(".ww");
    let binary = root.join("bin/ww");
    let library = root.join("fhs/lib/glia/stdlib/Right.glia");
    let original = fs::read(&library)?;
    let tools: Vec<_> = TOOLS
        .iter()
        .map(|(path, _)| Ok((*path, fs::read(root.join("fhs").join(path))?)))
        .collect::<Result<_>>()?;
    let upgrade = next
        .command(&home, &binary, &kubo.url, &["image", "upgrade"])
        .await?;
    ensure!(upgrade["release"] == next.root.to_string());
    next.installed(&home, host)?;
    ensure!(fs::read(&library)? != original);
    for (path, bytes) in &tools {
        ensure!(
            fs::read(root.join("fhs").join(path))? == *bytes,
            "source-only update changed {path}"
        );
    }

    let offline = kubo.url.clone();
    drop(kubo);
    let journal = root.join("image-update.json");
    let retained = root.join("image-update-retained.json");
    fs::copy(&retained, &journal)?;
    let digest = blake3::hash(&fs::read(&library)?).to_hex();
    fs::remove_file(root.join(".fhs-recovery").join(digest.as_str()))?;
    let rollback = next
        .command(&home, &binary, &offline, &["image", "upgrade"])
        .await?;
    ensure!(
        rollback["release"].is_null() && rollback["recovery"] == "restored previous FHS baseline"
    );
    first.installed(&home, host)?;
    ensure!(fs::read(&library)? == original);
    for (path, bytes) in &tools {
        ensure!(fs::read(root.join("fhs").join(path))? == *bytes);
    }
    println!("source-only update preserved tools, rollback restored the previous library");
    Ok(())
}
