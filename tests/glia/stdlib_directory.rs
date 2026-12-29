//! Installed qualification for ordinary Cell directory enumeration through the
//! Host-supplied effective FHS standard-library directory. The signed frontend
//! probe receives `WW_GLIA_STDLIB=/ipfs/<effective-dir-cid>` and enumerates it
//! with `std::fs::read_dir`; overlay replacement and whiteout behavior are
//! observed through the same Host generation path.
use super::{isolated_kubo::Kubo, keyring, platform, run};
use anyhow::{ensure, Context, Result};
use ed25519_dalek::{Signer, SigningKey};
use release::{
    auth::TrustedKeys,
    descriptor::{platform_path, Provenance, SOURCE_REPOSITORY},
    package,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::process::Command as TokioCommand;
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(90);
const SOURCE_POLICY: &str = "target/glia/source-policy.wasm";
const PROBE: &str = "target/glia/stdlib-probe.wasm";
const DRIVER: &str = "target/glia/command-driver.wasm";
const ASSEMBLER: &str = "target/glia/assembler.wasm";

impl Kubo {
    fn put_whiteout(&self, paths: &[&str]) -> Result<String> {
        let (cid, bytes) = cell::image::encode_whiteout_layer(None, paths)?;
        let file = tempfile::NamedTempFile::new()?;
        fs::write(file.path(), bytes)?;
        let stored = self.bytes(&[
            "block",
            "put",
            "--cid-codec=dag-cbor",
            file.path().to_str().context("whiteout path")?,
        ]);
        ensure!(
            String::from_utf8(stored)?.trim() == cid.to_string(),
            "whiteout CID mismatch"
        );
        let cid_text = cid.to_string();
        self.bytes(&["pin", "add", &cid_text]);
        Ok(cid_text)
    }

    async fn resolve_stdlib(&self, root: &str) -> Result<String> {
        let root: cid::Cid = root.parse()?;
        let client = ipfs::HttpClient::new(self.url.clone());
        let components = ["lib".to_owned(), "glia".to_owned(), "stdlib".to_owned()];
        match cell::image::select_executable(&client, root, &components).await? {
            cell::image::ExecutableSelection::Directory(cid) => Ok(cid.to_string()),
            _ => anyhow::bail!("effective stdlib path is not a directory"),
        }
    }
}

async fn install(home: &Path, kubo: &Kubo) -> Result<()> {
    let policy_hash = hex::encode(Sha256::digest(fs::read(SOURCE_POLICY)?));
    ensure!(
        option_env!("WW_GLIA_SOURCE_POLICY_SHA256") == Some(policy_hash.as_str()),
        "rebuild the Host with WW_GLIA_SOURCE_POLICY_SHA256={policy_hash}"
    );
    let dir = tempfile::tempdir()?;
    let tree = dir.path().join("tree");
    let spool = dir.path().join("spool");
    let host = Path::new(env!("CARGO_BIN_EXE_ww"));
    let native = tree.join(platform_path(platform())?);
    fs::create_dir_all(native.parent().unwrap())?;
    fs::copy(host, &native)?;
    let source = Provenance {
        repository: SOURCE_REPOSITORY.into(),
        revision: env!("WW_BUILD_GIT_SHA").into(),
        builder: "stdlib-directory-qualification".into(),
    };
    fs::write(tree.join("REVISION"), format!("{}\n", source.revision))?;
    fs::write(tree.join("VERSION"), format!("{}\n", ww::VERSION))?;

    let baseline = dir.path().join("stdlib");
    fs::create_dir_all(&baseline)?;
    fs::write(baseline.join("alpha.glia"), "let baseline = 1\n")?;
    fs::write(baseline.join("removed.glia"), "let removed = 1\n")?;
    let files = [
        ("bin/status.wasm", "std/status/bin/status.wasm"),
        ("bin/welcome.wasm", "examples/welcome/bin/welcome.wasm"),
        ("boot/auth.wasm", SOURCE_POLICY),
        ("boot/kernel.wasm", "std/kernel/bin/main.wasm"),
        ("bin/glia/driver.wasm", DRIVER),
        ("bin/glia/frontend.wasm", PROBE),
        ("bin/glia/assembler.wasm", ASSEMBLER),
    ];
    let mut manifest_files = Vec::new();
    for (path, source) in files {
        let absolute = fs::canonicalize(source)?;
        manifest_files.push(json!({
            "path": path,
            "source": absolute.to_str().context("source path")?,
        }));
    }
    for (name, path) in [
        ("alpha.glia", baseline.join("alpha.glia")),
        ("removed.glia", baseline.join("removed.glia")),
    ] {
        manifest_files.push(json!({
            "path": format!("lib/glia/stdlib/{name}"),
            "source": path.to_str().context("stdlib source path")?,
        }));
    }
    manifest_files.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));
    let sources = dir.path().join("sources.json");
    fs::write(
        &sources,
        serde_json::to_vec(&json!({"version": 1, "files": manifest_files}))?,
    )?;
    ww::packaging::stage_fhs(
        &sources,
        &tree.join("fhs-inventory.json"),
        &tree.join("fhs"),
    )?;
    let descriptor = package::prepare(
        &tree,
        &spool,
        package::Metadata {
            channel: ww::ipns::canonical_name(
                libp2p::identity::Keypair::generate_ed25519()
                    .public()
                    .to_peer_id(),
            ),
            sequence: 1,
            version: ww::VERSION.into(),
            hosts: BTreeMap::from([(platform().into(), source.clone())]),
            source,
        },
    )?;
    let key = SigningKey::from_bytes(&rand::random());
    let trust = keyring(&key);
    let signature = key.sign(&fs::read(tree.join("CHECKSUMS.txt"))?);
    fs::write(tree.join("CHECKSUMS.txt.sig"), signature.to_bytes())?;
    let signed = package::finalize(&tree, &spool, &TrustedKeys::from_bytes(&trust)?)?;
    let car = dir.path().join("release.car");
    package::write_car(&signed, &car)?;
    kubo.bytes(&["dag", "import", car.to_str().context("CAR path")?]);
    fs::write(home.join("release-keys"), &trust)?;
    let mut command = TokioCommand::new(native);
    command
        .env_clear()
        .current_dir(home)
        .args(["install", "--payload"])
        .arg(tree.join("fhs"))
        .arg("--manifest")
        .arg(tree.join("CHECKSUMS.txt"))
        .arg("--signature")
        .arg(tree.join("CHECKSUMS.txt.sig"))
        .arg("--bootstrap-release")
        .arg(signed.root().to_string())
        .arg("--ipfs-url")
        .arg(&kubo.url);
    let installed = run(home, command).await.map_err(anyhow::Error::msg)?;
    ensure!(installed["activation"] == false && installed["release"] == signed.root().to_string());
    let root = home.join(".ww");
    fs::File::create_new(root.join("release-keys"))?.write_all(&trust)?;
    descriptor.hosts[0]
        .artifact
        .verify(&fs::read(root.join("bin/ww"))?)?;
    for artifact in descriptor.deployment.artifacts() {
        artifact.verify(&fs::read(root.join(&artifact.path))?)?;
    }
    Ok(())
}

