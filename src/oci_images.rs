//! Local OCI layout acquisition. This module verifies bytes only; it grants no
//! execution authority and performs no Host or IPFS interaction.

use anyhow::{bail, ensure, Context, Result};
use native_oci::{Reference, Registry};
use serde::Serialize;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

pub const DEFAULT_REGISTRY: &str = native_oci::DEFAULT_REGISTRY;
const DOCKER_ENDPOINT: &str = "https://registry-1.docker.io";

/// Trusted caller settings. The Host will supply these explicitly when it
/// invokes the same acquisition path on a blocking worker.
#[derive(Clone, Debug)]
pub struct AcquireOptions {
    pub default_registry: String,
    pub endpoint: Option<String>,
}

impl Default for AcquireOptions {
    fn default() -> Self {
        Self {
            default_registry: DEFAULT_REGISTRY.to_owned(),
            endpoint: None,
        }
    }
}

/// Verified result of one local acquisition. `reference` pins the exact
/// top-level distribution bytes; `manifest_digest` identifies the selected
/// linux/arm64 manifest. Neither implies permission to execute.
#[derive(Debug, Serialize)]
pub struct AcquiredImage {
    pub reference: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub platform: String,
    pub layer_digests: Vec<String>,
    pub diff_ids: Vec<String>,
    pub expanded_bytes: u64,
    pub downloaded_bytes: u64,
    pub reused_bytes: u64,
    pub layout: PathBuf,
}

fn private_uid() -> u32 {
    // SAFETY: geteuid takes no arguments.
    unsafe { libc::geteuid() }
}

fn ensure_private_layout(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "OCI layout path must be absolute");
    if !path.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.uid() == private_uid() && metadata.mode() & 0o077 == 0,
        "OCI layout {} must be an owned mode 0700 directory",
        path.display()
    );
    Ok(())
}

/// Default private layout under `$HOME/.ww/oci`. Create `.ww` with mode 0700
/// when absent, but do not alter an existing directory.
pub fn local_layout(home: &Path) -> Result<PathBuf> {
    ensure!(home.is_absolute(), "HOME must be absolute");
    let ww = home.join(".ww");
    if !ww.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(&ww)?;
    }
    ensure!(
        ww.symlink_metadata()?.is_dir(),
        "{} must be a directory",
        ww.display()
    );
    let layout = ww.join("oci");
    ensure_private_layout(&layout)?;
    Ok(layout)
}

fn registry_reference(input: &str, default_registry: &str) -> Result<String> {
    match Reference::parse(input, default_registry)? {
        Reference::Registry(reference) => Ok(reference),
        Reference::Ipfs(_) => {
            bail!("IPFS OCI layout acquisition is not available yet");
        }
    }
}

/// Reject unsupported reference classes before touching HOME, layout or network.
pub fn validate_supported_reference(input: &str, default_registry: &str) -> Result<()> {
    registry_reference(input, default_registry).map(|_| ())
}

