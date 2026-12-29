//! Composer v1: CID-oriented structural overlay, independent of HTTP and storage.
//! See `doc/composer-v1.md` for the identity and supported-input contract.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use cid::Cid;
use futures::future::BoxFuture;

use super::codec::{self, Directory, Link, Node};
use super::operation::{
    CompositionError, FrozenLayer, FrozenMount, FrozenSource, GuestTarget, SourceKind,
};
use super::whiteout;

pub const PROFILE: &str = "wetware-composer-v1";
const MAX_LAYERS: usize = 128;
const MAX_DEPTH: usize = 128;
const MAX_NODES: usize = 100_000;
pub(super) const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_WORK: usize = 1_000_000;

#[derive(Clone, Copy)]
struct Limits {
    max_nodes: usize,
    max_read_bytes: usize,
    max_written_bytes: usize,
    max_work: usize,
}

const LIMITS: Limits = Limits {
    max_nodes: MAX_NODES,
    max_read_bytes: MAX_BYTES,
    max_written_bytes: MAX_BYTES,
    max_work: MAX_WORK,
};

#[async_trait]
pub(super) trait BlockSource: Sync {
    async fn get(&self, cid: &Cid, limit: usize) -> Result<Vec<u8>>;

    /// Capture verification makes one attempt with its remaining byte allowance.
    async fn get_capture(&self, cid: &Cid, limit: usize) -> Result<Vec<u8>> {
        self.get(cid, limit).await
    }
}

#[async_trait]
impl BlockSource for ipfs::HttpClient {
    async fn get(&self, cid: &Cid, limit: usize) -> Result<Vec<u8>> {
        self.snapshot_block_get(cid, limit).await
    }
}

#[async_trait]
impl BlockSource for ipfs::BootClient {
    async fn get(&self, cid: &Cid, limit: usize) -> Result<Vec<u8>> {
        self.block_get(cid, limit).await
    }

    async fn get_capture(&self, cid: &Cid, limit: usize) -> Result<Vec<u8>> {
        // Do not hide repeated/partial reads behind BootClient's retry loop.
        let fetch = self.client().snapshot_block_get(cid, limit);
        let timeout = match (self.operation_timeout(), self.retry_max_duration()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match timeout {
            Some(timeout) => tokio::time::timeout(timeout, fetch).await.map_err(|_| {
                ipfs::KuboOperationTimeout::new("capture verification block retrieval", timeout)
            })?,
            None => fetch.await,
        }
    }
}

#[derive(Debug)]
pub(super) struct Composition {
    pub root: Cid,
    pub blocks: Vec<(Cid, Vec<u8>)>,
}

#[derive(Clone)]
struct Cached {
    kind: CachedKind,
    size: u64,
    height: usize,
}

#[derive(Clone)]
enum CachedKind {
    Directory(Arc<Directory>),
    File { logical_size: u64 },
    Raw { logical_size: Option<u64> },
    Symlink,
}

struct Composer<'a, S> {
    source: &'a S,
    limits: Limits,
    nodes: HashMap<Cid, Cached>,
    generated: BTreeMap<Cid, Vec<u8>>,
    read_bytes: usize,
    written_bytes: usize,
    work: usize,
    capture_blocks: Option<HashMap<Cid, Vec<u8>>>,
    bounded_source_reads: bool,
    selected_leaf: Option<Cid>,
}

pub(super) async fn compose(source: &impl BlockSource, layers: &[Cid]) -> Result<Composition> {
    compose_with_limits(source, layers, LIMITS).await
}

async fn compose_with_limits(
    source: &impl BlockSource,
    layers: &[Cid],
    limits: Limits,
) -> Result<Composition> {
    compose_root_layers(source, layers, false, limits).await
}

pub(super) async fn compose_whiteout_layers(
    source: &impl BlockSource,
    layers: &[Cid],
) -> Result<Composition> {
    compose_root_layers(source, layers, true, LIMITS).await
}

async fn compose_root_layers(
    source: &impl BlockSource,
    layers: &[Cid],
    allow_whiteouts: bool,
    limits: Limits,
) -> Result<Composition> {
    let root = GuestTarget::root();
    compose_operations(
        source,
        layers.iter().map(|cid| (*cid, &root)),
        layers.len(),
        allow_whiteouts,
        limits,
    )
    .await
}

pub(super) async fn inspect_source(source: &impl BlockSource, cid: Cid) -> Result<FrozenSource> {
    Composer::new(source, LIMITS)
        .inspect(cid, 0, false, u64::MAX)
        .await
}

/// Validate immutable traversal with the same cumulative allowance as local
/// snapshot verification. Ordinary directory raw children remain opaque.
pub(super) async fn inspect_path(
    source: &impl BlockSource,
    root: Cid,
    components: &[String],
    budget: &mut InspectionBudget,
) -> Result<FrozenSource> {
    Ok(
        inspect_path_with_sibling(source, root, components, None, None, budget)
            .await?
            .selected,
    )
}

pub(super) struct PathInspection {
    pub selected: FrozenSource,
    pub sibling: Option<FrozenSource>,
    pub root_directory: Option<Cid>,
}

