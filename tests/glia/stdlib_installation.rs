//! Test-only source inventory. The signed release descriptor binds the index,
//! its source files and the tools. The fixture establishes no public format.
use super::*;
use anyhow::ensure;
use release::descriptor::AuthenticatedRelease;
use serde::{Deserialize, Serialize};

#[path = "stdlib_declaration.rs"]
mod declaration;
#[path = "stdlib_resolver.rs"]
mod resolver;
use resolver::{AdmissionError, Budget, LookupError, Resolver, Usage};

const LIBRARY: &str = "lib/glia/stdlib/";
const INDEX: &str = "lib/glia/stdlib/index.json";
const LEAF: &str = "lib/glia/stdlib/leaf.glia";
const PROFILE: &str = "synthetic-v1";
const LEAVES: [&[u8]; 2] = [b"let value = 1\n", b"let value = 2\n"];
// Stable across Host builds. The signed descriptor and effective root also
// identify the exact toolchain and activation used by each replay.
const INVENTORY_CIDS: [&str; 2] = [
    "bafkreiauttkqujhhzpejxkrsj64a26bm6qr65xq3xeilktltpkcwyhkmfu",
    "bafkreihr72yxrtpna7727tchaevyqgn6dwpujsgljfyebhnnsqas4shciu",
];

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Module {
    name: String,
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    profile: String,
    prelude: String,
    modules: Vec<Module>,
}

fn index(sources: &[(&str, &str, &[u8])]) -> Result<Vec<u8>> {
    let mut modules = sources
        .iter()
        .map(|&(name, path, bytes)| {
            let artifact = file(path, bytes);
            Module {
                name: name.into(),
                path: path.into(),
                size: artifact.size,
                sha256: hex::encode(artifact.sha256),
            }
        })
        .collect::<Vec<_>>();
    modules.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(serde_json::to_vec(&Index {
        profile: PROFILE.into(),
        prelude: "Prelude".into(),
        modules,
    })?)
}

fn package_sources(legacy: &Fixture, generation: u8, leaf: &[u8]) -> Result<Fixture> {
    let mut sources: [(&str, &str, &[u8]); 3] = [
        (
            "Sample",
            "lib/glia/stdlib/sample.glia",
            b"let sample x = x\n",
        ),
        (
            "Prelude",
            "lib/glia/stdlib/prelude.glia",
            b"let identity x = x\n",
        ),
        ("Leaf", LEAF, leaf),
    ];
    let manifest = index(&sources)?;
    sources.reverse();
    assert_eq!(manifest, index(&sources)?);
    let mut files = sources
        .iter()
        .map(|&(_, path, bytes)| (path, bytes))
        .collect::<Vec<_>>();
    files.push((INDEX, &manifest));
    package_with_files(
        legacy,
        generation,
        1,
        Some(Path::new(env!("CARGO_BIN_EXE_ww"))),
        &files,
    )
}

fn library_artifacts(deployment: &DeploymentArtifact) -> BTreeMap<&str, &Artifact> {
    deployment
        .artifacts()
        .filter_map(|artifact| {
            let path = artifact.path.strip_prefix("fhs/")?;
            path.starts_with(LIBRARY).then_some((path, artifact))
        })
        .collect()
}

fn validate_index<'a>(
    index: &Index,
    mut artifacts: BTreeMap<&str, &'a Artifact>,
) -> Result<Vec<&'a Artifact>> {
    artifacts
        .remove(INDEX)
        .context("Glia source library unavailable")?;
    ensure!(
        index.profile == PROFILE,
        "unsupported synthetic library profile"
    );
    ensure!(
        index
            .modules
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name),
        "ambiguous or unordered library module names"
    );
    ensure!(
        index
            .modules
            .iter()
            .any(|entry| entry.name == index.prelude),
        "missing library prelude"
    );
    let mut files = Vec::new();
    for entry in &index.modules {
        ensure!(entry.path.ends_with(".glia"), "invalid library source path");
        let file = artifacts
            .remove(entry.path.as_str())
            .with_context(|| format!("missing or repeated signed source: {}", entry.path))?;
        ensure!(
            entry.size == file.size && entry.sha256 == hex::encode(file.sha256),
            "library inventory disagrees with signed source: {}",
            entry.path
        );
        files.push(file);
    }
    ensure!(artifacts.is_empty(), "unexpected signed library files");
    Ok(files)
}

