//! Runtime container sources use the Host's configured registry and Kubo.
use crate::oci_images::{self, AcquireOptions, AcquiredImage};
use crate::system_capnp::{container_acquisition, container_source};
use anyhow::{anyhow, ensure, Context, Result};
use authority::EpochGuard;
use std::path::PathBuf;

/// Trusted Host acquisition boundaries. Existing local-pull environment names
/// remain the configuration convention: the Host cache path, default registry
/// and trusted registry endpoint, plus the content client's Kubo configuration.
/// Granular registry/repository restrictions are intentionally absent here.
#[derive(Clone, Debug)]
pub struct Settings {
    layout: Option<PathBuf>,
    default_registry: String,
    endpoint: Option<String>,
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

impl Settings {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            layout: env_value("WW_OCI_LAYOUT")?.map(PathBuf::from),
            default_registry: env_value("WW_DEFAULT_REGISTRY")?
                .unwrap_or_else(|| oci_images::DEFAULT_REGISTRY.to_owned()),
            endpoint: env_value("WW_REGISTRY_ENDPOINT")?,
        })
    }

    pub fn new(
        layout: Option<PathBuf>,
        default_registry: String,
        endpoint: Option<String>,
    ) -> Self {
        Self {
            layout,
            default_registry,
            endpoint,
        }
    }

    pub fn resolve_layout(&self) -> Result<PathBuf> {
        if let Some(path) = &self.layout {
            ensure!(path.is_absolute(), "WW_OCI_LAYOUT must be absolute");
            return Ok(path.clone());
        }
        let home = PathBuf::from(std::env::var_os("HOME").context("set HOME to locate ~/.ww/oci")?);
        oci_images::local_layout(&home)
    }

    pub fn options(&self) -> AcquireOptions {
        AcquireOptions {
            default_registry: self.default_registry.clone(),
            endpoint: self.endpoint.clone(),
        }
    }
}

impl Settings {
    pub(crate) async fn acquire(
        &self,
        source: container_source::Reader<'_>,
        client: Option<&crate::ipfs::HttpClient>,
        guard: &EpochGuard,
        transaction: cache::ForegroundTransaction,
    ) -> Result<AcquiredImage> {
        let hint = source.get_platform()?.to_str()?;
        ensure!(
            hint.is_empty() || hint == native_oci::PLATFORM,
            "unsupported container platform"
        );
        match source.which()? {
            container_source::Registry(reference) => {
                let reference = reference?.to_str()?.to_owned();
                let options = self.options();
                let layout = self.resolve_layout()?;
                let guard = guard.clone();
                // Cancellation cannot interrupt a blocking HTTP request. Keep
                // the permits with the worker and check before publishing.
                tokio::task::spawn_blocking(move || {
                    let _transaction = transaction;
                    guard.check()?;
                    oci_images::acquire_registry(&reference, &layout, &options, || {
                        Ok(crate::launcher::current_epoch(&guard)?)
                    })
                })
                .await
                .context("container acquisition worker failed")?
            }
            container_source::Ipfs(bytes) => {
                let cid = crate::ipfs::cid_identity::decode_cid(bytes?)?;
                let client = client.context("IPFS container acquisition unavailable")?;
                oci_images::acquire_layout(&cid, &self.resolve_layout()?, client.base_url(), || {
                    Ok(crate::launcher::current_epoch(guard)?)
                })
                .await
            }
        }
    }
}

pub(crate) fn write_result(
    acquired: &AcquiredImage,
    mut out: container_acquisition::Builder<'_>,
) -> capnp::Result<()> {
    let image =
        native_oci::ContainerImage::from_digest(&acquired.manifest_digest, &acquired.platform)
            .map_err(|error| capnp::Error::failed(error.to_string()))?;
    let root = native_oci::digest_cid(&acquired.root_digest)
        .map_err(|error| capnp::Error::failed(error.to_string()))?;
    out.set_root(&root.to_bytes());
    let mut wire = out.reborrow().init_image();
    wire.set_manifest(&image.manifest().to_bytes());
    wire.set_platform(image.platform());
    out.set_reference(&acquired.reference);
    out.set_downloaded_bytes(acquired.downloaded_bytes);
    out.set_reused_bytes(acquired.reused_bytes);
    Ok(())
}
