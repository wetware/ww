use super::*;
use chrono::Duration;
use ed25519_dalek::{Signer, SigningKey};
use ipld_dagpb::PbLink;
use libp2p_identity::Keypair;
use rust_ipns::Record;

#[test]
fn signed_proof_round_trip_reauthenticates_without_changing_consumer_floors() {
    let fixture = Fixture::new();
    let release = fixture.release(7);
    let (root, root_block) = envelope(release.descriptor_cid());
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 8, 9).unwrap();
    let floor_before = std::fs::read(consumer.watermark_path()).unwrap();

    let proof = SignedReleaseProof::capture(root, &root_block, &release).unwrap();
    let encoded = proof.encode().unwrap();
    let decoded = SignedReleaseProof::decode(&encoded).unwrap();
    let keys = TrustedKeys::from_bytes(&keyring(&fixture.release_key)).unwrap();
    let restored = decoded.authenticate(&keys).unwrap();
    assert_eq!(decoded.transport_root(), root);
    assert_eq!(decoded.encode().unwrap(), encoded);
    assert_eq!(restored.descriptor_cid(), release.descriptor_cid());
    restored
        .select(TARGET, COMPATIBILITY_PROFILE)
        .unwrap()
        .verify_host(HOST)
        .unwrap();
    assert_eq!(
        std::fs::read(consumer.watermark_path()).unwrap(),
        floor_before
    );
    assert_eq!(consumer.accepted_release_sequence(), Some(8));
    assert_eq!(consumer.accepted_ipns_sequence(), Some(9));

    let unknown = TrustedKeys::from_bytes(&keyring(&SigningKey::from_bytes(&[9; 32]))).unwrap();
    assert!(decoded.authenticate(&unknown).is_err());
}

#[test]
fn signed_proof_capture_rejects_root_and_descriptor_substitution() {
    let fixture = Fixture::new();
    let release = fixture.release(1);
    let other = fixture.release(2);
    let (root, root_block) = envelope(release.descriptor_cid());
    let (other_root, other_block) = envelope(other.descriptor_cid());

    assert!(SignedReleaseProof::capture(root, &other_block, &release).is_err());
    assert!(SignedReleaseProof::capture(other_root, &other_block, &release).is_err());
    assert!(SignedReleaseProof::capture(release.descriptor_cid(), &root_block, &release).is_err());
}

#[test]
fn signed_proof_reauthentication_rejects_modified_envelope_evidence() {
    let fixture = Fixture::new();
    let release = fixture.release(1);
    let (root, root_block) = envelope(release.descriptor_cid());
    let proof = SignedReleaseProof::capture(root, &root_block, &release).unwrap();
    let original = proof.encode().unwrap();
    let keys = TrustedKeys::from_bytes(&keyring(&fixture.release_key)).unwrap();

    // Losing any signed or root-binding component must remove authority.
    for field in [
        "manifest",
        "signature",
        "binding",
        "descriptor",
        "root_block",
    ] {
        let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let mut bytes = STANDARD.decode(value[field].as_str().unwrap()).unwrap();
        bytes[0] ^= 1;
        value[field] = serde_json::Value::String(STANDARD.encode(bytes));
        let changed = canonical_proof_json(&value);
        let decoded = SignedReleaseProof::decode(&changed).unwrap();
        assert!(
            decoded.authenticate(&keys).is_err(),
            "accepted modified {field}"
        );
    }

    // A different validly signed release cannot occupy this transport root.
    let other = fixture.release(2);
    let (other_root, other_block) = envelope(other.descriptor_cid());
    let other = SignedReleaseProof::capture(other_root, &other_block, &other).unwrap();
    let mut substituted: serde_json::Value =
        serde_json::from_slice(&other.encode().unwrap()).unwrap();
    substituted["root"] = serde_json::Value::String(root.to_string());
    substituted["root_block"] = serde_json::Value::String(STANDARD.encode(root_block));
    let decoded = SignedReleaseProof::decode(&canonical_proof_json(&substituted)).unwrap();
    assert!(decoded.authenticate(&keys).is_err());
}

// The wire order is part of v1 canonical encoding. The helper writes attack
// inputs without asking the production proof encoder to normalize them.
fn canonical_proof_json(value: &serde_json::Value) -> Vec<u8> {
    let names = [
        "version",
        "root",
        "root_block",
        "manifest",
        "signature",
        "binding",
        "descriptor",
    ];
    format!(
        "{{{}}}",
        names
            .iter()
            .map(|name| format!("{}:{}", serde_json::to_string(name).unwrap(), value[name]))
            .collect::<Vec<_>>()
            .join(",")
    )
    .into_bytes()
}

