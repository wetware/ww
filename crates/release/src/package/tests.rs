use super::*;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signer, SigningKey};

#[path = "transport_tests.rs"]
mod transport;

fn provenance(revision: char) -> Provenance {
    Provenance {
        repository: "https://github.com/wetware/ww".into(),
        revision: revision.to_string().repeat(40),
        builder: "github-actions".into(),
    }
}
fn keyring(key: &SigningKey) -> TrustedKeys {
    let mut der = vec![
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    der.extend_from_slice(key.verifying_key().as_bytes());
    TrustedKeys::from_bytes(format!("{}\n", STANDARD.encode(der)).as_bytes()).unwrap()
}
fn fixture(root: &Path) -> (PathBuf, PathBuf, SigningKey, Descriptor) {
    fixture_with_welcome(root, false)
}

fn fixture_with_welcome(
    root: &Path,
    include_welcome: bool,
) -> (PathBuf, PathBuf, SigningKey, Descriptor) {
    fixture_with_files(root, include_welcome, false)
}

fn fixture_with_files(
    root: &Path,
    include_welcome: bool,
    include_discovery: bool,
) -> (PathBuf, PathBuf, SigningKey, Descriptor) {
    let tree = root.join("tree");
    let spool = root.join("spool");
    fs::create_dir_all(tree.join("fhs/boot")).unwrap();
    fs::create_dir_all(tree.join("fhs/bin")).unwrap();
    fs::write(tree.join("fhs/boot/kernel.wasm"), b"fixture kernel").unwrap();
    fs::write(tree.join("fhs/bin/status.wasm"), b"fixture status").unwrap();
    if include_welcome {
        fs::write(tree.join("fhs/bin/welcome.wasm"), b"fixture welcome").unwrap();
    }
    if include_welcome || include_discovery {
        fs::write(tree.join("fhs/boot/auth.wasm"), b"fixture auth").unwrap();
    }
    if include_discovery {
        fs::write(tree.join("fhs/boot/discovery.wasm"), b"fixture discovery").unwrap();
    }
    fs::write(tree.join("VERSION"), b"0.1.1\n").unwrap();
    fs::write(tree.join("REVISION"), format!("{}\n", "b".repeat(40))).unwrap();
    let targets = [
        "aarch64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
    ];
    for (index, target) in targets.iter().enumerate() {
        let path = tree.join(crate::descriptor::platform_path(target).unwrap());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("fixture host {index}")).unwrap();
    }
    let mut builder = Builder::new(&spool).unwrap();
    builder.scan(&tree, "", 0, true).unwrap();
    let descriptor = Descriptor {
        channel: ipfs::ipns::canonical_name(
            libp2p_identity::Keypair::ed25519_from_bytes([42; 32])
                .unwrap()
                .public()
                .to_peer_id(),
        ),
        sequence: 12,
        version: "0.1.1".into(),
        source: provenance('b'),
        hosts: targets
            .iter()
            .enumerate()
            .map(|(index, target)| {
                let path = crate::descriptor::platform_path(target).unwrap();
                HostArtifact {
                    target: (*target).into(),
                    artifact: builder.files[path].artifact(path),
                    provenance: provenance(if index == 0 { 'a' } else { 'b' }),
                    compatibility: COMPATIBILITY_PROFILE.into(),
                }
            })
            .collect(),
        deployment: DeploymentArtifact {
            root: builder.directories["fhs"].cid,
            schema: if include_welcome || include_discovery {
                2
            } else {
                1
            },
            files: builder
                .files
                .iter()
                .filter(|(p, _)| p.starts_with("fhs/"))
                .map(|(p, f)| f.artifact(p))
                .collect(),
            compatibility: COMPATIBILITY_PROFILE.into(),
        },
    };
    fs::write(tree.join(DESCRIPTOR_FILE), descriptor.encode().unwrap()).unwrap();
    fs::write(tree.join(BINDING_PATH), descriptor.binding().unwrap()).unwrap();
    let binding = builder.file(&tree.join(BINDING_PATH)).unwrap();
    builder.files.insert(BINDING_PATH.into(), binding);
    let mut manifest = String::from("# sha256\n");
    for (path, file) in &builder.files {
        manifest.push_str(&format!("{}  {path}\n", hex::encode(file.sha256)));
    }
    let key = SigningKey::from_bytes(&[7; 32]);
    fs::write(tree.join("CHECKSUMS.txt"), &manifest).unwrap();
    fs::write(
        tree.join("CHECKSUMS.txt.sig"),
        key.sign(manifest.as_bytes()).to_bytes(),
    )
    .unwrap();
    (tree, spool, key, descriptor)
}

