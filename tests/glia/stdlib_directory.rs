//! Installed qualification for ordinary Cell directory enumeration through the
//! Host-supplied effective FHS standard-library directory. The signed frontend
//! probe receives `WW_GLIA_STDLIB=/ipfs/<effective-dir-cid>` and enumerates it
//! with `std::fs::read_dir`; overlay replacement and whiteout behavior are
//! observed through the same Host generation path.
use super::glia_cli::{boot_host, cli, install_with, Package};
use super::isolated_kubo::Kubo;
use anyhow::{ensure, Context, Result};
use release::descriptor::Descriptor;
use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::Duration;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(90);

impl Kubo {
    pub(super) fn put_whiteout(&self, paths: &[&str]) -> Result<String> {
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

    pub(super) async fn resolve_stdlib(&self, root: cid::Cid) -> Result<String> {
        let client = ipfs::HttpClient::new(self.url.clone());
        let components = ["lib".to_owned(), "glia".to_owned(), "stdlib".to_owned()];
        match cell::image::select_executable(&client, root, &components).await? {
            cell::image::ExecutableSelection::Directory(cid) => Ok(cid.to_string()),
            _ => anyhow::bail!("effective stdlib path is not a directory"),
        }
    }
}

struct Host {
    child: tokio::process::Child,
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
        let (child, port, _, root) =
            boot_host(home, kubo, descriptor, Package::StdlibProbe, mounts).await?;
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
        let stdlib = timeout(Duration::from_secs(20), kubo.resolve_stdlib(self.root))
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

    let alpha = home.join("alpha.glia");
    let removed = home.join("removed.glia");
    fs::write(&alpha, "pub let baseline = 1\n")?;
    fs::write(&removed, "pub let removed = 1\n")?;
    let descriptor = install_with(
        &home,
        &kubo,
        Package::StdlibProbe,
        &[
            (
                "bin/glia/frontend.wasm",
                Path::new("target/glia/stdlib-probe.wasm"),
            ),
            ("lib/glia/stdlib/alpha.glia", &alpha),
            ("lib/glia/stdlib/removed.glia", &removed),
        ],
    )
    .await?;
    let work = home.join("work");
    fs::create_dir(&work)?;
    fs::write(work.join("hello.glia"), b"let main () = ()\n")?;

    let baseline = Host::boot(&home, &kubo, &descriptor, &[]).await?;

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
    fs::write(stdlib.join("alpha.glia"), "pub let overlaid = 1\n")?;
    fs::write(stdlib.join("added.glia"), "let added = 1\n")?;
    let overlay_mount = overlay
        .canonicalize()?
        .to_str()
        .context("overlay path")?
        .to_owned();

    let overlaid = Host::boot(
        &home,
        &kubo,
        &descriptor,
        std::slice::from_ref(&overlay_mount),
    )
    .await?;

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
    let masked = Host::boot(
        &home,
        &kubo,
        &descriptor,
        &[overlay_mount, format!("/ipfs/{whiteout}")],
    )
    .await?;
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