#[test]
fn signed_proof_rejects_noncanonical_unknown_and_oversized_records() {
    let fixture = Fixture::new();
    let release = fixture.release(1);
    let (root, root_block) = envelope(release.descriptor_cid());
    let original = SignedReleaseProof::capture(root, &root_block, &release)
        .unwrap()
        .encode()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&original).unwrap();

    for bytes in [
        [original.as_slice(), b"\n"].concat(),
        serde_json::to_vec_pretty(&value).unwrap(),
        format!(
            "{{\"unknown\":true,{}",
            std::str::from_utf8(&original[1..]).unwrap()
        )
        .into_bytes(),
        format!(
            "{{\"version\":1,{}",
            std::str::from_utf8(&original[1..]).unwrap()
        )
        .into_bytes(),
        vec![b' '; 8 * 1024 * 1024 + 1],
    ] {
        assert!(SignedReleaseProof::decode(&bytes).is_err());
    }
    let mut changed = value.clone();
    changed["version"] = serde_json::json!(2);
    assert!(SignedReleaseProof::decode(&canonical_proof_json(&changed)).is_err());
    changed = value.clone();
    changed["root"] = serde_json::json!(root
        .to_string_of_base(cid::multibase::Base::Base32Upper)
        .unwrap());
    assert!(SignedReleaseProof::decode(&canonical_proof_json(&changed)).is_err());

    for (field, maximum) in [
        ("manifest", 1024 * 1024),
        ("descriptor", 1024 * 1024),
        ("root_block", 2 * 1024 * 1024),
        ("binding", 128),
        ("signature", 64),
    ] {
        let mut changed = value.clone();
        changed[field] = serde_json::json!(STANDARD.encode(vec![0; maximum + 1]));
        assert!(
            SignedReleaseProof::decode(&canonical_proof_json(&changed)).is_err(),
            "{field}"
        );
    }
    for length in [0, 63] {
        let mut changed = value.clone();
        changed["signature"] = serde_json::json!(STANDARD.encode(vec![0; length]));
        assert!(SignedReleaseProof::decode(&canonical_proof_json(&changed)).is_err());
    }
    let mut changed = value;
    changed["signature"] =
        serde_json::json!(STANDARD.encode([0; 64]).trim_end_matches('=').to_owned());
    assert!(SignedReleaseProof::decode(&canonical_proof_json(&changed)).is_err());
}

const TARGET: &str = "x86_64-unknown-linux-gnu";
const OTHER_TARGET: &str = "aarch64-apple-darwin";
const HOST: &[u8] = b"native Host executable";
fn payload(kernel: &[u8], status: &[u8], welcome: Option<&[u8]>) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::from([
        (KERNEL_PATH.into(), kernel.to_vec()),
        (STATUS_PATH.into(), status.to_vec()),
    ]);
    if let Some(bytes) = welcome {
        files.insert(WELCOME_PATH.into(), bytes.to_vec());
    }
    files
}

const KERNEL: &[u8] = b"kernel component";
const STATUS: &[u8] = b"status component";
const AUTH: &[u8] = b"auth component";

fn inventory_payload(
    kernel: &[u8],
    status: &[u8],
    welcome: Option<&[u8]>,
    auth: &[u8],
) -> BTreeMap<String, Vec<u8>> {
    let mut files = payload(kernel, status, welcome);
    files.insert(AUTH_PATH.into(), auth.to_vec());
    files
}