#[test]
fn signed_multiplatform_envelope_preserves_paths_and_reused_build_provenance() {
    let directory = tempfile::tempdir().unwrap();
    let (tree, spool, key, descriptor) = fixture(directory.path());
    let package = finalize(&tree, &spool, &keyring(&key)).unwrap();
    assert_eq!(
        package.resolve(DESCRIPTOR_LINK_NAME).unwrap(),
        descriptor.cid().unwrap()
    );
    let release = package.authenticate(&keyring(&key)).unwrap();
    assert_eq!(release.descriptor().hosts.len(), 5);
    assert_eq!(
        release.descriptor().hosts[0].provenance.revision,
        "a".repeat(40)
    );
    assert_eq!(release.descriptor().source.revision, "b".repeat(40));
    for host in &descriptor.hosts {
        assert_eq!(
            package.resolve(&host.artifact.path).unwrap(),
            host.artifact.root
        );
        let selection = release.select(&host.target, COMPATIBILITY_PROFILE).unwrap();
        selection
            .verify_host(&package.file_bytes(&host.artifact.path, 1024).unwrap())
            .unwrap();
    }
    let reopened = Package::open(&spool).unwrap();
    assert_eq!(reopened.root(), package.root());
    reopened.authenticate(&keyring(&key)).unwrap();
}

#[test]
fn descriptor_link_name_is_reserved_only_at_the_release_root() {
    let directory = tempfile::tempdir().unwrap();
    let tree = directory.path().join("tree");
    let nested = tree.join("fhs/etc");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join(DESCRIPTOR_LINK_NAME), b"payload").unwrap();
    let mut builder = Builder::new(&directory.path().join("spool")).unwrap();
    builder.scan(&tree, "", 0, true).unwrap();
    fs::write(tree.join(DESCRIPTOR_LINK_NAME), b"collision").unwrap();
    assert!(builder.scan(&tree, "", 0, true).is_err());
}

#[test]
fn signed_package_binds_welcome_to_the_fhs_tree() {
    let directory = tempfile::tempdir().unwrap();
    let (tree, spool, key, descriptor) = fixture_with_welcome(directory.path(), true);
    let keys = keyring(&key);
    let package = finalize(&tree, &spool, &keys).unwrap();
    let welcome = &descriptor.deployment.files[1];
    assert_eq!(package.resolve(&welcome.path).unwrap(), welcome.root);
    assert_eq!(
        package.file_bytes(&welcome.path, 1024).unwrap(),
        b"fixture welcome"
    );
    fs::write(tree.join(&welcome.path), b"replaced").unwrap();
    assert!(finalize(&tree, &spool, &keys).is_err());
    fs::remove_file(tree.join(&welcome.path)).unwrap();
    assert!(finalize(&tree, &spool, &keys).is_err());
}

#[test]
fn signed_package_binds_discovery_to_the_fhs_tree() {
    let directory = tempfile::tempdir().unwrap();
    let (tree, spool, key, descriptor) = fixture_with_files(directory.path(), false, true);
    let keys = keyring(&key);
    let package = finalize(&tree, &spool, &keys).unwrap();
    let discovery = descriptor
        .deployment
        .files
        .iter()
        .find(|file| file.path == crate::descriptor::DISCOVERY_PATH)
        .expect("discovery artifact");
    assert_eq!(package.resolve(&discovery.path).unwrap(), discovery.root);
    assert_eq!(
        package.file_bytes(&discovery.path, 1024).unwrap(),
        b"fixture discovery"
    );
    fs::write(tree.join(&discovery.path), b"replaced").unwrap();
    assert!(finalize(&tree, &spool, &keys).is_err());
    fs::remove_file(tree.join(&discovery.path)).unwrap();
    assert!(finalize(&tree, &spool, &keys).is_err());
}

