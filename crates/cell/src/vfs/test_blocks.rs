//! Content-addressed blocks for filesystem tests.
use cid::Cid;
use ipld_dagpb::{PbLink, PbNode};
use sha2::{Digest, Sha256};
use std::path::Path;

pub type Block = (Cid, Vec<u8>);

pub fn cid(codec: u64, bytes: &[u8]) -> Cid {
    Cid::new_v1(
        codec,
        cid::multihash::Multihash::wrap(0x12, &Sha256::digest(bytes)).unwrap(),
    )
}

pub fn directory(links: &[(&str, Cid, u64)]) -> Block {
    let bytes = PbNode {
        data: Some(bytes::Bytes::from_static(&[8, 1])),
        links: links
            .iter()
            .map(|(name, cid, size)| PbLink {
                name: Some((*name).to_owned()),
                cid: *cid,
                size: Some(*size),
            })
            .collect(),
    }
    .into_bytes();
    (cid(0x70, &bytes), bytes)
}

pub fn persist(path: &Path, block: &Block) -> Cid {
    std::fs::write(path.join(format!("{}.unixfs-block", block.0)), &block.1).unwrap();
    block.0
}

pub fn serve(blocks: std::collections::HashMap<Cid, Vec<u8>>) -> ipfs::HttpClient {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    socket.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(socket).unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut line = String::new();
            if tokio::io::BufReader::new(&mut stream)
                .read_line(&mut line)
                .await
                .is_err()
            {
                continue;
            }
            let key = line
                .split_whitespace()
                .nth(1)
                .and_then(|path| path.strip_prefix("/api/v0/block/get?arg="))
                .and_then(|id| id.parse::<Cid>().ok());
            let (status, body) = match key.and_then(|key| blocks.get(&key)) {
                Some(bytes) => ("200 OK", bytes.as_slice()),
                None => ("404 Not Found", &[][..]),
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            if stream.write_all(header.as_bytes()).await.is_ok() {
                let _ = stream.write_all(body).await;
            }
        }
    });
    ipfs::HttpClient::new(format!("http://{address}"))
}

/// Supply decoded metadata directly to tests of the path resolver and stub builder.
#[cfg(test)]
impl super::CidTree {
    pub(crate) fn seed_test_listing(&self, entries: Vec<super::DirEntry>) {
        self.dir_cache
            .lock()
            .unwrap()
            .put(*self.root_cid(), entries);
    }
}
