//! Opt-in installed CLI acceptance. Use a fresh release signer, HOME, and
//! offline Kubo for each case. Never reuse the developer's running Host.
use super::{isolated_kubo::Kubo, keyring, platform, run};
use anyhow::{ensure, Context, Result};
use ed25519_dalek::{Signer, SigningKey};
use release::{
    auth::TrustedKeys,
    descriptor::{platform_path, Descriptor, Provenance, SOURCE_REPOSITORY},
    package,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

// These tests exercise the exact public commands on the default port.
pub(super) static DEFAULT_PORT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const LIMIT: Duration = Duration::from_secs(90);
const INSTANTIATIONS: &str = "ww_wasmtime_instantiations_total{outcome=\"success\"}";
const SPAWN_ACCEPTED: &str = "ww_executor_spawn_admissions_total{outcome=\"accepted\"}";
const VALID: &[u8] = include_bytes!("conformance/m1/unit-main.glia");
const ORIGINAL: &[u8] = b"old\0\xff";
const DRIVER: &str = "bin/glia/driver.wasm";
const FRONTEND: &str = "bin/glia/frontend.wasm";
const ASSEMBLER: &str = "bin/glia/assembler.wasm";
const SHELL: &str = "bin/glia/shell.wasm";
const WAT_CORE: &[u8] = include_bytes!("abi/copy-byte.wat");
const WAT_COMPONENT: &[u8] = include_bytes!("../fixtures/counted-start-component.wat");

#[path = "completion_e2e.rs"]
mod completion_e2e;
#[path = "shim_forwarding.rs"]
mod shim_forwarding;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Package {
    StdlibProbe,
    Owner,
    Source,
    MissingDriver,
    MissingFrontend,
    MissingAssembler,
    Shell,
    Production,
    ProductionMissingFrontend,
}

fn omitted_tool(package: Package) -> Option<&'static str> {
    match package {
        Package::MissingDriver => Some(DRIVER),
        Package::MissingFrontend | Package::ProductionMissingFrontend => Some(FRONTEND),
        Package::MissingAssembler => Some(ASSEMBLER),
        Package::Owner
        | Package::Source
        | Package::Shell
        | Package::StdlibProbe
        | Package::Production => None,
    }
}

async fn install(home: &Path, kubo: &Kubo, package: Package) -> Result<Descriptor> {
    install_with(home, kubo, package, &[]).await
}

pub(super) async fn install_with(
    home: &Path,
    kubo: &Kubo,
    package: Package,
    extra: &[(&str, &Path)],
) -> Result<Descriptor> {
    let production = matches!(
        package,
        Package::Production | Package::ProductionMissingFrontend
    );
    let policy = match package {
        Package::Owner => "target/owner-policy.wasm",
        Package::Source
        | Package::MissingDriver
        | Package::MissingFrontend
        | Package::MissingAssembler
        | Package::StdlibProbe
        | Package::Shell
        | Package::Production
        | Package::ProductionMissingFrontend => {
            let path = "target/glia/source-policy.wasm";
            let hash = hex::encode(Sha256::digest(fs::read(path)?));
            ensure!(
                option_env!("WW_GLIA_SOURCE_POLICY_SHA256") == Some(hash.as_str()),
                "build the Host with the matching source policy digest"
            );
            path
        }
    };
    if matches!(
        package,
        Package::Shell | Package::Production | Package::ProductionMissingFrontend
    ) {
        let path = "target/glia/shell.wasm";
        let hash = hex::encode(Sha256::digest(fs::read(path)?));
        ensure!(
            option_env!("WW_GLIA_SHELL_SHA256") == Some(hash.as_str()),
            "build the Host with the matching installed shell digest"
        );
    }
    if package == Package::Shell {
        let path = "target/glia/shell.wasm";
        let hash = hex::encode(Sha256::digest(fs::read(path)?));
        ensure!(
            option_env!("WW_GLIA_SHELL_SHA256") == Some(hash.as_str()),
            "build the Host with the matching installed shell digest"
        );
    }
    let omitted = omitted_tool(package);
    let dir = tempfile::tempdir()?;
    let tree = dir.path().join("tree");
    let spool = dir.path().join("spool");
    let development_host = std::env::var_os("WW_GLIA_DEV_HOST").map(PathBuf::from);
    let host = development_host
        .as_deref()
        .unwrap_or_else(|| Path::new(env!("CARGO_BIN_EXE_ww")));
    let native = tree.join(platform_path(platform())?);
    fs::create_dir_all(native.parent().unwrap())?;
    fs::copy(host, &native)?;
    let source = Provenance {
        repository: SOURCE_REPOSITORY.into(),
        revision: env!("WW_BUILD_GIT_SHA").into(),
        builder: "installed-glia-cli".into(),
    };
    fs::write(tree.join("REVISION"), format!("{}\n", source.revision))?;
    fs::write(tree.join("VERSION"), format!("{}\n", ww::VERSION))?;
    let mut manifest: Value = serde_json::from_slice(&fs::read("fhs-sources.json")?)?;
    let files = manifest["files"]
        .as_array_mut()
        .context("missing stock FHS")?;
    // Schema-2 FHS sources may already carry boot/auth.wasm and stock library
    // sources; replace controlled entries so focused fixture cases keep their
    // explicit module lists. Production keeps the stock manifest unchanged.
    if production {
        if let Some(path) = omitted {
            files.retain(|entry| entry["path"].as_str() != Some(path));
        }
        files.retain(|entry| entry["path"].as_str() != Some("boot/auth.wasm"));
        files.push(json!({"path": "boot/auth.wasm", "source": policy}));
    } else {
        for path in ["boot/auth.wasm", DRIVER, FRONTEND, ASSEMBLER, SHELL] {
            files.retain(|entry| entry["path"].as_str() != Some(path));
        }
        files.retain(|entry| {
            !entry["path"]
                .as_str()
                .is_some_and(|path| path.starts_with("lib/glia/stdlib/"))
        });
        for (path, source) in [
            ("boot/auth.wasm", policy),
            (DRIVER, "target/glia/command-driver.wasm"),
            (FRONTEND, "target/glia/frontend.wasm"),
            (ASSEMBLER, "target/glia/assembler.wasm"),
        ] {
            if omitted == Some(path) {
                continue;
            }
            files.push(json!({"path":path, "source":source}));
        }
        if package == Package::Shell {
            files.push(json!({"path": SHELL, "source": "target/glia/shell.wasm"}));
        }
    }
    for (path, source) in extra {
        files.retain(|entry| entry["path"].as_str() != Some(*path));
        files.push(json!({
            "path": path,
            "source": source.to_str().context("fixture source path")?,
        }));
    }
    files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let sources = dir.path().join("sources.json");
    fs::write(&sources, serde_json::to_vec(&manifest)?)?;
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
    // Keep both installation paths under test. The directory probe uses
    // the signed local payload, while the CLI cases fetch the release CAR.
    let mut command = if package == Package::StdlibProbe {
        let mut cmd = Command::new(native);
        cmd.args(["install", "--payload"])
            .arg(tree.join("fhs"))
            .arg("--manifest")
            .arg(tree.join("CHECKSUMS.txt"))
            .arg("--signature")
            .arg(tree.join("CHECKSUMS.txt.sig"))
            .arg("--bootstrap-release");
        cmd
    } else {
        let mut cmd = Command::new(host);
        cmd.args(["install", "--release"]);
        cmd
    };
    command
        .env_clear()
        .current_dir(home)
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
    if let Some(path) = omitted {
        ensure!(!root.join("fhs").join(path).try_exists()?);
    } else {
        ensure!(root.join("fhs").join(ASSEMBLER).try_exists()?);
    }
    eprintln!(
        "{package:?} revision={} package={} descriptor={} Host sha256={}",
        descriptor.source.revision,
        signed.root(),
        descriptor.cid()?,
        hex::encode(descriptor.hosts[0].artifact.sha256)
    );
    Ok(descriptor)
}

