//! Verify the same descriptor graph for offline imports and explicit pulls.
use crate::{
    layout::{Descriptor, Layout},
    pinned, resolve, JSON_LIMIT,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{io, path::Path};

pub(super) const MAX_COMPRESSED: u64 = 1 << 30;
const MAX_EXPANDED: u64 = 4 << 30;

/// Verified content identities. The original layer bytes retain all ownership
/// metadata. This is neither a prepared filesystem nor an execution grant.
#[derive(Debug, Serialize)]
pub struct VerifiedImage {
    pub reference: String,
    pub platform: String,
    /// Exact index or direct manifest digest before platform selection.
    pub root_digest: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub layer_digests: Vec<String>,
    pub diff_ids: Vec<String>,
    pub expanded_bytes: u64,
}

pub(super) fn repository(repo: &str) -> Result<(&str, &str)> {
    let (registry, name) = repo
        .split_once('/')
        .context("expected registry/repository")?;
    let host = registry.split_once(':').map_or(registry, |p| p.0);
    ensure!(
        repo.len() <= 255
            && host.split('.').all(|label| !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')),
        "invalid registry name"
    );
    if let Some((_, port)) = registry.split_once(':') {
        ensure!(
            port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>()? != 0,
            "invalid port"
        );
    }
    ensure!(
        name.split('/').all(|part| {
            let alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
            part.starts_with(alnum)
                && part.ends_with(alnum)
                && part.chars().all(|c| alnum(c) || ".-_".contains(c))
        }),
        "invalid repository"
    );
    Ok((registry, name))
}

/// No network, tag resolution or trust in cached verification flags.
pub fn verify_cached(path: &Path, reference: &str, platform: &str) -> Result<VerifiedImage> {
    ensure!(platform == crate::PLATFORM, "unsupported platform");
    let (_, pin) = pinned(reference)?;
    let (layout, index) = Layout::open(path)?;
    let (image, _) = verify(layout, &index.select(Some(pin))?, reference, |_| Ok(()))?;
    Ok(image)
}

pub(super) fn verify(
    mut layout: Layout,
    root: &Descriptor,
    reference: &str,
    mut acquire: impl FnMut(&Descriptor) -> Result<()>,
) -> Result<(VerifiedImage, Descriptor)> {
    root.validate()?;
    let root = Descriptor::root(root.media_type.clone(), root.digest.clone(), root.size);
    let root_digest = root.digest.clone();
    let graph = resolve(root, |desc| {
        desc.validate()?;
        ensure!(desc.size <= JSON_LIMIT, "JSON byte limit");
        acquire(desc)?;
        layout.blob(desc, JSON_LIMIT)
    })?;
    let mut compressed = MAX_COMPRESSED;
    let mut expanded = MAX_EXPANDED;
    for (layer, diff) in graph.manifest.layers.iter().zip(&graph.diff_ids) {
        compressed = compressed
            .checked_sub(layer.size as u64)
            .context("compressed byte limit")?;
        acquire(layer)?;
        let size = crate::stage::verify_layer(
            layout.layer(layer)?,
            layer,
            diff,
            expanded,
            io::sink(),
            None,
        )?;
        expanded -= size;
    }
    let image = VerifiedImage {
        reference: reference.to_owned(),
        platform: crate::PLATFORM.into(),
        root_digest,
        manifest_digest: graph.selected.digest.clone(),
        config_digest: graph.manifest.config.digest,
        layer_digests: graph
            .manifest
            .layers
            .into_iter()
            .map(|d| d.digest)
            .collect(),
        diff_ids: graph.diff_ids,
        expanded_bytes: MAX_EXPANDED - expanded,
    };
    Ok((image, graph.selected))
}
