//! Shared local layout acquisition: select one platform, request only its
//! dependency descriptors, store exact blobs atomically and verify before
//! publishing selectable index entries. No acquisition authority.

use crate::{
    cache::Cache,
    digest_hex,
    layout::{Descriptor, Index, Layout, Manifest},
    pinned, sha256,
    verify::{verify, VerifiedImage},
    Configuration, INDEX, JSON_LIMIT, MANIFEST,
};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

/// One OCI object identity without platform or distribution provenance.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ObjectDescriptor {
    pub media_type: String,
    pub digest: String,
    pub size: usize,
}

impl ObjectDescriptor {
    fn from_descriptor(desc: &Descriptor) -> Self {
        Self {
            media_type: desc.media_type.clone(),
            digest: desc.digest.clone(),
            size: desc.size,
        }
    }

    fn to_descriptor(&self) -> Descriptor {
        Descriptor::root(self.media_type.clone(), self.digest.clone(), self.size)
    }

    /// Validated lowercase SHA-256 hex used under `blobs/sha256/<hex>`.
    pub fn hex(&self) -> Result<&str> {
        digest_hex(&self.digest)
    }

    fn validate_blob(&self, bytes: &[u8]) -> Result<()> {
        let desc = self.to_descriptor();
        desc.validate()?;
        ensure!(self.size <= JSON_LIMIT, "JSON byte limit");
        ensure!(bytes.len() == self.size, "blob size mismatch");
        ensure!(sha256(bytes) == self.digest, "blob digest mismatch");
        Ok(())
    }
}

/// Verified selection of one platform's dependency graph. The caller fetches
/// `layers` after storing the JSON objects already requested by the planner.
#[derive(Clone, Debug)]
pub struct LayoutPlan {
    pub root: ObjectDescriptor,
    pub manifest: ObjectDescriptor,
    pub config: ObjectDescriptor,
    pub layers: Vec<ObjectDescriptor>,
    pub diff_ids: Vec<String>,
}

enum Phase {
    RootIndex,
    Manifest,
    Config,
    Done,
}

/// Stepwise resolver for an unpinned OCI layout. Call `next_descriptor`, read
/// that JSON object from the source, pass the exact bytes to `feed`, and repeat
/// until a plan is returned. Only the selected platform's descriptors appear.
pub struct LayoutPlanner {
    root: Descriptor,
    layout_index: bool,
    selected: Option<Descriptor>,
    manifest: Option<Manifest>,
    phase: Phase,
}

impl LayoutPlanner {
    /// Validate `oci-layout`, parse `index.json`, and select one unique
    /// linux/arm64 layout root. No blob is read until requested.
    pub fn start(oci_layout: &[u8], index: &[u8], platform: &str) -> Result<Self> {
        ensure!(platform == crate::PLATFORM, "unsupported platform");
        ensure!(index.len() <= JSON_LIMIT, "JSON byte limit");
        crate::layout::validate_version(oci_layout)?;
        let layout: Index = serde_json::from_slice(index).context("parse OCI layout index")?;
        let (target, layout_index) = layout.select_root()?;
        target.validate()?;
        let (root, selected, phase) = match target.media_type.as_str() {
            INDEX => (target, None, Phase::RootIndex),
            MANIFEST => {
                let root = if layout_index {
                    Descriptor::root(INDEX.into(), sha256(index), index.len())
                } else {
                    target.clone()
                };
                (root, Some(target), Phase::Manifest)
            }
            _ => bail!("unsupported layout target"),
        };
        Ok(Self {
            root,
            layout_index,
            selected,
            manifest: None,
            phase,
        })
    }

    /// When the layout directly lists multiple platform manifests, store the
    /// exact input `index.json` bytes under this descriptor. They have already
    /// been read and count once. No request for an index blob is necessary.
    pub fn layout_index(&self) -> Option<ObjectDescriptor> {
        self.layout_index
            .then(|| ObjectDescriptor::from_descriptor(&self.root))
    }

    pub fn next_descriptor(&self) -> Option<ObjectDescriptor> {
        let desc = match self.phase {
            Phase::RootIndex => &self.root,
            Phase::Manifest => self.selected.as_ref()?,
            Phase::Config => &self.manifest.as_ref()?.config,
            Phase::Done => return None,
        };
        Some(ObjectDescriptor::from_descriptor(desc))
    }

