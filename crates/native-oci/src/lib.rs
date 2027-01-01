//! Verified OCI content for Native Cells. No execution authority.
//!
//! The layout is the offline blob cache. Preparation never writes into it,
//! never follows image links, and publishes only complete stores.

mod acquire;
mod cache;
mod identity;
mod layer;
mod layout;
mod reference;
#[cfg(feature = "registry")]
mod registry;
mod stage;
mod verify;
pub use acquire::{LayoutCache, LayoutPlan, LayoutPlanner, ObjectDescriptor};
pub use identity::{digest_cid, ContainerImage, PLATFORM};
pub use reference::{normalize_registry_reference, Reference, DEFAULT_REGISTRY};
pub use stage::{prepare_to, verify_store};

#[cfg(feature = "registry")]
pub use registry::{Pull, Registry};
pub use verify::{verify_cached, VerifiedImage};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

use layout::{Descriptor, Index, Layout, Manifest};

const INDEX: &str = "application/vnd.oci.image.index.v1+json";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const TAR: &str = "application/vnd.oci.image.layer.v1.tar";
const GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
pub const JSON_LIMIT: usize = 1 << 20;
pub const LAYOUT_VERSION_LIMIT: usize = 4096;
const INPUT_LIMIT: usize = 32 << 20;
const EXPANDED_LIMIT: usize = 64 << 20;
const STORE_LIMIT: usize = 72 << 20;

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn digest_hex(digest: &str) -> Result<&str> {
    let hex = digest.strip_prefix("sha256:").context("expected sha256")?;
    ensure!(
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "invalid digest"
    );
    Ok(hex)
}

fn bounded(reader: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "byte limit exceeded");
    Ok(bytes)
}

/// Internal handoff to the Linux supervisor. No authority or host paths.
#[derive(Debug, Serialize)]
pub struct DescriptorRecord {
    pub reference: String,
    pub platform: String,
    /// For a direct manifest pin this equals manifest_digest.
    pub index_digest: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub layer_digests: Vec<String>,
    pub diff_ids: Vec<String>,
    pub config: ImageConfig,
    pub rootfs: String,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct ImageConfig {
    #[serde(default)]
    pub env: Vec<String>,
    pub entrypoint: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    architecture: String,
    os: String,
    variant: Option<String>,
    #[serde(default)]
    config: ImageConfig,
    rootfs: RootFs,
    #[serde(rename = "history")]
    _history: Option<serde::de::IgnoredAny>,
    #[serde(rename = "created")]
    _created: Option<String>,
    #[serde(rename = "author")]
    _author: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RootFs {
    r#type: String,
    diff_ids: Vec<String>,
}

/// The only constructor verifies the complete layout. Consumers may copy the
/// store for private staging but cannot mutate the admitted bytes.
pub struct PreparedImage {
    record: DescriptorRecord,
    store: Vec<u8>,
}

impl PreparedImage {
    pub fn descriptor(&self) -> &DescriptorRecord {
        &self.record
    }

    pub fn store_tar(&self) -> &[u8] {
        &self.store
    }

    pub fn store_digest(&self) -> String {
        sha256(&self.store)
    }
}

/// Check an offline copy against a trusted digest of a previously prepared
/// store. Never take the pin from the same untrusted cache as the bytes.
/// This checks transport integrity only. It does not interpret arbitrary tar.
pub fn verify_copy(reader: impl Read, expected: &str) -> Result<Vec<u8>> {
    digest_hex(expected)?;
    let bytes = bounded(reader, STORE_LIMIT)?;
    ensure!(sha256(&bytes) == expected, "prepared store digest mismatch");
    Ok(bytes)
}

/// Read an OCI 1.0 layout with an explicitly pinned index or manifest.
/// The caller selects a local directory and supplies the trusted reference.
/// The repository name is descriptive only and never used for I/O.
pub fn prepare(path: &Path, reference: &str, platform: &str) -> Result<PreparedImage> {
    let mut store = Vec::new();
    let record = stage::in_memory(path, reference, platform, &mut store)?;
    Ok(PreparedImage { record, store })
}

/// Split a fully qualified repository@sha256:<hex> into borrowed parts.
/// This checks syntax only. A pin can name either an index or a manifest.
pub fn pinned(reference: &str) -> Result<(&str, &str)> {
    let (repo, pin) = reference.split_once('@').context("missing image pin")?;
    verify::repository(repo)?;
    digest_hex(pin)?;
    Ok((repo, pin))
}

struct Graph {
    selected: Descriptor,
    manifest: Manifest,
    config: ImageConfig,
    diff_ids: Vec<String>,
}

// Both local and registry sources must verify a descriptor before returning bytes.
fn resolve(
    root: Descriptor,
    mut read: impl FnMut(&Descriptor) -> Result<Vec<u8>>,
) -> Result<Graph> {
    let selected = match root.media_type.as_str() {
        INDEX => serde_json::from_slice::<Index>(&read(&root)?)?.select(None)?,
        MANIFEST => root,
        _ => anyhow::bail!("unsupported layout target"),
    };
    ensure!(selected.media_type == MANIFEST, "expected image manifest");
    let manifest: Manifest = serde_json::from_slice(&read(&selected)?)?;
    validate_manifest(&manifest)?;
    let config: Configuration = serde_json::from_slice(&read(&manifest.config)?)?;
    let (config, diff_ids) = validate_configuration(config, &manifest)?;
    Ok(Graph {
        selected,
        manifest,
        config,
        diff_ids,
    })
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    ensure!(
        manifest.schema_version == 2
            && manifest.media_type.as_deref().is_none_or(|m| m == MANIFEST)
            && manifest.config.media_type == CONFIG
            && (1..=32).contains(&manifest.layers.len()),
        "unsupported manifest"
    );
    for layer in &manifest.layers {
        layer.validate()?;
        ensure!(
            matches!(layer.media_type.as_str(), TAR | GZIP),
            "unsupported layer media type"
        );
    }
    Ok(())
}

fn validate_configuration(
    config: Configuration,
    manifest: &Manifest,
) -> Result<(ImageConfig, Vec<String>)> {
    let Configuration {
        architecture,
        os,
        variant,
        config,
        rootfs,
        ..
    } = config;
    ensure!(
        os == "linux" && architecture == "arm64" && variant.as_deref().is_none_or(|v| v == "v8"),
        "configuration platform mismatch"
    );
    ensure!(
        matches!(config.user.as_deref(), None | Some("" | "0" | "0:0")),
        "unsupported runtime user"
    );
    let RootFs { r#type, diff_ids } = rootfs;
    ensure!(
        r#type == "layers" && diff_ids.len() == manifest.layers.len(),
        "expected one diff ID per layer"
    );
    for (layer, diff) in manifest.layers.iter().zip(&diff_ids) {
        ensure!(
            matches!(layer.media_type.as_str(), TAR | GZIP),
            "unsupported layer media type"
        );
        digest_hex(diff)?;
    }
    Ok((config, diff_ids))
}