fn cli(home: &Path) -> TokioCommand {
    let mut command = TokioCommand::new(home.join(".ww/bin/ww"));
    command
        .env_clear()
        .env("HOME", home)
        .current_dir(home.join("work"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

struct Host {
    child: tokio::process::Child,
    port: String,
    root: String,
}

impl Host {
    async fn boot(home: &Path, kubo: &Kubo, mounts: &[String]) -> Result<Self> {
        let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let admin = format!("http://{addr}");
        let mut child = cli(home)
            .env("IPFS_API", &kubo.url)
            .args([
                "boot",
                "--listen",
                "/ip4/127.0.0.1/tcp/0",
                "--with-http-admin",
            ])
            .arg(addr.to_string())
            .args(mounts)
            .spawn()?;
        let http = reqwest::Client::builder().no_proxy().build()?;

        let (port, root) = timeout(LIMIT, async {
            loop {
                ensure!(child.try_wait()?.is_none(), "Host exited before readiness");
                if http
                    .get(format!("{admin}/readyz"))
                    .send()
                    .await
                    .is_ok_and(|response| response.status().is_success())
                {
                    let addresses = http
                        .get(format!("{admin}/host/addrs"))
                        .send()
                        .await?
                        .error_for_status()?
                        .text()
                        .await?;
                    let port = addresses
                        .lines()
                        .find_map(|line| line.strip_prefix("/ip4/127.0.0.1/tcp/"))
                        .context("loopback listener port")?
                        .parse::<u16>()?
                        .to_string();
                    let version: Value = http
                        .get(format!("{admin}/version"))
                        .send()
                        .await?
                        .error_for_status()?
                        .json()
                        .await?;
                    let root = version["kernel_effective_root"]
                        .as_str()
                        .context("effective root")?
                        .to_owned();
                    return Ok::<_, anyhow::Error>((port, root));
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await??;

        let login = timeout(
            LIMIT,
            cli(home).args(["auth", "check", "--port", &port]).output(),
        )
        .await??;
        ensure!(
            login.status.success(),
            "login failed: {}",
            String::from_utf8_lossy(&login.stderr)
        );
        Ok(Self { child, port, root })
    }

    async fn probe(mut self, home: &Path, kubo: &Kubo, expected: &str) -> Result<String> {
        let output: Output = timeout(
            LIMIT,
            cli(home)
                .args([
                    "glia",
                    "compile",
                    "--port",
                    &self.port,
                    "hello.glia",
                    "-o",
                    "hello.wasm",
                ])
                .output(),
        )
        .await??;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        ensure!(
            !output.status.success() && output.stdout.is_empty(),
            "probe unexpectedly succeeded: {} {stderr}",
            output.status
        );
        let line = stderr
            .lines()
            .find(|line| line.contains("STDLIB_PROBE "))
            .with_context(|| format!("probe line missing from stderr: {stderr}"))?
            .trim()
            .to_owned();
        let stdlib = timeout(Duration::from_secs(20), kubo.resolve_stdlib(&self.root))
            .await
            .context("stdlib resolution timed out")??;
        eprintln!("{line}");
        ensure!(
            line.ends_with(&format!("env=/ipfs/{stdlib} {expected}")),
            "unexpected probe result: {line}"
        );
        self.child.kill().await?;
        Ok(stdlib)
    }
}

#[tokio::test]
#[ignore = "requires ipfs, built source-policy/probe artifacts and matching WW_GLIA_SOURCE_POLICY_SHA256"]
async fn installed_effective_stdlib_directory_enumerates_overlays_and_whiteouts() -> Result<()> {
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;

    install(&home, &kubo).await?;
    let work = home.join("work");
    fs::create_dir(&work)?;
    fs::write(work.join("hello.glia"), b"let main () = ()\n")?;

    let baseline = Host::boot(&home, &kubo, &[]).await?;

    let baseline_cid = baseline
        .probe(
            &home,
            &kubo,
            "entries=alpha,removed alpha=baseline removed=true",
        )
        .await?;

    let overlay = dir.path().join("overlay");
    let stdlib = overlay.join("lib/glia/stdlib");
    fs::create_dir_all(&stdlib)?;
    fs::write(stdlib.join("alpha.glia"), "let overlaid = 1\n")?;
    fs::write(stdlib.join("added.glia"), "let added = 1\n")?;
    let overlay_mount = overlay
        .canonicalize()?
        .to_str()
        .context("overlay path")?
        .to_owned();

    let overlaid = Host::boot(&home, &kubo, std::slice::from_ref(&overlay_mount)).await?;

    let overlay_cid = overlaid
        .probe(
            &home,
            &kubo,
            "entries=added,alpha,removed alpha=overlaid removed=true",
        )
        .await?;
    ensure!(
        overlay_cid != baseline_cid,
        "overlay did not change stdlib CID"
    );

    let whiteout = kubo.put_whiteout(&["/lib/glia/stdlib/removed.glia"])?;
    let masked = Host::boot(&home, &kubo, &[overlay_mount, format!("/ipfs/{whiteout}")]).await?;
    let masked_cid = masked
        .probe(
            &home,
            &kubo,
            "entries=added,alpha alpha=overlaid removed=false",
        )
        .await?;
    ensure!(
        masked_cid != overlay_cid && masked_cid != baseline_cid,
        "whiteout did not change composed stdlib CID"
    );
    eprintln!(
        "installed effective stdlib enumeration passed: baseline={baseline_cid} overlay={overlay_cid} whiteout={masked_cid}"
    );
    Ok(())
}
