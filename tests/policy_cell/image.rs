//! Read-only UnixFS fixture. PID0 reads the policy image and configuration
//! through the normal CidTree without a daemon or a host-directory mount.
use anyhow::Result;
use axum::{extract::Query, http::StatusCode, routing::post, Json, Router};
use cid::Cid;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Default)]
struct Blocks(HashMap<String, Vec<u8>>);

type Link = (Cid, usize);

fn varint(mut n: usize, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push((n as u8) | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn field(tag: u8, data: &[u8], out: &mut Vec<u8>) {
    out.push(tag);
    varint(data.len(), out);
    out.extend(data);
}

impl Blocks {
    fn insert(&mut self, codec: u64, bytes: Vec<u8>) -> Cid {
        let hash = cid::multihash::Multihash::wrap(0x12, &Sha256::digest(&bytes)).unwrap();
        let cid = Cid::new_v1(codec, hash);
        self.0.insert(cid.to_string(), bytes);
        cid
    }

    fn node(&mut self, links: &[(&str, Link)], data: &[u8]) -> Link {
        let mut bytes = vec![];
        let mut children = 0;
        for (name, (cid, size)) in links {
            let mut link = vec![];
            field(10, &cid.to_bytes(), &mut link);
            if !name.is_empty() {
                field(18, name.as_bytes(), &mut link);
            }
            link.push(24);
            varint(*size, &mut link);
            field(18, &link, &mut bytes);
            children += size;
        }
        field(10, data, &mut bytes);
        let size = children + bytes.len();
        (self.insert(0x70, bytes), size)
    }

    fn file(&mut self, bytes: &[u8]) -> Link {
        let mut data = vec![8, 2, 24];
        varint(bytes.len(), &mut data);
        let mut links = vec![];
        for chunk in bytes.chunks(256 * 1024) {
            data.push(32);
            varint(chunk.len(), &mut data);
            links.push(("", (self.insert(0x55, chunk.to_vec()), chunk.len())));
        }
        self.node(&links, &data)
    }
}

pub(super) struct Image {
    pub root: Cid,
    pub backend: ipfs::HttpClient,
    pub staging: tempfile::TempDir,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for Image {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(super) fn command() -> Result<Vec<u8>> {
    Ok(wat::parse_str(include_str!(
        "../fixtures/counted-start-component.wat"
    ))?)
}

#[derive(serde::Deserialize)]
struct Request {
    arg: String,
}

impl Image {
    pub async fn new(mode: &str) -> Result<Self> {
        let wasm = std::fs::read("target/policy-cell/policy.wasm")?;
        let config = super::acceptance::config();
        let mut blocks = Blocks::default();
        let policy = blocks.file(&wasm);
        let users = blocks.file(&config);
        // Test PID0 registers the CID. Only the policy needs the actual bytes.
        let mode = if mode == "images" {
            let bytes = command()?;
            format!(
                "images {} {}",
                hex::encode(cell::routing_key::derive(&bytes).to_bytes()),
                hex::encode(bytes)
            )
        } else {
            mode.to_owned()
        };
        let setting = blocks.file(mode.as_bytes());
        let kernel = blocks.file(&std::fs::read("target/policy-cell/kernel.wasm")?);
        let boot = if mode == "absent" {
            blocks.node(&[("kernel.wasm", kernel)], &[8, 1])
        } else {
            blocks.node(&[("auth.wasm", policy), ("kernel.wasm", kernel)], &[8, 1])
        };
        let etc = blocks.node(&[("mode", setting), ("users", users)], &[8, 1]);
        let (root, _) = blocks.node(&[("boot", boot), ("etc", etc)], &[8, 1]);
        let sizes = [
            (policy.0.to_string(), wasm.len()),
            (users.0.to_string(), config.len()),
            (setting.0.to_string(), mode.len()),
        ];
        Self::serve(blocks, root, sizes).await
    }

    /// Keep both stock components identical while replacing only the command directory.
    pub async fn owner(command: Option<&[u8]>) -> Result<(Self, Option<Cid>)> {
        let mut blocks = Blocks::default();
        let kernel = blocks.file(&std::fs::read("std/kernel/bin/main.wasm")?);
        let wasm = std::fs::read("target/owner-policy.wasm")?;
        let auth = blocks.file(&wasm);
        let boot = blocks.node(&[("auth.wasm", auth), ("kernel.wasm", kernel)], &[8, 1]);
        let bin = command.map(|bytes| {
            let file = blocks.file(bytes);
            blocks.node(&[("test.wasm", file)], &[8, 1])
        });
        let mut entries = vec![("boot", boot)];
        if let Some(directory) = bin {
            entries.insert(0, ("bin", directory));
        }
        let (root, _) = blocks.node(&entries, &[8, 1]);
        Ok((
            Self::serve(blocks, root, [(auth.0.to_string(), wasm.len())]).await?,
            bin.map(|link| link.0),
        ))
    }

    async fn serve<const N: usize>(
        blocks: Blocks,
        root: Cid,
        sizes: [(String, usize); N],
    ) -> Result<Self> {
        let blocks = std::sync::Arc::new(blocks.0);
        let routes = Router::new()
            .route(
                "/api/v0/block/get",
                post(move |Query(req): Query<Request>| async move {
                    blocks.get(&req.arg).cloned().ok_or(StatusCode::NOT_FOUND)
                }),
            )
            .route(
                "/api/v0/files/stat",
                post(move |Query(req): Query<Request>| async move {
                    let cid = req.arg.trim_start_matches("/ipfs/");
                    let (_, size) = sizes
                        .iter()
                        .find(|(id, _)| id == cid)
                        .ok_or(StatusCode::NOT_FOUND)?;
                    Ok::<_, StatusCode>(Json(
                        serde_json::json!({"Hash":cid, "Type":"file", "Size":size}),
                    ))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let backend = ipfs::HttpClient::new(format!("http://{}", listener.local_addr()?));
        let server = tokio::spawn(async move { axum::serve(listener, routes).await });
        Ok(Self {
            root,
            backend,
            staging: tempfile::tempdir()?,
            server,
        })
    }
}