/// Inspect an optional sibling in the same verified parent directory. Only a
/// missing entry denotes sibling absence. Optionally report a direct child
/// directory of the root. Failed reads of a linked block propagate.
pub(super) async fn inspect_path_with_sibling(
    source: &impl BlockSource,
    root: Cid,
    components: &[String],
    sibling: Option<&str>,
    root_directory_name: Option<&str>,
    budget: &mut InspectionBudget,
) -> Result<PathInspection> {
    let mut inspector = Composer::new(
        source,
        Limits {
            max_nodes: MAX_NODES.saturating_sub(budget.nodes),
            max_read_bytes: MAX_BYTES.saturating_sub(budget.read_bytes),
            max_written_bytes: 0,
            max_work: MAX_WORK.saturating_sub(budget.work),
        },
    );
    inspector.bounded_source_reads = true;
    let result = async {
        let mut selected = root;
        let mut selected_size = None;
        let mut sibling_link = None;
        let mut root_directory = None;
        for (depth, component) in components.iter().enumerate() {
            inspector.charge_work(1)?;
            let node = inspector
                .load(selected, depth, selected_size.unwrap_or(u64::MAX))
                .await?;
            let CachedKind::Directory(directory) = node.kind else {
                return Err(CompositionError::InvalidSource(format!(
                    "immutable source component {component:?} has a file or symlink ancestor"
                ))
                .into());
            };
            // load() already classified the root's children. Do not follow
            // symlinks or fetch opaque raw children to determine their kind.
            if depth == 0 {
                if let Some(link) = root_directory_name.and_then(|name| directory.entries.get(name))
                {
                    let child = inspector
                        .nodes
                        .get(&link.cid)
                        .context("uninspected root child")?;
                    if matches!(child.kind, CachedKind::Directory(_)) {
                        root_directory = Some(link.cid);
                    }
                }
            }
            let link = directory.entries.get(component).ok_or_else(|| {
                CompositionError::MissingPath(format!(
                    "immutable source has no entry {component:?}"
                ))
            })?;
            selected = link.cid;
            selected_size = Some(link.size);
            if depth + 1 == components.len() {
                sibling_link = sibling
                    .and_then(|name| directory.entries.get(name))
                    .cloned();
            }
        }
        let inspected = inspector
            .inspect_selected(selected, components.len(), selected_size)
            .await?;
        let sibling = match sibling_link {
            Some(link) => Some(
                inspector
                    .inspect_selected(link.cid, components.len(), Some(link.size))
                    .await?,
            ),
            None => None,
        };
        Ok(PathInspection {
            selected: inspected,
            sibling,
            root_directory,
        })
    }
    .await;
    budget.nodes += inspector.nodes.len();
    budget.read_bytes += inspector.read_bytes;
    budget.work += inspector.work;
    result
}

/// Cumulative validation allowance for a complete local-source batch.
#[derive(Default)]
pub(super) struct InspectionBudget {
    nodes: usize,
    read_bytes: usize,
    work: usize,
    whiteouts: WhiteoutBudget,
}

impl InspectionBudget {
    pub(super) fn charge_work(&mut self) -> Result<()> {
        ensure!(
            self.work < MAX_WORK,
            CompositionError::ResourceLimit("capture verification work limit exceeded")
        );
        self.work += 1;
        Ok(())
    }
}

#[derive(Default)]
struct WhiteoutBudget {
    bytes: usize,
    paths: usize,
}

/// Verify the descriptor and its link before asking Kubo to traverse the DAG.
/// Composer validates the payload tree under the composition budget after pinning.
pub(super) async fn inspect_whiteout(
    source: &impl BlockSource,
    cid: Cid,
    budget: &mut InspectionBudget,
) -> Result<()> {
    let mut inspector = Composer::new(
        source,
        Limits {
            max_nodes: MAX_NODES.saturating_sub(budget.nodes),
            max_read_bytes: MAX_BYTES.saturating_sub(budget.read_bytes),
            max_written_bytes: 0,
            max_work: MAX_WORK.saturating_sub(budget.work),
        },
    );
    inspector.bounded_source_reads = true;
    inspector.read_whiteout(cid, &mut budget.whiteouts).await?;
    budget.nodes += 1;
    budget.read_bytes += inspector.read_bytes;
    budget.work += inspector.work;
    Ok(())
}

pub(super) struct CaptureInspection {
    pub source: FrozenSource,
    pub blocks: HashMap<Cid, Vec<u8>>,
}

/// Follow only the named directory edges, then retain verified blocks for the file.
pub(super) async fn capture_file_path(
    source: &impl BlockSource,
    root: Cid,
    path: &GuestTarget,
) -> Result<CaptureInspection> {
    let selected = select_path(source, root, path.components())
        .await?
        .capture()
        .await?;
    ensure!(
        selected.source.kind() == SourceKind::File,
        CompositionError::SelectedDirectory
    );
    Ok(selected)
}

/// The selected edge still needs a verified target. Keep the traversal budget
/// with it so reading the target cannot restart the byte or depth allowance.
pub(super) struct SelectedPath<'a, S> {
    pub cid: Cid,
    pub expected_size: Option<u64>,
    depth: usize,
    inspector: Composer<'a, S>,
}

