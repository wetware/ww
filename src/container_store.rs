//! Host-side image acquisition capability. Possession authorizes acquisition of
//! any supported image within Host-configured acquisition boundaries only; it
//! grants no preparation, execution or Runtime authority. Operations are
//! attributed to the committed UserId bound by the issuer.

use crate::oci_images::{self, AcquireOptions};
use crate::{system_capnp::container_source, system_capnp::container_store};
use anyhow::{anyhow, ensure, Context, Result};
use authority::{EpochGuard, UserId};
use std::{path::PathBuf, rc::Rc};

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

    fn resolve_layout(&self) -> Result<PathBuf> {
        if let Some(path) = &self.layout {
            ensure!(path.is_absolute(), "WW_OCI_LAYOUT must be absolute");
            return Ok(path.clone());
        }
        let home = PathBuf::from(std::env::var_os("HOME").context("set HOME to locate ~/.ww/oci")?);
        oci_images::local_layout(&home)
    }

    fn options(&self) -> AcquireOptions {
        AcquireOptions {
            default_registry: self.default_registry.clone(),
            endpoint: self.endpoint.clone(),
        }
    }
}

pub(crate) struct Service {
    guard: EpochGuard,
    owner: UserId,
    settings: Settings,
    content_client: Option<crate::ipfs::HttpClient>,
}

impl Service {
    pub(crate) fn new(
        guard: EpochGuard,
        owner: UserId,
        settings: Settings,
        content_client: Option<crate::ipfs::HttpClient>,
    ) -> Self {
        Self {
            guard,
            owner,
            settings,
            content_client,
        }
    }
}

fn failed(error: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(error.to_string())
}

impl container_store::Server for Service {
    async fn acquire(
        self: Rc<Self>,
        params: container_store::AcquireParams,
        mut results: container_store::AcquireResults,
    ) -> capnp::Result<()> {
        let owner = hex::encode(self.owner.to_bytes());
        if let Err(error) = self.guard.check() {
            tracing::debug!(%owner, error = %error, "ContainerStore acquisition rejected");
            return Err(error);
        }
        let params = params.get()?;
        let platform = params.get_platform()?.to_str()?;
        tracing::debug!(%owner, platform, "ContainerStore acquisition started");
        let acquired: capnp::Result<_> = async {
            if platform != "linux/arm64" {
                return Err(failed("unsupported container platform"));
            }
            let layout = self.settings.resolve_layout().map_err(failed)?;
            match params.get_source()?.which()? {
                container_source::Registry(reference) => {
                    let reference = reference?.to_str()?.to_owned();
                    let layout = layout.clone();
                    let options = self.settings.options();
                    tokio::task::spawn_blocking(move || {
                        oci_images::acquire_local(&reference, &layout, &options)
                    })
                    .await
                    .map_err(|error| {
                        failed(format!("container acquisition worker failed: {error}"))
                    })?
                    .map_err(|error| failed(format!("{error:#}")))
                }
                container_source::Ipfs(bytes) => {
                    let cid = crate::ipfs::cid_identity::decode_cid(bytes?)
                        .map_err(|error| failed(format!("{error:#}")))?;
                    let client = self
                        .content_client
                        .as_ref()
                        .ok_or_else(|| failed("IPFS container acquisition unavailable"))?;
                    oci_images::acquire_ipfs(&cid, &layout, client.base_url())
                        .await
                        .map_err(|error| failed(format!("{error:#}")))
                }
            }
        }
        .await;
        let acquired = match acquired {
            Ok(acquired) => acquired,
            Err(error) => {
                tracing::debug!(%owner, platform, error = %error, "ContainerStore acquisition failed");
                return Err(error);
            }
        };
        if let Err(error) = self.guard.check() {
            tracing::debug!(%owner, platform, error = %error, "ContainerStore acquisition failed");
            return Err(error);
        }
        tracing::debug!(
            %owner,
            reference = %acquired.reference,
            "ContainerStore acquisition completed"
        );
        let image =
            native_oci::ContainerImage::from_digest(&acquired.manifest_digest, &acquired.platform)
                .map_err(failed)?;
        let mut out = results.get().init_acquisition();
        let mut image_builder = out.reborrow().init_image();
        image_builder.set_manifest(&image.manifest().to_bytes());
        image_builder.set_platform(image.platform());
        out.set_reference(&acquired.reference);
        out.set_downloaded_bytes(acquired.downloaded_bytes);
        out.set_reused_bytes(acquired.reused_bytes);
        Ok(())
    }
}
