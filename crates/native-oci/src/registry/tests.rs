use super::Registry;
use crate::{prepare, sha256, verify_cached, CONFIG, GZIP, INDEX, MANIFEST, TAR};
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;
use tempfile::tempdir;

const TAG: &str = "example.test/ns/image:tag";
const ARM: &str = "linux/arm64";

#[derive(Default)]
struct Fixture {
    objects: BTreeMap<String, (&'static str, Vec<u8>)>,
    index: String,
    manifest: String,
    layer: String,
    interrupt: bool,
    anonymous: bool,
}

impl Fixture {
    fn insert(&mut self, media: &'static str, data: Vec<u8>) -> Value {
        let digest = sha256(&data);
        let desc = json!({"mediaType":media, "digest":digest,"size":data.len()});
        self.objects.insert(digest, (media, data));
        desc
    }

    fn image(arch: &str, version: u8, invalid_diff: bool) -> Self {
        let mut f = Self::default();
        // Both valid tar streams are empty. Vary their padding to distinguish their diff IDs.
        let base = f.insert(TAR, vec![0; 1024]);
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&[0; 2048]).unwrap();
        let top = f.insert(GZIP, gz.finish().unwrap());
        f.layer = top["digest"].as_str().unwrap().into();
        let diff = if invalid_diff {
            sha256(b"wrong")
        } else {
            sha256(&[0; 2048])
        };
        let config = f.insert(
            CONFIG,
            json!({
                "architecture":arch,"os":"linux","config":{"Env":[format!("VERSION={version}")]},
                "rootfs":{"type":"layers","diff_ids":[base["digest"],diff]}
            })
            .to_string()
            .into_bytes(),
        );
        let mut manifest = f.insert(
            MANIFEST,
            json!({
                "schemaVersion":2,"mediaType":MANIFEST,"config":config,"layers":[base,top]
            })
            .to_string()
            .into_bytes(),
        );
        f.manifest = manifest["digest"].as_str().unwrap().into();
        manifest["platform"] = json!({"architecture":arch,"os":"linux"});
        let index = f.insert(
            INDEX,
            json!({
                "schemaVersion":2,"mediaType":INDEX,"manifests":[manifest]
            })
            .to_string()
            .into_bytes(),
        );
        f.index = index["digest"].as_str().unwrap().into();
        f
    }

    fn pin(&self) -> String {
        format!("example.test/ns/image@{}", self.index)
    }

    fn run<T>(&self, action: impl FnOnce(&mut Registry) -> T) -> T {
        // Wake the listener even if an assertion in the client fails.
        struct Stop(SocketAddr);
        impl Drop for Stop {
            fn drop(&mut self) {
                let _ = TcpStream::connect(self.0);
            }
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = format!("http://{addr}");
        thread::scope(|scope| {
            scope.spawn(|| {
                for conn in listener.incoming() {
                    if !self.respond(conn.unwrap(), &endpoint) {
                        break;
                    }
                }
            });
            let _stop = Stop(addr);
            action(&mut Registry::for_test(&endpoint).unwrap())
        })
    }

    fn respond(&self, mut stream: TcpStream, endpoint: &str) -> bool {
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
        let authorized = lines
            .take_while(|line| !line.is_empty())
            .any(|line| line.eq_ignore_ascii_case("Authorization: Bearer test-token"));
        let close = "Connection: close\r\n";
        if path.starts_with("/token?") {
            assert!(!authorized);
            assert!(path.contains("service=fixture"));
            assert!(path
                .replace("%3A", ":")
                .replace("%2F", "/")
                .contains("scope=repository:ns/image:pull"));
            let body = r#"{"token":"test-token"}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\n{close}Content-Type: application/json\r\n\
                Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        } else if !authorized && !self.anonymous {
            write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\n{close}\
                WWW-Authenticate: Bearer realm=\"{endpoint}/token\",service=\"fixture\",\
                scope=\"repository:ns/image:pull\"\r\nContent-Length: 0\r\n\r\n"
            )
            .unwrap();
        } else {
            let requested = path.strip_prefix("/v2/ns/image/").unwrap();
            let (kind, key) = requested.split_once('/').unwrap();
            let key = if key == "tag" { &self.index } else { key };
            let (media, body) = &self.objects[key];
            assert_eq!(
                kind,
                if matches!(*media, INDEX | MANIFEST) {
                    "manifests"
                } else {
                    "blobs"
                }
            );
            let digest = sha256(body);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\n{close}Content-Type: {media}\r\n\
                Docker-Content-Digest: {digest}\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            let length = if self.interrupt && key == self.layer {
                body.len() / 2
            } else {
                body.len()
            };
            stream.write_all(&body[..length]).unwrap();
        }
        true
    }
}