// The caller supplies one authenticated release and one independently selected,
// immutable baseline root. The snapshot retains bytes and exposes only module names.
#[derive(Debug, PartialEq, Eq)]
struct SnapshotIdentity {
    root: cid::Cid,
    descriptor: cid::Cid,
    inventory: cid::Cid,
    profile: &'static str,
}

#[derive(Debug)]
struct Source {
    path: String,
    digest: [u8; 32],
    bytes: Box<[u8]>,
}

#[derive(Debug)]
struct Snapshot {
    identity: SnapshotIdentity,
    modules: BTreeMap<String, Source>,
}

fn compare_snapshot(handle: &Resolver<'_>, snapshot: Snapshot) {
    assert_eq!(handle.identity(), &snapshot.identity);
    for (name, source) in snapshot.modules {
        let (found, comparisons) = handle.lookup(&name);
        let found = found.expect("verified module");
        assert!(comparisons <= resolver::MAX_MODULES);
        assert_eq!(found.identity, handle.identity());
        assert_eq!(found.name, name);
        assert_eq!(found.signed_path, source.path);
        assert_eq!(found.digest, source.digest);
        assert_eq!(found.bytes, source.bytes.as_ref());
    }
}

async fn snapshot(
    client: &ipfs::HttpClient,
    root: cid::Cid,
    release: &AuthenticatedRelease,
) -> Result<Snapshot> {
    let artifacts = library_artifacts(&release.descriptor().deployment);
    let inventory = artifacts
        .get(INDEX)
        .context("Glia source library unavailable")?;
    ensure!(
        inventory.size <= resolver::MAX_INDEX_BYTES,
        "fixture index exceeds limit"
    );
    let bytes = cell::image::read_verified_path(client, root, INDEX).await?;
    inventory.verify(&bytes)?;
    let index = serde_json::from_slice::<Index>(&bytes)?;
    let inventory = inventory.root;
    let sources = validate_index(&index, artifacts)?;
    ensure!(
        sources.len() <= resolver::MAX_MODULES,
        "too many fixture modules"
    );
    let mut total_bytes = 0;
    for (entry, source) in index.modules.iter().zip(&sources) {
        ensure!(
            entry.name.len() <= resolver::MAX_NAME_BYTES
                && entry.path.len() <= resolver::MAX_PATH_BYTES
                && source.size <= resolver::MAX_SOURCE_BYTES,
            "fixture source exceeds limit"
        );
        total_bytes += source.size;
    }
    ensure!(
        total_bytes <= resolver::MAX_SNAPSHOT_BYTES,
        "fixture snapshot exceeds limit"
    );
    let mut modules = BTreeMap::new();
    for (entry, source) in index.modules.into_iter().zip(sources) {
        let bytes = cell::image::read_verified_path(client, root, &entry.path).await?;
        source.verify(&bytes)?;
        modules.insert(
            entry.name,
            Source {
                path: entry.path,
                digest: source.sha256,
                bytes: bytes.into_boxed_slice(),
            },
        );
    }
    Ok(Snapshot {
        identity: SnapshotIdentity {
            root,
            descriptor: release.descriptor_cid(),
            inventory,
            profile: PROFILE,
        },
        modules,
    })
}

fn source_bytes<'a>(fixture: &'a Fixture, artifact: &Artifact) -> &'a [u8] {
    &fixture.routes[&format!("cat:/ipfs/{}", artifact.root)]
}

