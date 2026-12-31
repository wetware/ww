//! Installed qualification for executable command imports. The signed source
//! policy launches the real compiler Cells with the Host-supplied effective
//! FHS standard-library directory. Compiled artifacts are then executed on a
//! separate owner-policy installation without source modules or compiler
//! authorization.
use super::glia_cli::{boot_host, cli, install_with, Package};
use super::isolated_kubo::Kubo;
use anyhow::{ensure, Context, Result};
use release::descriptor::Descriptor;
use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::Duration;
use tokio::process::Child;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(90);
const BASE: &str = include_str!("../../glia/frontend/tests/fixtures/imports/Base.glia");
const LEFT: &str = include_str!("../../glia/frontend/tests/fixtures/imports/Left.glia");
const RIGHT: &str = include_str!("../../glia/frontend/tests/fixtures/imports/Right.glia");
// Command initializers run once in source order before main, around the
// diamond computation; duplicate or reordered initialization changes stdout.
const MAIN: &str = r#"let _ = base::emit base::label
let answer = left::step (right::step 40)
let _ = base::emit "Q"
let main () =
  if answer == 42 then perform IO::write_string "42"
  else if answer == 44 then perform IO::write_string "44"
  else perform IO::write_string "other"
"#;

// FHS paths allow ASCII lowercase only, so the installed fixture modules use
// lowercase names while preserving Belmopan's linked 42/44 computation.
fn installed(source: &str) -> String {
    source
        .replace("Base::", "base::")
        .replace("Left::", "left::")
        .replace("Right::", "right::")
}

fn base_module(offset: &str, label: &str) -> String {
    let source = installed(BASE).replace("let offset = 1", &format!("let offset = {offset}"));
    format!(
        "{source}pub let emit text = perform IO::write_string text\npub let label = {label:?}\n"
    )
}

struct Host {
    child: Child,
    port: String,
    root: cid::Cid,
}

impl Host {
    async fn boot(
        home: &Path,
        kubo: &Kubo,
        descriptor: &Descriptor,
        mounts: &[String],
    ) -> Result<Self> {
        let (child, port, _, root) = boot_host(home, kubo, descriptor, None, mounts).await?;
        Ok(Self { child, port, root })
    }

    async fn stop(mut self) -> Result<()> {
        self.child.kill().await?;
        Ok(())
    }
}

fn write_module(path: &Path, source: &str) -> Result<()> {
    fs::write(path, source).with_context(|| format!("write {}", path.display()))
}

async fn compile(home: &Path, host: &Host, input: &str, output: &str) -> Result<Output> {
    Ok(timeout(
        LIMIT,
        cli(home)
            .args(["glia", "compile", "--port", &host.port, input, "-o", output])
            .output(),
    )
    .await??)
}

