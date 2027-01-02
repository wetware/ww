//! Acquire and verify content without preparing or executing it.
use crate::auth_cmd::{interruptible, LocalHost};
use anyhow::{bail, ensure, Context, Result};
use cell::{image::ExecutableSelection, resource::ComponentSource, routing_key};
use cid::Cid;
use ipfs::cid_identity::decode_cid;
#[cfg(native_pull)]
use ww::oci_images::{self, Reference};
use ww::system_capnp::{acquisition, runtime};

#[derive(clap::Args)]
#[command(override_usage = "ww pull [--host <HOST>] [--container] <REFERENCE>")]
pub(super) struct PullArgs {
    /// Authenticate to this Host (profile, PeerID, or multiaddr with terminal /p2p).
    #[arg(long)]
    host: Option<String>,
    /// Kubo HTTP API for local IPFS acquisition or remote Host discovery.
    #[arg(long, default_value_t = LocalHost::default().ipfs_url, env = "IPFS_API", hide_env_values = true)]
    ipfs_url: String,
    /// Acquire an OCI image from a registry or /ipfs/<cid> layout. Requires native-pull.
    #[arg(long)]
    container: bool,
    /// File CID or /ipfs/<cid>[/path], or an image reference with --container.
    #[arg(required = true, value_name = "REFERENCE")]
    reference: String,
}

enum Source {
    File {
        root: Cid,
        components: Vec<String>,
    },
    #[cfg(native_pull)]
    Container(Container),
}

#[cfg(native_pull)]
enum Container {
    Registry(String),
    Layout(Cid),
}

impl PullArgs {
    fn source(&self) -> Result<Source> {
        if self.container {
            #[cfg(not(native_pull))]
            bail!("container acquisition is unavailable in this build");
            #[cfg(native_pull)]
            return Ok(Source::Container(
                match Reference::parse(&self.reference, oci_images::DEFAULT_REGISTRY)? {
                    // Preserve short names for the selected Host's default registry.
                    Reference::Registry(_) => Container::Registry(self.reference.clone()),
                    Reference::Ipfs(cid) => Container::Layout(cid),
                },
            ));
        }
        let ComponentSource::Immutable { root, components } =
            cell::resource::classify_operand(&self.reference)?
        else {
            bail!("expected a file CID or /ipfs/<cid>[/path]. Use --container for OCI images");
        };
        Ok(Source::File { root, components })
    }

    pub(super) async fn run(self) -> Result<()> {
        let source = self.source()?;
        let report = if self.host.is_some() {
            LocalHost {
                host: self.host,
                ipfs_url: self.ipfs_url,
                ..LocalHost::default()
            }
            .with_session(tokio::signal::ctrl_c(), async move |session| {
                ensure!(
                    session.grant.has_runtime(),
                    "acquisition denied: authenticated session lacks Runtime"
                );
                let runtime = session.grant.get_runtime()?;
                interruptible(session.interrupt, source.remote(&runtime)).await
            })
            .await?
        } else {
            source.local(self.ipfs_url).await?
        };
        println!("{report}");
        Ok(())
    }
}

fn file_report(source: Cid, identity: Cid) -> String {
    format!("Pulled: {source}\nContent: {identity}")
}

