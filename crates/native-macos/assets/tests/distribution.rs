use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use ww_native_macos_assets::{install_linux, install_mac, remove};

fn hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn stage(fhs: &Path, supervisor: &[u8]) -> [u8; 32] {
    let dir = fhs.join("native/linux-arm64");
    fs::create_dir_all(&dir).unwrap();
    let mut raw = "ww-native-v1 native/linux-arm64\n".to_string();
    for (name, data) in [
        ("ww-native-supervisor", supervisor),
        ("native-cell", b"cell"),
    ] {
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(data).unwrap();
        let compressed = gz.finish().unwrap();
        fs::write(dir.join(format!("{name}.gz")), &compressed).unwrap();
        raw.push_str(&format!(
            "{name} {} {}\n{name}.gz {} {}\n",
            data.len(),
            hex::encode(hash(data)),
            compressed.len(),
            hex::encode(hash(&compressed))
        ));
    }
    fs::write(dir.join("inventory"), &raw).unwrap();
    hash(raw.as_bytes())
}

#[test]
fn leases_offline_rollback_and_interrupted_removal() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().canonicalize().unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    let fhs = cache.join("packages");
    let open = |inventory, s: &[u8]| install_linux(&fhs, &cache, inventory, hash(s), hash(b"cell"));
    let old = stage(&fhs, b"v1");
    let current = open(old, b"v1").unwrap();
    let inode = current.supervisor.metadata().unwrap().ino();
    assert_eq!(
        current.cell_binary.metadata().unwrap().mode() & 0o777,
        0o500
    );
    assert!(remove(&cache, old).is_err());
    let new = stage(&fhs, b"v2");
    assert!(open(new, b"v1").is_err());
    let payload = fhs.join("native/linux-arm64/native-cell.gz");
    fs::write(&payload, b"broken").unwrap();
    assert!(open(new, b"v2").is_err());
    assert_eq!(
        open(old, b"v1")
            .unwrap()
            .supervisor
            .metadata()
            .unwrap()
            .ino(),
        inode
    );
    drop(current);
    assert_eq!(stage(&fhs, b"v2"), new);
    let next = open(new, b"v2").unwrap();
    assert_eq!(fs::read(&next.supervisor).unwrap(), b"v2");
    fs::remove_dir_all(&fhs).unwrap();
    assert_eq!(
        open(old, b"v1")
            .unwrap()
            .supervisor
            .metadata()
            .unwrap()
            .ino(),
        inode
    );
    let path = next.supervisor.parent().unwrap().to_owned();
    drop(next);
    let retired = cache.join(format!(".retired-{}", hex::encode(new)));
    fs::rename(&path, &retired).unwrap();
    fs::remove_file(retired.join("native-cell")).unwrap();
    remove(&cache, new).unwrap();
    assert!(!retired.exists());
    assert!(open(new, b"v2").is_err());
    remove(&cache, old).unwrap();
    remove(&cache, old).unwrap();
    assert!(open(old, b"v1").is_err());
}

#[test]
fn inventory_is_bounded_strict_and_never_grants_new_pins() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().canonicalize().unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    let fhs = cache.join("packages");
    let old = stage(&fhs, b"v1");
    let open = |pin| install_linux(&fhs, &cache, pin, hash(b"v1"), hash(b"cell"));
    let path = fhs.join("native/linux-arm64/inventory");
    let valid = fs::read_to_string(&path).unwrap();
    for bad in [
        valid.replace("linux-arm64", "macos-arm64"),
        valid.replace(" 2 ", " 67108865 "),
        valid.replace(" 2 ", " 02 "),
        format!("{valid}\n"),
        "a".repeat(4097),
    ] {
        fs::write(&path, &bad).unwrap();
        assert!(open(old).is_err());
        assert!(open(hash(bad.as_bytes())).is_err());
    }
    fs::write(path, valid).unwrap();
    let set = open(old).unwrap();
    let cached = set.supervisor.parent().unwrap().join("inventory");
    fs::remove_file(cached).unwrap();
    assert!(open(old).is_err());
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

