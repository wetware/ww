//! Local OCI acquisition into a private layout. No Host login or execution.
use crate::auth_cmd::LocalHost;
use anyhow::{anyhow, ensure, Context, Result};
use std::path::PathBuf;
use ww::oci_images::{self, AcquireOptions, Reference};

#[derive(clap::Args)]
#[command(override_usage = "ww pull [--host <HOST>] --container <REFERENCE>")]
pub(super) struct PullArgs {
    /// Host selection reserved for future remote acquisition through its Terminal.
    #[command(flatten)]
    host: LocalHost,
    /// Acquire an OCI container image reference.
    #[arg(long)]
    container: bool,
    /// Registry reference or /ipfs/<cid> OCI layout reference.
    #[arg(required = true, value_name = "REFERENCE")]
    reference: String,
}

fn env_value(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => {
            let value = value.trim();
            Ok((!value.is_empty()).then(|| value.to_owned()))
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(anyhow!("{name}: {error}")),
    }
}

impl PullArgs {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.container,
            "ww pull requires --container; no other content types are available"
        );
        ensure!(
            self.host.host.is_none(),
            "remote Host acquisition is not available yet; omit --host to acquire into the local OCI layout"
        );
        ensure!(
            self.host.port.get() == 2025,
            "--port selects a Host; remote Host acquisition is not available yet"
        );
        Ok(())
    }

    pub(super) async fn run(self) -> Result<()> {
        self.validate()?;
        let options = AcquireOptions {
            default_registry: env_value("WW_DEFAULT_REGISTRY")?
                .unwrap_or_else(|| oci_images::DEFAULT_REGISTRY.to_owned()),
            endpoint: env_value("WW_REGISTRY_ENDPOINT")?,
        };
        let reference = Reference::parse(&self.reference, &options.default_registry)?;
        let layout = match std::env::var_os("WW_OCI_LAYOUT") {
            Some(value) if !value.is_empty() => {
                let path = PathBuf::from(value);
                ensure!(path.is_absolute(), "WW_OCI_LAYOUT must be absolute");
                path
            }
            _ => {
                let home = PathBuf::from(
                    std::env::var_os("HOME").context("set HOME to locate ~/.ww/oci")?,
                );
                oci_images::local_layout(&home)?
            }
        };
        let report = match reference {
            Reference::Registry(_) => {
                let input = self.reference;
                let layout = layout.clone();
                tokio::task::spawn_blocking(move || {
                    oci_images::acquire_local(&input, &layout, &options)
                })
                .await
                .context("OCI acquisition worker failed")??
            }
            Reference::Ipfs(cid) => {
                oci_images::acquire_ipfs(&cid, &layout, &self.host.ipfs_url).await?
            }
        };
        println!("Pulled: {}", report.reference);
        println!("Manifest: {}", report.manifest_digest);
        println!("Platform: {}", report.platform);
        println!("Layout: {}", report.layout.display());
        println!("Downloaded: {} bytes", report.downloaded_bytes);
        println!("Reused: {} bytes", report.reused_bytes);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    fn parse(args: &[&str]) -> super::PullArgs {
        let cli = crate::Cli::try_parse_from(args).unwrap();
        let crate::Commands::Pull(args) = cli.command else {
            panic!("expected pull");
        };
        args
    }

    #[test]
    fn pull_accepts_ratified_container_syntax_and_host_selection() {
        let local = parse(&["ww", "pull", "--container", "rust:bookworm"]);
        assert!(local.container);
        assert_eq!(local.reference, "rust:bookworm");
        assert!(local.validate().is_ok());

        let remote = parse(&[
            "ww",
            "pull",
            "--host",
            "mikel",
            "--container",
            "rust:bookworm",
        ]);
        assert_eq!(remote.host.host.as_deref(), Some("mikel"));
        assert!(remote
            .validate()
            .unwrap_err()
            .to_string()
            .contains("remote Host"));

        let ipfs = parse(&[
            "ww",
            "pull",
            "--container",
            "/ipfs/bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354",
        ]);
        assert!(ipfs.validate().is_ok());
    }

    #[test]
    fn pull_requires_container_and_rejects_other_content_flags() {
        let missing = parse(&["ww", "pull", "rust:bookworm"]);
        assert!(missing
            .validate()
            .unwrap_err()
            .to_string()
            .contains("requires --container"));
        for flag in ["--wasm", "--glia"] {
            assert!(crate::Cli::try_parse_from([
                "ww",
                "pull",
                "--container",
                flag,
                "rust:bookworm",
            ])
            .is_err());
        }
        let port = parse(&[
            "ww",
            "pull",
            "--port",
            "2026",
            "--container",
            "rust:bookworm",
        ]);
        assert!(port.validate().unwrap_err().to_string().contains("--port"));
    }
}
