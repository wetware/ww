//! Cache reads for deployment content without destructive shared-pin cleanup.

use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use cache::{PathWriteScope, Pinner};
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
        self.client.fetch(cid).await
    }

    async fn fetch_path(&self, cid: &Cid, subpath: &str) -> Result<Vec<u8>> {
        self.client.fetch_path(cid, subpath).await
    }

    async fn fetch_to_path(&self, cid: &Cid, dst: &Path) -> Result<()> {
        self.client.fetch_to_path(cid, dst).await
    }

    async fn fetch_path_to_path(&self, cid: &Cid, subpath: &str, dst: &Path) -> Result<()> {
        self.client.fetch_path_to_path(cid, subpath, dst).await
    }

    async fn fetch_to_path_scoped(
        &self,
        cid: &Cid,
        dst: &Path,
        write: &PathWriteScope,
    ) -> Result<()> {
        self.client.fetch_to_path_scoped(cid, dst, write).await
    }

    async fn fetch_path_to_path_scoped(
        &self,
        cid: &Cid,
        subpath: &str,
        dst: &Path,
        write: &PathWriteScope,
    ) -> Result<()> {
        self.client
            .fetch_path_to_path_scoped(cid, subpath, dst, write)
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
}