#[test]
fn signed_package_rejects_changed_payload_signature_binding_and_descriptor() {
    for target in [
        "bin/ww/linux/x86_64/ww",
        "CHECKSUMS.txt.sig",
        BINDING_PATH,
        DESCRIPTOR_FILE,
        "VERSION",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (tree, spool, key, _) = fixture(directory.path());
        let mut data = fs::read(tree.join(target)).unwrap();
        data[0] ^= 1;
        fs::write(tree.join(target), data).unwrap();
        assert!(
            finalize(&tree, &spool, &keyring(&key)).is_err(),
            "accepted changed {target}"
        );
    }
}

#[test]
fn package_rejects_missing_blocks_symlinks_and_spool_inside_tree() {
    let directory = tempfile::tempdir().unwrap();
    let (tree, spool, key, descriptor) = fixture(directory.path());
    let package = finalize(&tree, &spool, &keyring(&key)).unwrap();
    fs::remove_file(
        spool
            .join("blocks")
            .join(descriptor.hosts[0].artifact.root.to_string()),
    )
    .unwrap();
    assert!(package.authenticate(&keyring(&key)).is_err());
    assert!(Package::open(&spool).is_err());
    assert!(finalize(&tree, &tree.join("private-spool"), &keyring(&key)).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(tree.join("VERSION"), tree.join("alias")).unwrap();
        assert!(finalize(&tree, &spool, &keyring(&key)).is_err());
    }
}

