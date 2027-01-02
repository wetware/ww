//! Local OCI layout acquisition from a registry or a Kubo-hosted UnixFS OCI
//! layout. This module verifies bytes only; it grants no execution authority.

use anyhow::{bail, ensure, Context, Result};
pub use native_oci::Reference;
use native_oci::{LayoutCache, LayoutPlanner, ObjectDescriptor, Registry};
use serde::Serialize;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tokio::io::AsyncWriteExt;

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
    pub root_digest: String,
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
        Reference::Ipfs(_) => bail!("IPFS references use acquire_ipfs"),
    }
}

/// Acquire and verify one registry image into a private local OCI layout.
/// Call from a blocking worker outside an async runtime.
pub fn acquire_local(
    input: &str,
    layout: &Path,
    options: &AcquireOptions,
) -> Result<AcquiredImage> {
    acquire_registry(input, layout, options, || Ok(()))
}

pub(crate) fn acquire_registry<G>(
    input: &str,
    layout: &Path,
    options: &AcquireOptions,
    admit: impl Fn() -> Result<G>,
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
    let pull = registry.pull_guarded(layout, &reference, native_oci::PLATFORM, admit)?;
    let image = pull.image;
    Ok(AcquiredImage {
        reference: image.reference,
        root_digest: image.root_digest,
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

fn object_path(root: &str, object: &ObjectDescriptor) -> Result<String> {
    Ok(format!("{root}/blobs/sha256/{}", object.hex()?))
}

async fn stream_layer(
    cache: &LayoutCache,
    client: &crate::ipfs::HttpClient,
    path: &str,
    object: &ObjectDescriptor,
) -> Result<()> {
    let partial = cache.partial_path();
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .context("create reserved OCI partial object")?;
    let mut file = tokio::fs::File::from_std(file);
    let streamed = client.cat_to_writer(path, &mut file).await;
    let result = match streamed {
        Ok(count) if count == object.size as u64 => file.flush().await.map_err(Into::into),
        Ok(count) => Err(anyhow::anyhow!(
            "layer size mismatch: expected {}, received {count}",
            object.size
        )),
        Err(error) => Err(error),
    };
    drop(file);
    if let Err(error) = result {
        let _ = fs::remove_file(&partial);
        return Err(error).with_context(|| format!("read {path} from Kubo"));
    }
    cache
        .adopt_partial(object)
        .with_context(|| format!("verify downloaded layer {}", object.digest))
}

/// Acquire and verify one `/ipfs/<cid>` UnixFS OCI layout from Kubo into the
/// same private local layout store as registry pulls. Only selected platform
/// JSON objects and layer blobs are retrieved.
pub async fn acquire_ipfs(cid: &cid::Cid, layout: &Path, ipfs_url: &str) -> Result<AcquiredImage> {
    acquire_layout(cid, layout, ipfs_url, || Ok(())).await
}

pub(crate) async fn acquire_layout<G>(
    cid: &cid::Cid,
    layout: &Path,
    ipfs_url: &str,
    admit: impl Fn() -> Result<G>,
) -> Result<AcquiredImage> {
    let client = crate::ipfs::HttpClient::new(ipfs_url.to_owned());
    let root = format!("/ipfs/{cid}");
    let oci_layout = client
        .cat_bounded(
            &format!("{root}/oci-layout"),
            native_oci::LAYOUT_VERSION_LIMIT,
        )
        .await
        .context("read OCI layout version from Kubo")?;
    let index = client
        .cat_bounded(&format!("{root}/index.json"), native_oci::JSON_LIMIT)
        .await
        .context("read OCI layout index from Kubo")?;
    let mut planner = LayoutPlanner::start(&oci_layout, &index, native_oci::PLATFORM)?;
    ensure_private_layout(layout)?;
    let cache = LayoutCache::open(layout)?;
    // A flat index is already in hand. Preserve its exact bytes once so
    // offline verification follows the same root as a registry pull.
    if let Some(descriptor) = planner.layout_index() {
        if !cache.contains(&descriptor)? {
            cache.store(&descriptor, &index[..])?;
        }
    }
    let mut downloaded_bytes = (oci_layout.len() + index.len()) as u64;
    let mut reused_bytes = 0u64;
    let mut plan = None;
    while let Some(object) = planner.next_descriptor() {
        let bytes = if cache.contains(&object)? {
            reused_bytes = reused_bytes
                .checked_add(object.size as u64)
                .context("reused byte count overflow")?;
            cache.read_json(&object)?
        } else {
            let path = object_path(&root, &object)?;
            let bytes = client
                .cat_bounded(&path, object.size)
                .await
                .with_context(|| format!("read {path} from Kubo"))?;
            cache.store(&object, &bytes[..])?;
            downloaded_bytes = downloaded_bytes
                .checked_add(bytes.len() as u64)
                .context("downloaded byte count overflow")?;
            bytes
        };
        if let Some(completed) = planner.feed(&bytes)? {
            plan = Some(completed);
            break;
        }
    }
    let plan = plan.context("incomplete OCI layout plan")?;
    for layer in &plan.layers {
        if cache.contains(layer)? {
            reused_bytes = reused_bytes
                .checked_add(layer.size as u64)
                .context("reused byte count overflow")?;
            continue;
        }
        let path = object_path(&root, layer)?;
        stream_layer(&cache, &client, &path, layer).await?;
        downloaded_bytes = downloaded_bytes
            .checked_add(layer.size as u64)
            .context("downloaded byte count overflow")?;
    }
    let reference = format!("ipfs/{}@{}", hex::encode(cid.to_bytes()), plan.root.digest);
    let image =
        cache.verify_and_commit_guarded(&plan.root, &reference, native_oci::PLATFORM, admit)?;
    Ok(AcquiredImage {
        reference: image.reference,
        root_digest: image.root_digest,
        manifest_digest: image.manifest_digest,
        config_digest: image.config_digest,
        platform: image.platform,
        layer_digests: image.layer_digests,
        diff_ids: image.diff_ids,
        expanded_bytes: image.expanded_bytes,
        downloaded_bytes,
        reused_bytes,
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
            assert_eq!(first.root_digest, fixture.index);
            assert_eq!(first.manifest_digest, fixture.manifest);
            assert_ne!(first.root_digest, first.manifest_digest);
            assert_eq!(first.platform, "linux/arm64");
            assert_eq!(first.reused_bytes, 0);
            assert!(first.downloaded_bytes > 0);
            assert_eq!(first.layout, layout);
            let verified = verify_cached(&layout, &first.reference, "linux/arm64").unwrap();
            assert_eq!(verified.manifest_digest, fixture.manifest);
            let second = acquire_local("rust:bookworm", &layout, &options).unwrap();
            assert!(second.reused_bytes > 0);
            assert_eq!(second.reference, first.reference);
            let direct =
                acquire_local(&format!("rust@{}", fixture.manifest), &layout, &options).unwrap();
            assert_eq!(direct.root_digest, fixture.manifest);
            assert_eq!(direct.root_digest, direct.manifest_digest);
        });
    }

    #[test]
    fn registry_acquisition_refuses_ipfs_and_non_private_layouts_before_network() {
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
            .contains("IPFS references use acquire_ipfs"));
        assert!(!layout.exists());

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

    #[test]
    fn runtime_pull_acquires_registry_image() {
        let fixture = Fixture::new("library/rust", "bookworm");
        fixture.run(|endpoint| {
            let dir = tempfile::tempdir().unwrap();
            let layout = dir.path().join("oci");
            let settings = crate::container_pull::Settings::new(
                Some(layout.clone()),
                DEFAULT_REGISTRY.to_owned(),
                Some(endpoint.to_owned()),
            );
            let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
            let owner = authority::UserId::from_public_key(&key.verifying_key()).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                use crate::launcher::issuance::{ExecutionCeiling, ExecutionFactory};
                use authority::ExecutionIssuer;
                let (engine, _publisher) = cell::engine::runtime_engine().unwrap();
                let attempt = ExecutionFactory::new(
                    false,
                    authority::EpochGuard::fixed(authority::Epoch::zero()),
                    engine,
                    None,
                    rpc::CachePolicy::Shared,
                    crate::services::test_filesystem_resources(),
                    None,
                    rpc::outbound::OutboundRegistry::default(),
                    ExecutionCeiling::general(Default::default()),
                )
                .with_container_pull(settings)
                .begin()
                .unwrap();
                let mut request = attempt.issuer.runtime_request();
                let mut scope = request.get().init_scope();
                scope.reborrow().init_containers().set_any(());
                scope.set_acquire_containers(true);
                let service = request
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_runtime()
                    .unwrap();
                attempt.seal().commit_for_test(owner, || Ok(())).unwrap();
                let mut request = service.pull_request();
                let mut source = request.get().init_source().init_container();
                source.set_registry("rust:bookworm");
                let reply = request.send().promise.await.unwrap();
                let crate::system_capnp::acquisition::Container(acquisition) = reply
                    .get()
                    .unwrap()
                    .get_acquisition()
                    .unwrap()
                    .which()
                    .unwrap()
                else {
                    panic!("expected container acquisition")
                };
                let acquisition = acquisition.unwrap();
                assert_eq!(
                    acquisition.get_reference().unwrap().to_str().unwrap(),
                    format!("docker.io/library/rust@{}", fixture.index)
                );
                let root = native_oci::digest_cid(&fixture.index).unwrap();
                assert_eq!(acquisition.get_root().unwrap(), root.to_bytes());
                let wire = acquisition.get_image().unwrap();
                assert_ne!(wire.get_manifest().unwrap(), root.to_bytes());
                let image =
                    native_oci::ContainerImage::from_digest(&fixture.manifest, "linux/arm64")
                        .unwrap();
                assert_eq!(
                    wire.get_manifest().unwrap(),
                    image.manifest().to_bytes().as_slice()
                );
                assert_eq!(
                    wire.get_platform().unwrap().to_str().unwrap(),
                    "linux/arm64"
                );
                assert!(acquisition.get_downloaded_bytes() > 0);
                assert_eq!(acquisition.get_reused_bytes(), 0);
                verify_cached(
                    &layout,
                    &format!("docker.io/library/rust@{}", fixture.index),
                    "linux/arm64",
                )
                .unwrap();
            });
        });
    }

    #[tokio::test]
    async fn ipfs_acquisition_reports_unavailable_kubo_before_layout_changes() {
        let cid = cid::Cid::try_from("bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354")
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let layout = dir.path().join("oci");
        let error = acquire_ipfs(&cid, &layout, "http://127.0.0.1:1")
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("read OCI layout version from Kubo"),
            "{error:#}"
        );
        assert!(!layout.exists());
    }
}