#[test]
fn refresh_tag_reuse_layers_and_verify_offline() {
    let dir = tempdir().unwrap();
    let cache = dir.path();
    let first = Fixture::image("arm64", 1, false);
    let cold = first.run(|r| r.pull(cache, TAG, ARM)).unwrap();
    assert_eq!(cold.image.reference, first.pin());
    assert_eq!(cold.image.manifest_digest, first.manifest);
    assert_eq!(
        cold.downloaded_bytes,
        first
            .objects
            .values()
            .map(|(_, b)| b.len() as u64)
            .sum::<u64>()
    );
    let warm = first.run(|r| r.pull(cache, &first.pin(), ARM)).unwrap();
    assert_eq!(warm.downloaded_bytes, 0);
    assert_eq!(warm.reused_bytes, cold.downloaded_bytes);
    let next = Fixture::image("arm64", 2, false);
    let refreshed = next.run(|r| r.pull(cache, TAG, ARM)).unwrap();
    assert_ne!(refreshed.image.reference, first.pin());
    assert_eq!(refreshed.image.reference, next.pin());
    assert!(refreshed.reused_bytes >= 1024);
    // The listener has stopped. Both pins must still resolve independently.
    for image in [&first, &next] {
        let direct = format!("example.test/ns/image@{}", image.manifest);
        let selected = verify_cached(cache, &direct, ARM).unwrap();
        let verified = verify_cached(cache, &image.pin(), ARM).unwrap();
        assert_eq!(verified.layer_digests, selected.layer_digests);
        assert_eq!(verified.config_digest, selected.config_digest);
        assert_eq!(verified.manifest_digest, image.manifest);
        assert_eq!(
            prepare(cache, &image.pin(), ARM)
                .unwrap()
                .descriptor()
                .reference,
            image.pin()
        );
    }
    assert!(verify_cached(cache, TAG, ARM).is_err());
    assert!(verify_cached(cache, &first.pin(), "linux/amd64").is_err());
    let layer = cache.join("blobs/sha256").join(&first.layer[7..]);
    // Change only gzip mtime. The compressed size and expanded bytes still match.
    let mut bytes = std::fs::read(&layer).unwrap();
    bytes[4] ^= 1;
    std::fs::write(layer, bytes).unwrap();
    assert!(verify_cached(cache, &first.pin(), ARM).is_err());
}

#[test]
fn pinned_pull_repairs_missing_admitted_index_manifest_and_layer() {
    let dir = tempdir().unwrap();
    let cache = dir.path();
    let image = Fixture::image("arm64", 1, false);
    let pin = image.pin();
    let direct = format!("example.test/ns/image@{}", image.manifest);
    image.run(|r| r.pull(cache, TAG, ARM)).unwrap();
    for (reference, missing) in [
        (&pin, &image.index),
        (&pin, &image.manifest),
        (&direct, &image.manifest),
        (&pin, &image.layer),
    ] {
        let blob = cache.join("blobs/sha256").join(&missing[7..]);
        std::fs::remove_file(&blob).unwrap();
        assert!(verify_cached(cache, reference, ARM).is_err());
        let retry = image.run(|r| r.pull(cache, reference, ARM)).unwrap();
        let size = image.objects[missing].1.len() as u64;
        assert_eq!(retry.downloaded_bytes, size);
        assert_eq!(retry.image.reference, *reference);
        verify_cached(cache, reference, ARM).unwrap();
    }
}