#[allow(clippy::too_many_arguments)]
fn member(
    out: &mut Vec<u8>,
    ino: u32,
    name: &str,
    mode: u32,
    links: u32,
    data: &[u8],
    major: u32,
    minor: u32,
) {
    out.extend_from_slice(b"070701");
    for value in [
        ino,
        mode,
        0,
        0,
        links,
        0,
        data.len() as u32,
        0,
        0,
        major,
        minor,
        name.len() as u32 + 1,
        0,
    ] {
        out.extend_from_slice(format!("{value:08x}").as_bytes());
    }
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn cpio(init: &[u8], supervisor: &[u8], adapter: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    member(&mut out, 1, "dev", 0o40755, 2, b"", 0, 0);
    member(&mut out, 2, "dev/console", 0o20600, 1, b"", 5, 1);
    member(&mut out, 3, "init", 0o100755, 1, init, 0, 0);
    member(&mut out, 4, "bin", 0o40755, 2, b"", 0, 0);
    member(
        &mut out,
        5,
        "bin/ww-native-supervisor",
        0o100755,
        1,
        supervisor,
        0,
        0,
    );
    member(&mut out, 6, "bin/native-cell", 0o100755, 1, adapter, 0, 0);
    member(&mut out, 7, "TRAILER!!!", 0, 1, b"", 0, 0);
    out
}

fn init_for(archive: &[u8]) -> Vec<u8> {
    format!("stage-zero --store-sha256 {}", hex::encode(hash(archive))).into_bytes()
}

fn stage_mac(
    fhs: &Path,
    launcher: &[u8],
    kernel: &[u8],
    raw: &[u8],
    supervisor: &[u8],
    adapter: &[u8],
    archive: &[u8],
) -> [u8; 32] {
    let mac = fhs.join("native/macos-arm64");
    let linux = fhs.join("native/linux-arm64");
    fs::create_dir_all(&mac).unwrap();
    fs::create_dir_all(&linux).unwrap();
    let kernel_gz = gzip(kernel);
    let initramfs_gz = gzip(raw);
    fs::write(mac.join("vzlauncher"), launcher).unwrap();
    fs::write(linux.join("kernel.gz"), &kernel_gz).unwrap();
    fs::write(linux.join("initramfs.gz"), &initramfs_gz).unwrap();
    let mut receipt = "ww-native-v1 native/macos-arm64\n".to_string();
    receipt.push_str(&format!(
        "supervisor {}\nadapter {}\nstore {}\n",
        hex::encode(hash(supervisor)),
        hex::encode(hash(adapter)),
        hex::encode(hash(archive))
    ));
    receipt.push_str(&format!(
        "vzlauncher {} {}\n",
        launcher.len(),
        hex::encode(hash(launcher))
    ));
    for (name, expanded, compressed) in [
        ("kernel", kernel, &kernel_gz),
        ("initramfs", raw, &initramfs_gz),
    ] {
        receipt.push_str(&format!(
            "{name} {} {}\n{name}.gz {} {}\n",
            expanded.len(),
            hex::encode(hash(expanded)),
            compressed.len(),
            hex::encode(hash(compressed))
        ));
    }
    fs::write(mac.join("inventory"), &receipt).unwrap();
    hash(receipt.as_bytes())
}

#[test]
fn mac_assets_materialize_reuse_offline_and_remove_interrupted() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().canonicalize().unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    let fhs = cache.join("packages");
    let supervisor = b"supervisor";
    let adapter = b"adapter";
    let archive = b"archive";
    let raw = cpio(&init_for(archive), supervisor, adapter);
    let inventory = stage_mac(
        &fhs,
        b"launcher",
        b"kernel",
        &raw,
        supervisor,
        adapter,
        archive,
    );
    let open = |inventory| {
        install_mac(
            &fhs,
            &cache,
            inventory,
            hash(supervisor),
            hash(adapter),
            hash(archive),
        )
    };
    let assets = open(inventory).unwrap();
    assert_eq!(fs::read(&assets.boot.launcher).unwrap(), b"launcher");
    assert_eq!(fs::read(&assets.boot.kernel).unwrap(), b"kernel");
    assert_eq!(fs::read(&assets.boot.initramfs).unwrap(), raw);
    for (path, mode) in [
        (&assets.boot.launcher, 0o500),
        (&assets.boot.kernel, 0o400),
        (&assets.boot.initramfs, 0o400),
    ] {
        assert_eq!(path.metadata().unwrap().mode() & 0o7777, mode);
    }
    let inode = assets.boot.initramfs.metadata().unwrap().ino();
    let path = assets.boot.launcher.parent().unwrap().to_owned();
    assert!(remove(&cache, inventory).is_err());
    drop(assets);
    fs::remove_dir_all(&fhs).unwrap();
    let again = open(inventory).unwrap();
    assert_eq!(again.boot.initramfs.metadata().unwrap().ino(), inode);
    assert_eq!(fs::read(&again.boot.kernel).unwrap(), b"kernel");
    drop(again);
    let retired = cache.join(format!(".retired-{}", hex::encode(inventory)));
    fs::rename(&path, &retired).unwrap();
    fs::remove_file(retired.join("initramfs")).unwrap();
    remove(&cache, inventory).unwrap();
    assert!(!retired.exists());
    assert!(open(inventory).is_err());
    remove(&cache, inventory).unwrap();
}