/// Acquire and verify one registry image into a private local OCI layout.
/// Call from a blocking worker outside an async runtime.
pub fn acquire_local(
    input: &str,
    layout: &Path,
    options: &AcquireOptions,
) -> Result<AcquiredImage> {
    let reference = registry_reference(input, &options.default_registry)?;
    ensure_private_layout(layout)?;
    let authority = reference
        .split_once('/')
        .context("missing registry authority")?
        .0;
    let mut registry = Registry::new()?;
    let endpoint = options.endpoint.as_deref().or_else(|| {
        matches!(authority, "docker.io" | "index.docker.io").then_some(DOCKER_ENDPOINT)
    });
    if let Some(endpoint) = endpoint {
        registry = registry.with_endpoint(authority, endpoint)?;
    }
    let pull = registry.pull(layout, &reference, "linux/arm64")?;
    let image = pull.image;
    Ok(AcquiredImage {
        reference: image.reference,
        manifest_digest: image.manifest_digest,
        config_digest: image.config_digest,
        platform: image.platform,
        layer_digests: image.layer_digests,
        diff_ids: image.diff_ids,
        expanded_bytes: image.expanded_bytes,
        downloaded_bytes: pull.downloaded_bytes,
        reused_bytes: pull.reused_bytes,
        layout: layout.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_oci::verify_cached;
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::{
        collections::BTreeMap,
        io::{BufRead, BufReader, Write},
        net::{SocketAddr, TcpListener, TcpStream},
        os::unix::fs::PermissionsExt,
        thread,
    };

    const INDEX: &str = "application/vnd.oci.image.index.v1+json";
    const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
    const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
    const TAR: &str = "application/vnd.oci.image.layer.v1.tar";

    fn digest(bytes: &[u8]) -> String {
        format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
    }

    struct Fixture {
        repo: &'static str,
        tag: &'static str,
        objects: BTreeMap<String, (&'static str, Vec<u8>)>,
        index: String,
        manifest: String,
    }

    impl Fixture {
        fn new(repo: &'static str, tag: &'static str) -> Self {
            let mut objects = BTreeMap::new();
            let mut insert = |media: &'static str, bytes: Vec<u8>| -> Value {
                let digest = digest(&bytes);
                let desc = json!({
                    "mediaType": media,
                    "digest": digest,
                    "size": bytes.len()
                });
                objects.insert(digest, (media, bytes));
                desc
            };
            let layer_bytes = vec![0u8; 1024];
            let diff_id = digest(&layer_bytes);
            let layer = insert(TAR, layer_bytes);
            let config = insert(
                CONFIG,
                json!({
                    "architecture": "arm64",
                    "os": "linux",
                    "config": {"Cmd": ["/bin/sh"], "Env": ["VERSION=1"]},
                    "rootfs": {"type": "layers", "diff_ids": [diff_id]}
                })
                .to_string()
                .into_bytes(),
            );
            let manifest = insert(
                MANIFEST,
                json!({
                    "schemaVersion": 2,
                    "mediaType": MANIFEST,
                    "config": config,
                    "layers": [layer]
                })
                .to_string()
                .into_bytes(),
            );
            let manifest_digest = manifest["digest"].as_str().unwrap().to_owned();
            let mut descriptor = manifest;
            descriptor["platform"] = json!({"architecture": "arm64", "os": "linux"});
            let index = insert(
                INDEX,
                json!({
                    "schemaVersion": 2,
                    "mediaType": INDEX,
                    "manifests": [descriptor]
                })
                .to_string()
                .into_bytes(),
            );
            let index_digest = index["digest"].as_str().unwrap().to_owned();
            Self {
                repo,
                tag,
                objects,
                index: index_digest,
                manifest: manifest_digest,
            }
        }

        fn run<T>(&self, action: impl FnOnce(&str) -> T) -> T {
            struct Stop(SocketAddr);
            impl Drop for Stop {
                fn drop(&mut self) {
                    let _ = TcpStream::connect(self.0);
                }
            }
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            thread::scope(|scope| {
                scope.spawn(|| {
                    for stream in listener.incoming() {
                        if !self.respond(stream.unwrap()) {
                            break;
                        }
                    }
                });
                let _stop = Stop(addr);
                action(&format!("http://{addr}"))
            })
        }

        fn respond(&self, mut stream: TcpStream) -> bool {
            let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
            let Some(request) = lines.next() else {
                return false;
            };
            let path = request
                .strip_prefix("GET ")
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let rest = path.strip_prefix(&format!("/v2/{}/", self.repo)).unwrap();
            let (kind, key) = rest.split_once('/').unwrap();
            let key = if kind == "manifests" && key == self.tag {
                self.index.as_str()
            } else {
                key
            };
            let (media, body) = &self.objects[key];
            assert_eq!(
                kind,
                if matches!(*media, INDEX | MANIFEST) {
                    "manifests"
                } else {
                    "blobs"
                }
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {media}\r\n\
                 Docker-Content-Digest: {}\r\nContent-Length: {}\r\n\r\n",
                digest(body),
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
            true
        }
    }

    #[test]
    fn short_reference_pulls_into_private_layout_and_reuses_verified_blobs() {
        let fixture = Fixture::new("library/rust", "bookworm");
        fixture.run(|endpoint| {
            let dir = tempfile::tempdir().unwrap();
            let layout = local_layout(dir.path()).unwrap();
            let metadata = layout.symlink_metadata().unwrap();
            assert_eq!(metadata.mode() & 0o777, 0o700);
            let options = AcquireOptions {
                default_registry: DEFAULT_REGISTRY.to_owned(),
                endpoint: Some(endpoint.to_owned()),
            };
            let first = acquire_local("rust:bookworm", &layout, &options).unwrap();
            assert_eq!(
                first.reference,
                format!("docker.io/library/rust@{}", fixture.index)
            );
            assert_eq!(first.manifest_digest, fixture.manifest);
            assert_eq!(first.platform, "linux/arm64");
            assert_eq!(first.reused_bytes, 0);
            assert!(first.downloaded_bytes > 0);
            assert_eq!(first.layout, layout);
            let verified = verify_cached(&layout, &first.reference, "linux/arm64").unwrap();
            assert_eq!(verified.manifest_digest, fixture.manifest);
            let second = acquire_local("rust:bookworm", &layout, &options).unwrap();
            assert!(second.reused_bytes > 0);
            assert_eq!(second.reference, first.reference);
        });
    }

    #[test]
    fn acquisition_refuses_ipfs_and_non_private_layouts_before_network() {
        let dir = tempfile::tempdir().unwrap();
        let layout = dir.path().join("oci");
        let ipfs = acquire_local(
            "/ipfs/bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354",
            &layout,
            &AcquireOptions::default(),
        )
        .unwrap_err();
        assert!(ipfs
            .to_string()
            .contains("IPFS OCI layout acquisition is not available"));
        assert!(!layout.exists());
        assert!(validate_supported_reference("/ipfs/not-a-cid", DEFAULT_REGISTRY).is_err());
        validate_supported_reference("rust:bookworm", DEFAULT_REGISTRY).unwrap();

        std::fs::create_dir(&layout).unwrap();
        std::fs::set_permissions(&layout, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = acquire_local(
            "example.test/ns/image:tag",
            &layout,
            &AcquireOptions::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("owned mode 0700"), "{error}");
    }
}