#[test]
fn pinned_pull_refuses_corrupt_root_and_mismatched_repair() {
    let dir = tempdir().unwrap();
    let cache = dir.path();
    let mut image = Fixture::image("arm64", 1, false);
    let pin = image.pin();
    image.run(|r| r.pull(cache, &pin, ARM)).unwrap();
    let root = cache.join("blobs/sha256").join(&image.index[7..]);
    let mut corrupt = std::fs::read(&root).unwrap();
    corrupt[0] ^= 1;
    std::fs::write(&root, &corrupt).unwrap();
    assert!(image.run(|r| r.pull(cache, &pin, ARM)).is_err());
    assert_eq!(std::fs::read(&root).unwrap(), corrupt);
    std::fs::remove_file(&root).unwrap();
    image.objects.get_mut(&image.index).unwrap().1.push(b' ');
    let err = image.run(|r| r.pull(cache, &pin, ARM)).unwrap_err();
    assert!(err.to_string().contains("root descriptor mismatch"));
    assert!(!root.exists());
    image.objects.get_mut(&image.index).unwrap().1 = corrupt;
    assert!(image.run(|r| r.pull(cache, &pin, ARM)).is_err());
    assert!(!root.exists());
}

#[test]
fn pinned_download_retries_incomplete_layer_without_selecting_partial_image() {
    let dir = tempdir().unwrap();
    let cache = dir.path();
    let mut image = Fixture::image("arm64", 1, false);
    let pin = image.pin();
    image.interrupt = true;
    assert!(image.run(|r| r.pull(cache, &pin, ARM)).is_err());
    assert!(verify_cached(cache, &pin, ARM).is_err());
    let index = std::fs::read_to_string(cache.join("index.json")).unwrap();
    assert!(!index.contains(&image.index));
    // A killed writer can also leave an uncommitted file behind.
    let partial = cache.join(".ww-oci-partial");
    std::fs::write(&partial, b"partial").unwrap();
    image.interrupt = false;
    let retry = image.run(|r| r.pull(cache, &pin, ARM)).unwrap();
    assert!(retry.reused_bytes >= 1024);
    assert!(!partial.exists());
    assert_eq!(retry.image.reference, pin);
    assert!(verify_cached(cache, &pin, ARM).is_ok());
}

#[test]
fn rejects_wrong_platform_bad_digest_and_unverified_diff_id() {
    let mut altered = Fixture::image("arm64", 1, false);
    altered.objects.get_mut(&altered.layer).unwrap().1[0] ^= 1;
    for image in [
        Fixture::image("amd64", 1, false),
        altered,
        Fixture::image("arm64", 1, true),
    ] {
        let dir = tempdir().unwrap();
        assert!(image.run(|r| r.pull(dir.path(), TAG, ARM)).is_err());
        assert!(verify_cached(dir.path(), &image.pin(), ARM).is_err());
        let index = std::fs::read_to_string(dir.path().join("index.json")).unwrap();
        assert!(!index.contains(&image.index));
    }
}

#[test]
fn anonymous_manifest_pin_rejects_substituted_response() {
    let dir = tempdir().unwrap();
    let mut image = Fixture::image("arm64", 1, false);
    image.anonymous = true;
    let pin = format!("example.test/ns/image@{}", image.manifest);
    // Appending whitespace preserves valid JSON while changing the digest.
    image.objects.get_mut(&image.manifest).unwrap().1.push(b' ');
    assert!(image.run(|r| r.pull(dir.path(), &pin, ARM)).is_err());
    image.objects.get_mut(&image.manifest).unwrap().1.pop();
    let result = image.run(|r| r.pull(dir.path(), &pin, ARM)).unwrap();
    assert_eq!(result.image.manifest_digest, image.manifest);
    assert_eq!(result.image.reference, pin);
    assert!(verify_cached(dir.path(), &pin, ARM).is_ok());
}