// codec::decode checked this sum for overflow before returning the directory.
fn directory_size(dir: &Directory, block_len: u64) -> u64 {
    block_len + dir.entries.values().map(|link| link.size).sum::<u64>()
}

/// Verify only the selected directory and immediate entry types. Raw file
/// contents stay opaque until a file read verifies them.
pub(super) async fn list_path<S: BlockSource>(
    source: &S,
    root: Cid,
    components: &[String],
) -> Result<Option<Vec<cache::DirectoryEntry>>> {
    use cache::DirectoryEntryKind;
    let SelectedPath {
        cid,
        expected_size,
        mut inspector,
        ..
    } = select_path(source, root, components).await?;
    ensure!(
        codec::is_sha256(&cid),
        CompositionError::UnsupportedProfile("expected a SHA-256 CID".into())
    );
    if cid.codec() == 0x55 {
        return Ok(None);
    }
    ensure!(
        cid.codec() == 0x70,
        CompositionError::UnsupportedProfile("expected a UnixFS directory".into())
    );
    let bytes = inspector
        .read_block(&cid, expected_size.unwrap_or(u64::MAX))
        .await?;
    let block_len = bytes.len() as u64;
    let Node::Directory(directory) = codec::decode(&cid, bytes).map_err(invalid_dag)? else {
        return Ok(None);
    };
    if let Some(size) = expected_size {
        ensure!(
            size == directory_size(&directory, block_len),
            CompositionError::InvalidDag(format!("incorrect Tsize for {cid}"))
        );
    }
    ensure!(
        directory.entries.len() <= crate::vfs::MAX_DIRECTORY_LINKS,
        CompositionError::ResourceLimit("directory link limit exceeded")
    );
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(directory.entries.len())
        .map_err(|_| CompositionError::ResourceLimit("directory entry allocation failed"))?;
    for (name, link) in directory.entries {
        inspector.charge_work(1)?;
        ensure!(
            codec::is_sha256(&link.cid),
            CompositionError::UnsupportedProfile("expected a SHA-256 directory entry".into())
        );
        let kind = if link.cid.codec() == 0x55 {
            ensure!(
                link.size <= codec::MAX_BLOCK_BYTES as u64,
                CompositionError::ResourceLimit("raw directory entry exceeds block limit")
            );
            DirectoryEntryKind::File
        } else {
            ensure!(
                link.cid.codec() == 0x70,
                CompositionError::UnsupportedProfile(format!(
                    "unsupported directory entry codec for {}",
                    link.cid
                ))
            );
            let bytes = inspector.read_block(&link.cid, link.size).await?;
            let block_len = bytes.len() as u64;
            match codec::decode(&link.cid, bytes).map_err(invalid_dag)? {
                Node::Directory(child) => {
                    inspector.charge_work(child.entries.len())?;
                    ensure!(
                        link.size == directory_size(&child, block_len),
                        CompositionError::InvalidDag(format!("incorrect Tsize for {}", link.cid))
                    );
                    DirectoryEntryKind::Directory
                }
                Node::File { size, .. } | Node::Raw { size, .. } => {
                    ensure!(
                        link.size == size,
                        CompositionError::InvalidDag(format!("incorrect Tsize for {}", link.cid))
                    );
                    DirectoryEntryKind::File
                }
                Node::Symlink { size } => {
                    ensure!(
                        link.size == size,
                        CompositionError::InvalidDag(format!("incorrect Tsize for {}", link.cid))
                    );
                    DirectoryEntryKind::Symlink
                }
            }
        };
        entries.push(cache::DirectoryEntry { name, kind });
    }
    Ok(Some(entries))
}

pub(super) async fn select_path<'a, S: BlockSource>(
    source: &'a S,
    root: Cid,
    components: &[String],
) -> Result<SelectedPath<'a, S>> {
    ensure!(
        components.len() <= MAX_DEPTH,
        CompositionError::ResourceLimit("path depth limit exceeded")
    );
    let mut inspector = Composer::new(source, LIMITS);
    inspector.bounded_source_reads = true;
    let mut cid = root;
    let mut expected_size = None;
    for name in components {
        tokio::task::yield_now().await;
        ensure!(
            cid.codec() == 0x70 && codec::is_sha256(&cid),
            CompositionError::InvalidSource(
                "expected a SHA-256 UnixFS directory in file path".into()
            )
        );
        let bytes = inspector
            .read_block(&cid, expected_size.unwrap_or(u64::MAX))
            .await?;
        let block_len = bytes.len() as u64;
        let Node::Directory(dir) = codec::decode(&cid, bytes).map_err(invalid_dag)? else {
            return Err(
                CompositionError::InvalidSource("expected directory in file path".into()).into(),
            );
        };
        inspector.charge_work(dir.entries.len())?;
        if let Some(size) = expected_size {
            ensure!(
                size == directory_size(&dir, block_len),
                CompositionError::InvalidDag(format!("incorrect Tsize for {cid}"))
            );
        }
        let link = dir.entries.get(name).ok_or_else(|| {
            CompositionError::MissingPath(format!("immutable source has no entry {name:?}"))
        })?;
        cid = link.cid;
        expected_size = Some(link.size);
    }
    // Ancestor blocks were decoded and discarded before capture.
    inspector.limits.max_nodes -= components.len();
    Ok(SelectedPath {
        cid,
        expected_size,
        inspector,
        depth: components.len(),
    })
}