fn block(codec: u64, bytes: &[u8]) -> Cid {
    Cid::new_v1(
        codec,
        Multihash::wrap(0x12, &Sha256::digest(bytes)).unwrap(),
    )
}
fn file(path: &str, bytes: &[u8]) -> Artifact {
    Artifact {
        path: path.into(),
        root: block(0x55, bytes),
        sha256: Sha256::digest(bytes).into(),
        size: bytes.len() as u64,
    }
}
fn provenance(revision: char) -> Provenance {
    Provenance {
        repository: SOURCE_REPOSITORY.into(),
        revision: revision.to_string().repeat(40),
        builder: "github-actions".into(),
    }
}
fn descriptor(name: PeerId, sequence: u64) -> Descriptor {
    let kernel = file("fhs/boot/kernel.wasm", KERNEL);
    let status = file("fhs/bin/status.wasm", STATUS);
    Descriptor {
        channel: canonical_name(name),
        sequence,
        version: "0.1.1".into(),
        source: provenance('b'),
        hosts: vec![
            HostArtifact {
                target: OTHER_TARGET.into(),
                artifact: file(platform_path(OTHER_TARGET).unwrap(), HOST),
                provenance: provenance('a'),
                compatibility: COMPATIBILITY_PROFILE.into(),
            },
            HostArtifact {
                target: TARGET.into(),
                artifact: file(platform_path(TARGET).unwrap(), HOST),
                provenance: provenance('b'),
                compatibility: COMPATIBILITY_PROFILE.into(),
            },
        ],
        deployment: DeploymentArtifact {
            root: block(0x70, b"FHS graph"),
            schema: 1,
            files: vec![status, kernel],
            compatibility: COMPATIBILITY_PROFILE.into(),
        },
    }
}
fn keyring(key: &SigningKey) -> Vec<u8> {
    let mut der = vec![
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    der.extend_from_slice(key.verifying_key().as_bytes());
    format!("{}\n", STANDARD.encode(der)).into_bytes()
}
fn manifest(descriptor: &Descriptor) -> Vec<u8> {
    let mut hashes = BTreeMap::new();
    hashes.insert(
        BINDING_PATH.to_owned(),
        Sha256::digest(descriptor.binding().unwrap()).into(),
    );
    for artifact in descriptor.artifacts() {
        hashes.insert(artifact.path.clone(), artifact.sha256);
    }
    let mut output = "# sha256\n".to_string();
    for (path, digest) in hashes {
        output.push_str(&format!("{}  {path}\n", hex::encode(digest)));
    }
    output.into_bytes()
}
fn authenticate(descriptor: &Descriptor, key: &SigningKey) -> AuthenticatedRelease {
    let manifest = manifest(descriptor);
    AuthenticatedRelease::authenticate(
        &TrustedKeys::from_bytes(&keyring(key)).unwrap(),
        &manifest,
        &key.sign(&manifest).to_bytes(),
        &descriptor.binding().unwrap(),
        descriptor.cid().unwrap(),
        &descriptor.encode().unwrap(),
    )
    .unwrap()
}
fn envelope(descriptor: Cid) -> (Cid, Vec<u8>) {
    let bytes = PbNode {
        data: Some(Bytes::from_static(&[0x08, 0x01])),
        links: vec![PbLink {
            cid: descriptor,
            name: Some(DESCRIPTOR_LINK_NAME.into()),
            size: Some(1),
        }],
    }
    .into_bytes();
    (block(0x70, &bytes), bytes.to_vec())
}
fn signed(key: &Keypair, root: Cid, sequence: u64, lifetime: i64) -> Vec<u8> {
    Record::new(
        key,
        format!("/ipfs/{root}"),
        Utc::now() + Duration::seconds(lifetime),
        sequence,
        std::time::Duration::from_secs(5 * 60),
    )
    .unwrap()
    .encode()
    .unwrap()
}
struct Fixture {
    name_key: Keypair,
    release_key: SigningKey,
    directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        Self {
            name_key: Keypair::generate_ed25519(),
            release_key: SigningKey::from_bytes(&[3; 32]),
            directory: tempfile::tempdir().unwrap(),
        }
    }
    fn name(&self) -> PeerId {
        self.name_key.public().to_peer_id()
    }
    fn consumer(&self) -> Result<Consumer> {
        Consumer::open(
            self.directory.path(),
            self.name(),
            &keyring(&self.release_key),
        )
    }
    fn release(&self, sequence: u64) -> AuthenticatedRelease {
        authenticate(&descriptor(self.name(), sequence), &self.release_key)
    }
    fn accept(
        &self,
        consumer: &mut Consumer,
        release_seq: u64,
        ipns_seq: u64,
    ) -> Result<Selection> {
        let release = self.release(release_seq);
        let (root, bytes) = envelope(release.descriptor_cid());
        consumer.accept(
            &signed(&self.name_key, root, ipns_seq, 3600),
            &bytes,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE,
        )
    }
}

#[test]
fn canonical_multiplatform_descriptor_preserves_actual_build_provenance() {
    let fixture = Fixture::new();
    let descriptor = descriptor(fixture.name(), 7);
    let bytes = descriptor.encode().unwrap();
    let decoded = Descriptor::decode(descriptor.cid().unwrap(), &bytes).unwrap();
    assert_eq!(decoded.hosts.len(), 2);
    assert_eq!(decoded.hosts[0].provenance.revision, "a".repeat(40));
    assert_eq!(decoded.source.revision, "b".repeat(40));
    assert_eq!(decoded.encode().unwrap(), bytes);
    assert_eq!(
        binding_cid(&descriptor.binding().unwrap()).unwrap(),
        descriptor.cid().unwrap()
    );
    let map = Map::decode(&bytes).unwrap();
    let Value::Map(deployment) = map.get("deployment").unwrap() else {
        panic!("deployment")
    };
    assert!(matches!(deployment.get("root"), Some(Value::Link(_))));
    let release = authenticate(&descriptor, &fixture.release_key);
    for target in [TARGET, OTHER_TARGET] {
        let selection = release.select(target, COMPATIBILITY_PROFILE).unwrap();
        selection.verify_host(HOST).unwrap();
        selection
            .verify_deployment(&payload(KERNEL, STATUS, None))
            .unwrap();
    }
    assert!(release.select(TARGET, "unknown-profile").is_err());
    assert!(release
        .select("unknown-target", COMPATIBILITY_PROFILE)
        .is_err());
}