#[test]
fn package_bytes_match_the_execution_v2_fixture() {
    // The signed compatibility profile changes the descriptor, manifest,
    // signature and package root. Regenerate with export_disposable_package_fixture.
    let directory = tempfile::tempdir().unwrap();
    let (tree, spool, key, descriptor) = fixture(directory.path());
    let package = finalize(&tree, &spool, &keyring(&key)).unwrap();
    assert_eq!(
        package.root().to_string(),
        "bafybeiehcbc2e7iqvc4f6m4pborudhl2vh2mq7asicpln7c3h4ntupq5hi"
    );
    assert_eq!(
        descriptor.cid().unwrap().to_string(),
        "bafyreigmcm5wfyoc53xrxj4qsblv7upa4cziw7nwh5kg3ulkdimkjidbem"
    );
    for (name, digest) in [
        (
            "CHECKSUMS.txt",
            "a6a5bac894b78598cca2fb62f48a0c1ae41d60e415a6985c626ce051242fec7e",
        ),
        (
            "CHECKSUMS.txt.sig",
            "1328ce2551b779879e50f4808b183abf40959164e9830c751155f49f4237e244",
        ),
    ] {
        assert_eq!(
            hex::encode(Sha256::digest(fs::read(tree.join(name)).unwrap())),
            digest
        );
    }
    let mut blocks: Vec<_> = fs::read_dir(spool.join("blocks"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    blocks.sort();
    assert_eq!(blocks.len(), 27);
    let mut digest = Sha256::new();
    for block in blocks {
        digest.update(block.file_name().unwrap().to_str().unwrap().as_bytes());
        digest.update([0]);
        digest.update(fs::read(block).unwrap());
    }
    assert_eq!(
        hex::encode(digest.finalize()),
        "977b04a69ba6a4a8dd36fb8c6b0b14df9fbbc25f563d0bd37ab3ae1f55df6321"
    );
    assert_eq!(Package::open(&spool).unwrap().root(), package.root());
}

#[test]
fn graph_byte_budget_is_inclusive_and_shared_blocks_are_charged_once() {
    let directory = tempfile::tempdir().unwrap();
    let mut builder = Builder::new(directory.path()).unwrap();
    let leaf = builder.block(0x55, b"payload").unwrap().cid;
    let package = Package::at(directory.path(), leaf, &Admission::unmetered());
    let mut graph = GraphValidation {
        total: MAX_GRAPH_BYTES - 7,
        ..Default::default()
    };
    graph.walk(&package, leaf, 0).unwrap();
    assert_eq!(graph.total, MAX_GRAPH_BYTES);
    graph.walk(&package, leaf, 1).unwrap();
    assert_eq!(graph.total, MAX_GRAPH_BYTES);
    let other = builder.block(0x55, b"x").unwrap().cid;
    assert!(graph.walk(&package, other, 0).is_err());
}

#[test]
fn graph_block_and_traversal_budgets_fail_before_accepting_excess_work() {
    let directory = tempfile::tempdir().unwrap();
    let mut builder = Builder::new(directory.path()).unwrap();
    let leaf = builder.block(0x55, b"payload").unwrap().cid;
    let package = Package::at(directory.path(), leaf, &Admission::unmetered());
    let mut graph = GraphValidation::default();
    for index in 0..MAX_BLOCKS - 1 {
        graph.visited.insert(Cid::new_v1(
            0x55,
            cid::multihash::Multihash::wrap(0x12, &Sha256::digest(index.to_le_bytes())).unwrap(),
        ));
    }
    graph.walk(&package, leaf, 0).unwrap();
    let other = builder.block(0x55, b"other").unwrap().cid;
    assert!(graph.walk(&package, other, 0).is_err());

    let mut graph = GraphValidation {
        visits: MAX_BLOCKS * 4 - 1,
        ..Default::default()
    };
    graph.walk(&package, leaf, 0).unwrap();
    assert!(graph.walk(&package, leaf, 0).is_err());
}

#[tokio::test]
async fn remote_acquisition_reconstructs_authenticated_graph() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let directory = tempfile::tempdir().unwrap();
    let (tree, spool, key, _) = fixture(directory.path());
    let package = finalize(&tree, &spool, &keyring(&key)).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let mut buffer = [0; 1024];
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0 && request.len() + count <= 4096);
                request.extend_from_slice(&buffer[..count]);
            }
            let request = std::str::from_utf8(&request).unwrap();
            let path = request.split_whitespace().nth(1).unwrap();
            let cid: Cid = path
                .strip_prefix("/api/v0/block/get?arg=")
                .unwrap()
                .parse()
                .unwrap();
            let bytes = fs::read(spool.join("blocks").join(cid.to_string())).unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&bytes).await.unwrap();
        }
    });
    let client = ipfs::HttpClient::new(format!("http://{address}"));
    let destination = directory.path().join("download");
    let fetched = Package::fetch(&client, package.root(), &destination)
        .await
        .unwrap();
    assert_eq!(fetched.root(), package.root());
    fetched.authenticate(&keyring(&key)).unwrap();
    Package::open(&destination)
        .unwrap()
        .authenticate(&keyring(&key))
        .unwrap();
    server.abort();
}