impl<S: BlockSource> SelectedPath<'_, S> {
    pub(super) fn remaining_bytes(&self) -> usize {
        self.inspector.limits.max_read_bytes - self.inspector.read_bytes
    }

    pub(super) async fn capture(mut self) -> Result<CaptureInspection> {
        self.inspector.selected_leaf = Some(self.cid);
        self.inspector.capture_blocks = Some(HashMap::new());
        let source = self
            .inspector
            .inspect_selected(self.cid, self.depth, self.expected_size)
            .await?;
        Ok(CaptureInspection {
            source,
            blocks: self
                .inspector
                .capture_blocks
                .take()
                .expect("capture recording enabled"),
        })
    }
}

pub(super) async fn inspect_capture(
    source: &impl BlockSource,
    cid: Cid,
    budget: &mut InspectionBudget,
) -> Result<CaptureInspection> {
    let mut inspector = Composer::new(
        source,
        Limits {
            max_nodes: MAX_NODES.saturating_sub(budget.nodes),
            max_read_bytes: MAX_BYTES.saturating_sub(budget.read_bytes),
            max_written_bytes: 0,
            max_work: MAX_WORK.saturating_sub(budget.work),
        },
    );
    inspector.capture_blocks = Some(HashMap::new());
    let result = inspector.inspect(cid, 0, false, u64::MAX).await;
    // Preserve aggregate charges on failure. The caller cannot retry with fresh limits.
    budget.nodes += inspector
        .nodes
        .len()
        .max(inspector.capture_blocks.as_ref().map_or(0, HashMap::len));
    budget.read_bytes += inspector.read_bytes;
    budget.work += inspector.work;
    Ok(CaptureInspection {
        source: result?,
        blocks: inspector
            .capture_blocks
            .take()
            .expect("capture recording enabled"),
    })
}

pub(super) async fn compose_mounts(
    source: &impl BlockSource,
    initial_root: Option<Cid>,
    mounts: &[FrozenMount],
) -> Result<Composition> {
    compose_mounts_with_limits(source, initial_root, mounts, LIMITS).await
}

async fn compose_mounts_with_limits(
    source: &impl BlockSource,
    initial_root: Option<Cid>,
    mounts: &[FrozenMount],
    limits: Limits,
) -> Result<Composition> {
    let root = GuestTarget::root();
    let operations = initial_root.iter().map(|cid| (*cid, &root)).chain(
        mounts
            .iter()
            .map(|mount| (mount.source().cid(), mount.target())),
    );
    compose_operations(
        source,
        operations,
        mounts
            .len()
            .saturating_add(usize::from(initial_root.is_some())),
        false,
        limits,
    )
    .await
}

pub(super) async fn compose_layers(
    source: &impl BlockSource,
    initial_root: Option<Cid>,
    layers: &[FrozenLayer],
) -> Result<Composition> {
    let root = GuestTarget::root();
    let operations = initial_root
        .into_iter()
        .map(|cid| (cid, &root))
        .chain(layers.iter().map(|layer| (layer.cid(), layer.target())));
    let count = operations.clone().count();
    compose_operations(source, operations, count, true, LIMITS).await
}

async fn compose_operations<'a>(
    source: &impl BlockSource,
    operations: impl Iterator<Item = (Cid, &'a GuestTarget)>,
    count: usize,
    allow_whiteouts: bool,
    limits: Limits,
) -> Result<Composition> {
    ensure!(count > 0, CompositionError::EmptyOperations);
    ensure!(
        count <= MAX_LAYERS,
        CompositionError::ResourceLimit("Composer v1 layer limit exceeded")
    );
    let mut composer = Composer::new(source, limits);
    // Validate every source before applying any operation. The requested depth
    // includes the entire file sub-DAG, even when cached at a shallower path.
    let mut validated = Vec::with_capacity(count);
    let mut whiteout_budget = WhiteoutBudget::default();
    for (cid, target) in operations {
        let (payload, deletions) = if allow_whiteouts && cid.codec() == whiteout::CODEC {
            ensure!(
                target.components().is_empty(),
                CompositionError::InvalidTarget("whiteout layers require the root target".into())
            );
            composer.read_whiteout(cid, &mut whiteout_budget).await?
        } else {
            (Some(cid), Vec::new())
        };
        let link = if let Some(cid) = payload {
            let inspected = composer
                .inspect(
                    cid,
                    target.components().len(),
                    target.components().is_empty(),
                    u64::MAX,
                )
                .await?;
            Some(Link {
                cid,
                size: inspected.dag_size(),
            })
        } else {
            None
        };
        validated.push((link, target, deletions));
    }
    let mut root = None;
    for (payload, target, deletions) in validated {
        if let Some(mut current) = root {
            for path in &deletions {
                current = composer.remove_at(current, path, 0).await?;
            }
            root = Some(current);
        }
        if let Some(link) = payload {
            root = Some(match root {
                Some(current) => composer.apply_at(current, target, &link, 0).await?,
                None if target.components().is_empty() => link.cid,
                None => {
                    let empty = composer.empty_directory(0)?;
                    composer.apply_at(empty, target, &link, 0).await?
                }
            });
        }
    }
    let root = match root {
        Some(root) => root,
        None => composer.empty_directory(0)?,
    };

    // Intermediate layer results are implementation details. Persist only
    // generated directories reachable from the final root.
    let mut pending = vec![root];
    let mut reachable = HashSet::new();
    while let Some(cid) = pending.pop() {
        tokio::task::yield_now().await;
        if !reachable.insert(cid) {
            continue;
        }
        let directory = composer.nodes.get(&cid).and_then(|node| match &node.kind {
            CachedKind::Directory(directory) => Some(directory.clone()),
            _ => None,
        });
        if let Some(directory) = directory {
            composer.charge_work(directory.entries.len())?;
            pending.extend(directory.entries.values().map(|link| link.cid));
        }
    }
    Ok(Composition {
        root,
        blocks: composer
            .generated
            .into_iter()
            .filter(|(cid, _)| reachable.contains(cid))
            .collect(),
    })
}