#[test]
fn previous_execution_profile_cannot_pair_with_this_host_or_deployment() {
    let fixture = Fixture::new();
    let mut previous = descriptor(fixture.name(), 1);
    let old = "wetware-host-pid0-p3-v1";
    previous.deployment.compatibility = old.into();
    assert!(previous.validate().is_err());
    previous.deployment.compatibility = COMPATIBILITY_PROFILE.into();
    previous.hosts[0].compatibility = old.into();
    assert!(previous.validate().is_err());
    previous.deployment.compatibility = old.into();
    previous.hosts[1].compatibility = old.into();
    assert!(previous.validate().is_err());
}

#[test]
fn signed_welcome_requires_the_declared_path_digest_and_bytes() {
    let fixture = Fixture::new();
    let mut d = descriptor(fixture.name(), 1);
    let select = |d: &Descriptor| {
        authenticate(d, &fixture.release_key)
            .select(TARGET, COMPATIBILITY_PROFILE)
            .unwrap()
    };
    let welcome = b"welcome component";
    assert!(select(&d)
        .verify_deployment(&payload(KERNEL, STATUS, Some(welcome)))
        .is_err());

    d.deployment.schema = 2;
    d.deployment
        .files
        .insert(1, file("fhs/bin/welcome.wasm", welcome));
    d.deployment.files.insert(2, file(AUTH_PATH, AUTH));
    let selected = select(&d);
    selected
        .verify_deployment(&inventory_payload(KERNEL, STATUS, Some(welcome), AUTH))
        .unwrap();
    assert!(selected
        .verify_deployment(&inventory_payload(KERNEL, STATUS, None, AUTH))
        .is_err());
    assert!(selected
        .verify_deployment(&inventory_payload(KERNEL, STATUS, Some(STATUS), AUTH))
        .is_err());
    let mut missing_auth = d.clone();
    missing_auth
        .deployment
        .files
        .retain(|artifact| artifact.path != AUTH_PATH);
    assert!(missing_auth.encode().is_err());

    let signed = String::from_utf8(manifest(&d)).unwrap();
    let checksum = format!(
        "{}  fhs/bin/welcome.wasm\n",
        hex::encode(Sha256::digest(welcome))
    );
    for changed in [
        format!("{signed}{}  fhs/bin/extra.wasm\n", "0".repeat(64)),
        signed.replace(&checksum, ""),
        signed.replace(
            &checksum,
            &format!("{}  fhs/bin/welcome.wasm\n", "0".repeat(64)),
        ),
    ] {
        let bytes = changed.as_bytes();
        assert!(AuthenticatedRelease::authenticate(
            &TrustedKeys::from_bytes(&keyring(&fixture.release_key)).unwrap(),
            bytes,
            &fixture.release_key.sign(bytes).to_bytes(),
            &d.binding().unwrap(),
            d.cid().unwrap(),
            &d.encode().unwrap(),
        )
        .is_err());
    }

    d.deployment.files[1].path = "examples/welcome/bin/welcome.wasm".into();
    assert!(d.encode().is_err());
}

#[test]
fn malformed_binding_aliases_and_unsupported_cids_fail() {
    let fixture = Fixture::new();
    let descriptor = descriptor(fixture.name(), 1);
    let binding = descriptor.binding().unwrap();
    for bad in [
        binding[..binding.len() - 1].to_vec(),
        [binding.as_slice(), b"\n"].concat(),
        [b" ", binding.as_slice()].concat(),
        format!("/ipfs/{}\n", descriptor.cid().unwrap()).into_bytes(),
        format!(
            "{}\n",
            descriptor
                .cid()
                .unwrap()
                .to_string_of_base(cid::multibase::Base::Base32Upper)
                .unwrap()
        )
        .into_bytes(),
        format!("{}\n", block(0x55, b"raw")).into_bytes(),
        vec![b'x'; MAX_BINDING_BYTES + 1],
    ] {
        assert!(
            binding_cid(&bad).is_err(),
            "accepted malformed binding: {bad:?}"
        );
    }
}

#[test]
fn schema_unknown_fields_wrong_types_and_bytes_fail() {
    let fixture = Fixture::new();
    let descriptor = descriptor(fixture.name(), 1);
    let original = descriptor.encode().unwrap();
    let map = Map::decode(&original).unwrap();
    for bad in [
        map.insert("schema", Value::Integer(3)).unwrap(),
        map.insert("sequence", Value::Integer(-1)).unwrap(),
        map.insert("hosts", Value::Text("bad".into())).unwrap(),
        map.insert("unexpected", Value::Null).unwrap(),
        map.remove("channel").unwrap(),
    ] {
        let bytes = bad.encode().unwrap();
        assert!(Descriptor::decode(descriptor_cid(&bytes), &bytes).is_err());
    }
    let mut mutated = original.clone();
    *mutated.last_mut().unwrap() ^= 1;
    assert!(Descriptor::decode(descriptor.cid().unwrap(), &mutated).is_err());
    assert!(Descriptor::decode(block(0x55, &original), &original).is_err());
    assert!(Descriptor::decode(
        descriptor.cid().unwrap(),
        &vec![0; ipfs::map::MAX_BLOCK_BYTES + 1]
    )
    .is_err());
}

