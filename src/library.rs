//! Authenticated source-library provisioning over an independently selected
//! immutable FHS root. Verification reuses the signed deployment artifacts;
//! consumers receive only [`glia_library::Snapshot`].

use anyhow::{ensure, Context, Result};
use cid::Cid;
use glia_library::{Digest, Snapshot, SnapshotIdentity, SourceFile};
use serde::Deserialize;
use std::collections::BTreeMap;

use crate::cell::image::read_verified_path_bounded;
use crate::release::descriptor::{Artifact, AuthenticatedRelease, DeploymentArtifact};

/// Relative FHS prefix for an installed source library. The final production
/// layout remains a review decision; this value preserves the existing
/// synthetic qualification layout.
pub const SYNTHETIC_V1_PREFIX: &str = "lib/glia/stdlib/";

/// Relative signed-artifact layout of one source library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryLayout {
    prefix: String,
}

impl LibraryLayout {
    pub fn new(prefix: impl Into<String>) -> Result<Self> {
        let prefix = prefix.into();
        ensure!(
            prefix.ends_with('/') && !prefix.starts_with('/'),
            "library layout prefix must be a relative directory ending with '/'"
        );
        let trimmed = prefix.strip_suffix('/').expect("checked suffix");
        ensure!(
            !trimmed.is_empty()
                && trimmed
                    .split('/')
                    .all(|part| !part.is_empty() && part != "." && part != ".."),
            "invalid library layout prefix"
        );
        Ok(Self { prefix })
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    pub fn index_path(&self) -> String {
        format!("{}index.json", self.prefix)
    }
}

/// Provisional bounds matching the existing synthetic fixture qualification.
/// Production bounds require review with the real inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LibraryLimits {
    pub max_index_bytes: usize,
    pub max_modules: usize,
    pub max_name_bytes: usize,
    pub max_path_bytes: usize,
    pub max_source_bytes: usize,
    pub max_snapshot_bytes: usize,
}