impl Source {
    async fn local(self, ipfs_url: String) -> Result<String> {
        match self {
            Self::File { root, components } => {
                let client = ipfs::HttpClient::new(ipfs_url);
                match cell::image::select_executable(&client, root, &components).await? {
                    ExecutableSelection::File { source_file, bytes } => {
                        Ok(file_report(source_file, routing_key::derive(&bytes)))
                    }
                    ExecutableSelection::Missing => bail!("UnixFS path not found"),
                    ExecutableSelection::Directory(_) => {
                        bail!("expected a file, found a directory")
                    }
                }
            }
            #[cfg(native_pull)]
            Self::Container(container) => {
                let settings = ww::container_pull::Settings::from_env()?;
                let layout = settings.resolve_layout()?;
                let report = match container {
                    Container::Registry(input) => {
                        let options = settings.options();
                        tokio::task::spawn_blocking(move || {
                            oci_images::acquire_local(&input, &layout, &options)
                        })
                        .await
                        .context("OCI acquisition worker failed")??
                    }
                    Container::Layout(cid) => {
                        oci_images::acquire_ipfs(&cid, &layout, &ipfs_url).await?
                    }
                };
                Ok(format!(
                    "Pulled: {}\nRoot CID: {}\nManifest CID: {}\nManifest: {}\nPlatform: {}\nLayout: {}\nDownloaded: {} bytes\nReused: {} bytes",
                    report.reference, native_oci::digest_cid(&report.root_digest)?,
                    native_oci::digest_cid(&report.manifest_digest)?, report.manifest_digest,
                    report.platform, report.layout.display(),
                    report.downloaded_bytes, report.reused_bytes
                ))
            }
        }
    }

    async fn remote(&self, runtime: &runtime::Client) -> Result<String> {
        let mut request = runtime.pull_request();
        let source = request.get().init_source();
        match self {
            Self::File { root, components } => {
                let mut input = source.init_wasm();
                if components.is_empty() {
                    input.set_cid(&root.to_bytes());
                } else {
                    let mut path = input.init_unixfs();
                    path.reborrow().set_root(&root.to_bytes());
                    path.set_path(components.join("/"));
                }
            }
            #[cfg(native_pull)]
            Self::Container(container) => {
                let mut input = source.init_container();
                match container {
                    Container::Registry(reference) => input.set_registry(reference),
                    Container::Layout(cid) => input.set_ipfs(&cid.to_bytes()),
                }
            }
        }
        let response = tokio::time::timeout(ipfs::transfer::TOTAL_TIMEOUT, request.send().promise)
            .await
            .context("Host acquisition timed out")?
            .context("Host refused acquisition")?;
        match (self, response.get()?.get_acquisition()?.which()?) {
            (Self::File { root, components }, acquisition::Wasm(file)) => {
                let file = file?;
                let source = decode_cid(file.get_source_file()?)?;
                let identity = decode_cid(file.get_executable_cid()?)?;
                ensure!(
                    matches!(source.codec(), 0x55 | 0x70)
                        && (!components.is_empty() || source == *root)
                        && routing_key::is_canonical(&identity)
                        && (!routing_key::is_canonical(&source) || source == identity),
                    "inconsistent file identity from Host"
                );
                Ok(file_report(source, identity))
            }
            #[cfg(native_pull)]
            (Self::Container(container), acquisition::Container(image)) => {
                let image = image?;
                let reference = image.get_reference()?.to_str()?;
                let (repo, pin) = native_oci::pinned(reference)?;
                let root = native_oci::digest_cid(pin)?;
                ensure!(
                    image.get_root()? == root.to_bytes(),
                    "inconsistent OCI root from Host"
                );
                match container {
                    Container::Registry(input) => {
                        if let Some((_, requested)) = input.split_once('@') {
                            ensure!(requested == pin, "inconsistent registry pin from Host");
                        }
                    }
                    Container::Layout(cid) => ensure!(
                        repo == format!("ipfs/{}", hex::encode(cid.to_bytes())),
                        "inconsistent layout root from Host"
                    ),
                }
                let wire = image.get_image()?;
                let selected = native_oci::ContainerImage::from_wire(
                    wire.get_manifest()?,
                    wire.get_platform()?.to_str()?,
                )?;
                Ok(format!(
                    "Pulled: {}\nRoot CID: {root}\nManifest CID: {}\nManifest: sha256:{}\nPlatform: {}\nDownloaded: {} bytes\nReused: {} bytes",
                    reference, selected.manifest(),
                    hex::encode(selected.manifest().hash().digest()),
                    selected.platform(), image.get_downloaded_bytes(), image.get_reused_bytes()
                ))
            }
            _ => bail!("Host returned the wrong acquisition type"),
        }
    }
}

#[cfg(test)]
mod tests;