#[test]
fn bounds_expanded_gzip_during_streaming_verification() {
    let image = Fixture::image("arm64", 1, false);
    let compressed = &image.objects[&image.layer].1;
    let layer = super::Descriptor::root(GZIP.into(), image.layer.clone(), compressed.len());
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(compressed).unwrap();
    std::io::Seek::rewind(&mut file).unwrap();
    let err = crate::stage::verify_layer(
        file,
        &layer,
        &sha256(&[0; 2048]),
        2047,
        std::io::sink(),
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains("expanded byte limit"));
}

#[test]
fn rejects_ambiguous_references_and_non_https_origins() {
    let dir = tempdir().unwrap();
    let mut registry = Registry::new().unwrap();
    for input in [
        "registry.test/repo",
        "registry.test/../repo:latest",
        "registry.test/repo:tag?extra",
        "registry.test/repo@sha256:abc",
        "registry.test/repo:tag@sha256:abc",
        "https://registry.test/repo:tag",
    ] {
        assert!(registry.pull(dir.path(), input, ARM).is_err());
    }
    assert!(registry.pull(dir.path(), TAG, "linux/amd64").is_err());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    for url in [
        "http://example.test",
        "https://name@example.test",
        "https://example.test/v2/",
    ] {
        assert!(Registry::new()
            .unwrap()
            .with_endpoint("example.test", url)
            .is_err());
    }
    assert!(Registry::new()
        .unwrap()
        .with_endpoint("example.test", "http://127.0.0.1:5000")
        .is_ok());
    assert!(Registry::new()
        .unwrap()
        .with_endpoint("example.test", "http://example.test")
        .is_err());
    assert!(super::repository("example.test:5000/org/repo").is_ok());
}

#[test]
fn concurrent_writer_cannot_remove_active_partial_file() {
    let dir = tempdir().unwrap();
    let first = crate::cache::Cache::open(dir.path()).unwrap();
    let partial = dir.path().join(".ww-oci-partial");
    std::fs::write(&partial, b"writing").unwrap();
    assert!(crate::cache::Cache::open(dir.path()).is_err());
    assert_eq!(std::fs::read(&partial).unwrap(), b"writing");
    drop(first);
    crate::cache::Cache::open(dir.path()).unwrap();
    assert!(!partial.exists());
}

#[test]
fn compressed_limit_rejects_descriptor_before_layer_request() {
    let mut image = Fixture::image("arm64", 1, false);
    let mut manifest: Value = serde_json::from_slice(&image.objects[&image.manifest].1).unwrap();
    manifest["layers"][0]["size"] = json!(crate::verify::MAX_COMPRESSED + 1);
    let desc = image.insert(MANIFEST, manifest.to_string().into_bytes());
    let pin = format!("example.test/ns/image@{}", desc["digest"].as_str().unwrap());
    let dir = tempdir().unwrap();
    let err = image.run(|r| r.pull(dir.path(), &pin, ARM)).unwrap_err();
    assert!(err.to_string().contains("compressed byte limit"));
    assert!(verify_cached(dir.path(), &pin, ARM).is_err());
}

#[test]
fn retirement_after_transfer_withholds_index_and_allows_verified_reuse() {
    let image = Fixture::image("arm64", 1, false);
    let dir = tempdir().unwrap();
    let last = dir
        .path()
        .join("blobs/sha256")
        .join(image.layer.strip_prefix("sha256:").unwrap());
    image.run(|registry| {
        let result = registry.pull_guarded(dir.path(), TAG, ARM, || {
            anyhow::ensure!(!last.exists(), "retired");
            Ok(())
        });
        assert_eq!(result.unwrap_err().to_string(), "retired");
        assert!(verify_cached(dir.path(), &image.pin(), ARM).is_err());
        let retry = registry.pull(dir.path(), TAG, ARM).unwrap();
        assert!(retry.reused_bytes > 0);
        assert_eq!(retry.image.manifest_digest, image.manifest);
    });
}