fn invalid_dag(error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<CompositionError>().is_some() {
        error
    } else {
        CompositionError::InvalidDag(format!("{error:#}")).into()
    }
}

impl<S: BlockSource> Composer<'_, S> {
    async fn read_whiteout(
        &mut self,
        cid: Cid,
        budget: &mut WhiteoutBudget,
    ) -> Result<(Option<Cid>, Vec<GuestTarget>)> {
        ensure!(
            self.nodes.len() < self.limits.max_nodes,
            CompositionError::ResourceLimit("Composer node limit exceeded by whiteout")
        );
        let remaining = whiteout::MAX_BYTES - budget.bytes;
        let bytes = self
            .read_block_with_limit(&cid, remaining as u64, || {
                CompositionError::ResourceLimit("composition exceeds 64 KiB of whiteout manifests")
            })
            .await?;
        self.limits.max_nodes -= 1;
        budget.bytes += bytes.len();
        let (payload, deletions) = whiteout::decode(&cid, &bytes)?;
        budget.paths += deletions.len();
        ensure!(
            budget.paths <= whiteout::MAX_PATHS,
            CompositionError::ResourceLimit("composition exceeds 128 whiteout paths")
        );
        for path in &deletions {
            self.charge_work(path.components().len())?;
        }
        Ok((payload, deletions))
    }

    fn new(source: &S, limits: Limits) -> Composer<'_, S> {
        Composer {
            source,
            limits,
            nodes: HashMap::new(),
            generated: BTreeMap::new(),
            read_bytes: 0,
            written_bytes: 0,
            work: 0,
            capture_blocks: None,
            bounded_source_reads: false,
            selected_leaf: None,
        }
    }

    // Ordinary directory raw links stay opaque during whole-DAG inspection.
    // Selecting a raw file measures its bytes and validates its own link.
    async fn inspect_selected(
        &mut self,
        cid: Cid,
        depth: usize,
        expected_size: Option<u64>,
    ) -> Result<FrozenSource> {
        let inspected = self
            .inspect(cid, depth, false, expected_size.unwrap_or(u64::MAX))
            .await?;
        ensure!(
            expected_size.is_none_or(|size| size == inspected.dag_size()),
            CompositionError::InvalidDag(format!("incorrect Tsize for {cid}"))
        );
        Ok(inspected)
    }

    async fn inspect(
        &mut self,
        cid: Cid,
        depth: usize,
        root_only: bool,
        max_wire_bytes: u64,
    ) -> Result<FrozenSource> {
        let node = self.load(cid, depth, max_wire_bytes).await?;
        // Preserve root-only rejection before fetching an opaque raw payload.
        ensure!(
            !root_only || matches!(node.kind, CachedKind::Directory(_)),
            CompositionError::InvalidSource(format!("merge layer {cid} is not a directory"))
        );
        let node = self.measure_raw(cid, node, max_wire_bytes).await?;
        let kind = match node.kind {
            CachedKind::Directory(_) => SourceKind::Directory,
            CachedKind::File { .. } | CachedKind::Raw { .. } => SourceKind::File,
            CachedKind::Symlink => {
                return Err(CompositionError::InvalidSource(format!(
                    "standalone symlink source {cid} is unsupported"
                ))
                .into())
            }
        };
        Ok(FrozenSource::inspected(cid, kind, node.size))
    }

    async fn measure_raw(&mut self, cid: Cid, node: Cached, max_wire_bytes: u64) -> Result<Cached> {
        if !matches!(node.kind, CachedKind::Raw { logical_size: None }) {
            return Ok(node);
        }
        let bytes = self.read_block(&cid, max_wire_bytes).await?;
        codec::verify_cid(&cid, &bytes).map_err(invalid_dag)?;
        let size = bytes.len() as u64;
        let node = Cached {
            kind: CachedKind::Raw {
                logical_size: Some(size),
            },
            size,
            height: 0,
        };
        self.nodes.insert(cid, node.clone());
        Ok(node)
    }

    fn empty_directory(&mut self, depth: usize) -> Result<Cid> {
        self.intern_directory(
            Directory {
                data: bytes::Bytes::from_static(&[8, 1]),
                entries: BTreeMap::new(),
            },
            depth,
        )
    }

    fn apply_at<'a>(
        &'a mut self,
        current: Cid,
        target: &'a GuestTarget,
        source_link: &'a Link,
        depth: usize,
    ) -> BoxFuture<'a, Result<Cid>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            if depth == target.components().len() {
                return self.merge(current, source_link.cid, depth).await;
            }
            self.charge_work(1)?;
            let node = self
                .nodes
                .get(&current)
                .context("missing target ancestor")?;
            let CachedKind::Directory(directory) = &node.kind else {
                return Err(CompositionError::TargetObstruction {
                    target: target.clone(),
                    ancestor: target.prefix(depth),
                }
                .into());
            };
            let directory = directory.clone();
            // Charge before copying the entries and metadata for the path edit.
            self.charge_work(directory.entries.len())?;
            let name = &target.components()[depth];
            let previous = directory.entries.get(name);
            let child = if depth + 1 == target.components().len() {
                match previous {
                    Some(link) => self.merge(link.cid, source_link.cid, depth + 1).await?,
                    None => source_link.cid,
                }
            } else {
                let next = match previous {
                    Some(link) => link.cid,
                    None => self.empty_directory(depth + 1)?,
                };
                self.apply_at(next, target, source_link, depth + 1).await?
            };
            let link = if child == source_link.cid {
                source_link.clone()
            } else if let Some(previous) = previous.filter(|link| link.cid == child) {
                previous.clone()
            } else {
                Link {
                    cid: child,
                    size: self
                        .nodes
                        .get(&child)
                        .context("missing target result")?
                        .size,
                }
            };
            if previous == Some(&link) {
                return Ok(current);
            }
            let mut directory = (*directory).clone();
            directory.entries.insert(name.clone(), link);
            self.intern_directory(directory, depth)
        })
    }

    fn remove_at<'a>(
        &'a mut self,
        current: Cid,
        target: &'a GuestTarget,
        depth: usize,
    ) -> BoxFuture<'a, Result<Cid>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            self.charge_work(1)?;
            let CachedKind::Directory(directory) = &self.nodes[&current].kind else {
                return Err(CompositionError::TargetObstruction {
                    target: target.clone(),
                    ancestor: target.prefix(depth),
                }
                .into());
            };
            let name = &target.components()[depth];
            let Some(link) = directory.entries.get(name) else {
                return Ok(current);
            };
            let directory = directory.clone();
            let replacement = if depth + 1 == target.components().len() {
                None
            } else {
                let previous = link.cid;
                let cid = self.remove_at(previous, target, depth + 1).await?;
                if cid == previous {
                    return Ok(current);
                }
                Some(Link {
                    cid,
                    size: self.nodes[&cid].size,
                })
            };
            self.charge_work(directory.entries.len())?;
            let mut directory = (*directory).clone();
            if let Some(link) = replacement {
                directory.entries.insert(name.clone(), link);
            } else {
                directory.entries.remove(name);
            }
            self.intern_directory(directory, depth)
        })
    }

    fn intern_directory(&mut self, directory: Directory, depth: usize) -> Result<Cid> {
        let height = directory
            .entries
            .values()
            .map(|link| self.nodes[&link.cid].height + 1)
            .max()
            .unwrap_or(0);
        ensure!(
            depth + height <= MAX_DEPTH,
            CompositionError::ResourceLimit("Composer v1 directory depth limit exceeded")
        );
        // Callers charge the entries before cloning/merging. Encoding and
        // height scans visit that same bounded entry set.
        let (cid, bytes, size) = codec::encode(&directory).map_err(invalid_dag)?;
        if self.nodes.contains_key(&cid) {
            return Ok(cid);
        }
        ensure!(
            self.nodes.len() < self.limits.max_nodes,
            CompositionError::ResourceLimit("Composer v1 node limit exceeded")
        );
        self.written_bytes =
            self.written_bytes
                .checked_add(bytes.len())
                .ok_or(CompositionError::ResourceLimit(
                    "composition output byte count overflow",
                ))?;
        ensure!(
            self.written_bytes <= self.limits.max_written_bytes,
            CompositionError::ResourceLimit("Composer v1 output byte limit exceeded")
        );
        self.nodes.insert(
            cid,
            Cached {
                kind: CachedKind::Directory(Arc::new(directory)),
                size,
                height,
            },
        );
        self.generated.insert(cid, bytes);
        Ok(cid)
    }

    fn charge_work(&mut self, amount: usize) -> Result<()> {
        self.work = self
            .work
            .checked_add(amount)
            .ok_or(CompositionError::ResourceLimit(
                "composition work count overflow",
            ))?;
        ensure!(
            self.work <= self.limits.max_work,
            CompositionError::ResourceLimit("Composer v1 work limit exceeded")
        );
        Ok(())
    }

    async fn read_block(&mut self, cid: &Cid, max_wire_bytes: u64) -> Result<Vec<u8>> {
        self.read_block_with_limit(cid, max_wire_bytes, || {
            CompositionError::InvalidDag(format!("incorrect Tsize for {cid}"))
        })
        .await
    }

    async fn read_block_with_limit(
        &mut self,
        cid: &Cid,
        max_wire_bytes: u64,
        wire_limit_error: impl Fn() -> CompositionError + Send,
    ) -> Result<Vec<u8>> {
        let remaining = self.limits.max_read_bytes.saturating_sub(self.read_bytes);
        let wire_limit = usize::try_from(max_wire_bytes).unwrap_or(usize::MAX);
        let allowance = codec::MAX_BLOCK_BYTES.min(wire_limit).min(remaining);
        let bounded = self.capture_blocks.is_some() || self.bounded_source_reads;
        let result = if bounded {
            ensure!(
                self.capture_blocks.as_ref().map_or(0, HashMap::len) < self.limits.max_nodes,
                CompositionError::ResourceLimit("capture verification node limit exceeded")
            );
            // On failure the transport cannot report how many bytes it consumed.
            self.read_bytes += allowance;
            self.source.get_capture(cid, allowance).await
        } else {
            self.source.get(cid, allowance).await
        };
        let limit_error = || {
            if wire_limit < codec::MAX_BLOCK_BYTES && wire_limit < remaining {
                wire_limit_error()
            } else if bounded {
                CompositionError::ResourceLimit(
                    "capture verification block exceeds remaining byte allowance",
                )
            } else if allowance == codec::MAX_BLOCK_BYTES {
                CompositionError::ResourceLimit("Composer v1 block exceeds 1048576 bytes")
            } else {
                CompositionError::ResourceLimit("Composer v1 input byte limit exceeded")
            }
        };
        let bytes = result
            .map_err(|error| {
                if error
                    .downcast_ref::<ipfs::KuboResponseLimit>()
                    .is_some_and(|e| e.status.is_success())
                {
                    anyhow::Error::new(limit_error()).context(error)
                } else {
                    error
                }
            })
            .with_context(|| format!("reading composition block {cid}"))?;
        ensure!(bytes.len() <= allowance, limit_error());
        if bounded {
            self.read_bytes -= allowance;
        }
        self.read_bytes =
            self.read_bytes
                .checked_add(bytes.len())
                .ok_or(CompositionError::ResourceLimit(
                    "composition byte count overflow",
                ))?;
        ensure!(
            self.read_bytes <= self.limits.max_read_bytes,
            CompositionError::ResourceLimit("Composer v1 input byte limit exceeded")
        );
        if let Some(blocks) = &mut self.capture_blocks {
            blocks.insert(*cid, bytes.clone());
        }
        Ok(bytes)
    }

    fn load_file_child(
        &mut self,
        cid: Cid,
        depth: usize,
        max_wire_bytes: u64,
    ) -> BoxFuture<'_, Result<Cached>> {
        Box::pin(async move {
            let mut child = self
                .load(cid, depth, max_wire_bytes)
                .await
                .with_context(|| format!("validating UnixFS file child {cid}"))?;
            child = self.measure_raw(cid, child, max_wire_bytes).await?;
            ensure!(
                matches!(
                    &child.kind,
                    CachedKind::File { .. }
                        | CachedKind::Raw {
                            logical_size: Some(_)
                        }
                ),
                CompositionError::InvalidDag("unsupported UnixFS file child type".into())
            );
            Ok(child)
        })
    }

    fn load(
        &mut self,
        cid: Cid,
        depth: usize,
        max_wire_bytes: u64,
    ) -> BoxFuture<'_, Result<Cached>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            if self.capture_blocks.is_some() {
                self.charge_work(1)?;
            }
            ensure!(
                depth <= MAX_DEPTH,
                CompositionError::ResourceLimit("Composer v1 directory depth limit exceeded")
            );
            ensure!(
                codec::is_sha256(&cid),
                CompositionError::UnsupportedProfile("Composer v1 requires SHA-256 CIDs".into())
            );
            if let Some(node) = self.nodes.get(&cid) {
                ensure!(
                    depth + node.height <= MAX_DEPTH,
                    CompositionError::ResourceLimit("Composer v1 directory depth limit exceeded")
                );
                return Ok(node.clone());
            }
            ensure!(
                self.nodes.len() < self.limits.max_nodes,
                CompositionError::ResourceLimit("Composer v1 node limit exceeded")
            );
            // Ordinary raw directory children stay opaque. Standalone sources
            // and file chunks upgrade this cache entry through measure_raw.
            if cid.codec() == 0x55 {
                let node = Cached {
                    kind: CachedKind::Raw { logical_size: None },
                    size: 0,
                    height: 0,
                };
                self.nodes.insert(cid, node.clone());
                return if self.capture_blocks.is_some() {
                    self.measure_raw(cid, node, max_wire_bytes).await
                } else {
                    Ok(node)
                };
            }
            ensure!(
                cid.codec() == 0x70,
                CompositionError::UnsupportedProfile(format!(
                    "unsupported Composer v1 codec {}",
                    cid.codec()
                ))
            );
            let bytes = self.read_block(&cid, max_wire_bytes).await?;
            let block_size = bytes.len() as u64;
            let node = match codec::decode(&cid, bytes).map_err(invalid_dag)? {
                Node::Raw { logical_size, size } => Cached {
                    kind: CachedKind::Raw {
                        logical_size: Some(logical_size),
                    },
                    size,
                    height: 0,
                },
                Node::Symlink { size } => Cached {
                    kind: CachedKind::Symlink,
                    size,
                    height: 0,
                },
                Node::File { file, size } => {
                    self.charge_work(file.links.len())?;
                    let mut logical_size = file.inline_size;
                    let mut height = 0;
                    for link in file.links {
                        let child = self.load_file_child(link.cid, depth + 1, link.size).await?;
                        ensure!(
                            link.size == child.size,
                            CompositionError::InvalidDag(format!(
                                "incorrect Tsize for {}",
                                link.cid
                            ))
                        );
                        let child_logical_size = match child.kind {
                            CachedKind::File { logical_size } => logical_size,
                            CachedKind::Raw {
                                logical_size: Some(logical_size),
                            } => logical_size,
                            _ => unreachable!("file child type checked by load_file_child"),
                        };
                        ensure!(
                            link.logical_size == child_logical_size,
                            CompositionError::InvalidDag(format!(
                                "UnixFS file blocksize for {} is {}, expected {}",
                                link.cid, link.logical_size, child_logical_size
                            ))
                        );
                        logical_size =
                            logical_size
                                .checked_add(child_logical_size)
                                .ok_or_else(|| {
                                    CompositionError::InvalidDag("UnixFS file size overflow".into())
                                })?;
                        height = height.max(child.height + 1);
                    }
                    ensure!(
                        logical_size == file.logical_size,
                        CompositionError::InvalidDag(
                            "UnixFS file size does not match inline data and child logical sizes"
                                .into()
                        )
                    );
                    Cached {
                        kind: CachedKind::File { logical_size },
                        size,
                        height,
                    }
                }
                Node::Directory(directory) => {
                    self.charge_work(directory.entries.len())?;
                    if let Some(selected) = self.selected_leaf {
                        ensure!(
                            cid == selected,
                            CompositionError::InvalidDag(
                                "selected file contains a directory".into(),
                            )
                        );
                        // Verify this directory's Tsize without reading its descendants.
                        let size = directory_size(&directory, block_size);
                        return Ok(Cached {
                            kind: CachedKind::Directory(Arc::new(directory)),
                            size,
                            height: 0,
                        });
                    }
                    let mut size = block_size;
                    let mut height = 0;
                    for link in directory.entries.values() {
                        let child = self.load(link.cid, depth + 1, link.size).await?;
                        if link.cid.codec() != 0x55 || self.capture_blocks.is_some() {
                            ensure!(
                                link.size == child.size,
                                CompositionError::InvalidDag(format!(
                                    "incorrect Tsize for {}",
                                    link.cid
                                ))
                            );
                        }
                        size = size.checked_add(link.size).ok_or_else(|| {
                            CompositionError::InvalidDag("UnixFS cumulative size overflow".into())
                        })?;
                        height = height.max(child.height + 1);
                    }
                    Cached {
                        kind: CachedKind::Directory(Arc::new(directory)),
                        size,
                        height,
                    }
                }
            };
            ensure!(
                self.nodes.len() < self.limits.max_nodes,
                CompositionError::ResourceLimit("Composer v1 node limit exceeded")
            );
            self.nodes.insert(cid, node.clone());
            Ok(node)
        })
    }

    fn merge(&mut self, base: Cid, overlay: Cid, depth: usize) -> BoxFuture<'_, Result<Cid>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            ensure!(
                depth <= MAX_DEPTH,
                CompositionError::ResourceLimit("Composer v1 directory depth limit exceeded")
            );
            if base == overlay {
                return Ok(base);
            }
            let base_node = self.nodes.get(&base).context("missing base node")?.clone();
            let overlay_node = self
                .nodes
                .get(&overlay)
                .context("missing overlay node")?
                .clone();
            let (CachedKind::Directory(base_dir), CachedKind::Directory(overlay_dir)) =
                (base_node.kind, overlay_node.kind)
            else {
                return Ok(overlay);
            };
            self.charge_work(base_dir.entries.len() + overlay_dir.entries.len())?;
            let mut merged = (*base_dir).clone();
            // Later directories own metadata wholesale, including omissions.
            merged.data = overlay_dir.data.clone();
            for (name, overlay_link) in &overlay_dir.entries {
                let link = if let Some(base_link) = merged.entries.get(name) {
                    let cid = self
                        .merge(base_link.cid, overlay_link.cid, depth + 1)
                        .await?;
                    if cid == overlay_link.cid {
                        overlay_link.clone()
                    } else if cid == base_link.cid {
                        base_link.clone()
                    } else {
                        Link {
                            cid,
                            size: self
                                .nodes
                                .get(&cid)
                                .context("missing merged directory")?
                                .size,
                        }
                    }
                } else {
                    overlay_link.clone()
                };
                merged.entries.insert(name.clone(), link);
            }
            // Composer v1 selects the base representation when both inputs
            // match the composed entries and metadata (e.g. CIDv0 vs CIDv1).
            if merged == *base_dir {
                return Ok(base);
            }
            if merged == *overlay_dir {
                return Ok(overlay);
            }
            self.intern_directory(merged, depth)
        })
    }
}

#[cfg(test)]
#[path = "composer_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "composer_property_tests.rs"]
mod property_tests;