pub(super) fn cli(home: &Path) -> Command {
    let mut cmd = Command::new(home.join(".ww/bin/ww"));
    cmd.env_clear()
        .env("HOME", home)
        .current_dir(home.join("work"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

/// Boot the Host and also return its admin HTTP address for `/metrics`.
async fn boot_admin(
    home: &Path,
    kubo: &Kubo,
    descriptor: &Descriptor,
    package: Package,
) -> Result<(Child, String, std::net::SocketAddr)> {
    boot_admin_with(home, kubo, descriptor, package, &[], None).await
}

enum ExpectedChange<'a> {
    Replaced(&'a str, &'a [u8]),
    Removed(&'a str),
}

async fn boot_admin_with(
    home: &Path,
    kubo: &Kubo,
    descriptor: &Descriptor,
    package: Package,
    mounts: &[String],
    change: Option<ExpectedChange<'_>>,
) -> Result<(Child, String, std::net::SocketAddr)> {
    // Only cases checking the CLI default need the fixed port.
    let requested = (package == Package::Source).then_some(2025);
    let (host, port, addr, root) = boot_host(home, kubo, descriptor, requested, mounts).await?;
    let client = ipfs::HttpClient::new(kubo.url.clone());
    let mut verified_change = change.is_none();
    for artifact in descriptor.deployment.artifacts() {
        let path = artifact
            .path
            .strip_prefix("fhs/")
            .context("signed FHS path")?;
        let read = cell::image::read_verified_path(&client, root, path).await;
        match &change {
            Some(ExpectedChange::Removed(name)) if path == *name => {
                let error = read.expect_err("whiteout left the signed artifact visible");
                ensure!(
                    matches!(
                        error.downcast_ref::<cell::image::CompositionError>(),
                        Some(cell::image::CompositionError::MissingPath(_))
                    ),
                    "unexpected error reading {path}: {error}"
                );
                verified_change = true;
            }
            Some(ExpectedChange::Replaced(name, expected)) if path == *name => {
                ensure!(read? == *expected, "unexpected replacement at {path}");
                verified_change = true;
            }
            _ => {
                let bytes = read?;
                artifact.verify(&bytes)?;
                eprintln!(
                    "{path} bytes={} sha256={}",
                    bytes.len(),
                    hex::encode(artifact.sha256)
                );
            }
        }
    }
    ensure!(
        verified_change,
        "expected change outside the signed inventory"
    );
    Ok((host, port, addr))
}

pub(super) async fn boot_host(
    home: &Path,
    kubo: &Kubo,
    descriptor: &Descriptor,
    requested: Option<u16>,
    mounts: &[String],
) -> Result<(Child, String, std::net::SocketAddr, cid::Cid)> {
    let listen = format!("/ip4/127.0.0.1/tcp/{}", requested.unwrap_or(0));
    let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut host = cli(home)
        .env("IPFS_API", &kubo.url)
        .args(["boot", "--listen", &listen, "--with-http-admin"])
        .arg(addr.to_string())
        .args(mounts)
        .spawn()?;
    let http = reqwest::Client::builder().no_proxy().build()?;
    let port = timeout(LIMIT, async {
        loop {
            ensure!(host.try_wait()?.is_none(), "Host exited before readiness");
            if http
                .get(format!("http://{addr}/readyz"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                let addrs = http
                    .get(format!("http://{addr}/host/addrs"))
                    .send()
                    .await?
                    .error_for_status()?
                    .text()
                    .await?;
                let port = addrs
                    .lines()
                    .find_map(|s| s.strip_prefix("/ip4/127.0.0.1/tcp/"))
                    .context("loopback port")?
                    .parse::<u16>()?;
                return Ok::<_, anyhow::Error>(port.to_string());
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;
    if let Some(expected) = requested {
        ensure!(port == expected.to_string());
    }
    let version: Value = http
        .get(format!("http://{addr}/version"))
        .timeout(LIMIT)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(version["git_sha"] == descriptor.source.revision && version["kernel_epoch_seq"] == 0);
    let root = version["kernel_effective_root"]
        .as_str()
        .context("effective root")?
        .parse()?;
    eprintln!("effective root={root}");
    let check = timeout(
        LIMIT,
        cli(home).args(["auth", "check", "--port", &port]).output(),
    )
    .await??;
    ensure!(
        check.status.success(),
        "login failed: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    Ok((host, port, addr, root))
}

fn compile(home: &Path, port: &str) -> Command {
    let mut cmd = cli(home);
    cmd.args(["glia", "compile"]);
    if port != "2025" {
        cmd.args(["--port", port]);
    }
    cmd
}

fn preserved(home: &Path, result: &Output, reason: &str, expected: &[u8]) -> Result<()> {
    let message = String::from_utf8_lossy(&result.stderr);
    ensure!(
        result.status.code() == Some(1) && result.stdout.is_empty() && message.contains(reason),
        "expected {reason:?}, got {} with {} stdout bytes and {message}",
        result.status,
        result.stdout.len()
    );
    let work = home.join("work");
    ensure!(fs::read(work.join("hello.wasm"))? == expected);
    ensure!(fs::read_dir(work)?.count() == 2, "staging file survived");
    eprintln!("preserved destination on {reason}");
    Ok(())
}

async fn file(home: &Path, port: &str) -> Result<Output> {
    Ok(timeout(
        LIMIT,
        compile(home, port)
            .args(["hello.glia", "-o", "hello.wasm"])
            .output(),
    )
    .await??)
}

fn wat_compile(home: &Path, port: &str) -> Command {
    let mut command = compile(home, port);
    command.arg("--from-wat");
    command
}

async fn wat_stdin(
    home: &Path,
    port: &str,
    input: &[u8],
    destination: Option<&str>,
) -> Result<Output> {
    let mut command = wat_compile(home, port);
    if let Some(path) = destination {
        command.args(["-o", path]);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("missing WAT stdin")?;
    tokio::io::AsyncWriteExt::write_all(&mut stdin, input).await?;
    drop(stdin);
    Ok(timeout(LIMIT, child.wait_with_output()).await??)
}

fn validate_component(bytes: &[u8]) -> Result<()> {
    ensure!(
        !bytes.is_empty()
            && bytes.len() <= cell::sched::MAX_COMPONENT_BYTES
            && wasmparser::Parser::is_component(bytes),
        "expected a bounded WebAssembly component"
    );
    use wasmparser::WasmFeatures as Features;
    wasmparser::Validator::new_with_features(
        Features::WASM3
            | Features::COMPONENT_MODEL
            | Features::CM_ASYNC
            | Features::CM_ASYNC_STACKFUL
            | Features::CM_THREADING,
    )
    .validate_all(bytes)?;
    Ok(())
}

async fn compile_stdin(
    home: &Path,
    port: &str,
    input: &[u8],
    destination: Option<&str>,
) -> Result<Output> {
    let mut command = compile(home, port);
    if let Some(path) = destination {
        command.args(["-o", path]);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("missing compiler stdin")?;
    tokio::io::AsyncWriteExt::write_all(&mut stdin, input).await?;
    drop(stdin);
    Ok(timeout(LIMIT, child.wait_with_output()).await??)
}

async fn cancel_input(home: &Path, port: &str, expected: &[u8]) -> Result<()> {
    cancel_input_mode(home, port, false, expected).await
}

async fn cancel_wat_input(home: &Path, port: &str, expected: &[u8]) -> Result<()> {
    cancel_input_mode(home, port, true, expected).await
}

async fn cancel_input_mode(home: &Path, port: &str, from_wat: bool, expected: &[u8]) -> Result<()> {
    let (reader, _keep_open) = std::io::pipe()?;
    let mut command = compile(home, port);
    if from_wat {
        command.arg("--from-wat");
    }
    let mut child = command
        .args(["-o", "hello.wasm"])
        .stdin(reader.try_clone()?)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // The parent observes the child's shared file description, so no sleep
    // estimate decides whether the command reached its pending read.
    let flags = || -> Result<i32> {
        // SAFETY: reader remains open throughout the probe.
        let value = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
        ensure!(value >= 0);
        Ok(value)
    };
    timeout(LIMIT, async {
        while flags()? & libc::O_NONBLOCK == 0 {
            ensure!(
                child.try_wait()?.is_none(),
                "compile exited before reading stdin"
            );
            sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let pid = child.id().context("compile child exited")?;
    // SAFETY: target only this owned, unreaped child.
    ensure!(unsafe { libc::kill(pid as i32, libc::SIGINT) } == 0);
    let result = timeout(LIMIT, child.wait_with_output()).await??;
    ensure!(flags()? & libc::O_NONBLOCK == 0);
    let message = String::from_utf8_lossy(&result.stderr);
    ensure!(
        !message.contains("Warning: The compiler process"),
        "pre-send cancellation emitted a lifecycle warning: {message}"
    );
    preserved(home, &result, "compiler input cancelled", expected)
}

async fn setup(package: Package) -> Result<(tempfile::TempDir, Kubo, Child, String)> {
    let (dir, kubo, host, port, _admin) = setup_admin(package).await?;
    Ok((dir, kubo, host, port))
}

async fn setup_admin(
    package: Package,
) -> Result<(tempfile::TempDir, Kubo, Child, String, std::net::SocketAddr)> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let descriptor = install(&home, &kubo, package).await?;
    let work = home.join("work");
    fs::create_dir(&work)?;
    fs::write(work.join("hello.glia"), VALID)?;
    fs::write(work.join("hello.wasm"), ORIGINAL)?;
    let (host, port, admin) = boot_admin(&home, &kubo, &descriptor, package).await?;
    Ok((dir, kubo, host, port, admin))
}

async fn withheld(package: Package) -> Result<()> {
    let (dir, _kubo, mut host, port, admin) = setup_admin(package).await?;
    let home = dir.path().canonicalize()?;
    let missing = omitted_tool(package);
    let expected = match missing {
        None => "session lacks installed source grant".to_owned(),
        Some(path) => {
            format!("session lacks installed source grant: the installed generation lacks {path}")
        }
    };
    let http = reqwest::Client::builder().no_proxy().build()?;
    let before = scrape_metrics(&http, admin).await?;
    let denied = file(&home, &port).await?;
    let after = scrape_metrics(&http, admin).await?;
    assert_no_compiler_process(&before, &after, "withheld owner invocation")?;
    preserved(&home, &denied, &expected, ORIGINAL)?;
    let stderr = String::from_utf8_lossy(&denied.stderr);
    ensure!(!stderr.contains("remote exception"), "{stderr}");
    ensure!(!stderr.contains("Failed:"), "{stderr}");
    const UNCERTAINTY: &str =
        "Warning: The compiler process may still be running; cleanup could not be confirmed.";
    if missing.is_some() {
        ensure!(
            stderr.contains(&format!("Error: {expected}\n{UNCERTAINTY}")),
            "{stderr}"
        );
        for forbidden in [
            "before driver",
            "without a confirmed driver process",
            "exit unknown",
            "cleanup Unconfirmed",
            "compilation failed",
        ] {
            ensure!(!stderr.contains(forbidden), "{forbidden}: {stderr}");
        }
    } else {
        ensure!(
            stderr.contains(
                "Error: compilation failed before driver (exit unknown, cleanup NotDispatched): session lacks installed source grant"
            ),
            "{stderr}"
        );
        ensure!(!stderr.contains("Warning:"), "{stderr}");
    }
    ensure!(!stderr.contains("compilation failed at driver"), "{stderr}");
    if let Some(path) = missing {
        for role in [DRIVER, FRONTEND, ASSEMBLER] {
            if role != path {
                ensure!(!stderr.contains(role), "unexpected role {role}: {stderr}");
            }
        }
        ensure!(
            stderr.contains(": the installed generation lacks"),
            "missing bounded cause: {stderr}"
        );
    } else {
        for role in [DRIVER, FRONTEND, ASSEMBLER] {
            ensure!(!stderr.contains(role), "inventory disclosure: {stderr}");
        }
        ensure!(
            !stderr.contains("the installed generation lacks"),
            "unexpected admission cause: {stderr}"
        );
    }
    if missing.is_some() {
        // A new session reacquires the same current cause.
        let again = file(&home, &port).await?;
        let repeated = scrape_metrics(&http, admin).await?;
        assert_no_compiler_process(&after, &repeated, "repeated withheld invocation")?;
        preserved(&home, &again, &expected, ORIGINAL)?;
        let again = String::from_utf8_lossy(&again.stderr);
        ensure!(
            again.contains(&format!("Error: {expected}\n{UNCERTAINTY}")),
            "{again}"
        );
        for forbidden in [
            "before driver",
            "without a confirmed driver process",
            "exit unknown",
            "cleanup Unconfirmed",
            "compilation failed",
            "remote exception",
        ] {
            ensure!(!again.contains(forbidden), "{forbidden}: {again}");
        }
        // An unauthorized principal gets no session and learns no inventory.
        let other = ww::keys::generate()?;
        ww::keys::save(&other, &home.join(".ww/identity"))?;
        let denied = timeout(
            LIMIT,
            compile(&home, &port)
                .args(["hello.glia", "-o", "hello.wasm"])
                .output(),
        )
        .await??;
        let unauthorized = scrape_metrics(&http, admin).await?;
        assert_no_compiler_process(&repeated, &unauthorized, "unauthorized invocation")?;
        preserved(&home, &denied, "Host identity mismatch", ORIGINAL)?;
        let stderr = String::from_utf8_lossy(&denied.stderr);
        for role in [DRIVER, FRONTEND, ASSEMBLER] {
            ensure!(
                !stderr.contains(role),
                "inventory disclosure to unauthorized principal: {stderr}"
            );
        }
        ensure!(
            !stderr.contains("session lacks installed source grant")
                && !stderr.contains("the installed generation lacks"),
            "source admission leaked to unauthorized principal: {stderr}"
        );
    }
    host.kill().await?;
    preserved(
        &home,
        &file(&home, &port).await?,
        "Host unavailable",
        ORIGINAL,
    )
}

#[tokio::test]
#[ignore = "requires isolated Kubo, stock FHS, owner-policy and production compiler Cells"]
async fn owner_without_source_grant() -> Result<()> {
    withheld(Package::Owner).await
}

#[tokio::test]
#[ignore = "requires the paired source policy and Host with a signed incomplete tool inventory"]
async fn missing_driver() -> Result<()> {
    withheld(Package::MissingDriver).await
}

#[tokio::test]
#[ignore = "requires the paired source policy and Host with a signed incomplete tool inventory"]
async fn missing_frontend() -> Result<()> {
    withheld(Package::MissingFrontend).await
}

#[tokio::test]
#[ignore = "requires the paired source policy and Host with a signed incomplete tool inventory"]
async fn missing_assembler() -> Result<()> {
    withheld(Package::MissingAssembler).await
}

#[tokio::test]
#[ignore = "requires the paired source policy and Host, isolated Kubo and free loopback port 2025"]
async fn authorized_source() -> Result<()> {
    let _port = DEFAULT_PORT.lock().await;
    let (dir, _kubo, mut host, port) = setup(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    let mut old = fs::File::open(work.join("hello.wasm"))?;
    eprintln!("ww glia compile hello.glia -o hello.wasm");
    let start = Instant::now();
    let result = file(&home, &port).await?;
    let elapsed = start.elapsed();
    ensure!(
        result.status.success() && result.stdout.is_empty() && result.stderr.is_empty(),
        "{} stdout={} stderr={}",
        result.status,
        result.stdout.len(),
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = fs::read(work.join("hello.wasm"))?;
    let mut previous = Vec::new();
    old.read_to_end(&mut previous)?;
    ensure!(previous == ORIGINAL, "overwrote the prior file in place");
    ensure!(fs::read_dir(&work)?.count() == 2);
    ensure!(
        bytes.len() <= cell::sched::MAX_COMPONENT_BYTES && wasmparser::Parser::is_component(&bytes)
    );
    use wasmparser::WasmFeatures as Features;
    let component = wasmparser::Validator::new_with_features(
        Features::WASM3
            | Features::COMPONENT_MODEL
            | Features::CM_ASYNC
            | Features::CM_ASYNC_STACKFUL
            | Features::CM_THREADING,
    )
    .validate_all(&bytes)?;
    ensure!(component
        .component_item_for_export("wasi:cli/run@0.3.0")
        .is_some());
    eprintln!(
        "installed compilation succeeded bytes={} cid={} sha256={} elapsed={elapsed:?}",
        bytes.len(),
        cell::routing_key::derive(&bytes),
        hex::encode(Sha256::digest(&bytes))
    );
    let warm = Instant::now();
    let stdout = timeout(LIMIT, compile(&home, &port).arg("hello.glia").output()).await??;
    ensure!(
        stdout.status.success() && stdout.stdout == bytes && stdout.stderr.is_empty(),
        "binary stdout mismatch: {}",
        String::from_utf8_lossy(&stdout.stderr)
    );
    eprintln!("identical binary stdout elapsed={:?}", warm.elapsed());
    let stdin_file = compile_stdin(&home, &port, VALID, Some("hello.wasm")).await?;
    ensure!(
        stdin_file.status.success() && stdin_file.stdout.is_empty() && stdin_file.stderr.is_empty(),
        "stdin file output mismatch: {} stdout={} stderr={}",
        stdin_file.status,
        stdin_file.stdout.len(),
        String::from_utf8_lossy(&stdin_file.stderr)
    );
    ensure!(fs::read(work.join("hello.wasm"))? == bytes);
    ensure!(fs::read_dir(&work)?.count() == 2);
    let stdin_stdout = compile_stdin(&home, &port, VALID, None).await?;
    ensure!(
        stdin_stdout.status.success()
            && stdin_stdout.stdout == bytes
            && stdin_stdout.stderr.is_empty(),
        "stdin binary stdout mismatch: {} stdout={} stderr={}",
        stdin_stdout.status,
        stdin_stdout.stdout.len(),
        String::from_utf8_lossy(&stdin_stdout.stderr)
    );
    ensure!(fs::read(work.join("hello.wasm"))? == bytes);
    ensure!(fs::read_dir(&work)?.count() == 2);
    eprintln!("installed stdin source compiled identically to file and binary stdout");
    fs::write(work.join("hello.glia"), b"let main () =")?;
    let invalid = file(&home, &port).await?;
    preserved(&home, &invalid, "frontend revision 1 parse Syntax", &bytes)?;
    let message = String::from_utf8_lossy(&invalid.stderr);
    ensure!(
        message.contains("cleanup Confirmed")
            && message.contains("source compilation failed")
            && !message.contains("exit 0,")
            && !message.contains("exit unknown,")
            && !message.contains("Warning:")
    );
    eprintln!("invalid source stderr={message}");
    cancel_input(&home, &port, &bytes).await?;
    host.kill().await?;
    preserved(
        &home,
        &file(&home, &port).await?,
        "Host unavailable",
        &bytes,
    )
}

async fn run_source(home: &Path, input: &[u8]) -> Result<Output> {
    let mut child = cli(home)
        .args(["run", "hello.glia"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // The launcher alone decides when to forward native stdin to the child.
    // The pipe can contain data before the compiler opens the source.
    let mut stdin = child.stdin.take().context("missing program stdin")?;
    tokio::io::AsyncWriteExt::write_all(&mut stdin, input).await?;
    drop(stdin);
    Ok(timeout(LIMIT, child.wait_with_output()).await??)
}

async fn expect_run(home: &Path, input: &[u8], expected: &[u8]) -> Result<()> {
    let work = home.join("work");
    let result = run_source(home, input).await?;
    ensure!(
        result.status.success() && result.stdout == expected && result.stderr.is_empty(),
        "ww run hello.glia: {} stdout={:02x?} stderr={}",
        result.status,
        result.stdout,
        String::from_utf8_lossy(&result.stderr)
    );
    ensure!(fs::read(work.join("hello.wasm"))? == ORIGINAL && fs::read_dir(work)?.count() == 2);
    eprintln!(
        "ww run hello.glia input={input:02x?} stdout={:02x?} stderr empty exit 0",
        result.stdout
    );
    Ok(())
}

/// Run `ww run <operands>` with piped streams, forwarding `input` to the
/// program's standard input and closing it. The launcher alone decides when to
/// forward native stdin, so the pipe may hold data before the compiler opens.
async fn run_operands(home: &Path, operands: &[&str], input: &[u8]) -> Result<Output> {
    let mut command = cli(home);
    command.args(["run"]).args(operands);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("missing program stdin")?;
    tokio::io::AsyncWriteExt::write_all(&mut stdin, input).await?;
    drop(stdin);
    Ok(timeout(LIMIT, child.wait_with_output()).await??)
}

async fn scrape_metrics(http: &reqwest::Client, admin: std::net::SocketAddr) -> Result<String> {
    Ok(http
        .get(format!("http://{admin}/metrics"))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?)
}

fn metric(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(name)?;
        rest.trim().parse().ok()
    })
}

fn assert_no_compiler_process(before: &str, after: &str, context: &str) -> Result<()> {
    for name in [INSTANTIATIONS, SPAWN_ACCEPTED] {
        let before = metric(before, name).with_context(|| format!("missing baseline {name}"))?;
        let after = metric(after, name).with_context(|| format!("missing {name}"))?;
        ensure!(
            before == after,
            "{context} changed {name}: {before} -> {after}"
        );
    }
    eprintln!("{context}: no compiler process or accepted spawn admission");
    Ok(())
}

/// A source large enough that compilation outlasts the round trip from
/// observing the compiler Cell to signalling it.
fn large_source() -> Vec<u8> {
    let mut source = String::from("let id x = x\n");
    for index in 0..30_000 {
        source.push_str(&format!("let _ = id {index}\n"));
    }
    source.push_str("let main () = ()\n");
    source.into_bytes()
}

#[tokio::test]
#[ignore = "requires signed source installation, pinned echo program and free loopback port 2025"]
async fn authorized_program() -> Result<()> {
    let _port = DEFAULT_PORT.lock().await;
    let pin =
        option_env!("WW_GLIA_PROGRAM_CID").context("build with the Checkpoint A program CID")?;
    let (dir, kubo, mut host, port) = setup(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    let source = work.join("hello.glia");
    let artifact = work.join("hello.wasm");
    fs::write(&source, include_bytes!("conformance/m1/echo-byte.glia"))?;
    let compiled = file(&home, &port).await?;
    ensure!(
        compiled.status.success() && compiled.stdout.is_empty() && compiled.stderr.is_empty(),
        "echo compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let bytes = fs::read(&artifact)?;
    ensure!(cell::routing_key::derive(&bytes).to_string() == pin);
    eprintln!(
        "installed echo bytes={} cid={pin} sha256={}",
        bytes.len(),
        hex::encode(Sha256::digest(&bytes))
    );

    // The independently pinned Executor exists before its block does.
    // Compilation must neither publish the block nor supply it to that grant.
    let denied = run_source(&home, &[]).await?;
    preserved(&home, &denied, "executable retrieval failed", &bytes)?;

    // Provision only the separately pinned block in this offline repository.
    let stored = kubo.bytes(&[
        "block",
        "put",
        "--cid-codec=raw",
        "--mhtype=blake3",
        artifact.to_str().context("artifact path")?,
    ]);
    ensure!(std::str::from_utf8(&stored)?.trim() == pin);
    fs::write(&artifact, ORIGINAL)?;
    for input in [&[0u8][..], &[0xff], &[]] {
        expect_run(&home, input, input).await?;
    }

    // Trailing flag-like arguments reach the program through the source path.
    // The Glia guest API does not expose argv, so this proves the launcher
    // forwards them without misparsing; the program still echoes its stdin.
    let flagged = run_operands(&home, &["hello.glia", "--flag", "two words"], &[0x00]).await?;
    ensure!(
        flagged.status.success() && flagged.stdout == [0u8] && flagged.stderr.is_empty(),
        "flag-like arguments: {} stdout={:02x?} stderr={}",
        flagged.status,
        flagged.stdout,
        String::from_utf8_lossy(&flagged.stderr)
    );
    ensure!(fs::read(&artifact)? == ORIGINAL && fs::read_dir(&work)?.count() == 2);

    // Re-read the current source, even with an approved program still available.
    fs::write(&source, VALID)?;
    let mismatch = run_source(&home, &[]).await?;
    preserved(
        &home,
        &mismatch,
        "granted Executor does not match",
        ORIGINAL,
    )?;
    fs::write(&source, b"let main () =")?;
    let invalid = run_source(&home, &[]).await?;
    preserved(
        &home,
        &invalid,
        "frontend revision 1 parse Syntax",
        ORIGINAL,
    )?;
    let invalid_stderr = String::from_utf8_lossy(&invalid.stderr);
    ensure!(
        invalid_stderr.contains("cleanup Confirmed") && !invalid_stderr.contains("Warning:"),
        "unexpected invalid-source diagnostic: {invalid_stderr}"
    );
    host.kill().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires WW_GLIA_RUN_ACCEPTED=1 without a program pin and free loopback port 2025"]
async fn accepted_program() -> Result<()> {
    ensure!(
        option_env!("WW_GLIA_RUN_ACCEPTED") == Some("1")
            && option_env!("WW_GLIA_PROGRAM_CID").is_none(),
        "build with single-result execution and no pinned program"
    );
    let _port = DEFAULT_PORT.lock().await;
    let (dir, _kubo, mut host, port) = setup(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let source = home.join("work/hello.glia");
    let echo = include_str!("conformance/m1/echo-byte.glia");
    fs::write(&source, echo)?;
    for input in [&[0u8][..], &[0xff], &[], b"Q"] {
        expect_run(&home, input, input).await?;
    }
    // Trailing flag-like arguments reach the program in the single-result
    // profile too; stdout/stderr stay separated and the adjacent file stays intact.
    let flagged = run_operands(&home, &["hello.glia", "--flag", "two words"], &[0x00]).await?;
    ensure!(
        flagged.status.success() && flagged.stdout == [0x00] && flagged.stderr.is_empty(),
        "single-result flag-like arguments: {} stdout={:02x?} stderr={}",
        flagged.status,
        flagged.stdout,
        String::from_utf8_lossy(&flagged.stderr)
    );
    ensure!(
        fs::read(home.join("work/hello.wasm"))? == ORIGINAL
            && fs::read_dir(home.join("work"))?.count() == 2
    );

    // Only the source changes. No preceding compile, block import or Host restart.
    let twice = echo.replace(
        "perform IO::write_byte b",
        "let _ = perform IO::write_byte b in perform IO::write_byte b",
    );
    ensure!(twice != echo);
    fs::write(&source, twice)?;
    expect_run(&home, b"Q", b"QQ").await?;

    // A failed build cannot fall back to the last result or the adjacent file.
    fs::write(&source, b"let main () =")?;
    let invalid = run_source(&home, b"Q").await?;
    preserved(
        &home,
        &invalid,
        "frontend revision 1 parse Syntax",
        ORIGINAL,
    )?;
    let invalid_stderr = String::from_utf8_lossy(&invalid.stderr);
    ensure!(
        invalid_stderr.contains("cleanup Confirmed") && !invalid_stderr.contains("Warning:"),
        "unexpected invalid-source diagnostic: {invalid_stderr}"
    );
    fs::write(&source, echo)?;
    expect_run(&home, b"Q", b"Q").await?;

    // Compile the stage fixture, then replace the output before running the
    // source. The program must use its own session's accepted component.
    fs::write(
        &source,
        include_bytes!("../../glia/frontend/tests/fixtures/emission/hello-world.glia"),
    )?;
    let compiled = file(&home, &port).await?;
    ensure!(
        compiled.status.success() && compiled.stdout.is_empty() && compiled.stderr.is_empty(),
        "Hello World compilation failed: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let artifact = home.join("work/hello.wasm");
    let bytes = fs::read(&artifact)?;
    ensure!(wasmparser::Parser::is_component(&bytes));
    eprintln!(
        "installed hello-world bytes={} sha256={}",
        bytes.len(),
        hex::encode(Sha256::digest(&bytes))
    );
    fs::write(&artifact, ORIGINAL)?;
    expect_run(&home, &[], b"Hello, World!\n").await?;

    cancel_input(&home, &port, ORIGINAL).await?;
    host.kill().await?;
    preserved(
        &home,
        &run_source(&home, &[]).await?,
        "Host unavailable",
        ORIGINAL,
    )
}

#[tokio::test]
#[ignore = "requires WW_GLIA_RUN_ACCEPTED=1 without a program pin and free loopback port 2025"]
async fn shortcut_cancellation() -> Result<()> {
    // The shortcut needs execution authority for its compiled bytes. The
    // single-result profile grants it per session without a pinned block.
    ensure!(
        option_env!("WW_GLIA_RUN_ACCEPTED") == Some("1")
            && option_env!("WW_GLIA_PROGRAM_CID").is_none(),
        "build with single-result execution and no pinned program"
    );
    let _port = DEFAULT_PORT.lock().await;
    let (dir, _kubo, mut host, _port_str, admin) = setup_admin(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    let http = reqwest::Client::builder().no_proxy().build()?;
    let intact = || -> Result<()> {
        ensure!(
            fs::read(work.join("hello.wasm"))? == ORIGINAL && fs::read_dir(&work)?.count() == 2
        );
        Ok(())
    };

    // Phase 1 — compilation interrupted before the program spawns. Wait until
    // the Host's instantiation counter rises: on a freshly booted Host the
    // first Cell a shortcut run starts is the compiler driver, so the compiler
    // is known to be running before the signal is sent. The large source makes
    // compilation outlast the observation-to-signal round trip.
    fs::write(work.join("hello.glia"), large_source())?;
    let before = metric(&scrape_metrics(&http, admin).await?, INSTANTIATIONS)
        .context("Host did not report an instantiation counter")?;
    let mut child = cli(&home)
        .args(["run", "hello.glia"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    timeout(LIMIT, async {
        loop {
            ensure!(
                child.try_wait()?.is_none(),
                "run exited before compilation started"
            );
            let text = scrape_metrics(&http, admin).await?;
            if metric(&text, INSTANTIATIONS).is_some_and(|count| count > before) {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let pid = child.id().context("run child exited before interruption")?;
    // SAFETY: target only this owned, unreaped child.
    ensure!(unsafe { libc::kill(pid as i32, libc::SIGINT) } == 0);
    let compiled = timeout(LIMIT, child.wait_with_output()).await??;
    ensure!(
        compiled.stdout.is_empty() && !compiled.status.success(),
        "interrupted compilation produced output or success: {:02x?} {}",
        compiled.stdout,
        compiled.status
    );
    let message = String::from_utf8_lossy(&compiled.stderr);
    ensure!(
        message.contains("compilation failed at driver")
            && message.contains("cleanup Confirmed")
            && message.contains("interrupted")
            && !message.contains("Warning:"),
        "expected a compilation-phase interruption with confirmed cleanup, got {} stderr={message}",
        compiled.status
    );
    eprintln!("compile interruption stderr={message}");
    intact()?;

    // The compiler remains usable after the confirmed cleanup.
    fs::write(
        work.join("hello.glia"),
        include_bytes!("conformance/m1/echo-byte.glia"),
    )?;
    let warm = run_operands(&home, &["hello.glia"], &[0x00]).await?;
    ensure!(
        warm.status.success() && warm.stdout == [0u8] && warm.stderr.is_empty(),
        "warm run failed: {}",
        String::from_utf8_lossy(&warm.stderr)
    );
    intact()?;

    // Phase 2 — running program interrupted after confirmed spawn. The fixture
    // writes one confirmation byte and then waits for input, so receiving that
    // byte proves the program spawned and is alive before the signal is sent.
    let fixture = concat!(
        "let main () =\n",
        "  let _ = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 65) in\n",
        "  Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())\n",
    );
    fs::write(work.join("hello.glia"), fixture)?;
    let mut child = cli(&home)
        .args(["run", "hello.glia"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Keep the stdin write end open so the program blocks on its reader rather
    // than seeing EOF and completing on its own.
    let _keep_stdin = child.stdin.take();
    let mut stdout = child.stdout.take().context("missing program stdout")?;
    let mut stderr = child.stderr.take().context("missing program stderr")?;
    let mut confirmation = [0u8; 1];
    timeout(
        LIMIT,
        tokio::io::AsyncReadExt::read_exact(&mut stdout, &mut confirmation),
    )
    .await??;
    ensure!(
        confirmation == [65],
        "expected the program's spawn confirmation byte, got {:02x?}",
        confirmation
    );
    let pid = child.id().context("run child exited before interruption")?;
    // SAFETY: target only this owned, unreaped child.
    ensure!(unsafe { libc::kill(pid as i32, libc::SIGINT) } == 0);
    let (mut rest_out, mut rest_err) = (Vec::new(), Vec::new());
    let status = timeout(LIMIT, async {
        let (out, err, status) = tokio::join!(
            tokio::io::AsyncReadExt::read_to_end(&mut stdout, &mut rest_out),
            tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut rest_err),
            child.wait(),
        );
        out?;
        err?;
        Ok::<_, anyhow::Error>(status?)
    })
    .await??;
    ensure!(
        rest_out.is_empty() && !status.success(),
        "interrupted program produced extra output or success: {:02x?} {status}",
        rest_out
    );
    let message = String::from_utf8_lossy(&rest_err);
    ensure!(
        message.contains("termination confirmed") && !message.contains("Warning:"),
        "expected confirmed termination of the running program, got {status} stderr={message}"
    );
    eprintln!("execution interruption stderr={message}");
    intact()?;
    host.kill().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires signed source installation and free loopback port 2025"]
async fn authorized_wat() -> Result<()> {
    let _port = DEFAULT_PORT.lock().await;
    let (dir, _kubo, mut host, port) = setup(Package::Source).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");

    // Both core-module and complete-component WAT are opaque inputs to the driver.
    let mut core_output = None;
    for (label, wat) in [("core", WAT_CORE), ("component", WAT_COMPONENT)] {
        let path = home.join(format!("{label}.wat"));
        fs::write(&path, wat)?;
        fs::write(work.join("hello.wasm"), ORIGINAL)?;
        let out = timeout(
            LIMIT,
            compile(&home, &port)
                .args([
                    "--from-wat",
                    path.to_str().context("wat path")?,
                    "-o",
                    "hello.wasm",
                ])
                .output(),
        )
        .await??;
        ensure!(
            out.status.success() && out.stdout.is_empty() && out.stderr.is_empty(),
            "{label} WAT file compile failed: {} stdout={} stderr={}",
            out.status,
            out.stdout.len(),
            String::from_utf8_lossy(&out.stderr)
        );
        let bytes = fs::read(work.join("hello.wasm"))?;
        validate_component(&bytes)?;
        ensure!(
            bytes != ORIGINAL
                && fs::read(work.join("hello.wasm"))? == bytes
                && fs::read_dir(&work)?.count() == 2
        );
        eprintln!(
            "installed {label} WAT file bytes={} cid={} sha256={}",
            bytes.len(),
            cell::routing_key::derive(&bytes),
            hex::encode(Sha256::digest(&bytes))
        );
        if label == "core" {
            core_output = Some(bytes.clone());
        }

        // Binary stdout via stdin matches file output and leaves destination untouched.
        fs::write(work.join("hello.wasm"), ORIGINAL)?;
        let stdout = wat_stdin(&home, &port, wat, None).await?;
        ensure!(
            stdout.status.success() && stdout.stdout == bytes && stdout.stderr.is_empty(),
            "{label} WAT stdin binary stdout mismatch: {} stdout={} stderr={}",
            stdout.status,
            stdout.stdout.len(),
            String::from_utf8_lossy(&stdout.stderr)
        );
        ensure!(
            fs::read(work.join("hello.wasm"))? == ORIGINAL && fs::read_dir(&work)?.count() == 2
        );

        // Stdin to -o matches file output atomically.
        let file_out = wat_stdin(&home, &port, wat, Some("hello.wasm")).await?;
        ensure!(
            file_out.status.success() && file_out.stdout.is_empty() && file_out.stderr.is_empty(),
            "{label} WAT stdin file output mismatch: {} stdout={} stderr={}",
            file_out.status,
            file_out.stdout.len(),
            String::from_utf8_lossy(&file_out.stderr)
        );
        ensure!(fs::read(work.join("hello.wasm"))? == bytes && fs::read_dir(&work)?.count() == 2);
        eprintln!("installed {label} WAT stdin matches file and binary stdout");
    }

    // Malformed WAT stays bounded on stderr, does not warn, and preserves -o.
    let malformed = home.join("malformed.wat");
    fs::write(&malformed, b"(component")?;
    fs::write(work.join("hello.wasm"), ORIGINAL)?;
    let bad = timeout(
        LIMIT,
        compile(&home, &port)
            .args([
                "--from-wat",
                malformed.to_str().context("malformed path")?,
                "-o",
                "hello.wasm",
            ])
            .output(),
    )
    .await??;
    let bad_text = String::from_utf8_lossy(&bad.stderr);
    ensure!(
        !bad.status.success()
            && bad.stdout.is_empty()
            && bad_text.contains("WAT compilation failed")
            && bad_text.contains("cleanup Confirmed")
            && !bad_text.contains("Warning:")
            && bad_text.len() < 4096,
        "unexpected malformed WAT result: {} stdout={} stderr={bad_text}",
        bad.status,
        bad.stdout.len()
    );
    preserved(&home, &bad, "WAT compilation failed", ORIGINAL)?;
    eprintln!("malformed WAT stderr={bad_text}");

    // Oversized file and stdin are rejected before dispatch and preserve -o.
    let oversized = home.join("oversized.wat");
    fs::File::create(&oversized)?.set_len(cell::sched::MAX_COMPONENT_BYTES as u64 + 1)?;
    let oversized_stdin = vec![0u8; cell::sched::MAX_COMPONENT_BYTES + 1];
    for (label, result) in [
        (
            "file",
            timeout(
                LIMIT,
                compile(&home, &port)
                    .args([
                        "--from-wat",
                        oversized.to_str().context("oversized path")?,
                        "-o",
                        "hello.wasm",
                    ])
                    .output(),
            )
            .await??,
        ),
        (
            "stdin",
            wat_stdin(&home, &port, &oversized_stdin, Some("hello.wasm")).await?,
        ),
    ] {
        let text = String::from_utf8_lossy(&result.stderr);
        let limit = cell::sched::MAX_COMPONENT_BYTES;
        let reason = format!("exceeds {limit} bytes");
        ensure!(
            result.status.code() == Some(1)
                && result.stdout.is_empty()
                && text.contains(&reason)
                && !text.contains("Warning:"),
            "oversized WAT {label} mismatch: {} stdout={} stderr={text}",
            result.status,
            result.stdout.len()
        );
        preserved(&home, &result, &reason, ORIGINAL)?;
    }
    eprintln!("oversized WAT file and stdin rejected before dispatch");

    // Pre-send cancellation preserves the destination and emits no warning.
    cancel_wat_input(&home, &port, ORIGINAL).await?;
    eprintln!("WAT pre-send cancellation preserved destination without warning");

    // Compilation grants no execution authority: a separate run attempt is refused.
    let core_output = core_output.context("missing core WAT output")?;
    fs::write(work.join("hello.wasm"), &core_output)?;
    let run = run_operands(&home, &["hello.wasm"], &[0x00]).await?;
    ensure!(
        !run.status.success() && run.stdout.is_empty() && !run.stderr.is_empty(),
        "WAT output unexpectedly executed without separate authorization: {} stdout={:02x?} stderr={}",
        run.status,
        run.stdout,
        String::from_utf8_lossy(&run.stderr)
    );
    ensure!(fs::read(work.join("hello.wasm"))? == core_output && fs::read_dir(&work)?.count() == 2);
    eprintln!(
        "WAT output refused without separate authorization: {}",
        String::from_utf8_lossy(&run.stderr).trim()
    );

    fs::write(work.join("hello.wasm"), ORIGINAL)?;
    host.kill().await?;
    let unavailable = timeout(
        LIMIT,
        compile(&home, &port)
            .args([
                "--from-wat",
                oversized.to_str().context("oversized path")?,
                "-o",
                "hello.wasm",
            ])
            .output(),
    )
    .await??;
    preserved(&home, &unavailable, "Host unavailable", ORIGINAL)?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires paired source policy/Host missing frontend and isolated Kubo"]
async fn wat_missing_frontend() -> Result<()> {
    let (dir, _kubo, mut host, port) = setup(Package::MissingFrontend).await?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    let source = file(&home, &port).await?;
    preserved(
        &home,
        &source,
        "session lacks installed source grant: the installed generation lacks bin/glia/frontend.wasm",
        ORIGINAL,
    )?;

    let path = home.join("route.wat");
    fs::write(&path, WAT_CORE)?;
    let out = timeout(
        LIMIT,
        compile(&home, &port)
            .args([
                "--from-wat",
                path.to_str().context("wat path")?,
                "-o",
                "hello.wasm",
            ])
            .output(),
    )
    .await??;
    ensure!(
        out.status.success() && out.stdout.is_empty() && out.stderr.is_empty(),
        "WAT compile failed without frontend: {} stdout={} stderr={}",
        out.status,
        out.stdout.len(),
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = fs::read(work.join("hello.wasm"))?;
    validate_component(&bytes)?;
    let stdout = wat_stdin(&home, &port, WAT_CORE, None).await?;
    ensure!(
        stdout.status.success() && stdout.stdout == bytes && stdout.stderr.is_empty(),
        "WAT stdin mismatch without frontend: {} stdout={} stderr={}",
        stdout.status,
        stdout.stdout.len(),
        String::from_utf8_lossy(&stdout.stderr)
    );
    ensure!(fs::read_dir(&work)?.count() == 2);
    eprintln!("WAT succeeded without installed frontend while source missing-frontend was denied");
    host.kill().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated Kubo and disposable signed owner/source-policy installations with omitted roles"]
async fn wat_grant_denials() -> Result<()> {
    const UNCERTAINTY: &str =
        "Warning: The compiler process may still be running; cleanup could not be confirmed.";
    for package in [
        Package::Owner,
        Package::MissingDriver,
        Package::MissingAssembler,
    ] {
        let (dir, _kubo, mut host, port, admin) = setup_admin(package).await?;
        let home = dir.path().canonicalize()?;
        let input = home.join("input.wat");
        fs::write(&input, WAT_CORE)?;
        let missing = omitted_tool(package);
        let expected = match missing {
            None => "session lacks installed WAT grant".to_owned(),
            Some(path) => {
                format!("session lacks installed WAT grant: the installed generation lacks {path}")
            }
        };
        let http = reqwest::Client::builder().no_proxy().build()?;
        let before = scrape_metrics(&http, admin).await?;
        let denied = timeout(
            LIMIT,
            compile(&home, &port)
                .args([
                    "--from-wat",
                    input.to_str().context("input path")?,
                    "-o",
                    "hello.wasm",
                ])
                .output(),
        )
        .await??;
        let after = scrape_metrics(&http, admin).await?;
        assert_no_compiler_process(&before, &after, "withheld WAT invocation")?;
        preserved(&home, &denied, &expected, ORIGINAL)?;
        let stderr = String::from_utf8_lossy(&denied.stderr);
        ensure!(
            !stderr.contains("remote exception") && !stderr.contains("Failed:"),
            "{stderr}"
        );
        if missing.is_none() {
            ensure!(
                stderr.contains(&format!(
                    "Error: compilation failed before driver (exit unknown, cleanup NotDispatched): {expected}"
                )),
                "{stderr}"
            );
            ensure!(!stderr.contains("Warning:"), "{stderr}");
            for role in [DRIVER, FRONTEND, ASSEMBLER] {
                ensure!(!stderr.contains(role), "inventory disclosure: {stderr}");
            }
            ensure!(
                !stderr.contains("the installed generation lacks"),
                "{stderr}"
            );
        } else {
            ensure!(
                stderr.contains(&format!("Error: {expected}\n{UNCERTAINTY}")),
                "{stderr}"
            );
            for forbidden in [
                "before driver",
                "without a confirmed driver process",
                "exit unknown",
                "cleanup Unconfirmed",
                "compilation failed",
            ] {
                ensure!(!stderr.contains(forbidden), "{forbidden}: {stderr}");
            }
            for role in [DRIVER, FRONTEND, ASSEMBLER] {
                if Some(role) != missing {
                    ensure!(!stderr.contains(role), "unexpected role {role}: {stderr}");
                }
            }
            ensure!(
                stderr.contains(": the installed generation lacks"),
                "{stderr}"
            );
        }

        let repeated = timeout(
            LIMIT,
            compile(&home, &port)
                .args([
                    "--from-wat",
                    input.to_str().context("input path")?,
                    "-o",
                    "hello.wasm",
                ])
                .output(),
        )
        .await??;
        let repeated_metrics = scrape_metrics(&http, admin).await?;
        assert_no_compiler_process(
            &after,
            &repeated_metrics,
            "repeated withheld WAT invocation",
        )?;
        preserved(&home, &repeated, &expected, ORIGINAL)?;

        host.kill().await?;
        let unavailable = timeout(
            LIMIT,
            compile(&home, &port)
                .args([
                    "--from-wat",
                    input.to_str().context("input path")?,
                    "-o",
                    "hello.wasm",
                ])
                .output(),
        )
        .await??;
        preserved(&home, &unavailable, "Host unavailable", ORIGINAL)?;
        eprintln!("withheld WAT {package:?} preserved destination with bounded denial");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the stock production package, paired Host pins and isolated Kubo"]
async fn production_stock_package() -> Result<()> {
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let source = tempfile::tempdir()?;
    let source_home = source.path().canonicalize()?;
    let descriptor = install_with(&source_home, &kubo, Package::Production, &[]).await?;
    let work = source_home.join("work");
    fs::create_dir(&work)?;
    fs::write(
        work.join("imports.glia"),
        b"let answer = Left::step (Right::step 40)\n\
          let main () =\n\
            if answer == 42 then perform IO::write_string \"42\"\n\
            else perform IO::write_string \"other\"\n",
    )?;
    let (mut host, port, _admin) =
        boot_admin(&source_home, &kubo, &descriptor, Package::Production).await?;
    let compiled = timeout(
        LIMIT,
        compile(&source_home, &port)
            .args(["imports.glia", "-o", "imports.wasm"])
            .output(),
    )
    .await??;
    ensure!(
        compiled.status.success() && compiled.stdout.is_empty() && compiled.stderr.is_empty(),
        "stock compilation failed: {} {}",
        compiled.status,
        String::from_utf8_lossy(&compiled.stderr)
    );
    let bytes = fs::read(work.join("imports.wasm"))?;
    validate_component(&bytes)?;
    eprintln!(
        "stock package compiled imported modules bytes={} cid={}",
        bytes.len(),
        cell::routing_key::derive(&bytes)
    );
    host.kill().await?;

    // Execute the compiled artifact on an installation without source modules.
    let owner = tempfile::tempdir()?;
    let owner_home = owner.path().canonicalize()?;
    let owner_descriptor = install_with(&owner_home, &kubo, Package::Owner, &[]).await?;
    ensure!(!owner_home.join(".ww/fhs/lib/glia/stdlib").try_exists()?);
    let owner_work = owner_home.join("work");
    fs::create_dir(&owner_work)?;
    fs::write(owner_work.join("imports.wasm"), &bytes)?;
    let (mut owner_host, owner_port, _) =
        boot_admin(&owner_home, &kubo, &owner_descriptor, Package::Owner).await?;
    let ran = timeout(
        LIMIT,
        cli(&owner_home)
            .args(["run", "--port", &owner_port, "imports.wasm"])
            .output(),
    )
    .await??;
    ensure!(
        ran.status.success() && ran.stdout == b"42" && ran.stderr.is_empty(),
        "stock artifact execution failed: {} stdout={:?} stderr={}",
        ran.status,
        ran.stdout,
        String::from_utf8_lossy(&ran.stderr)
    );
    owner_host.kill().await?;
    eprintln!("stock compiled artifact executed without source modules: stdout=42");
    Ok(())
}

#[tokio::test]
#[ignore = "requires the stock production package with a missing frontend and paired Host pins"]
async fn production_missing_frontend() -> Result<()> {
    withheld(Package::ProductionMissingFrontend).await
}