async fn compile_ok(home: &Path, host: &Host, input: &str, output: &str) -> Result<Vec<u8>> {
    let result = compile(home, host, input, output).await?;
    ensure!(
        result.status.success() && result.stdout.is_empty() && result.stderr.is_empty(),
        "compile {input} failed: {} stdout={} stderr={}",
        result.status,
        result.stdout.len(),
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = fs::read(home.join("work").join(output))?;
    ensure!(
        !bytes.is_empty() && wasmparser::Parser::is_component(&bytes),
        "compile {input} produced an invalid component"
    );
    Ok(bytes)
}

async fn compile_fail(home: &Path, host: &Host, source: &str) -> Result<String> {
    let name = "rejected.glia";
    fs::write(home.join("work").join(name), source)?;
    let result = compile(home, host, name, "rejected.wasm").await?;
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    ensure!(
        !result.status.success() && result.stdout.is_empty() && !stderr.is_empty(),
        "unexpected rejection result: {} stdout={} stderr={stderr}",
        result.status,
        result.stdout.len()
    );
    ensure!(
        !stderr.contains("Warning: The compiler process") && !stderr.contains("remote exception"),
        "unexpected rejection diagnostic: {stderr}"
    );
    ensure!(
        !home.join("work/rejected.wasm").try_exists()?,
        "failed compilation left rejected.wasm"
    );
    Ok(stderr)
}

async fn run_artifact(home: &Path, host: &Host, artifact: &str) -> Result<Output> {
    Ok(timeout(
        LIMIT,
        cli(home)
            .args(["run", "--port", &host.port, artifact])
            .output(),
    )
    .await??)
}

fn expect_output(result: &Output, label: &str, expected: &[u8]) -> Result<()> {
    ensure!(
        result.status.success() && result.stdout == expected && result.stderr.is_empty(),
        "{label}: {} stdout={:02x?} stderr={}",
        result.status,
        result.stdout,
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

async fn no_stdlib_directory(kubo: &Kubo, root: cid::Cid) -> Result<()> {
    let client = ipfs::HttpClient::new(kubo.url.clone());
    let components = ["lib".to_owned(), "glia".to_owned(), "stdlib".to_owned()];
    let selection = cell::image::select_executable(&client, root, &components).await?;
    ensure!(
        matches!(selection, cell::image::ExecutableSelection::Missing),
        "owner installation unexpectedly contains standard-library sources"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated Kubo, built source policy and compiler Cells with matching digests"]
async fn installed_command_imports_pin_each_concurrent_host() -> Result<()> {
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let mut hosts = Vec::new();
    for name in ["first", "second"] {
        let home = root.join(name);
        fs::create_dir_all(home.join("work"))?;
        let descriptor = install_with(&home, &kubo, Package::Source, &[]).await?;
        let host = Host::boot(
            &home,
            &kubo,
            &descriptor,
            &["--discover".into(), "off".into()],
        )
        .await?;
        let key = home.join(".ww/identity");
        let owner = ww::keys::load(key.to_str().context("identity path")?)?;
        let pin = ww::keys::to_libp2p(&owner)?.public().to_peer_id();
        hosts.push((home, host, pin));
    }

    // TCP listeners can share a fixed port on macOS. Exercise both live
    // installations without depending on which listener the OS would select.
    let (a, b) = (&hosts[0], &hosts[1]);
    for ((home, own, pin), (_, other, received)) in [(a, b), (b, a)] {
        ensure!(own.port != other.port && pin != received);
        for target in [other, own] {
            let result = timeout(
                LIMIT,
                cli(home)
                    .args(["auth", "check", "--port", &target.port])
                    .output(),
            )
            .await??;
            let stderr = String::from_utf8_lossy(&result.stderr);
            if target.port == own.port {
                ensure!(result.status.success(), "login failed: {stderr}");
            } else {
                ensure!(
                    result.status.code() == Some(1)
                        && result.stdout.is_empty()
                        && stderr.contains(&format!(
                            "Host identity mismatch. Expected {pin}, received {received}."
                        )),
                    "wrong-port login returned {}: {stderr}",
                    result.status
                );
            }
        }
    }
    for (_, host, _) in hosts {
        host.stop().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated Kubo, built source/owner policies and compiler Cells with matching digests"]
async fn installed_command_imports_compile_and_execute_without_source_modules() -> Result<()> {
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let fixture = home.join("fixtures");
    fs::create_dir(&fixture)?;

    let base = fixture.join("base.glia");
    let left = fixture.join("left.glia");
    let right = fixture.join("right.glia");
    let broken = fixture.join("broken.glia");
    let dangling = fixture.join("dangling.glia");
    let removed = fixture.join("removed.glia");
    write_module(&base, &base_module("1", "B"))?;
    write_module(&left, &installed(LEFT))?;
    write_module(&right, &installed(RIGHT))?;
    write_module(&broken, "let value = ")?;
    write_module(&dangling, "pub let value = absent::value\n")?;
    write_module(&removed, "pub let value = \"removed\"\n")?;

    let descriptor = install_with(
        &home,
        &kubo,
        Package::Source,
        &[
            ("lib/glia/stdlib/base.glia", &base),
            ("lib/glia/stdlib/left.glia", &left),
            ("lib/glia/stdlib/right.glia", &right),
            ("lib/glia/stdlib/broken.glia", &broken),
            ("lib/glia/stdlib/dangling.glia", &dangling),
            ("lib/glia/stdlib/removed.glia", &removed),
        ],
    )
    .await?;
    let work = home.join("work");
    fs::create_dir(&work)?;
    fs::write(work.join("main.glia"), MAIN)?;

    // The complete fixture compiles with unreferenced malformed and broken
    // modules present: only the referenced transitive closure is loaded.
    let baseline = Host::boot(&home, &kubo, &descriptor, &[]).await?;
    let baseline_stdlib = kubo.resolve_stdlib(baseline.root).await?;
    let baseline_bytes = compile_ok(&home, &baseline, "main.glia", "baseline.wasm").await?;

    let missing = compile_fail(
        &home,
        &baseline,
        "let main () = let _ = missing::value in ()\n",
    )
    .await?;
    ensure!(
        missing.contains("frontend revision 1 check Unsupported"),
        "direct missing module diagnostic: {missing}"
    );
    let unresolved = compile_fail(&home, &baseline, "let main () = let _ = absent in ()\n").await?;
    ensure!(
        unresolved.contains("frontend revision 1 check Unresolved"),
        "unresolved local dependency diagnostic: {unresolved}"
    );
    let transitive = compile_fail(
        &home,
        &baseline,
        "let main () = let _ = dangling::value in ()\n",
    )
    .await?;
    ensure!(
        transitive.contains("frontend module lib/glia/stdlib/dangling.glia check Unsupported"),
        "missing transitive dependency diagnostic: {transitive}"
    );
    let malformed = compile_fail(
        &home,
        &baseline,
        "let main () = let _ = broken::value in ()\n",
    )
    .await?;
    ensure!(
        malformed.contains("frontend module lib/glia/stdlib/broken.glia parse Syntax"),
        "malformed dependency diagnostic: {malformed}"
    );

    // Compilation itself does not grant execution authority on the source Host.
    let denied = run_artifact(&home, &baseline, "baseline.wasm").await?;
    ensure!(
        !denied.status.success() && denied.stdout.is_empty() && !denied.stderr.is_empty(),
        "source installation unexpectedly executed its compiled artifact"
    );
    let stderr = String::from_utf8_lossy(&denied.stderr);
    if option_env!("WW_GLIA_RUN_ACCEPTED").is_none() {
        ensure!(
            stderr.contains("session lacks execution authority"),
            "source execution denial: {stderr}"
        );
    } else {
        ensure!(
            stderr.contains("accepted program unavailable"),
            "accepted source execution denial: {stderr}"
        );
    }
    baseline.stop().await?;

    // Overlay replacement and a whiteout compose into one effective library.
    // The unrelated added module and unrelated malformed module stay harmless.
    let overlay = dir.path().join("overlay");
    let overlay_stdlib = overlay.join("lib/glia/stdlib");
    fs::create_dir_all(&overlay_stdlib)?;
    write_module(&overlay_stdlib.join("base.glia"), &base_module("2", "O"))?;
    write_module(&overlay_stdlib.join("unused.glia"), "pub let value = 7\n")?;
    fs::create_dir(overlay_stdlib.join("unreadable.glia"))?;
    let overlay_mount = overlay
        .canonicalize()?
        .to_str()
        .context("overlay path")?
        .to_owned();
    let whiteout = kubo.put_whiteout(&["/lib/glia/stdlib/removed.glia"])?;
    let mixed = Host::boot(
        &home,
        &kubo,
        &descriptor,
        &[overlay_mount, format!("/ipfs/{whiteout}")],
    )
    .await?;
    let overlay_stdlib_cid = kubo.resolve_stdlib(mixed.root).await?;
    ensure!(
        overlay_stdlib_cid != baseline_stdlib,
        "overlay and whiteout did not change the effective library CID"
    );
    fs::write(work.join("main.glia"), MAIN)?;
    let overlay_bytes = compile_ok(&home, &mixed, "main.glia", "overlay.wasm").await?;

    let unreadable = compile_fail(
        &home,
        &mixed,
        "let main () = let _ = unreadable::value in ()\n",
    )
    .await?;
    ensure!(
        unreadable.contains("frontend revision 1 source")
            && unreadable.contains("/ipfs/")
            && unreadable.contains("unreadable.glia")
            && !unreadable.contains("parse Syntax")
            && !unreadable.contains("check Unresolved"),
        "unreadable dependency diagnostic: {unreadable}"
    );
    let masked = compile_fail(
        &home,
        &mixed,
        "let main () = perform IO::write_string removed::value\n",
    )
    .await?;
    ensure!(
        masked.contains("frontend revision 1 check Unsupported"),
        "whiteout masking diagnostic: {masked}"
    );
    mixed.stop().await?;

    // Withdrawing overlay and whiteout restores the original effective library.
    let restored = Host::boot(&home, &kubo, &descriptor, &[]).await?;
    let restored_stdlib = kubo.resolve_stdlib(restored.root).await?;
    ensure!(
        restored_stdlib == baseline_stdlib,
        "withdrawing mounts did not restore the effective library CID"
    );
    let restored_bytes = compile_ok(&home, &restored, "main.glia", "restored.wasm").await?;
    ensure!(
        restored_bytes == baseline_bytes,
        "restored resolution changed the compiled baseline artifact"
    );
    fs::write(
        work.join("removed.glia"),
        "let main () = perform IO::write_string removed::value\n",
    )?;
    let removed_bytes = compile_ok(&home, &restored, "removed.glia", "removed.wasm").await?;
    restored.stop().await?;
    // Remove the source installation entirely before executing its artifacts.
    drop(dir);

    // Execute the already compiled artifacts on an independent owner-policy
    // installation with general execution authority and no source modules.
    let owner_dir = tempfile::tempdir()?;
    let owner_home = owner_dir.path().canonicalize()?;
    let owner_descriptor = install_with(&owner_home, &kubo, Package::Owner, &[]).await?;
    let owner_work = owner_home.join("work");
    fs::create_dir(&owner_work)?;
    fs::write(owner_work.join("baseline.wasm"), &baseline_bytes)?;
    fs::write(owner_work.join("overlay.wasm"), &overlay_bytes)?;
    fs::write(owner_work.join("restored.wasm"), &restored_bytes)?;
    fs::write(owner_work.join("removed.wasm"), &removed_bytes)?;
    let owner = Host::boot(&owner_home, &kubo, &owner_descriptor, &[]).await?;
    no_stdlib_directory(&kubo, owner.root).await?;

    for (artifact, expected, label) in [
        ("baseline.wasm", &b"BQ42"[..], "baseline diamond result"),
        ("overlay.wasm", &b"OQ44"[..], "overlay replacement result"),
        ("restored.wasm", &b"BQ42"[..], "restored baseline result"),
        ("removed.wasm", &b"removed"[..], "restored whiteout result"),
    ] {
        let result = run_artifact(&owner_home, &owner, artifact).await?;
        expect_output(&result, label, expected)?;
        eprintln!(
            "installed command import execution {label}: stdout={:?}",
            String::from_utf8_lossy(&result.stdout)
        );
    }
    owner.stop().await?;
    eprintln!(
        "installed effective library CIDs: baseline={baseline_stdlib} overlay_whiteout={overlay_stdlib_cid} restored={restored_stdlib}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires WW_GLIA_RUN_ACCEPTED=1 without a program pin, isolated Kubo"]
async fn installed_command_imports_run_source_with_accepted_program() -> Result<()> {
    ensure!(
        option_env!("WW_GLIA_RUN_ACCEPTED") == Some("1")
            && option_env!("WW_GLIA_PROGRAM_CID").is_none(),
        "build with single-result execution and no pinned program"
    );
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let fixture = home.join("fixtures");
    fs::create_dir(&fixture)?;
    let base = fixture.join("base.glia");
    let left = fixture.join("left.glia");
    let right = fixture.join("right.glia");
    write_module(&base, &base_module("1", "B"))?;
    write_module(&left, &installed(LEFT))?;
    write_module(&right, &installed(RIGHT))?;
    let descriptor = install_with(
        &home,
        &kubo,
        Package::Source,
        &[
            ("lib/glia/stdlib/base.glia", &base),
            ("lib/glia/stdlib/left.glia", &left),
            ("lib/glia/stdlib/right.glia", &right),
        ],
    )
    .await?;
    let work = home.join("work");
    fs::create_dir(&work)?;
    fs::write(work.join("main.glia"), MAIN)?;
    let host = Host::boot(&home, &kubo, &descriptor, &[]).await?;
    let stdlib = kubo.resolve_stdlib(host.root).await?;
    let result = timeout(
        LIMIT,
        cli(&home)
            .args(["run", "--port", &host.port, "main.glia"])
            .output(),
    )
    .await??;
    expect_output(&result, "ww run main.glia", b"BQ42")?;
    eprintln!("installed accepted run main.glia stdlib={stdlib} stdout=BQ42");
    host.stop().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated Kubo, built source/owner policies and compiler Cells with matching digests"]
async fn installed_hex_byte_without_source_modules() -> Result<()> {
    let kubo = Kubo::start().context("set WW_TEST_REQUIRE_KUBO=1")?;
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let work = home.join("work");
    fs::create_dir(&work)?;
    fs::write(
        work.join("main.glia"),
        include_str!("codecs/source/hex-byte.glia"),
    )?;
    let descriptor = install_with(
        &home,
        &kubo,
        Package::Source,
        &[(
            "lib/glia/stdlib/Hex.glia",
            Path::new("tests/glia/codecs/source/Hex.glia"),
        )],
    )
    .await?;
    let source = Host::boot(&home, &kubo, &descriptor, &[]).await?;
    let library = kubo.resolve_stdlib(source.root).await?;
    let bytes = compile_ok(&home, &source, "main.glia", "hex.wasm").await?;
    source.stop().await?;
    drop(dir);

    let owner_dir = tempfile::tempdir()?;
    let home = owner_dir.path().canonicalize()?;
    let work = home.join("work");
    fs::create_dir(&work)?;
    fs::write(work.join("hex.wasm"), &bytes)?;
    let descriptor = install_with(&home, &kubo, Package::Owner, &[]).await?;
    let owner = Host::boot(&home, &kubo, &descriptor, &[]).await?;
    no_stdlib_directory(&kubo, owner.root).await?;
    for input in [&b"\x00"[..], b"\xaf", b"\xff", b""] {
        let path = work.join("input");
        fs::write(&path, input)?;
        let result = timeout(
            LIMIT,
            cli(&home)
                .args(["run", "--port", &owner.port, "hex.wasm"])
                .stdin(fs::File::open(path)?)
                .output(),
        )
        .await??;
        expect_output(&result, "Hex byte", hex::encode(input).as_bytes())?;
    }
    owner.stop().await?;
    eprintln!("Hex library={library} component={}", bytes.len());
    Ok(())
}
