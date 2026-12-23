//! Exercise the installer and offline image recovery without a running Host.
use super::*;
use ww::upgrade::{provenance::ProofReference, storage};

const ACTIVE: &str = "fhs-release.json";

pub(super) fn retained(home: &Path, fixture: &Fixture) -> Result<Vec<u8>> {
    let path = home.join(".ww").join(ACTIVE);
    let bytes = storage::read_private_record(&path)?.context("missing FHS reference")?;
    let reference: ProofReference = serde_json::from_slice(&bytes)?;
    let proof = storage::release_proof(home, &reference)?;
    let release = proof.authenticate(&TrustedKeys::from_bytes(&keyring(&fixture.key))?)?;
    assert_eq!(proof.transport_root(), fixture.root);
    assert_eq!(release.descriptor_cid(), fixture.descriptor.cid()?);
    installed(&home.join(".ww"), fixture)?;
    Ok(bytes)
}

pub(super) async fn recovery(
    home: &Path,
    first: &Fixture,
    previous: &[u8],
    next: &Fixture,
) -> Result<()> {
    let root = home.join(".ww");
    let active = root.join(ACTIVE);
    let current = retained(home, next)?;
    let receipt = root.join("installation.json");
    let original = fs::read(&receipt)?;
    let server = Server::start(BTreeMap::new()).await;
    let check = || try_update(home, &server, next, true);

    // A real older signature cannot authenticate the new inventory.
    fs::write(&active, previous)?;
    let error = check().await.unwrap_err();
    assert!(error.contains("SHA-256 mismatch: fhs/bin/glia/"), "{error}");
    fs::write(&active, &current)?;

    // Even a matching local receipt cannot bless a mixed generation.
    let tool = "fhs/bin/glia/assembler.wasm";
    let path = root.join(tool);
    let old = first
        .descriptor
        .deployment
        .artifacts()
        .find(|f| f.path == tool)
        .unwrap();
    let bytes = &first.routes[&format!("cat:/ipfs/{}", old.root)];
    let actual = fs::read(&path)?;
    let mut mixed = Receipt::load(&root)?;
    mixed
        .additional
        .insert(tool.into(), blake3::hash(bytes).to_hex().to_string());
    fs::write(&path, bytes)?;
    fs::write(&receipt, mixed.encode()?)?;
    let error = check().await.unwrap_err();
    assert!(
        error.contains(&format!("SHA-256 mismatch: {tool}")),
        "{error}"
    );
    fs::write(&path, actual)?;
    fs::write(&receipt, &original)?;

    let journal = root.join("image-update.json");
    fs::copy(root.join("image-update-retained.json"), &journal)?;
    let pending = fs::read(&journal)?;
    let recover = || try_update(home, &server, first, false);
    let proofs = root.join("bin/.ww-host-upgrade/proofs");
    let missing = proofs.join(next.root.to_string());
    let saved = home.join("saved-proof");
    fs::rename(&missing, &saved)?;
    let error = recover().await.unwrap_err();
    assert!(error.contains("read retained FHS proof"), "{error}");
    fs::rename(&saved, &missing)?;

    // A trust failure is not permission to roll back.
    let keys = home.join("release-keys");
    fs::write(&keys, keyring(&SigningKey::from_bytes(&[42; 32])))?;
    let error = recover().await.unwrap_err();
    assert!(error.contains("authenticate retained FHS proof"), "{error}");
    fs::write(keys, keyring(&next.key))?;
    assert_eq!(fs::read(&journal)?, pending);
    assert_eq!(fs::read(&receipt)?, original);
    assert_eq!(retained(home, next)?, current);

    // Loss of target payload selects rollback, which needs its own proof.
    let hash = &Receipt::load(&root)?.additional[tool];
    fs::remove_file(root.join(".fhs-recovery").join(hash))?;
    let prior = proofs.join(first.root.to_string());
    fs::rename(&prior, &saved)?;
    let error = recover().await.unwrap_err();
    assert!(error.contains("read retained FHS proof"), "{error}");
    fs::rename(&saved, prior)?;
    assert_eq!(
        check().await.unwrap()["recovery"],
        "restored previous FHS baseline"
    );
    assert_eq!(fs::read(&journal)?, pending);
    assert_eq!(fs::read(&receipt)?, original);
    assert_eq!(retained(home, next)?, current);
    assert_eq!(
        recover().await.unwrap()["recovery"],
        "restored previous FHS baseline"
    );
    assert_eq!(retained(home, first)?, previous);
    assert!(!journal.exists());
    assert!(!root.join("installed-release.json").exists());
    assert!(server.requests.lock().unwrap().is_empty());
    Ok(())
}