#[test]
fn invalid_platform_artifact_provenance_and_compatibility_fail() {
    let fixture = Fixture::new();
    let base = descriptor(fixture.name(), 1);
    let mut variants = vec![];
    let mut d = base.clone();
    d.hosts.push(d.hosts[0].clone());
    variants.push(d);
    let mut d = base.clone();
    d.hosts[0].target = "unsupported".into();
    variants.push(d);
    let mut d = base.clone();
    d.hosts[0].artifact.path = "../ww".into();
    variants.push(d);
    let mut d = base.clone();
    d.hosts[0].artifact.sha256[0] ^= 1;
    variants.push(d);
    let mut d = base.clone();
    d.hosts[0].artifact.size = 0;
    variants.push(d);
    let mut d = base.clone();
    d.hosts[0].provenance.revision = "missing".into();
    variants.push(d);
    let mut d = base.clone();
    d.source.repository = "https://attacker.invalid/ww".into();
    variants.push(d);
    let mut d = base.clone();
    d.source.builder = "".into();
    variants.push(d);
    let mut d = base.clone();
    d.deployment.compatibility = "unknown".into();
    variants.push(d);
    let mut d = base.clone();
    d.hosts[0].compatibility = "unknown".into();
    variants.push(d);
    let mut d = base.clone();
    d.sequence = 0;
    variants.push(d);
    let mut d = base.clone();
    d.sequence = u64::MAX;
    variants.push(d);
    let mut d = base.clone();
    d.channel = format!("/ipns/{}", d.channel);
    variants.push(d);
    let mut d = base.clone();
    d.hosts.clear();
    variants.push(d);
    for d in variants {
        assert!(d.encode().is_err(), "accepted {d:?}");
    }
}

#[test]
fn manifest_signature_binding_and_artifact_tampering_fail() {
    let fixture = Fixture::new();
    let d = descriptor(fixture.name(), 1);
    let bytes = d.encode().unwrap();
    let binding = d.binding().unwrap();
    let manifest = manifest(&d);
    let signature = fixture.release_key.sign(&manifest).to_bytes();
    let keys = TrustedKeys::from_bytes(&keyring(&fixture.release_key)).unwrap();
    for signature in [
        signature[..63].to_vec(),
        vec![0; 64],
        SigningKey::from_bytes(&[9; 32])
            .sign(&manifest)
            .to_bytes()
            .to_vec(),
    ] {
        assert!(AuthenticatedRelease::authenticate(
            &keys,
            &manifest,
            &signature,
            &binding,
            d.cid().unwrap(),
            &bytes
        )
        .is_err());
    }
    let mut wrong_binding = binding.clone();
    wrong_binding[5] ^= 1;
    assert!(AuthenticatedRelease::authenticate(
        &keys,
        &manifest,
        &signature,
        &wrong_binding,
        d.cid().unwrap(),
        &bytes
    )
    .is_err());
    let mut wrong_manifest = manifest.clone();
    wrong_manifest[10] ^= 1;
    let wrong_signature = fixture.release_key.sign(&wrong_manifest).to_bytes();
    assert!(AuthenticatedRelease::authenticate(
        &keys,
        &wrong_manifest,
        &wrong_signature,
        &binding,
        d.cid().unwrap(),
        &bytes
    )
    .is_err());
    let selection = authenticate(&d, &fixture.release_key)
        .select(TARGET, COMPATIBILITY_PROFILE)
        .unwrap();
    assert!(selection.verify_host(b"host").is_err());
    let mut corrupt = HOST.to_vec();
    corrupt[0] ^= 1;
    assert!(selection.verify_host(&corrupt).is_err());
    assert!(selection
        .verify_deployment(&payload(STATUS, KERNEL, None))
        .is_err());
}

#[test]
fn transport_root_requires_exact_authenticated_descriptor_link() {
    let fixture = Fixture::new();
    let d = descriptor(fixture.name(), 1);
    let (root, bytes) = envelope(d.cid().unwrap());
    verify_transport_root(root, &bytes, d.cid().unwrap()).unwrap();
    assert!(
        verify_transport_root(root, &bytes, descriptor(fixture.name(), 2).cid().unwrap()).is_err()
    );
    assert!(verify_transport_root(root, b"corrupt", d.cid().unwrap()).is_err());
    let empty = PbNode {
        data: Some(Bytes::from_static(&[8, 1])),
        links: vec![],
    }
    .into_bytes();
    assert!(verify_transport_root(block(0x70, &empty), &empty, d.cid().unwrap()).is_err());
    let duplicate = PbNode {
        data: Some(Bytes::from_static(&[8, 1])),
        links: vec![
            PbLink {
                cid: d.cid().unwrap(),
                name: Some(DESCRIPTOR_LINK_NAME.into()),
                size: Some(1),
            },
            PbLink {
                cid: d.cid().unwrap(),
                name: Some(DESCRIPTOR_LINK_NAME.into()),
                size: Some(1),
            },
        ],
    }
    .into_bytes();
    assert!(verify_transport_root(block(0x70, &duplicate), &duplicate, d.cid().unwrap()).is_err());
}

