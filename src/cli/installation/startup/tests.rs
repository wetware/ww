use super::*;
use crate::installation::{durable, record_image, relative_files, MutationLock};
use std::fs;
use ww::cell::image::{CaptureBatch, CaptureRequest, GuestTarget};

#[tokio::test]
async fn only_the_guarded_managed_capture_can_supply_provenance() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let root = home.join(".ww");
    fs::create_dir_all(root.join("bin"))?;
    let mut release = upgrade_cmd::tests::signed_capture_fixture(&home).await?;
    let reference = durable::retain_release_proof(&home, release.native.generation())?;
    let binding = Baseline::Signed(reference.clone());
    binding.publish(&root)?;
    // The FHS can come from an image-only update. No native locator or
    // retained native generation participates in authenticating these files.
    fs::write(root.join("installed-release.json"), b"unrelated")?;
    let mut receipt = Receipt {
        version: 2,
        hashes: std::array::from_fn(|_| digest(b"other Host")),
        additional: Default::default(),
        previous: None,
        complete: true,
    };
    for (name, bytes) in &release.fhs {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, bytes)?;
    }
    record_image(
        &mut receipt,
        &relative_files(std::mem::take(&mut release.fhs))?,
    );
    durable::write_record(&root.join("installation.json"), &receipt.encode()?)?;
    let layer = |path: &Path| Mount {
        source: path.to_str().unwrap().to_owned(),
        target: GuestTarget::root(),
    };
    let fhs = root.join("fhs");
    let overlay = home.join("overlay");
    fs::create_dir_all(overlay.join("bin"))?;
    fs::write(overlay.join("bin/status.wasm"), b"operator override")?;
    let mounts = [layer(&fhs), layer(&overlay)];
    let stage = |layers: &[Mount], baseline| prepare(Some(home.clone()), layers, baseline);
    assert!(stage(&mounts, false)?.1.is_none());
    assert!(stage(&[layer(&overlay), layer(&fhs)], true)?.1.is_none());

    let (owner, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::default(),
    )?;
    let (scope, scope_owner, finalizer, _) = resources.try_filesystem_scope()?;
    let tx = resources.try_foreground_transaction(resources.try_logical_io()?, &[&scope])?;
    let capture = || {
        CaptureBatch::capture(
            mounts
                .iter()
                .map(|m| CaptureRequest {
                    path: m.source.clone().into(),
                    root_mount: true,
                })
                .collect(),
            &tx,
            Default::default(),
            (),
        )
    };

    let mutation = MutationLock::acquire(&home)?;
    let (lock, candidate) = stage(&mounts, true)?;
    let (_, original) = candidate.unwrap();
    let batch = capture().await?;
    assert!(mutation.exclusive_fhs().is_err());
    let captured = &batch.sources()[0];
    let verify = || authenticate(&home, &original, captured);
    let (descriptor, signed) = verify()?.unwrap();
    assert_eq!(
        descriptor.to_string(),
        release.native.generation().record().descriptor
    );
    assert_eq!(&signed, release.selection().deployment());
    assert!(authenticate(&home, &original, &batch.sources()[1]).is_err());

    // Even an out-of-protocol writer cannot replace already sealed bytes.
    let status = fhs.join("bin/status.wasm");
    let bytes = fs::read(&status)?;
    let mut altered = bytes.clone();
    altered[0] ^= 1;
    fs::write(&status, &altered)?;
    assert_eq!(verify()?.unwrap().0, descriptor);
    let changed = capture().await?;
    let mut forged = original.clone();
    forged.hashes[2] = digest(&altered);
    assert!(authenticate(&home, &forged, &changed.sources()[0]).is_err());
    assert!(authenticate(&home, &forged, captured).is_err());
    fs::write(status, bytes)?;
    fs::write(fhs.join("extra"), b"unmanaged")?;
    assert!(authenticate(&home, &original, &capture().await?.sources()[0]).is_err());
    fs::remove_file(fhs.join("extra"))?;
    drop(lock);
    let _writer = mutation.exclusive_fhs()?;

    Baseline::Unbound.publish(&root)?;
    assert!(verify()?.is_none());
    binding.publish(&root)?;
    let keys = root.join("release-keys");
    let trusted = fs::read(&keys)?;
    fs::write(&keys, b"invalid")?;
    assert!(verify().is_err());
    fs::write(keys, trusted)?;
    assert_eq!(verify()?.unwrap().0, descriptor);
    fs::remove_file(
        root.join("bin/.ww-host-upgrade/proofs")
            .join(reference.root),
    )?;
    assert!(verify().is_err());
    assert_eq!(signed, *release.selection().deployment());
    drop(tx);
    drop(scope_owner);
    drop(finalizer);
    owner.shutdown().await?;
    Ok(())
}