/// Export deterministic, nonproduction fixtures for the standalone publisher's
/// disposable Kubo qualification. No repository or infrastructure key is read.
#[test]
#[ignore = "writes an explicitly requested local integration fixture"]
fn export_disposable_package_fixture() {
    let root = PathBuf::from(
        std::env::var_os("WW_RELEASE_FIXTURE_DIRECTORY").expect("fixture directory required"),
    );
    assert!(!root.exists(), "fixture directory must not exist");
    fs::create_dir_all(&root).unwrap();
    let (tree, spool, key, descriptor) = fixture(&root);
    finalize(&tree, &spool, &keyring(&key)).unwrap();
    let mut public = vec![
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    public.extend_from_slice(key.verifying_key().as_bytes());
    fs::write(
        root.join("trusted-release-keys"),
        format!("{}\n", STANDARD.encode(public)),
    )
    .unwrap();
    let discovery = libp2p_identity::Keypair::ed25519_from_bytes([42; 32]).unwrap();
    fs::write(
        root.join("test-discovery-key.protobuf"),
        discovery.to_protobuf_encoding().unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("metadata.json"),
        serde_json::to_vec_pretty(&Metadata {
            channel: descriptor.channel,
            sequence: descriptor.sequence,
            version: descriptor.version,
            source: descriptor.source,
            hosts: descriptor
                .hosts
                .into_iter()
                .map(|host| (host.target, host.provenance))
                .collect(),
        })
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn metered_closure_and_path_validation_charge_shared_children() {
    let dir = tempfile::tempdir().unwrap();
    let mut builder = Builder::new(dir.path()).unwrap();
    let x = builder.block(0x55, b"x").unwrap();
    let y = builder.block(0x55, b"yz").unwrap();
    let file = builder.file_parent(&[x, y]).unwrap();
    let directory = builder
        .directory(BTreeMap::from([("f".into(), file)]))
        .unwrap();
    let root = builder
        .directory(BTreeMap::from([
            ("a".into(), directory),
            ("b".into(), directory),
        ]))
        .unwrap();
    let admission = Admission::new(AdmissionLimits {
        visits: 6 + 2 * (3 + 3),
        logical_bytes: 6,
        ..Default::default()
    });
    let package = builder.package_with(root.cid, &admission).unwrap();
    let cold = admission.usage();
    assert_eq!((cold.visits, cold.reads, cold.decodes), (6, 5, 3));
    assert_eq!(package.file_bytes("a/f", 3).unwrap(), b"xyz");
    assert_eq!(package.file_bytes("b/f", 3).unwrap(), b"xyz");
    let full = admission.usage();
    assert_eq!((full.visits, full.logical_bytes, full.reads), (18, 6, 9));
    assert!(package
        .file_bytes("b/f", 3)
        .unwrap_err()
        .is::<AdmissionExceeded>());
    assert_eq!(admission.usage().reads, full.reads);

    // Reusing the good file from one path must not validate the second parent's
    // declared child size. The second parent carries immutable but invalid data.
    let bad_child = Link { logical: 4, ..file };
    let bad_parent = builder.file_parent(&[bad_child]).unwrap();
    let root = builder
        .directory(BTreeMap::from([
            ("a".into(), file),
            ("b".into(), bad_parent),
        ]))
        .unwrap();
    let package = builder
        .package_with(root.cid, &Admission::new(Default::default()))
        .unwrap();
    assert_eq!(package.file_bytes("a", 3).unwrap(), b"xyz");
    assert!(package
        .file_bytes("b", 4)
        .unwrap_err()
        .to_string()
        .contains("child size mismatch"));
}

#[test]
fn metered_file_reads_and_decodes_are_inclusive_without_cache() {
    let dir = tempfile::tempdir().unwrap();
    let mut builder = Builder::new(dir.path()).unwrap();
    let leaf = builder.block(0x55, b"z").unwrap();
    let root = builder
        .directory(BTreeMap::from([("x".into(), leaf)]))
        .unwrap();
    let bytes = root.size - leaf.size;
    for (allowance, success) in [(bytes - 1, false), (bytes, true), (bytes + 1, true)] {
        let admission = Admission::new(AdmissionLimits {
            read_bytes: allowance,
            cache_bytes: 0,
            ..Default::default()
        });
        let package = Package::at(dir.path(), root.cid, &admission);
        assert_eq!(package.block_info(&root.cid).is_ok(), success);
        assert_eq!(admission.usage().decodes, u64::from(success));
        assert!(package.block_info(&root.cid).is_err());
    }
    let admission = Admission::new(AdmissionLimits {
        decodes: 1,
        cache_bytes: 0,
        ..Default::default()
    });
    let package = Package::at(dir.path(), root.cid, &admission);
    assert!(package.block_info(&root.cid).is_ok());
    assert!(package
        .block_info(&root.cid)
        .unwrap_err()
        .is::<AdmissionExceeded>());
    assert_eq!(admission.usage().read_bytes, bytes * 2);
}

#[test]
fn exact_car_ceiling_and_manifest_logical_work_are_separate() {
    let dir = tempfile::tempdir().unwrap();
    let (tree, spool, key, _) = fixture(dir.path());
    let keys = keyring(&key);
    let release = finalize(&tree, &spool, &keys).unwrap();
    let car = dir.path().join("release.car");
    write_car(&release, &car).unwrap();
    let file_size = fs::metadata(&car).unwrap().len();
    let admission = Admission::new(AdmissionLimits {
        read_bytes: file_size - 1,
        ..Default::default()
    });
    let scratch = dir.path().join("scratch");
    assert!(read_car_with_admission(&car, &scratch, &admission)
        .err()
        .unwrap()
        .is::<AdmissionExceeded>());
    assert!(!scratch.exists());

    let baseline = Admission::new(Default::default());
    read_car_with_admission(&car, &scratch, &baseline)
        .unwrap()
        .authenticate(&keys)
        .unwrap();
    let logical = baseline.usage().logical_bytes;
    for (i, allowed) in [logical - 1, logical, logical + 1].into_iter().enumerate() {
        let admission = Admission::new(AdmissionLimits {
            logical_bytes: allowed,
            ..Default::default()
        });
        let result = read_car_with_admission(&car, &dir.path().join(i.to_string()), &admission)
            .unwrap()
            .authenticate(&keys);
        assert_eq!(result.is_ok(), allowed >= logical);
        if let Err(error) = result {
            assert!(error.is::<AdmissionExceeded>());
        }
    }
}

#[test]
fn shared_file_digest_is_reused_and_each_artifact_still_verifies() {
    let dir = tempfile::tempdir().unwrap();
    let mut builder = Builder::new(dir.path()).unwrap();
    let x = builder.block(0x55, b"x").unwrap();
    let y = builder.block(0x55, b"yz").unwrap();
    let file = builder.file_parent(&[x, y]).unwrap();
    let root = builder
        .directory(BTreeMap::from([("a".into(), file), ("b".into(), file)]))
        .unwrap();
    let admission = Admission::new(Default::default());
    let package = builder.package_with(root.cid, &admission).unwrap();
    let mut digests = BTreeMap::new();
    let mut artifact = Artifact {
        path: "a".into(),
        root: file.cid,
        sha256: Sha256::digest(b"xyz").into(),
        size: 3,
    };
    package.verify_artifact(&artifact, &mut digests).unwrap();
    artifact.path = "b".into();
    let first = admission.usage();
    package.verify_artifact(&artifact, &mut digests).unwrap();
    let second = admission.usage();
    assert_eq!(second.logical_bytes - first.logical_bytes, 3);
    assert_eq!(second.visits - first.visits, 2 + 3);
    assert_eq!(second.reads, first.reads);
    assert_eq!(second.processing_bytes, first.processing_bytes);
    artifact.sha256 = [0; 32];
    assert!(package.verify_artifact(&artifact, &mut digests).is_err());
    artifact.sha256 = Sha256::digest(b"xyz").into();
    for size in [2, 4] {
        artifact.size = size;
        assert!(package.verify_artifact(&artifact, &mut digests).is_err());
    }
    artifact.size = 3;
    artifact.root = x.cid;
    assert!(package.verify_artifact(&artifact, &mut digests).is_err());
}

#[test]
fn second_rotation_key_charges_both_manifest_signature_passes() {
    let dir = tempfile::tempdir().unwrap();
    let (tree, spool, key, _) = fixture(dir.path());
    let keys = keyring(&key);
    finalize(&tree, &spool, &keys).unwrap();
    let manifest_length = fs::metadata(tree.join("CHECKSUMS.txt")).unwrap().len();
    let measure = |keys: &TrustedKeys| {
        let admission = Admission::new(Default::default());
        let release = Package::open_with_admission(&spool, &admission).unwrap();
        release.authenticate(keys).unwrap();
        admission.usage().processing_bytes
    };
    let mut encoded = String::new();
    for signer in [&SigningKey::from_bytes(&[5; 32]), &key] {
        let mut der = hex::decode("302a300506032b6570032100").unwrap();
        der.extend_from_slice(signer.verifying_key().as_bytes());
        encoded.push_str(&STANDARD.encode(der));
        encoded.push('\n');
    }
    let rotating = TrustedKeys::from_bytes(encoded.as_bytes()).unwrap();
    assert_eq!(measure(&rotating) - measure(&keys), 2 * manifest_length);
}
