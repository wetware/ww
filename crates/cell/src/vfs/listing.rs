use super::{
    CidTree, DirEntry, EntryType, ListingCancelled, TraversalLogicalLease, DIRLIST_SUFFIX,
    MAX_DIRECTORY_LINKS, MAX_LISTING_METADATA_BYTES,
};
use crate::image::codec::{self, Node};
use anyhow::{bail, Result};
use cid::Cid;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;

pub(super) async fn read(
    tree: &CidTree,
    transaction: &cache::ForegroundTransaction,
    scope: &cache::FsScope,
    cid: &Cid,
    logical: Option<Arc<TraversalLogicalLease>>,
) -> Result<Vec<DirEntry>> {
    let mut source = ListingBlocks {
        tree,
        transaction,
        scope,
        logical,
        remaining_bytes: MAX_LISTING_METADATA_BYTES,
        deadline: tokio::time::Instant::now() + ipfs::transfer::TOTAL_TIMEOUT,
    };
    let (_, node) = source.read(*cid, u64::MAX).await?;
    let Node::Directory(directory) = node else {
        bail!("expected UnixFS directory at {cid}");
    };
    anyhow::ensure!(
        directory.entries.len() <= MAX_DIRECTORY_LINKS,
        "directory link limit exceeded"
    );
    let mut entries = Vec::with_capacity(directory.entries.len());
    for (name, link) in directory.entries {
        let (entry_type, size) = if link.cid.codec() == 0x55 {
            anyhow::ensure!(
                link.size <= codec::MAX_BLOCK_BYTES as u64,
                "raw file exceeds block limit"
            );
            (EntryType::File, link.size)
        } else {
            let (bytes, child) = source.read(link.cid, link.size).await?;
            match child {
                Node::Directory(_) => (EntryType::Dir, 0),
                Node::File { file, .. } => (EntryType::File, file.logical_size),
                Node::Raw { logical_size, .. } => (EntryType::File, logical_size),
                Node::Symlink { .. } => {
                    let target = String::from_utf8(codec::file_inline(&bytes)?.to_vec())?;
                    let size = target.len() as u64;
                    (EntryType::Symlink { target }, size)
                }
            }
        };
        entries.push(DirEntry {
            name,
            cid: link.cid.to_string(),
            entry_type,
            size,
        });
    }
    if scope.cancellation().is_cancelled() {
        return Err(ListingCancelled.into());
    }

    Ok(entries)
}

struct ListingBlocks<'a> {
    tree: &'a CidTree,
    transaction: &'a cache::ForegroundTransaction,
    scope: &'a cache::FsScope,
    logical: Option<Arc<TraversalLogicalLease>>,
    remaining_bytes: usize,
    deadline: tokio::time::Instant,
}

impl ListingBlocks<'_> {
    async fn read(&mut self, cid: Cid, max_wire_bytes: u64) -> Result<(Vec<u8>, Node)> {
        anyhow::ensure!(cid.codec() == 0x70, "unsupported directory metadata codec");
        let cancellation = self.scope.cancellation();
        if cancellation.is_cancelled() {
            return Err(ListingCancelled.into());
        }
        let path = self.tree.staging_dir.join(format!("{cid}{DIRLIST_SUFFIX}"));
        let deadline = self.deadline;
        let limit = self
            .remaining_bytes
            .min(codec::MAX_BLOCK_BYTES)
            .min(usize::try_from(max_wire_bytes).unwrap_or(usize::MAX));
        anyhow::ensure!(limit > 0, "directory metadata byte limit exceeded");
        let read_path = path.clone();
        let lease = self.logical.clone();
        let cached = self
            .transaction
            .run_blocking(
                cache::FilesystemOperation::ListingRead,
                move || -> std::io::Result<_> {
                    let _lease = lease;
                    read_cached_block(&read_path, limit)
                },
            )
            .await?
            .into_inner()?;
        if let Some(bytes) = cached {
            anyhow::ensure!(
                bytes.len() <= limit,
                "cached directory metadata byte limit exceeded"
            );
            self.remaining_bytes -= bytes.len();
            let node = codec::decode(&cid, bytes.clone())?;
            return Ok((bytes, node));
        }

        let ipfs = self.tree.ipfs.clone();
        let lease = self.logical.clone();
        #[cfg(any(test, feature = "test-support"))]
        let request_scope = self.scope.clone();
        let bytes = self
            .transaction
            .run_operation(cache::FilesystemOperation::ListingRead, async move {
                let _lease = lease;
                let result = tokio::select! {
                    biased;
                    () = cancellation.cancelled() => Err(ListingCancelled.into()),
                    result = tokio::time::timeout_at(deadline, ipfs.block_get(&cid, limit)) => result.map_err(|_| ipfs::KuboOperationTimeout::total("directory listing"))?,
                };
                #[cfg(any(test, feature = "test-support"))]
                request_scope.test_event(
                    cache::FilesystemOperation::ListingRead,
                    cache::FsTestStage::Completed,
                    None,
                );
                result
            })
            .await?
            .into_inner()?;
        if self.scope.cancellation().is_cancelled() {
            return Err(ListingCancelled.into());
        }
        self.remaining_bytes -= bytes.len();
        let node = codec::decode(&cid, bytes.clone())?;
        let lease = self.logical.clone();
        let bytes = self
            .transaction
            .run_blocking(cache::FilesystemOperation::ListingWrite, move || {
                let _lease = lease;
                // Publish complete blocks so concurrent readers see a single immutable value.
                let _ = persist_block(&path, &bytes);
                bytes
            })
            .await?
            .into_inner();
        Ok((bytes, node))
    }
}

fn persist_block(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().expect("cache block has a staging directory");
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.persist(path)?;
    Ok(())
}

fn read_cached_block(path: &Path, limit: usize) -> std::io::Result<Option<Vec<u8>>> {
    let file = match rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .map(std::fs::File::from)
    .map_err(std::io::Error::from)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "expected cached UnixFS block file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}
