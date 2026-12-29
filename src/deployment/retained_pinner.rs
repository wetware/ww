//! Cache reads for deployment content without destructive shared-pin cleanup.

use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use cache::{FsCancellation, PathWriteScope, Pinner};
use cid::Cid;

/// The Host caches local staged files. Only deployment code acquires Kubo pins.
/// An open descriptor holds a staging lease even if ARC evicts the entry.
pub struct RetainedPinner {
    client: ipfs::HttpClient,
}

impl RetainedPinner {
    pub fn new(client: ipfs::HttpClient) -> Self {
        Self { client }
    }

    async fn read_verified(
        &self,
        cid: Cid,
        subpath: &str,
        cancellation: Option<&FsCancellation>,
    ) -> Result<Vec<u8>> {
        let read = cell::image::read_verified_path(&self.client, cid, subpath);
        match cancellation {
            Some(cancellation) => tokio::select! {
                biased;
                () = cancellation.cancelled() => Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "verified IPFS read root closed",
                ).into()),
                result = read => result,
            },
            None => read.await,
        }
    }
}

#[async_trait]
impl Pinner for RetainedPinner {
    async fn pin(&self, _cid: &Cid) -> Result<()> {
        Ok(())
    }

    async fn unpin(&self, _cid: &Cid) -> Result<()> {
        Ok(())
    }

    async fn fetch(&self, cid: &Cid) -> Result<Vec<u8>> {
        self.read_verified(*cid, "", None).await
    }

    async fn fetch_path(&self, cid: &Cid, subpath: &str) -> Result<Vec<u8>> {
        self.read_verified(*cid, subpath, None).await
    }

    async fn list_directory(
        &self,
        cid: &Cid,
        subpath: &str,
    ) -> Result<Option<Vec<cache::DirectoryEntry>>> {
        cell::image::read_verified_directory(&self.client, *cid, subpath).await
    }

    async fn fetch_to_path_scoped(
        &self,
        cid: &Cid,
        dst: &Path,
        write: &PathWriteScope,
    ) -> Result<()> {
        write
            .write_fetched_bytes(
                dst,
                self.read_verified(*cid, "", Some(write.cancellation())),
            )
            .await
    }

    async fn fetch_path_to_path_scoped(
        &self,
        cid: &Cid,
        subpath: &str,
        dst: &Path,
        write: &PathWriteScope,
    ) -> Result<()> {
        write
            .write_fetched_bytes(
                dst,
                self.read_verified(*cid, subpath, Some(write.cancellation())),
            )
            .await
    }

    async fn size(&self, cid: &Cid) -> Result<u64> {
        let stat = self
            .client
            .mfs()
            .files_stat(&format!("/ipfs/{cid}"), false)
            .await?;
        // Directory subpaths can materialize multiple files. Without a total
        // staged-byte charge, keep their generation only for active readers.
        Ok(if stat.entry_type == "file" {
            stat.size.max(1)
        } else {
            u64::MAX
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn cache_residency_does_not_change_kubo_pins() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let pinner = RetainedPinner::new(client);
        let cid = "bafkreigh2akiscaildcw453gm7nmiv5df6b5u3rtmw3klhyxqqzkjureme"
            .parse()
            .unwrap();
        pinner.pin(&cid).await.unwrap();
        pinner.unpin(&cid).await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
    }

    // Value: protects=closing a guest filesystem root cancels its verified Kubo read and releases Host foreground capacity; fails_when=scoped materialization ignores FsCancellation; why_new=verified block reads replaced the cancellation-aware cat writer; seam=none
    #[tokio::test]
    async fn scoped_verified_fetch_stops_when_origin_closes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let (host_owner, host) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::new(8, 2, 8).unwrap(),
        )
        .unwrap();
        let (origin, origin_owner, origin_finalizer, completion) =
            host.try_filesystem_scope().unwrap();
        let cache = cache::PinsetCache::new(
            std::sync::Arc::new(RetainedPinner::new(client)),
            1024,
            host.clone(),
        )
        .await
        .unwrap();
        let cid = cell::vfs::test_blocks::cid(0x55, b"nested child");
        let staged = cache
            .staged_content_in(&origin, host.try_logical_io().unwrap(), &cid)
            .await
            .unwrap();
        let mut materialize = Box::pin(cache.materialize_staged(&staged, None));
        let (mut socket, _) = tokio::select! {
            accepted = listener.accept() => accepted.unwrap(),
            result = &mut materialize => panic!("materialization ended before Kubo read: {result:?}"),
        };
        let mut request = vec![0; 4096];
        let count = socket.read(&mut request).await.unwrap();
        assert!(
            String::from_utf8_lossy(&request[..count]).contains("/api/v0/block/get"),
            "verified materialization did not use block/get"
        );
        assert!(host.try_foreground().is_err());

        drop(origin_owner);
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), &mut materialize)
            .await
            .expect("verified Kubo read ignored origin cancellation");
        assert!(result.is_err());

        drop(materialize);
        drop(staged);
        assert!(host.try_foreground().is_ok());
        origin_finalizer.run().await.unwrap();
        completion.wait().await.unwrap();
        drop(cache);
        host_owner.shutdown().await.unwrap();
    }
}