#[test]
fn delayed_older_observation_cannot_regress_either_floor_across_restart() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 1, 10).unwrap();
    fixture.accept(&mut consumer, 2, 20).unwrap();
    assert!(fixture.accept(&mut consumer, 1, 10).is_err());
    let bytes = std::fs::read(consumer.watermark_path()).unwrap();
    drop(consumer);
    let mut consumer = fixture.consumer().unwrap();
    assert_eq!(consumer.accepted_release_sequence(), Some(2));
    assert_eq!(consumer.accepted_ipns_sequence(), Some(20));
    assert!(
        fixture.accept(&mut consumer, 1, 21).is_err(),
        "new transport sequence cannot replay old release"
    );
    assert!(
        fixture.accept(&mut consumer, 3, 19).is_err(),
        "new release cannot lower transport floor"
    );
    assert_eq!(std::fs::read(consumer.watermark_path()).unwrap(), bytes);
    fixture.accept(&mut consumer, 2, 22).unwrap(); // independent transport refresh
    fixture.accept(&mut consumer, 3, 23).unwrap();
}

#[test]
fn fresh_consumer_can_accept_stale_signed_discovery_without_latest_proof() {
    let fixture = Fixture::new();
    let mut established = fixture.consumer().unwrap();
    fixture.accept(&mut established, 2, 20).unwrap();
    assert!(fixture.accept(&mut established, 1, 10).is_err());
    let fresh_directory = tempfile::tempdir().unwrap();
    let mut fresh = Consumer::open(
        fresh_directory.path(),
        fixture.name(),
        &keyring(&fixture.release_key),
    )
    .unwrap();
    fixture.accept(&mut fresh, 1, 10).unwrap();
    assert_eq!(fresh.accepted_release_sequence(), Some(1));
    // No new-consumer policy claims that sequence 1 is globally latest.
}

#[test]
fn equal_release_sequence_requires_same_descriptor_and_equal_transport_requires_same_root() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 2, 20).unwrap();
    let mut d = descriptor(fixture.name(), 2);
    d.version = "0.1.2".into();
    let release = authenticate(&d, &fixture.release_key);
    let (root, bytes) = envelope(release.descriptor_cid());
    assert!(consumer
        .accept(
            &signed(&fixture.name_key, root, 21, 3600),
            &bytes,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE
        )
        .is_err());
    assert!(fixture.accept(&mut consumer, 3, 20).is_err());
}

#[test]
fn historical_selection_never_changes_existing_watermark() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 4, 40).unwrap();
    let before = std::fs::read(consumer.watermark_path()).unwrap();
    let historical = fixture
        .release(1)
        .select(TARGET, COMPATIBILITY_PROFILE)
        .unwrap();
    historical.verify_host(HOST).unwrap();
    assert_eq!(std::fs::read(consumer.watermark_path()).unwrap(), before);
    assert_eq!(consumer.accepted_release_sequence(), Some(4));
}

#[test]
fn consumer_cannot_import_another_release_authenticator_or_channel() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    let d = descriptor(fixture.name(), 1);
    let release = authenticate(&d, &SigningKey::from_bytes(&[9; 32]));
    let (root, bytes) = envelope(release.descriptor_cid());
    assert!(consumer
        .accept(
            &signed(&fixture.name_key, root, 10, 3600),
            &bytes,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE
        )
        .is_err());
    let other = Keypair::generate_ed25519().public().to_peer_id();
    let release = authenticate(&descriptor(other, 1), &fixture.release_key);
    let (root, bytes) = envelope(release.descriptor_cid());
    assert!(consumer
        .accept(
            &signed(&fixture.name_key, root, 10, 3600),
            &bytes,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE
        )
        .is_err());
    assert_eq!(consumer.accepted_release_sequence(), None);
}

#[test]
fn wrong_signer_expiry_and_incompatible_selection_do_not_advance_state() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    let release = fixture.release(1);
    let (root, bytes) = envelope(release.descriptor_cid());
    assert!(consumer
        .accept(
            &signed(&Keypair::generate_ed25519(), root, 1, 3600),
            &bytes,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE
        )
        .is_err());
    assert!(consumer
        .accept(
            &signed(&fixture.name_key, root, 1, -1),
            &bytes,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE
        )
        .is_err());
    assert!(consumer
        .accept(
            &signed(&fixture.name_key, root, 1, 3600),
            &bytes,
            &release,
            TARGET,
            "unknown"
        )
        .is_err());
    assert!(!consumer.watermark_path().exists());
}