#[test]
fn mac_assets_reject_tamper_and_preserve_authorized_rollback() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().canonicalize().unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    let fhs = cache.join("packages");
    let supervisor = b"supervisor";
    let adapter = b"adapter";
    let archive = b"archive";
    let raw = cpio(&init_for(archive), supervisor, adapter);
    let open = |inventory| {
        install_mac(
            &fhs,
            &cache,
            inventory,
            hash(supervisor),
            hash(adapter),
            hash(archive),
        )
    };
    let old = stage_mac(
        &fhs,
        b"launcher-v1",
        b"kernel-v1",
        &raw,
        supervisor,
        adapter,
        archive,
    );
    let old_assets = open(old).unwrap();
    let old_inode = old_assets.boot.launcher.metadata().unwrap().ino();
    drop(old_assets);
    let new = stage_mac(
        &fhs,
        b"launcher-v2",
        b"kernel-v2",
        &raw,
        supervisor,
        adapter,
        archive,
    );
    assert_ne!(old, new);
    // The new FHS is installed, while the prior authorized generation remains reusable.
    let new_assets = open(new).unwrap();
    assert_eq!(fs::read(&new_assets.boot.launcher).unwrap(), b"launcher-v2");
    let new_path = new_assets.boot.launcher.parent().unwrap().to_owned();
    drop(new_assets);
    let old_again = open(old).unwrap();
    assert_eq!(old_again.boot.launcher.metadata().unwrap().ino(), old_inode);
    assert_eq!(fs::read(&old_again.boot.launcher).unwrap(), b"launcher-v1");
    drop(old_again);
    // A corrupt source cannot replace or mask the cached release.
    remove(&cache, new).unwrap();
    assert!(!new_path.exists());
    fs::write(fhs.join("native/linux-arm64/kernel.gz"), b"broken").unwrap();
    assert!(open(new).is_err());
    assert!(!new_path.exists());

    // Matching outer pins cannot excuse an embedded pair or layout mismatch.
    let other = b"other-supervisor";
    let wrong_pair = cpio(&init_for(archive), other, adapter);
    let wrong_inventory = stage_mac(
        &fhs,
        b"launcher-v2",
        b"kernel-v2",
        &wrong_pair,
        supervisor,
        adapter,
        archive,
    );
    assert!(open(wrong_inventory).is_err());
    let mut bad_layout = raw.clone();
    bad_layout[14..22].copy_from_slice(b"000081a4");
    let layout_inventory = stage_mac(
        &fhs,
        b"launcher-v2",
        b"kernel-v2",
        &bad_layout,
        supervisor,
        adapter,
        archive,
    );
    assert!(open(layout_inventory).is_err());
    let mut trailing = raw.clone();
    trailing.push(b'X');
    let trailing_inventory = stage_mac(
        &fhs,
        b"launcher-v2",
        b"kernel-v2",
        &trailing,
        supervisor,
        adapter,
        archive,
    );
    assert!(open(trailing_inventory).is_err());

    // Revoke only after every holder releases the generation.
    remove(&cache, old).unwrap();
    assert!(open(old).is_err());
}