    /// Validate bytes for the current descriptor and advance. Returns the
    /// complete plan after the configuration object is accepted.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Option<LayoutPlan>> {
        let descriptor = self.next_descriptor().context("layout plan complete")?;
        descriptor.validate_blob(bytes)?;
        let phase = std::mem::replace(&mut self.phase, Phase::Done);
        match phase {
            Phase::RootIndex => {
                let index: Index =
                    serde_json::from_slice(bytes).context("parse OCI image index")?;
                let selected = index.select(None)?;
                ensure!(selected.media_type == MANIFEST, "expected image manifest");
                selected.validate()?;
                self.selected = Some(selected);
                self.phase = Phase::Manifest;
                Ok(None)
            }
            Phase::Manifest => {
                let manifest: Manifest =
                    serde_json::from_slice(bytes).context("parse image manifest")?;
                crate::validate_manifest(&manifest)?;
                self.manifest = Some(manifest);
                self.phase = Phase::Config;
                Ok(None)
            }
            Phase::Config => {
                let manifest = self.manifest.take().context("missing manifest")?;
                let config: Configuration =
                    serde_json::from_slice(bytes).context("parse image configuration")?;
                let (_, diff_ids) = crate::validate_configuration(config, &manifest)?;
                let selected = self
                    .selected
                    .clone()
                    .context("missing manifest descriptor")?;
                Ok(Some(LayoutPlan {
                    root: ObjectDescriptor::from_descriptor(&self.root),
                    manifest: ObjectDescriptor::from_descriptor(&selected),
                    config: ObjectDescriptor::from_descriptor(&manifest.config),
                    layers: manifest
                        .layers
                        .iter()
                        .map(ObjectDescriptor::from_descriptor)
                        .collect(),
                    diff_ids,
                }))
            }
            Phase::Done => bail!("layout plan complete"),
        }
    }
}

/// Exclusive writer and offline reader for one private OCI layout directory.
/// Reuses the same atomic blob store and index publication as registry pulls.
pub struct LayoutCache {
    cache: Cache,
    path: PathBuf,
}

impl LayoutCache {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            cache: Cache::open(path)?,
            path: path.to_owned(),
        })
    }

    pub fn contains(&self, object: &ObjectDescriptor) -> Result<bool> {
        self.cache.contains(&object.to_descriptor())
    }

    pub fn store(&self, object: &ObjectDescriptor, input: impl Read) -> Result<()> {
        let desc = object.to_descriptor();
        desc.validate()?;
        object.hex()?;
        self.cache.store(&desc, input)
    }

    /// Reserved incomplete-object path under the held directory lock.
    pub fn partial_path(&self) -> PathBuf {
        self.path.join(".ww-oci-partial")
    }

    /// Verify the exact size and SHA-256 of the reserved partial file and
    /// publish it as the named blob. Removes invalid partial data.
    pub fn adopt_partial(&self, object: &ObjectDescriptor) -> Result<()> {
        let desc = object.to_descriptor();
        desc.validate()?;
        object.hex()?;
        self.cache.adopt_partial(&desc)
    }

    /// Read a small JSON blob already present locally and verify its digest.
    pub fn read_json(&self, object: &ObjectDescriptor) -> Result<Vec<u8>> {
        let desc = object.to_descriptor();
        desc.validate()?;
        let (mut layout, _) = Layout::open(&self.path)?;
        layout.blob(&desc, JSON_LIMIT)
    }
}

impl LayoutCache {
    /// Verify the complete selected graph from local blobs, then publish the
    /// root and selected descriptors to `index.json`. The reference pin must
    /// equal the root descriptor digest. Failure leaves the prior selection.
    pub fn verify_and_commit(
        &self,
        root: &ObjectDescriptor,
        reference: &str,
        platform: &str,
    ) -> Result<VerifiedImage> {
        self.verify_and_commit_guarded(root, reference, platform, || Ok(()))
    }