#[test]
fn consumer_lock_serializes_writers_and_missing_initialized_state_fails_closed() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    assert!(fixture.consumer().is_err());
    fixture.accept(&mut consumer, 1, 10).unwrap();
    let path = consumer.watermark_path().to_path_buf();
    drop(consumer);
    std::fs::remove_file(path).unwrap();
    assert!(fixture.consumer().is_err());
}

#[test]
fn corrupt_proof_and_oversized_state_fail_closed() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 1, 10).unwrap();
    let path = consumer.watermark_path().to_path_buf();
    let bytes = std::fs::read(&path).unwrap();
    drop(consumer);
    let mut state: Watermark = serde_json::from_slice(&bytes).unwrap();
    state.descriptor = STANDARD.encode(b"tampered");
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(fixture.consumer().is_err());
    std::fs::write(&path, vec![b' '; MAX_STATE_BYTES + 1]).unwrap();
    assert!(fixture.consumer().is_err());
}

#[test]
fn persistence_failure_poisons_handle_and_cannot_advance_memory() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    std::fs::create_dir(consumer.watermark_path()).unwrap(); // force atomic rename failure
    assert!(fixture.accept(&mut consumer, 1, 10).is_err());
    assert_eq!(consumer.accepted_release_sequence(), None);
    std::fs::remove_dir(consumer.watermark_path()).unwrap();
    assert!(
        fixture.accept(&mut consumer, 2, 20).is_err(),
        "uncertain persistence requires recovery"
    );
    drop(consumer);
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 2, 20).unwrap();
}

#[test]
fn expired_persisted_records_remain_both_ordering_floors() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 2, 20).unwrap();
    let path = consumer.watermark_path().to_path_buf();
    let mut state: Watermark = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let release = fixture.release(2);
    let (root, _) = envelope(release.descriptor_cid());
    state.ipns = STANDARD.encode(signed(&fixture.name_key, root, 20, -1));
    drop(consumer);
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut consumer = fixture.consumer().unwrap();
    assert_eq!(consumer.accepted_ipns_sequence(), Some(20));
    assert!(fixture.accept(&mut consumer, 1, 21).is_err());
    assert!(fixture.accept(&mut consumer, 3, 19).is_err());
    fixture.accept(&mut consumer, 3, 21).unwrap();
}

#[test]
fn version_one_descriptor_golden_cid() {
    let name: PeerId = "12D3KooWGuR5BdSqp23UeoeesuwYwW3ebQ9rZ8aVwfWEDU8kvCYJ"
        .parse()
        .unwrap();
    let descriptor = descriptor(name, 7);
    assert_eq!(
        descriptor.cid().unwrap().to_string(),
        "bafyreie7ibyo5w5r52bh2u23bikog2lq44hftwzll5sttfsxs3fxslem2u"
    );
}

#[test]
fn crashed_consumer_temporary_is_bounded_and_never_recovery_authority() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 2, 20).unwrap();
    let temporary = consumer.watermark_path().with_extension("next");
    std::fs::write(&temporary, b"incomplete newer proof").unwrap();
    // On Unix a fork can retain the open file description until exec.
    #[cfg(unix)]
    let _inherited_fd = consumer.lock.try_clone().unwrap();
    drop(consumer);
    let mut consumer = fixture.consumer().unwrap();
    assert_eq!(consumer.accepted_release_sequence(), Some(2));
    fixture.accept(&mut consumer, 3, 30).unwrap();
    assert!(!temporary.exists());
    assert_eq!(
        std::fs::read_dir(fixture.directory.path()).unwrap().count(),
        2
    );
}

