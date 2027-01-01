//! Local or authenticated Host OCI acquisition. Acquires bytes only; grants
//! no preparation or execution authority.
use crate::auth_cmd::{interruptible, LocalHost};
use anyhow::{anyhow, ensure, Context, Result};
use std::path::PathBuf;
use ww::oci_images::{self, AcquireOptions, Reference};

#[derive(clap::Args)]
#[command(override_usage = "ww pull [--host <HOST>] --container <REFERENCE>")]
pub(super) struct PullArgs {
    /// Authenticated Host selection for acquisition through its Terminal.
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

enum PullSource {
    Registry(String),
    Ipfs(cid::Cid),
}

fn remote_source(input: &str, parsed: &Reference) -> PullSource {
    match parsed {
        Reference::Registry(_) => PullSource::Registry(input.to_owned()),
        Reference::Ipfs(cid) => PullSource::Ipfs(*cid),
    }
}

impl PullArgs {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.container,
            "ww pull requires --container; no other content types are available"
        );
        ensure!(
            self.host.host.is_some() || self.host.port.get() == 2025,
            "--port requires --host; omit --port for local acquisition"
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
        if self.host.host.is_some() {
            let source = remote_source(&self.reference, &reference);
            return self.run_remote(source).await;
        }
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

struct RemoteReport {
    reference: String,
    manifest_digest: String,
    platform: String,
    downloaded_bytes: u64,
    reused_bytes: u64,
}

async fn fetch_remote(
    store: &ww::system_capnp::container_store::Client,
    source: &PullSource,
) -> Result<RemoteReport> {
    let mut request = store.acquire_request();
    {
        let mut params = request.get();
        params.set_platform("linux/arm64");
        match source {
            PullSource::Registry(reference) => {
                params.init_source().set_registry(reference);
            }
            PullSource::Ipfs(cid) => {
                let bytes = cid.to_bytes();
                params.init_source().set_ipfs(&bytes);
            }
        }
    }
    let response = request
        .send()
        .promise
        .await
        .context("Host refused container acquisition")?;
    let acquisition = response.get()?.get_acquisition()?;
    let wire = acquisition.get_image()?;
    let image = native_oci::ContainerImage::from_wire(
        wire.get_manifest()?,
        wire.get_platform()?.to_str()?,
    )?;
    let manifest = image.manifest();
    Ok(RemoteReport {
        reference: acquisition.get_reference()?.to_str()?.to_owned(),
        manifest_digest: format!("sha256:{}", hex::encode(&manifest.to_bytes()[4..])),
        platform: image.platform().to_owned(),
        downloaded_bytes: acquisition.get_downloaded_bytes(),
        reused_bytes: acquisition.get_reused_bytes(),
    })
}

impl PullArgs {
    async fn run_remote(self, source: PullSource) -> Result<()> {
        let host = self.host.clone();
        host.with_session(tokio::signal::ctrl_c(), async move |session| {
            ensure!(
                session.grant.has_container_store(),
                "acquisition denied: authenticated session lacks ContainerStore"
            );
            let store = session.grant.get_container_store()?;
            let report = interruptible(session.interrupt, fetch_remote(&store, &source))
                .await
                .context("container acquisition not dispatched")?;
            println!("Pulled: {}", report.reference);
            println!("Manifest: {}", report.manifest_digest);
            println!("Platform: {}", report.platform);
            println!("Downloaded: {} bytes", report.downloaded_bytes);
            println!("Reused: {} bytes", report.reused_bytes);
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::{oci_images, Reference};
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
        assert!(remote.validate().is_ok());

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

        let parsed = Reference::parse("rust:bookworm", oci_images::DEFAULT_REGISTRY).unwrap();
        assert!(matches!(
            super::remote_source("rust:bookworm", &parsed),
            super::PullSource::Registry(reference) if reference == "rust:bookworm"
        ));
    }

    struct StoreStub;

    impl ww::system_capnp::container_store::Server for StoreStub {
        async fn acquire(
            self: capnp::capability::Rc<Self>,
            params: ww::system_capnp::container_store::AcquireParams,
            mut results: ww::system_capnp::container_store::AcquireResults,
        ) -> capnp::Result<()> {
            let params = params.get()?;
            assert_eq!(params.get_platform()?.to_str()?, "linux/arm64");
            match params.get_source()?.which()? {
                ww::system_capnp::container_source::Registry(reference) => {
                    assert_eq!(reference?.to_str()?, "rust:bookworm");
                }
                ww::system_capnp::container_source::Ipfs(cid) => {
                    assert_eq!(cid?.len(), 36);
                }
            }
            let digest = format!("sha256:{}", "11".repeat(32));
            let image = native_oci::ContainerImage::from_digest(&digest, "linux/arm64")
                .map_err(|error| capnp::Error::failed(error.to_string()))?;
            let mut out = results.get().init_acquisition();
            let mut wire = out.reborrow().init_image();
            wire.set_manifest(&image.manifest().to_bytes());
            wire.set_platform("linux/arm64");
            out.set_reference("docker.io/library/rust@sha256:2222");
            out.set_downloaded_bytes(123);
            out.set_reused_bytes(45);
            Ok(())
        }
    }

    #[tokio::test]
    async fn remote_pull_uses_container_store_contract() {
        let store: ww::system_capnp::container_store::Client = capnp_rpc::new_client(StoreStub);
        let report = super::fetch_remote(
            &store,
            &super::PullSource::Registry("rust:bookworm".to_owned()),
        )
        .await
        .unwrap();
        assert_eq!(report.reference, "docker.io/library/rust@sha256:2222");
        assert_eq!(
            report.manifest_digest,
            format!("sha256:{}", "11".repeat(32))
        );
        assert_eq!(report.platform, "linux/arm64");
        assert_eq!(report.downloaded_bytes, 123);
        assert_eq!(report.reused_bytes, 45);

        let cid = cid::Cid::try_from("bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354")
            .unwrap();
        super::fetch_remote(&store, &super::PullSource::Ipfs(cid))
            .await
            .unwrap();
    }
}