impl Default for LibraryLimits {
    fn default() -> Self {
        Self {
            max_index_bytes: 4 * 1024,
            max_modules: 8,
            max_name_bytes: 64,
            max_path_bytes: 128,
            max_source_bytes: 1024,
            max_snapshot_bytes: 4 * 1024,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    profile: String,
    prelude: String,
    modules: Vec<ModuleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleEntry {
    name: String,
    path: String,
    size: u64,
    sha256: String,
}

/// Load and verify the source library from one immutable root using the
/// release's authenticated deployment artifacts.
pub async fn load(
    client: &ipfs::HttpClient,
    root: Cid,
    release: &AuthenticatedRelease,
    layout: &LibraryLayout,
    requested_profile: &str,
) -> Result<Snapshot> {
    load_with(
        root,
        release.descriptor_cid(),
        &release.descriptor().deployment,
        layout,
        requested_profile,
        &LibraryLimits::default(),
        async |path: &str, limit: usize| {
            read_verified_path_bounded(client, root, path, limit).await
        },
    )
    .await
}

async fn load_with(
    root: Cid,
    descriptor: Cid,
    deployment: &DeploymentArtifact,
    layout: &LibraryLayout,
    requested_profile: &str,
    limits: &LibraryLimits,
    read: impl AsyncFn(&str, usize) -> Result<Vec<u8>>,
) -> Result<Snapshot> {
    let mut artifacts: BTreeMap<&str, &Artifact> = BTreeMap::new();
    for artifact in deployment.artifacts() {
        let Some(path) = artifact.path.strip_prefix("fhs/") else {
            continue;
        };
        if path.starts_with(layout.prefix()) {
            ensure!(
                artifacts.insert(path, artifact).is_none(),
                "duplicate signed library path: {path}"
            );
        }
    }
    let index_path = layout.index_path();
    let inventory = artifacts
        .remove(index_path.as_str())
        .context("Glia source library unavailable")?;
    ensure!(
        inventory.size > 0 && inventory.size <= limits.max_index_bytes as u64,
        "library inventory exceeds byte limit"
    );
    let bytes = read(&index_path, inventory.size as usize).await?;
    inventory.verify(&bytes)?;
    let index: Index = serde_json::from_slice(&bytes).context("invalid library inventory")?;
    ensure!(
        index.profile == requested_profile,
        "unsupported library profile {requested_profile:?}; snapshot provides {:?}",
        index.profile
    );
    ensure!(
        index.modules.len() <= limits.max_modules,
        "library snapshot exceeds module limit"
    );
    ensure!(
        index
            .modules
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name),
        "ambiguous or unordered library module names"
    );
    ensure!(
        index
            .modules
            .iter()
            .any(|entry| entry.name == index.prelude),
        "missing library prelude"
    );
    let mut declared = 0u64;
    for entry in &index.modules {
        ensure!(
            entry.name.len() <= limits.max_name_bytes
                && entry.path.len() <= limits.max_path_bytes
                && entry.size > 0
                && entry.size <= limits.max_source_bytes as u64,
            "library source exceeds limit"
        );
        ensure!(entry.path.ends_with(".glia"), "invalid library source path");
        declared = declared
            .checked_add(entry.size)
            .context("library snapshot exceeds byte limit")?;
    }
    ensure!(
        declared <= limits.max_snapshot_bytes as u64,
        "library snapshot exceeds byte limit"
    );
    let mut modules = Vec::with_capacity(index.modules.len());
    for entry in index.modules {
        let artifact = artifacts
            .remove(entry.path.as_str())
            .with_context(|| format!("missing or repeated signed source: {}", entry.path))?;
        ensure!(
            entry.size == artifact.size && entry.sha256 == hex::encode(artifact.sha256),
            "library inventory disagrees with signed source: {}",
            entry.path
        );
        let bytes = read(&entry.path, artifact.size as usize).await?;
        artifact.verify(&bytes)?;
        modules.push((
            entry.name,
            vec![SourceFile::new(
                entry.path,
                Digest::sha256(artifact.sha256),
                bytes,
            )],
        ));
    }
    ensure!(artifacts.is_empty(), "unexpected signed library files");
    Snapshot::new(
        SnapshotIdentity {
            root: root.to_string(),
            descriptor: descriptor.to_string(),
            inventory: inventory.root.to_string(),
            profile: index.profile,
        },
        index.prelude,
        modules,
    )
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn raw_cid(bytes: &[u8]) -> Cid {
        let digest = Sha256::digest(bytes);
        Cid::new_v1(
            0x55,
            cid::multihash::Multihash::wrap(0x12, &digest).expect("sha256"),
        )
    }

    fn artifact(path: &str, bytes: &[u8]) -> Artifact {
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        Artifact {
            path: format!("fhs/{path}"),
            root: raw_cid(bytes),
            sha256: digest,
            size: bytes.len() as u64,
        }
    }

    fn index_bytes(profile: &str, prelude: &str, modules: &[(&str, &str, &[u8])]) -> Vec<u8> {
        let mut modules = modules.to_vec();
        modules.sort_by(|left, right| left.0.cmp(right.0));
        let entries: Vec<_> = modules
            .iter()
            .map(|(name, path, bytes)| {
                json!({
                    "name": name,
                    "path": path,
                    "size": bytes.len(),
                    "sha256": hex::encode(Sha256::digest(bytes)),
                })
            })
            .collect();
        serde_json::to_vec(&json!({
            "profile": profile,
            "prelude": prelude,
            "modules": entries,
        }))
        .unwrap()
    }

    #[derive(Clone)]
    struct Fixture {
        deployment: DeploymentArtifact,
        routes: BTreeMap<String, Vec<u8>>,
    }

    fn fixture(leaf: &[u8]) -> Fixture {
        let prelude = b"let identity x = x\n";
        let index = index_bytes(
            "synthetic-v1",
            "Prelude",
            &[
                ("Leaf", "lib/glia/stdlib/leaf.glia", leaf),
                ("Prelude", "lib/glia/stdlib/prelude.glia", prelude),
            ],
        );
        let files = vec![
            artifact("lib/glia/stdlib/index.json", &index),
            artifact("lib/glia/stdlib/leaf.glia", leaf),
            artifact("lib/glia/stdlib/prelude.glia", prelude),
        ];
        let mut routes = BTreeMap::new();
        routes.insert("lib/glia/stdlib/index.json".into(), index);
        routes.insert("lib/glia/stdlib/leaf.glia".into(), leaf.to_vec());
        routes.insert("lib/glia/stdlib/prelude.glia".into(), prelude.to_vec());
        Fixture {
            deployment: DeploymentArtifact {
                root: raw_cid(b"fhs-root"),
                schema: 2,
                files,
                compatibility: "test".into(),
            },
            routes,
        }
    }

    async fn read_routes(
        routes: &BTreeMap<String, Vec<u8>>,
        path: &str,
        _limit: usize,
    ) -> Result<Vec<u8>> {
        routes
            .get(path)
            .cloned()
            .with_context(|| format!("missing route {path}"))
    }

    #[tokio::test]
    async fn loads_verified_snapshot_from_signed_artifacts() -> Result<()> {
        let layout = LibraryLayout::new(SYNTHETIC_V1_PREFIX)?;
        let fixture = fixture(b"let value = 1\n");
        let root = raw_cid(b"root-a");
        let descriptor = raw_cid(b"descriptor-a");
        let snapshot = load_with(
            root,
            descriptor,
            &fixture.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&fixture.routes, path, limit).await,
        )
        .await?;
        assert_eq!(snapshot.identity().root, root.to_string());
        assert_eq!(snapshot.identity().descriptor, descriptor.to_string());
        assert_eq!(snapshot.identity().profile, "synthetic-v1");
        assert_eq!(snapshot.prelude(), "Prelude");
        let leaf = snapshot.module("Leaf").unwrap();
        assert_eq!(leaf.name(), "Leaf");
        assert_eq!(leaf.files()[0].path(), "lib/glia/stdlib/leaf.glia");
        assert_eq!(leaf.files()[0].bytes(), b"let value = 1\n");
        assert_eq!(
            leaf.files()[0].digest().spec(),
            glia_library::DigestAlgorithm::Sha256V1
        );
        assert_eq!(leaf.files()[0].digest().version(), 1);
        assert_eq!(
            snapshot.identity().inventory,
            raw_cid(&fixture.routes["lib/glia/stdlib/index.json"]).to_string()
        );
        eprintln!(
            "loaded source snapshot inventory={} modules={}",
            snapshot.identity().inventory,
            snapshot.modules().len()
        );
        Ok(())
    }

    #[tokio::test]
    async fn overlay_shadowing_is_rejected_and_retained_snapshot_stays_selected() -> Result<()> {
        let layout = LibraryLayout::new(SYNTHETIC_V1_PREFIX)?;
        let a = fixture(b"let value = 1\n");
        let b = fixture(b"let value = 2\n");
        let root_a = raw_cid(b"root-a");
        let root_b = raw_cid(b"root-b");
        let descriptor_a = raw_cid(b"descriptor-a");
        let descriptor_b = raw_cid(b"descriptor-b");
        let snapshot_a = load_with(
            root_a,
            descriptor_a,
            &a.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&a.routes, path, limit).await,
        )
        .await?;

        // The effective root can expose A while the signed release is B.
        let shadowed = load_with(
            root_a,
            descriptor_b,
            &b.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&a.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(
            shadowed.to_string(),
            "release artifact SHA-256 mismatch: fhs/lib/glia/stdlib/index.json"
        );

        let snapshot_b = load_with(
            root_b,
            descriptor_b,
            &b.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&b.routes, path, limit).await,
        )
        .await?;
        assert_ne!(snapshot_a.identity(), snapshot_b.identity());
        assert_eq!(
            snapshot_a.module("Leaf").unwrap().files()[0].bytes(),
            b"let value = 1\n"
        );
        assert_eq!(
            snapshot_b.module("Leaf").unwrap().files()[0].bytes(),
            b"let value = 2\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn substituted_sources_and_mixed_generations_fail_closed() -> Result<()> {
        let layout = LibraryLayout::new(SYNTHETIC_V1_PREFIX)?;
        let a = fixture(b"let value = 1\n");
        let b = fixture(b"let value = 2\n");
        let root = raw_cid(b"root");
        let descriptor = raw_cid(b"descriptor");
        let mut mixed = b.routes.clone();
        mixed.insert(
            "lib/glia/stdlib/leaf.glia".into(),
            a.routes["lib/glia/stdlib/leaf.glia"].clone(),
        );
        let error = load_with(
            root,
            descriptor,
            &b.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&mixed, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "release artifact SHA-256 mismatch: fhs/lib/glia/stdlib/leaf.glia"
        );

        let mut missing_index = b.deployment.clone();
        missing_index
            .files
            .retain(|file| !file.path.ends_with("index.json"));
        let error = load_with(
            root,
            descriptor,
            &missing_index,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&b.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "Glia source library unavailable");

        let mut unexpected = b.deployment.clone();
        unexpected
            .files
            .push(artifact("lib/glia/stdlib/extra.glia", b"let extra = 0\n"));
        let error = load_with(
            root,
            descriptor,
            &unexpected,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&b.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "unexpected signed library files");
        Ok(())
    }

    fn replace_index(mut fixture: Fixture, index: Vec<u8>) -> Fixture {
        fixture
            .deployment
            .files
            .retain(|file| !file.path.ends_with("index.json"));
        fixture
            .deployment
            .files
            .push(artifact("lib/glia/stdlib/index.json", &index));
        fixture
            .routes
            .insert("lib/glia/stdlib/index.json".into(), index);
        fixture
    }

    #[tokio::test]
    async fn inventory_controls_reject_missing_sources_unordered_names_and_limits() -> Result<()> {
        let layout = LibraryLayout::new(SYNTHETIC_V1_PREFIX)?;
        let root = raw_cid(b"root");
        let descriptor = raw_cid(b"descriptor");
        let base = fixture(b"let value = 1\n");

        let mut missing = base.deployment.clone();
        missing
            .files
            .retain(|file| !file.path.ends_with("leaf.glia"));
        let error = load_with(
            root,
            descriptor,
            &missing,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&base.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "missing or repeated signed source: lib/glia/stdlib/leaf.glia"
        );

        let mut unordered: serde_json::Value =
            serde_json::from_slice(&base.routes["lib/glia/stdlib/index.json"]).unwrap();
        unordered["modules"].as_array_mut().unwrap().reverse();
        let unordered = replace_index(base.clone(), serde_json::to_vec(&unordered).unwrap());
        let error = load_with(
            root,
            descriptor,
            &unordered.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&unordered.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "ambiguous or unordered library module names"
        );

        let no_prelude = index_bytes(
            "synthetic-v1",
            "Prelude",
            &[("Leaf", "lib/glia/stdlib/leaf.glia", b"let value = 1\n")],
        );
        let no_prelude = replace_index(fixture(b"let value = 1\n"), no_prelude);
        let error = load_with(
            root,
            descriptor,
            &no_prelude.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&no_prelude.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "missing library prelude");

        for (limits, expected) in [
            (
                LibraryLimits {
                    max_index_bytes: 1,
                    ..LibraryLimits::default()
                },
                "library inventory exceeds byte limit",
            ),
            (
                LibraryLimits {
                    max_snapshot_bytes: 1,
                    ..LibraryLimits::default()
                },
                "library snapshot exceeds byte limit",
            ),
            (
                LibraryLimits {
                    max_source_bytes: 1,
                    ..LibraryLimits::default()
                },
                "library source exceeds limit",
            ),
        ] {
            let error = load_with(
                root,
                descriptor,
                &base.deployment,
                &layout,
                "synthetic-v1",
                &limits,
                async |path, limit| read_routes(&base.routes, path, limit).await,
            )
            .await
            .unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn invalid_source_utf8_is_rejected_before_snapshot_evidence() -> Result<()> {
        let layout = LibraryLayout::new(SYNTHETIC_V1_PREFIX)?;
        let root = raw_cid(b"root");
        let descriptor = raw_cid(b"descriptor");
        let invalid = fixture(b"let value = \xff\n");
        let error = load_with(
            root,
            descriptor,
            &invalid.deployment,
            &layout,
            "synthetic-v1",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&invalid.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "source bytes for module Leaf are not valid UTF-8: lib/glia/stdlib/leaf.glia"
        );
        Ok(())
    }

    #[tokio::test]
    async fn inventory_and_profile_controls_are_explicit() -> Result<()> {
        let layout = LibraryLayout::new(SYNTHETIC_V1_PREFIX)?;
        let f = fixture(b"let value = 1\n");
        let root = raw_cid(b"root");
        let descriptor = raw_cid(b"descriptor");
        let error = load_with(
            root,
            descriptor,
            &f.deployment,
            &layout,
            "other",
            &LibraryLimits::default(),
            async |path, limit| read_routes(&f.routes, path, limit).await,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("unsupported library profile"));
        assert!(LibraryLayout::new("/absolute/").is_err());
        assert!(LibraryLayout::new("relative").is_err());
        assert!(LibraryLayout::new("../escape/").is_err());
        Ok(())
    }
}