#[test]
fn retired_signing_key_still_proves_floor_but_cannot_authorize_new_discovery() {
    let fixture = Fixture::new();
    let mut consumer = fixture.consumer().unwrap();
    fixture.accept(&mut consumer, 2, 20).unwrap();
    drop(consumer);
    let new_key = SigningKey::from_bytes(&[4; 32]);
    let mut consumer =
        Consumer::open(fixture.directory.path(), fixture.name(), &keyring(&new_key)).unwrap();
    assert_eq!(consumer.accepted_release_sequence(), Some(2));
    assert_eq!(consumer.accepted_ipns_sequence(), Some(20));
    assert!(
        fixture.accept(&mut consumer, 3, 30).is_err(),
        "retired key authorized new discovery"
    );
    let stale = authenticate(&descriptor(fixture.name(), 1), &new_key);
    let (stale_root, stale_block) = envelope(stale.descriptor_cid());
    assert!(consumer
        .accept(
            &signed(&fixture.name_key, stale_root, 21, 60),
            &stale_block,
            &stale,
            TARGET,
            COMPATIBILITY_PROFILE
        )
        .is_err());
    let release = authenticate(&descriptor(fixture.name(), 3), &new_key);
    let (root, block) = envelope(release.descriptor_cid());
    assert!(consumer
        .accept(
            &signed(&fixture.name_key, root, 19, 60),
            &block,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE
        )
        .is_err());
    consumer
        .accept(
            &signed(&fixture.name_key, root, 30, 60),
            &block,
            &release,
            TARGET,
            COMPATIBILITY_PROFILE,
        )
        .unwrap();
    assert_eq!(consumer.accepted_release_sequence(), Some(3));
    drop(consumer);
    let consumer =
        Consumer::open(fixture.directory.path(), fixture.name(), &keyring(&new_key)).unwrap();
    assert_eq!(consumer.accepted_release_sequence(), Some(3));
    assert_eq!(consumer.accepted_ipns_sequence(), Some(30));
}

#[test]
fn signed_inventory_accepts_optional_discovery_component() {
    let fixture = Fixture::new();
    let discovery = b"discovery component";
    let mut d = descriptor(fixture.name(), 1);
    d.deployment.schema = 2;
    d.deployment.files = vec![
        file(STATUS_PATH, STATUS),
        file(AUTH_PATH, AUTH),
        file(DISCOVERY_PATH, discovery),
        file(KERNEL_PATH, KERNEL),
    ];
    d.deployment.files.sort_by(|a, b| a.path.cmp(&b.path));
    let release = authenticate(&d, &fixture.release_key);
    let selection = release.select(TARGET, COMPATIBILITY_PROFILE).unwrap();
    let mut files = inventory_payload(KERNEL, STATUS, None, AUTH);
    assert!(selection.verify_deployment(&files).is_err());
    files.insert(DISCOVERY_PATH.into(), discovery.to_vec());
    selection.verify_deployment(&files).unwrap();
    files.insert(DISCOVERY_PATH.into(), b"wrong discovery bytes".to_vec());
    assert!(selection.verify_deployment(&files).is_err());

    let mut legacy = descriptor(fixture.name(), 2);
    legacy
        .deployment
        .files
        .push(file(DISCOVERY_PATH, discovery));
    legacy.deployment.files.sort_by(|a, b| a.path.cmp(&b.path));
    assert!(legacy.encode().is_err());
}

#[test]
fn signed_inventory_rejects_ambiguous_names_and_unlisted_links() {
    let fixture = Fixture::new();
    let mut d = descriptor(fixture.name(), 1);
    d.deployment.schema = 2;
    d.deployment.files.insert(1, file(AUTH_PATH, AUTH));
    let extra = file("fhs/share/guide.txt", b"guide");
    d.deployment.files.push(extra.clone());
    let release = authenticate(&d, &fixture.release_key);
    let selection = release.select(TARGET, COMPATIBILITY_PROFILE).unwrap();
    let mut bytes = inventory_payload(KERNEL, STATUS, None, AUTH);
    assert!(selection.verify_deployment(&bytes).is_err());
    bytes.insert(extra.path.clone(), b"guide".to_vec());
    selection.verify_deployment(&bytes).unwrap();
    for wrong in [b"Guide".as_slice(), b"guid"] {
        bytes.insert(extra.path.clone(), wrong.to_vec());
        assert!(selection.verify_deployment(&bytes).is_err());
    }
    for path in [
        "fhs/boot/kernel.wasm",
        "fhs/bin/status.wasm",
        "fhs/../identity",
        "fhs/share//guide",
        "/fhs/share",
        "fhs/boot/Kernel.wasm",
        "fhs/bin",
    ] {
        let mut bad = d.clone();
        bad.deployment.files[3].path = path.into();
        bad.deployment.files.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(bad.encode().is_err(), "{path}");
    }
    for index in 0..3 {
        let mut bad = d.clone();
        bad.deployment.files.remove(index);
        assert!(bad.encode().is_err());
    }
    for size in [0, fhs::MAX_FILE_SIZE + 1] {
        let mut bad = d.clone();
        bad.deployment.files[3].size = size;
        assert!(bad.encode().is_err());
    }
    for names in [vec!["guide.txt"], vec!["guide.txt", "hidden"], vec![]] {
        let node = PbNode {
            data: Some(Bytes::from_static(&[8, 1])),
            links: names
                .iter()
                .map(|name| ipld_dagpb::PbLink {
                    cid: extra.root,
                    name: Some(name.to_string()),
                    size: Some(5),
                })
                .collect(),
        };
        let raw = node.into_bytes();
        assert_eq!(
            d.deployment
                .verify_directory("fhs/share/", block(0x70, &raw), &raw)
                .is_ok(),
            names.len() == 1
        );
    }
}