    /// Acquire the publication guard after verification, before updating the index.
    pub fn verify_and_commit_guarded<G>(
        &self,
        root: &ObjectDescriptor,
        reference: &str,
        platform: &str,
        admit: impl FnOnce() -> Result<G>,
    ) -> Result<VerifiedImage> {
        ensure!(platform == crate::PLATFORM, "unsupported platform");
        let (_, pin) = pinned(reference)?;
        ensure!(pin == root.digest, "reference pin mismatch");
        let desc = root.to_descriptor();
        desc.validate()?;
        let (layout, _) = Layout::open(&self.path)?;
        let (image, selected) = verify(layout, &desc, reference, |_| Ok(()))?;
        let _publication = admit()?;
        self.cache.commit(&desc, &selected)?;
        Ok(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify_cached;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    const TAR: &str = "application/vnd.oci.image.layer.v1.tar";

    fn object(media_type: &str, bytes: &[u8]) -> ObjectDescriptor {
        ObjectDescriptor {
            media_type: media_type.to_owned(),
            digest: crate::sha256(bytes),
            size: bytes.len(),
        }
    }

    fn descriptor(media_type: &str, bytes: &[u8], platform: Option<&str>) -> Value {
        let digest = crate::sha256(bytes);
        let mut value = json!({
            "mediaType": media_type,
            "digest": digest,
            "size": bytes.len()
        });
        if let Some(platform) = platform {
            let (os, architecture) = platform.split_once('/').unwrap();
            value["platform"] = json!({"os": os, "architecture": architecture});
        }
        value
    }

    struct Image {
        layer: Vec<u8>,
        config: Vec<u8>,
        manifest: Vec<u8>,
    }

    impl Image {
        fn new(architecture: &str, layer: Vec<u8>) -> Self {
            let diff_id = crate::sha256(&layer);
            let config = json!({
                "architecture": architecture,
                "os": "linux",
                "config": {"Cmd": ["/bin/sh"]},
                "rootfs": {"type": "layers", "diff_ids": [diff_id]}
            })
            .to_string()
            .into_bytes();
            let manifest = json!({
                "schemaVersion": 2,
                "mediaType": crate::MANIFEST,
                "config": descriptor(crate::CONFIG, &config, None),
                "layers": [descriptor(TAR, &layer, None)]
            })
            .to_string()
            .into_bytes();
            Self {
                layer,
                config,
                manifest,
            }
        }

        fn manifest_object(&self) -> ObjectDescriptor {
            object(crate::MANIFEST, &self.manifest)
        }

        fn config_object(&self) -> ObjectDescriptor {
            object(crate::CONFIG, &self.config)
        }

        fn layer_object(&self) -> ObjectDescriptor {
            object(TAR, &self.layer)
        }
    }

    fn layout_version() -> &'static [u8] {
        br#"{"imageLayoutVersion":"1.0.0"}"#
    }

    #[test]
    fn planner_requests_only_the_selected_platform_dependencies() {
        let arm = Image::new("arm64", vec![0; 1024]);
        let amd = Image::new("amd64", vec![1; 1024]);
        let direct_layout = json!({
            "schemaVersion": 2,
            "manifests": [
                descriptor(crate::MANIFEST, &arm.manifest, Some("linux/arm64")),
                descriptor(crate::MANIFEST, &amd.manifest, Some("linux/amd64"))
            ]
        })
        .to_string()
        .into_bytes();
        let mut direct =
            LayoutPlanner::start(layout_version(), &direct_layout, "linux/arm64").unwrap();
        let direct_root = object(crate::INDEX, &direct_layout);
        assert_eq!(direct.layout_index().unwrap(), direct_root);
        assert_eq!(direct.next_descriptor().unwrap(), arm.manifest_object());
        assert!(direct.feed(&arm.manifest).unwrap().is_none());
        assert_eq!(direct.next_descriptor().unwrap(), arm.config_object());
        let direct_plan = direct.feed(&arm.config).unwrap().unwrap();
        assert_eq!(direct_plan.root, direct_root);
        assert_eq!(direct_plan.manifest, arm.manifest_object());
        assert_eq!(direct_plan.layers, vec![arm.layer_object()]);
        assert!(!direct_plan.layers.contains(&amd.layer_object()));

        let index_blob = json!({
            "schemaVersion": 2,
            "mediaType": crate::INDEX,
            "manifests": [
                descriptor(crate::MANIFEST, &arm.manifest, Some("linux/arm64")),
                descriptor(crate::MANIFEST, &amd.manifest, Some("linux/amd64"))
            ]
        })
        .to_string()
        .into_bytes();
        let mut blobs = BTreeMap::new();
        for (bytes, media) in [
            (&index_blob[..], crate::INDEX),
            (&arm.manifest[..], crate::MANIFEST),
            (&arm.config[..], crate::CONFIG),
            (&amd.manifest[..], crate::MANIFEST),
            (&amd.config[..], crate::CONFIG),
        ] {
            let desc = object(media, bytes);
            blobs.insert(desc.digest.clone(), bytes.to_vec());
        }
        let index = json!({
            "schemaVersion": 2,
            "manifests": [descriptor(crate::INDEX, &index_blob, None)]
        })
        .to_string()
        .into_bytes();
        let mut planner = LayoutPlanner::start(layout_version(), &index, "linux/arm64").unwrap();
        assert!(planner.layout_index().is_none());
        let mut requested = Vec::new();
        let plan = loop {
            let desc = planner.next_descriptor().unwrap();
            requested.push(desc.digest.clone());
            let bytes = blobs.get(&desc.digest).unwrap();
            if let Some(plan) = planner.feed(bytes).unwrap() {
                break plan;
            }
        };
        assert_eq!(plan.root, object(crate::INDEX, &index_blob));
        assert_eq!(plan.manifest, arm.manifest_object());
        assert_eq!(plan.config, arm.config_object());
        assert_eq!(plan.layers, vec![arm.layer_object()]);
        assert_eq!(plan.diff_ids, vec![crate::sha256(&arm.layer)]);
        assert_eq!(
            requested,
            vec![
                object(crate::INDEX, &index_blob).digest,
                arm.manifest_object().digest,
                arm.config_object().digest,
            ]
        );
        assert!(!requested.contains(&amd.manifest_object().digest));
        assert!(!requested.contains(&amd.config_object().digest));
    }

    #[test]
    fn planner_selects_direct_manifest_and_rejects_malformed_or_altered_inputs() {
        let image = Image::new("arm64", vec![0; 1024]);
        let index = json!({
            "schemaVersion": 2,
            "manifests": [descriptor(crate::MANIFEST, &image.manifest, Some("linux/arm64"))]
        })
        .to_string()
        .into_bytes();
        let mut planner = LayoutPlanner::start(layout_version(), &index, "linux/arm64").unwrap();
        assert!(planner.layout_index().is_none());
        let manifest = planner.next_descriptor().unwrap();
        assert_eq!(manifest, image.manifest_object());
        assert!(planner.feed(&image.config).is_err());
        let mut altered = image.manifest.clone();
        altered[0] ^= 1;
        assert!(planner.feed(&altered).is_err());

        let mut planner = LayoutPlanner::start(layout_version(), &index, "linux/arm64").unwrap();
        assert!(planner.feed(&image.manifest).unwrap().is_none());
        let plan = planner.feed(&image.config).unwrap().unwrap();
        assert_eq!(plan.root, image.manifest_object());
        assert_eq!(plan.layers, vec![image.layer_object()]);

        let wrong_version = br#"{"imageLayoutVersion":"2.0.0"}"#;
        assert!(LayoutPlanner::start(wrong_version, &index, "linux/arm64").is_err());
        let ambiguous = json!({
            "schemaVersion": 2,
            "manifests": [
                descriptor(crate::MANIFEST, &image.manifest, Some("linux/arm64")),
                descriptor(crate::MANIFEST, &image.manifest, None)
            ]
        })
        .to_string()
        .into_bytes();
        assert!(LayoutPlanner::start(layout_version(), &ambiguous, "linux/arm64").is_err());
        let wrong_platform = json!({
            "schemaVersion": 2,
            "manifests": [descriptor(crate::MANIFEST, &image.manifest, Some("linux/amd64"))]
        })
        .to_string()
        .into_bytes();
        assert!(LayoutPlanner::start(layout_version(), &wrong_platform, "linux/arm64").is_err());
        let unmarked = json!({
            "schemaVersion": 2,
            "manifests": [
                descriptor(crate::MANIFEST, &image.manifest, None),
                descriptor(crate::MANIFEST, &image.manifest, Some("linux/amd64"))
            ]
        });
        assert!(LayoutPlanner::start(
            layout_version(),
            &serde_json::to_vec(&unmarked).unwrap(),
            "linux/arm64"
        )
        .is_err());
        let mixed = json!({
            "schemaVersion": 2,
            "manifests": [
                descriptor(crate::MANIFEST, &image.manifest, Some("linux/arm64")),
                descriptor(crate::INDEX, &wrong_platform, Some("linux/amd64"))
            ]
        });
        assert!(LayoutPlanner::start(
            layout_version(),
            &serde_json::to_vec(&mixed).unwrap(),
            "linux/arm64"
        )
        .is_err());

        let wrong_config = Image::new("amd64", vec![2; 1024]);
        let index = json!({
            "schemaVersion": 2,
            "manifests": [descriptor(crate::MANIFEST, &wrong_config.manifest, Some("linux/arm64"))]
        })
        .to_string()
        .into_bytes();
        let mut planner = LayoutPlanner::start(layout_version(), &index, "linux/arm64").unwrap();
        assert!(planner.feed(&wrong_config.manifest).unwrap().is_none());
        let error = planner.feed(&wrong_config.config).unwrap_err().to_string();
        assert!(error.contains("configuration platform mismatch"), "{error}");
    }

    #[test]
    fn layout_cache_publishes_only_verified_complete_graphs() {
        let dir = tempfile::tempdir().unwrap();
        let image = Image::new("arm64", vec![0; 1024]);
        let root = image.manifest_object();
        let reference = format!("ipfs/test@{}", root.digest);
        let cache = LayoutCache::open(dir.path()).unwrap();
        cache.store(&root, &image.manifest[..]).unwrap();
        cache
            .store(&image.config_object(), &image.config[..])
            .unwrap();
        cache
            .store(&image.layer_object(), &image.layer[..])
            .unwrap();
        assert!(cache
            .verify_and_commit_guarded(
                &root,
                &reference,
                "linux/arm64",
                || -> anyhow::Result<()> { anyhow::bail!("retired") }
            )
            .is_err());
        assert!(verify_cached(dir.path(), &reference, "linux/arm64").is_err());
        let verified = cache
            .verify_and_commit(&root, &reference, "linux/arm64")
            .unwrap();
        assert_eq!(verified.manifest_digest, root.digest);
        let offline = verify_cached(dir.path(), &reference, "linux/arm64").unwrap();
        assert_eq!(offline.manifest_digest, root.digest);
        drop(cache);

        let dir = tempfile::tempdir().unwrap();
        let layer_bytes = vec![0; 1024];
        let bad_config = json!({
            "architecture": "arm64",
            "os": "linux",
            "config": {"Cmd": ["/bin/sh"]},
            "rootfs": {"type": "layers", "diff_ids": [crate::sha256(b"wrong")]}
        })
        .to_string()
        .into_bytes();
        let bad_manifest = json!({
            "schemaVersion": 2,
            "mediaType": crate::MANIFEST,
            "config": descriptor(crate::CONFIG, &bad_config, None),
            "layers": [descriptor(TAR, &layer_bytes, None)]
        })
        .to_string()
        .into_bytes();
        let root = object(crate::MANIFEST, &bad_manifest);
        let reference = format!("ipfs/bad@{}", root.digest);
        let config = object(crate::CONFIG, &bad_config);
        let layer = object(TAR, &layer_bytes);
        let cache = LayoutCache::open(dir.path()).unwrap();
        cache.store(&root, &bad_manifest[..]).unwrap();
        cache.store(&config, &bad_config[..]).unwrap();
        cache.store(&layer, &layer_bytes[..]).unwrap();
        let error = cache
            .verify_and_commit(&root, &reference, "linux/arm64")
            .unwrap_err();
        assert!(
            error.to_string().contains("layer diff ID mismatch"),
            "{error}"
        );
        let index = std::fs::read_to_string(dir.path().join("index.json")).unwrap();
        assert!(!index.contains(&root.digest));
        assert!(verify_cached(dir.path(), &reference, "linux/arm64").is_err());
    }

    #[test]
    fn adopt_partial_verifies_and_cleans_incomplete_objects() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = vec![0; 1024];
        let object = object(TAR, &bytes);
        let cache = LayoutCache::open(dir.path()).unwrap();
        let partial = cache.partial_path();
        std::fs::write(&partial, &bytes[..10]).unwrap();
        assert!(cache.adopt_partial(&object).is_err());
        assert!(!partial.exists());
        assert!(!cache.contains(&object).unwrap());

        std::fs::write(&partial, &bytes).unwrap();
        cache.adopt_partial(&object).unwrap();
        assert!(!partial.exists());
        assert!(cache.contains(&object).unwrap());
    }
}