fn index_controls(first: &Fixture, next: &Fixture) -> Result<()> {
    let a = library_artifacts(&first.descriptor.deployment);
    let b = library_artifacts(&next.descriptor.deployment);
    let index_bytes = source_bytes(first, a[INDEX]);
    let parse = || serde_json::from_slice::<Index>(index_bytes);
    let index = parse()?;
    validate_index(&index, a.clone())?;
    assert_eq!(
        validate_index(&index, b).unwrap_err().to_string(),
        format!("library inventory disagrees with signed source: {LEAF}")
    );

    let mut missing = a.clone();
    missing.remove(LEAF);
    assert_eq!(
        validate_index(&index, missing).unwrap_err().to_string(),
        format!("missing or repeated signed source: {LEAF}")
    );

    let mut duplicate = parse()?;
    duplicate.modules[1].name = duplicate.modules[0].name.clone();
    assert_eq!(
        validate_index(&duplicate, a.clone())
            .unwrap_err()
            .to_string(),
        "ambiguous or unordered library module names"
    );
    let mut alias = parse()?;
    alias.modules[1].path = alias.modules[0].path.clone();
    assert_eq!(
        validate_index(&alias, a.clone()).unwrap_err().to_string(),
        format!("missing or repeated signed source: {LEAF}")
    );

    let extra_path = "lib/glia/stdlib/unexpected.glia";
    let extra = file(&format!("fhs/{extra_path}"), b"let extra = 0\n");
    let mut unexpected = a;
    unexpected.insert(extra_path, &extra);
    assert_eq!(
        validate_index(&index, unexpected).unwrap_err().to_string(),
        "unexpected signed library files"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires make test-glia-stdlib-installation"]
async fn signed_sources_follow_the_running_generation() -> Result<()> {
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let client = ipfs::HttpClient::new(kubo.url.clone());
    let temp = tempfile::tempdir()?;
    let home = &temp.path().canonicalize()?;
    let root = home.join(".ww");
    let host = file(
        platform_path(platform())?,
        &fs::read(env!("CARGO_BIN_EXE_ww"))?,
    );
    let policy = fs::read("target/owner-policy.wasm")?;
    let legacy = Fixture::new(
        &host,
        &fs::read("std/kernel/bin/main.wasm")?,
        &fs::read("std/status/bin/status.wasm")?,
        None,
        Some(&policy),
    );
    assert_eq!(LEAVES[0].len(), LEAVES[1].len());
    let first = package_sources(&legacy, 1, LEAVES[0])?;
    let next = package_sources(&legacy, 2, LEAVES[1])?;
    let keys = TrustedKeys::from_bytes(&keyring(&legacy.key))?;
    let legacy_release = admission_tests::authenticate(&legacy, &keys)?;
    let a = admission_tests::authenticate(&first, &keys)?;
    let b = admission_tests::authenticate(&next, &keys)?;
    assert_eq!(a.descriptor().hosts, b.descriptor().hosts);
    let signed_host = &b.descriptor().hosts[0].artifact;
    assert_eq!(signed_host.sha256, host.sha256);
    assert_eq!(signed_host.size, host.size);
    assert_ne!(
        a.descriptor().deployment.root,
        b.descriptor().deployment.root
    );
    let first_files = &a.descriptor().deployment.files;
    let next_files = &b.descriptor().deployment.files;
    assert_eq!(first_files.len(), next_files.len());
    let changed = first_files
        .iter()
        .zip(next_files)
        .filter_map(|(left, right)| {
            assert_eq!(left.path, right.path);
            (left != right).then_some(left.path.strip_prefix("fhs/").unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(changed, [INDEX, LEAF]);
    for (role, _) in TOOLS {
        let path = format!("fhs/{}", role.path());
        let index = first_files
            .iter()
            .position(|file| file.path == path)
            .unwrap();
        assert_eq!(
            source_bytes(&first, &first_files[index]),
            source_bytes(&next, &next_files[index])
        );
    }
    index_controls(&first, &next)?;

    install(home, &legacy).await;
    installed(&root, &legacy)?;
    assert_eq!(
        snapshot(&client, legacy.descriptor.deployment.root, &legacy_release)
            .await
            .unwrap_err()
            .to_string(),
        "Glia source library unavailable"
    );

    let fresh = tempfile::tempdir()?;
    install(fresh.path(), &first).await;
    installed(&fresh.path().join(".ww"), &first)?;
    let server = Server::start(first.routes.clone()).await;
    assert_eq!(
        update(home, &server, &first, false).await["activation"],
        false
    );
    installed(&root, &first)?;
    let mut running = Host::boot(home, &kubo, None).await?;
    let active_a = running.root().await?;
    let layout = ww::library::LibraryLayout::new(ww::library::SYNTHETIC_V1_PREFIX)?;
    let loaded_a = ww::library::load(&client, active_a, &a, &layout, PROFILE).await?;
    assert_eq!(loaded_a.identity().root, active_a.to_string());
    assert_eq!(
        loaded_a.identity().descriptor,
        a.descriptor_cid().to_string()
    );
    assert_eq!(loaded_a.identity().profile, PROFILE);
    assert_eq!(loaded_a.identity().inventory, INVENTORY_CIDS[0]);
    assert_eq!(loaded_a.prelude(), "Prelude");
    assert_eq!(
        loaded_a.module("Leaf").unwrap().files()[0].bytes(),
        LEAVES[0]
    );
    let unsupported = ww::library::load(&client, active_a, &a, &layout, "unsupported-profile")
        .await
        .unwrap_err();
    assert!(
        unsupported
            .to_string()
            .contains("unsupported library profile"),
        "{unsupported}"
    );
    let budget = Budget::default();
    let snapshot_a = snapshot(&client, active_a, &a).await?;
    let resolver_a = budget.open(snapshot_a, PROFILE).unwrap();
    let (leaf_a, comparisons) = resolver_a.lookup("Leaf");
    let leaf_a = leaf_a.unwrap();
    let declaration_a = declaration::observe(&leaf_a)?;
    assert_eq!(comparisons, 1);
    assert_eq!(leaf_a.bytes, LEAVES[0]);
    assert_eq!(leaf_a.identity.root, active_a);
    assert_eq!(leaf_a.identity.descriptor, a.descriptor_cid());
    assert_eq!(leaf_a.identity.profile, PROFILE);
    assert_eq!(leaf_a.digest, file(LEAF, LEAVES[0]).sha256);
    assert_eq!(leaf_a.signed_path, LEAF);
    let used_a = budget.usage();
    assert_eq!(used_a.snapshots, 1);
    assert_eq!(&resolver_a.lookup("Leaf").0.unwrap(), &leaf_a);
    assert_eq!(
        resolver_a.lookup("leaf"),
        (Err(LookupError::MissingModule), 3)
    );
    assert_eq!(
        resolver_a.lookup(LEAF),
        (Err(LookupError::MissingModule), 3)
    );
    assert_eq!(
        resolver_a.lookup(&"x".repeat(resolver::MAX_NAME_BYTES + 1)),
        (Err(LookupError::NameLimit), 0)
    );
    assert_eq!(budget.usage(), used_a);

    let paths = library_artifacts(&next.descriptor.deployment);
    let next_leaf = paths[LEAF];
    let route = format!("cat:/ipfs/{}", next_leaf.root);
    let receipt_a = fs::read(root.join("installation.json"))?;
    for replacement in [None, Some(LEAVES[0])] {
        let mut routes = next.routes.clone();
        if let Some(bytes) = replacement {
            routes.insert(route.clone(), bytes.to_vec());
        } else {
            routes.remove(&route);
        }
        let invalid = Server::start(routes).await;
        let error = try_update(home, &invalid, &next, false).await.unwrap_err();
        assert!(invalid.requests.lock().unwrap().contains(&route), "{error}");
        if replacement.is_some() {
            assert!(
                error.contains("SHA-256 mismatch: fhs/lib/glia/stdlib/leaf.glia"),
                "{error}"
            );
        }
        assert_eq!(fs::read(root.join("installation.json"))?, receipt_a);
        assert!(!root.join("image-update.json").exists());
        installed(&root, &first)?;
    }

    let server = Server::start(next.routes.clone()).await;
    assert_eq!(
        update(home, &server, &next, false).await["activation"],
        false
    );
    installed(&root, &next)?;
    assert!(!server
        .requests
        .lock()
        .unwrap()
        .contains(&format!("cat:/ipfs/{}", signed_host.root)));
    let requests = server.requests.lock().unwrap().len();

    // Replay a pending journal with A's receipt and leaf and B's index.
    let pending = root.join("image-update.json");
    let retained = root.join("image-update-retained.json");
    fs::copy(&retained, &pending)?;
    fs::write(root.join("installation.json"), &receipt_a)?;
    fs::write(root.join("fhs").join(LEAF), LEAVES[0])?;
    let recovered = update(home, &server, &first, false).await;
    assert_eq!(recovered["release"], next.root.to_string());
    assert_eq!(recovered["recovery"], "completed recorded FHS update");
    assert!(!pending.exists());
    installed(&root, &next)?;
    assert_eq!(running.root().await?, active_a);
    compare_snapshot(&resolver_a, snapshot(&client, active_a, &a).await?);
    assert!(snapshot(&client, active_a, &b).await.is_err());
    running.child.kill().await?;

    let mut running = Host::boot(home, &kubo, None).await?;
    let active_b = running.root().await?;
    let verified_b = snapshot(&client, active_b, &b).await?;
    let loaded_b = ww::library::load(&client, active_b, &b, &layout, PROFILE).await?;
    assert_eq!(loaded_b.identity().root, active_b.to_string());
    assert_eq!(
        loaded_b.identity().descriptor,
        b.descriptor_cid().to_string()
    );
    assert_eq!(loaded_b.identity().profile, PROFILE);
    assert_eq!(loaded_b.identity().inventory, INVENTORY_CIDS[1]);
    assert_ne!(loaded_a.identity(), loaded_b.identity());
    assert_eq!(
        loaded_a.module("Leaf").unwrap().files()[0].bytes(),
        LEAVES[0]
    );
    assert_eq!(
        loaded_b.module("Leaf").unwrap().files()[0].bytes(),
        LEAVES[1]
    );
    assert_ne!(active_a, active_b);
    assert_ne!(
        resolver_a.identity().inventory,
        verified_b.identity.inventory
    );
    assert!(snapshot(&client, active_b, &a).await.is_err());
    running.child.kill().await?;

    // Boot with a coherent A library over B. The effective root can expose A,
    // but the independently pinned B selection still exposes only B.
    let overlay = home.join("overlay");
    fs::create_dir_all(overlay.join(LIBRARY))?;
    let a_files = library_artifacts(&first.descriptor.deployment);
    for path in [INDEX, LEAF] {
        fs::write(overlay.join(path), source_bytes(&first, a_files[path]))?;
    }
    let mut shadowed =
        Host::boot(home, &kubo, Some(overlay.to_str().context("overlay path")?)).await?;
    let effective = shadowed.root().await?;
    assert_ne!(effective, active_b);
    assert_eq!(
        cell::image::read_verified_path(&client, effective, LEAF).await?,
        LEAVES[0]
    );
    assert_eq!(
        snapshot(&client, effective, &b)
            .await
            .unwrap_err()
            .to_string(),
        "release artifact SHA-256 mismatch: fhs/lib/glia/stdlib/index.json"
    );
    assert_eq!(
        ww::library::load(&client, effective, &b, &layout, PROFILE)
            .await
            .unwrap_err()
            .to_string(),
        "release artifact SHA-256 mismatch: fhs/lib/glia/stdlib/index.json"
    );
    let resolver_b = budget.open(verified_b, PROFILE).unwrap();
    let (leaf_b, comparisons) = resolver_b.lookup("Leaf");
    let leaf_b = leaf_b.unwrap();
    let declaration_b = declaration::observe(&leaf_b)?;
    declaration::replacement_controls(&leaf_a, &leaf_b, &declaration_a, &declaration_b)?;
    assert_eq!(comparisons, 1);
    assert_eq!(leaf_b.bytes, LEAVES[1]);
    assert_eq!(leaf_b.identity.root, active_b);
    assert_eq!(leaf_b.identity.descriptor, b.descriptor_cid());
    assert_eq!(leaf_b.identity.profile, PROFILE);
    assert_eq!(leaf_b.name, "Leaf");
    assert_eq!(leaf_b.digest, next_leaf.sha256);
    assert_eq!(leaf_b.signed_path, LEAF);

    let used_both = Usage {
        snapshots: 2,
        source_bytes: used_a.source_bytes * 2,
    };
    assert_eq!(budget.usage(), used_both);
    assert_eq!(
        budget
            .open(snapshot(&client, active_b, &b).await?, PROFILE)
            .err(),
        Some(AdmissionError::LiveLimit)
    );
    assert_eq!(budget.usage(), used_both);
    compare_snapshot(&resolver_b, snapshot(&client, active_b, &b).await?);

    // Interleave accesses through the two retained handles while the overlay is live.
    for (handle, expected_leaf, expected_declaration) in [
        (&resolver_a, &leaf_a, &declaration_a),
        (&resolver_b, &leaf_b, &declaration_b),
        (&resolver_a, &leaf_a, &declaration_a),
    ] {
        let leaf = handle.lookup("Leaf").0.unwrap();
        assert_eq!(&leaf, expected_leaf);
        assert_eq!(
            expected_declaration.check(&declaration::observe(&leaf)?),
            Ok(())
        );
    }
    assert_eq!(budget.usage(), used_both);

    // In a second interruption, B's retained leaf is unavailable.
    fs::copy(&retained, &pending)?;
    fs::write(
        root.join("fhs").join(INDEX),
        source_bytes(&first, a_files[INDEX]),
    )?;
    fs::remove_file(
        root.join(".fhs-recovery")
            .join(blake3::hash(LEAVES[1]).to_hex().as_str()),
    )?;
    let rolled_back = update(home, &server, &next, false).await;
    assert!(rolled_back["release"].is_null());
    assert_eq!(rolled_back["recovery"], "restored previous FHS baseline");
    assert_eq!(server.requests.lock().unwrap().len(), requests);
    assert!(!pending.exists());
    assert_eq!(fs::read(root.join("installation.json"))?, receipt_a);
    installed(&root, &first)?;
    host.verify(&fs::read(root.join("bin/ww"))?)?;
    assert_eq!(shadowed.root().await?, effective);
    shadowed.child.kill().await?;

    let mut running = Host::boot(home, &kubo, None).await?;
    assert_eq!(running.root().await?, active_a);
    compare_snapshot(&resolver_a, snapshot(&client, active_a, &a).await?);
    running.child.kill().await?;
    for (handle, expected) in [&resolver_a, &resolver_b].into_iter().zip(INVENTORY_CIDS) {
        let identity = handle.identity();
        assert_eq!(identity.inventory, expected.parse::<cid::Cid>()?);
        eprintln!(
            "synthetic library {} {} {} {}",
            identity.profile, identity.inventory, identity.descriptor, identity.root
        );
    }
    let recovered_a = snapshot(&client, active_a, &a).await?;
    // The production loader retains verified bytes independently of Kubo and
    // later generations; the fixture handles keep their separate accounting.
    assert_eq!(
        loaded_a.module("Leaf").unwrap().files()[0].bytes(),
        LEAVES[0]
    );
    assert_eq!(
        loaded_b.module("Leaf").unwrap().files()[0].bytes(),
        LEAVES[1]
    );
    assert_eq!(loaded_a.identity().inventory, INVENTORY_CIDS[0]);
    assert_eq!(loaded_b.identity().inventory, INVENTORY_CIDS[1]);
    // The test consumer needs only its retained handles after provisioning.
    drop(client);
    drop(kubo);
    for (handle, expected_leaf, expected_declaration) in [
        (&resolver_b, &leaf_b, &declaration_b),
        (&resolver_a, &leaf_a, &declaration_a),
    ] {
        let leaf = handle.lookup("Leaf").0.unwrap();
        assert_eq!(&leaf, expected_leaf);
        assert_eq!(
            expected_declaration.check(&declaration::observe(&leaf)?),
            Ok(())
        );
    }
    drop(resolver_b);
    assert_eq!(budget.usage(), used_a);
    let reopened_a = budget.open(recovered_a, PROFILE).unwrap();
    assert_eq!(reopened_a.lookup("Leaf"), resolver_a.lookup("Leaf"));
    assert_eq!(budget.usage(), used_both);
    drop(reopened_a);
    drop(resolver_a);
    assert_eq!(budget.usage(), Usage::default());
    Ok(())
}
