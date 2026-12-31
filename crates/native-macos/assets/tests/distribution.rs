use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use ww_native_macos_assets::{install_linux, remove};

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
