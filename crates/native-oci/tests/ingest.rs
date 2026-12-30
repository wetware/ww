use flate2::{write::GzEncoder, Compression};
use native_oci::{prepare, verify_copy, PreparedImage};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use tar::{Archive, Builder, EntryType, Header};
use tempfile::{tempdir, TempDir};

const PLATFORM: &str = "linux/arm64";

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn layer(entries: &[(&str, u8, &str)]) -> Vec<u8> {
    let mut tar = Builder::new(Vec::new());
    for &(path, ty, data) in entries {
        let mut h = Header::new_ustar();
        h.set_path(path).unwrap();
        h.set_entry_type(EntryType::new(ty));
        h.set_uid(0);
        h.set_gid(42);
        h.set_mtime(16);
        h.set_mode(match ty {
            b'2' => 0o777,
            b'5' => 0o1777,
            _ => 0o640,
        });
        let bytes = if matches!(ty, b'1' | b'2') {
            h.set_link_name_literal(data).unwrap();
            &[][..]
        } else {
            data.as_bytes()
        };
        h.set_size(bytes.len() as u64);
        h.set_cksum();
        tar.append(&h, bytes).unwrap();
    }
    tar.into_inner().unwrap()
}

struct Fixture {
    dir: TempDir,
    reference: String,
    manifest: Value,
    config: Value,
}

impl Fixture {
    fn new(layers: &[Vec<u8>]) -> Self {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("blobs/sha256")).unwrap();
        fs::write(
            dir.path().join("oci-layout"),
            br#"{"imageLayoutVersion":"1.0.0"}"#,
        )
        .unwrap();
        let mut f = Self {
            dir,
            reference: String::new(),
            manifest: json!({"schemaVersion":2, "layers":[]}),
            config: json!({"architecture":"arm64","os":"linux","config":{"Cmd":["/bin/sh"]},
                "rootfs":{"type":"layers","diff_ids":[]}}),
        };
        for (i, data) in layers.iter().enumerate() {
            let desc = if i == 0 {
                let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
                gzip.write_all(data).unwrap();
                f.blob("layer.v1.tar+gzip", &gzip.finish().unwrap())
            } else {
                f.blob("layer.v1.tar", data)
            };
            f.manifest["layers"].as_array_mut().unwrap().push(desc);
            f.config["rootfs"]["diff_ids"]
                .as_array_mut()
                .unwrap()
                .push(json!(digest(data)));
        }
        f.pin();
        f
    }

    fn path(&self, desc: &Value) -> PathBuf {
        self.dir
            .path()
            .join("blobs/sha256")
            .join(&desc["digest"].as_str().unwrap()[7..])
    }

    fn blob(&self, ty: &str, data: &[u8]) -> Value {
        let desc = json!({"mediaType":format!("application/vnd.oci.image.{ty}"),
            "digest":digest(data),"size":data.len()});
        fs::write(self.path(&desc), data).unwrap();
        desc
    }

    fn pin(&mut self) {
        self.manifest["config"] = self.blob("config.v1+json", self.config.to_string().as_bytes());
        let desc = self.blob("manifest.v1+json", self.manifest.to_string().as_bytes());
        self.reference = format!("example.org/test@{}", desc["digest"].as_str().unwrap());
        self.index(desc);
    }

    fn index(&self, desc: Value) {
        fs::write(
            self.dir.path().join("index.json"),
            json!({"schemaVersion":2,"manifests":[desc]}).to_string(),
        )
        .unwrap();
    }

    fn prepare(&self) -> anyhow::Result<PreparedImage> {
        prepare(self.dir.path(), &self.reference, PLATFORM)
    }
}

#[test]
fn lower_only_whiteouts_and_exact_metadata() {
    let f = Fixture::new(&[
        layer(&[
            ("d", b'5', ""),
            ("d/old", b'0', "old"),
            ("d2", b'0', "keep"),
            ("removed", b'5', ""),
            ("removed/file", b'0', "old"),
            ("x", b'0', "old"),
        ]),
        layer(&[
            ("d/new", b'0', "new"),
            ("d/.wh..wh..opq", b'0', ""),
            ("x", b'0', "replacement"),
            (".wh.x", b'0', ""),
            (".wh.removed", b'0', ""),
            ("link", b'2', "/d/new"),
            ("relative", b'2', "../x"),
        ]),
    ]);
    let image = f.prepare().unwrap();
    let record = image.descriptor();
    assert_eq!(
        json!(record.layer_digests),
        json!([
            f.manifest["layers"][0]["digest"],
            f.manifest["layers"][1]["digest"]
        ])
    );
    assert_eq!(json!(record.diff_ids), f.config["rootfs"]["diff_ids"]);
    assert_eq!(record.config_digest, f.manifest["config"]["digest"]);
    let mut contents = BTreeMap::new();
    for entry in Archive::new(image.store_tar()).entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().to_str().unwrap().to_string();
        if name.starts_with("images/") {
            assert_eq!(
                serde_json::from_reader::<_, Value>(entry).unwrap(),
                json!(record)
            );
            continue;
        }
        let Some(name) = name.strip_prefix(&format!("{}/", record.rootfs)) else {
            continue;
        };
        assert_eq!(entry.header().gid().unwrap(), 42);
        assert_eq!(entry.header().mtime().unwrap(), 16);
        let mut data = String::new();
        if let Some(target) = entry.link_name().unwrap() {
            data = target.to_str().unwrap().into();
        } else {
            assert_eq!(
                entry.header().mode().unwrap(),
                if name == "d" { 0o1777 } else { 0o640 }
            );
            entry.read_to_string(&mut data).unwrap();
        }
        contents.insert(name.to_owned(), data);
    }
    assert_eq!(
        json!(contents),
        json!({"d":"","d/new":"new","d2":"keep","x":"replacement",
        "link":"/d/new","relative":"../x"})
    );
}

#[test]
fn explicit_platform_and_unambiguous_index() {
    let mut f = Fixture::new(&[layer(&[])]);
    assert!(prepare(f.dir.path(), &f.reference, "linux/amd64").is_err());
    let mut manifest = f.blob("manifest.v1+json", f.manifest.to_string().as_bytes());
    manifest["platform"] = json!({"architecture":"arm64","os":"linux","variant":"v8"});
    let other = json!({"architecture":"amd64","os":"linux"});
    let mut wrong = manifest.clone();
    wrong["platform"] = other;
    for (choices, valid) in [
        (json!([wrong, manifest]), true),
        (json!([manifest, manifest]), false),
        (json!([wrong]), false),
    ] {
        let index = f.blob(
            "index.v1+json",
            json!({"schemaVersion":2,"manifests":choices})
                .to_string()
                .as_bytes(),
        );
        f.reference = format!("example.org/test@{}", index["digest"].as_str().unwrap());
        f.index(index);
        assert_eq!(f.prepare().is_ok(), valid);
    }
    f.config["architecture"] = json!("amd64");
    f.pin();
    assert!(f.prepare().is_err());
}

#[test]
fn rejects_substitution_and_interruption_then_retries_offline() {
    let f = Fixture::new(&[layer(&[("x", b'0', "a")]), layer(&[("y", b'0', "b")])]);
    let admitted = f.prepare().unwrap();
    let pin = admitted.store_digest();
    for desc in [
        &f.manifest["config"],
        &f.manifest["layers"][0],
        &f.manifest["layers"][1],
    ] {
        let path = f.path(desc);
        let mut data = fs::read(&path).unwrap();
        data[0] ^= 1;
        fs::write(&path, &data).unwrap();
        assert!(f.prepare().is_err());
        data[0] ^= 1;
        fs::write(&path, &data[..data.len() / 2]).unwrap();
        assert!(f.prepare().is_err());
        fs::write(path, data).unwrap();
    }
    assert!(!f.dir.path().join("images").exists());
    assert_eq!(f.prepare().unwrap().store_digest(), pin);
    drop(f);
    let mut first = verify_copy(admitted.store_tar(), &pin).unwrap();
    let second = verify_copy(admitted.store_tar(), &pin).unwrap();
    first[0] ^= 1;
    assert!(verify_copy(&first[..], &pin).is_err());
    assert!(verify_copy(&second[..512], &pin).is_err());
    assert_eq!(second, admitted.store_tar());
    assert_eq!(digest(&second), pin);
}

#[test]
fn rejects_unrepresentable_semantics() {
    for entries in [
        vec![("dev", b'3', "")],
        vec![("pax", b'x', "abc")],
        vec![("x", b'1', "y")],
        vec![("x", b'0', "1"), ("x", b'0', "2")],
        vec![("x", b'2', "/tmp"), ("x/y", b'0', "bad")],
        vec![(".wh.x", b'0', "nonempty")],
    ] {
        assert!(Fixture::new(&[layer(&entries)]).prepare().is_err());
    }
    let mut f = Fixture::new(&[layer(&[])]);
    f.config["config"]["User"] = json!("1000");
    f.pin();
    assert!(f.prepare().is_err());
    f.config["config"] = json!({"Volumes":{"/tmp":{}}});
    f.pin();
    assert!(f.prepare().is_err());
}

#[test]
fn checks_diff_order_count_size_and_limits() {
    let mut f = Fixture::new(&[layer(&[]), layer(&[("x", b'0', "x")])]);
    let original = f.config.clone();
    f.config["rootfs"]["diff_ids"]
        .as_array_mut()
        .unwrap()
        .reverse();
    f.pin();
    assert!(f.prepare().is_err());
    f.config["rootfs"]["diff_ids"] = json!([]);
    f.pin();
    assert!(f.prepare().is_err());
    f.config = original;
    for size in [0, 33 << 20] {
        f.manifest["layers"][0]["size"] = json!(size);
        f.pin();
        assert!(f.prepare().is_err());
    }
}

#[test]
fn refuses_layout_symlinks() {
    let f = Fixture::new(&[layer(&[])]);
    let blob = f.path(&f.manifest["config"]);
    let target = f.dir.path().join("other");
    fs::rename(&blob, &target).unwrap();
    std::os::unix::fs::symlink(target, blob).unwrap();
    assert!(f.prepare().is_err());
}

#[test]
fn rejects_privileged_modes_and_malformed_archives() {
    let mut privileged = layer(&[("x", b'0', "content")]);
    let mut setid = Header::from_byte_slice(&privileged[..512]).clone();
    setid.set_mode(0o4755);
    setid.set_cksum();
    privileged[..512].copy_from_slice(setid.as_bytes());
    assert!(Fixture::new(&[privileged]).prepare().is_err());

    let mut negative = layer(&[("x", b'0', "")]);
    let mut header = Header::from_byte_slice(&negative[..512]).clone();
    header.as_ustar_mut().unwrap().mtime.fill(0xff);
    header.set_cksum();
    negative[..512].copy_from_slice(header.as_bytes());
    assert!(matches!(Fixture::new(&[negative]).prepare(), Err(e)
        if e.root_cause().to_string().contains("binary tar metadata")));

    let mut malformed = layer(&[]);
    malformed.extend(layer(&[("extra", b'0', "hidden")]));
    assert!(Fixture::new(&[malformed]).prepare().is_err());
    let mut truncated = layer(&[("x", b'0', "payload")]);
    truncated.truncate(1024);
    assert!(Fixture::new(&[truncated]).prepare().is_err());
}

#[test]
fn bounds_expansion_even_when_compressed_input_fits() {
    let mut f = Fixture::new(&[layer(&[])]);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    std::io::copy(&mut std::io::repeat(0).take((64 << 20) + 1), &mut gz).unwrap();
    f.manifest["layers"][0] = f.blob("layer.v1.tar+gzip", &gz.finish().unwrap());
    f.pin();
    assert!(matches!(f.prepare(),Err(e) if e.to_string().contains("byte limit exceeded")));
}

#[test]
fn replacement_removes_descendants_and_root_opacity_preserves_new_files() {
    let f = Fixture::new(&[
        layer(&[("dir", b'5', ""), ("dir/lower", b'0', "old")]),
        layer(&[("dir", b'0', "new")]),
    ]);
    let image = f.prepare().unwrap();
    let paths = |image: &PreparedImage| {
        Archive::new(image.store_tar())
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().into_owned())
            .collect::<Vec<_>>()
    };
    assert!(!paths(&image).iter().any(|p| p.ends_with("dir/lower")));
    let root = Fixture::new(&[
        layer(&[("lower", b'0', "old")]),
        layer(&[("new", b'0', "new"), (".wh..wh..opq", b'0', "")]),
    ])
    .prepare()
    .unwrap();
    assert!(paths(&root).iter().any(|p| p.ends_with("new")));
    assert!(!paths(&root).iter().any(|p| p.ends_with("lower")));
}

fn private_output() -> TempDir {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

fn streamed_store(f: &Fixture) -> Vec<u8> {
    let dir = private_output();
    let dest = dir.path().join("store.tar");
    let pin = native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest).unwrap();
    let bytes = fs::read(dest).unwrap();
    assert_eq!(pin, digest(&bytes));
    bytes
}

#[test]
fn streamed_store_preserves_gnu_root_and_setid_metadata() {
    let mut tar = Builder::new(Vec::new());
    let mut h = Header::new_gnu();
    h.as_gnu_mut().unwrap().name[..2].copy_from_slice(b"./");
    h.set_entry_type(EntryType::Directory);
    h.set_size(0);
    h.set_mode(0o751);
    h.set_uid(11);
    h.set_gid(42);
    h.set_mtime(123);
    h.set_cksum();
    tar.append(&h, std::io::empty()).unwrap();
    h.set_path("tool").unwrap();
    h.set_entry_type(EntryType::Regular);
    h.set_mode(0o6755);
    h.set_size(1);
    h.set_cksum();
    tar.append(&h, &b"x"[..]).unwrap();
    let f = Fixture::new(&[tar.into_inner().unwrap()]);
    let bytes = streamed_store(&f);
    let root = PathBuf::from("rootfs").join(f.reference.split_once("@sha256:").unwrap().1);
    let mut modes = BTreeMap::new();
    for entry in Archive::new(&bytes[..]).entries().unwrap() {
        let entry = entry.unwrap();
        let name = entry.path().unwrap();
        if let Ok(path) = name.strip_prefix(&root) {
            let header = entry.header();
            assert_eq!(header.uid().unwrap(), 11);
            assert_eq!(header.gid().unwrap(), 42);
            assert_eq!(header.mtime().unwrap(), 123);
            modes.insert(path.to_owned(), header.mode().unwrap());
        }
    }
    assert_eq!(modes[&PathBuf::new()], 0o751);
    assert_eq!(modes[&PathBuf::from("tool")], 0o6755);
}

fn pax_symlink(attrs: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Builder::new(Vec::new());
    tar.append_pax_extensions(attrs.iter().copied()).unwrap();
    let mut h = Header::new_ustar();
    h.set_path("fallback").unwrap();
    h.set_link_name("fallback-target").unwrap();
    h.set_entry_type(EntryType::Symlink);
    h.set_size(0);
    h.set_mode(0o777);
    h.set_uid(0);
    h.set_gid(0);
    h.set_mtime(16);
    h.set_cksum();
    tar.append(&h, std::io::empty()).unwrap();
    tar.into_inner().unwrap()
}

#[test]
fn streamed_store_uses_effective_pax_paths() {
    let name = "n".repeat(100);
    let target = "t".repeat(100);
    let f = Fixture::new(&[pax_symlink(&[
        ("path", name.as_bytes()),
        ("linkpath", target.as_bytes()),
    ])]);
    let bytes = streamed_store(&f);
    let mut archive = Archive::new(&bytes[..]);
    let entry = archive
        .entries()
        .unwrap()
        .map(Result::unwrap)
        .find(|e| e.path().unwrap().ends_with(&name))
        .unwrap();
    assert!(entry.header().entry_type().is_symlink());
    assert_eq!(
        entry.link_name().unwrap().unwrap().to_str().unwrap(),
        target
    );
}

#[test]
fn streamed_store_keeps_hardlink_identity_after_target_replacement() {
    let f = Fixture::new(&[
        layer(&[("a", b'0', "old"), ("b", b'1', "a"), ("c", b'1', "a")]),
        layer(&[(".wh.a", b'0', ""), ("a", b'0', "new")]),
    ]);
    let bytes = streamed_store(&f);
    let root = PathBuf::from("rootfs").join(f.reference.split_once("@sha256:").unwrap().1);
    let mut data = BTreeMap::new();
    let mut links = BTreeMap::new();
    for entry in Archive::new(&bytes[..]).entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().into_owned();
        if !name.starts_with(&root) || name == root {
            continue;
        }
        if entry.header().entry_type().is_hard_link() {
            let target = entry.link_name().unwrap().unwrap().into_owned();
            assert!(data.contains_key(&target));
            links.insert(name, target);
        } else {
            let mut value = String::new();
            entry.read_to_string(&mut value).unwrap();
            data.insert(name, value);
        }
    }
    assert_eq!(data[&root.join("a")], "new");
    assert_eq!(links.len(), 1);
    let (alias, target) = links.first_key_value().unwrap();
    assert_eq!(data[target], "old");
    assert!(
        alias != target
            && [alias, target]
                .iter()
                .all(|p| p.ends_with("b") || p.ends_with("c"))
    );
}

#[test]
fn streamed_store_rejects_bad_later_layer_without_publication_or_overwrite() {
    let dir = private_output();
    let dest = dir.path().join("store.tar");
    let first = layer(&[("a", b'0', "first")]);
    for invalid in [
        pax_symlink(&[("path", b"../escape")]),
        pax_symlink(&[("SCHILY.xattr.user.note", b"data")]),
        layer(&[("link", b'1', "missing")]),
    ] {
        let f = Fixture::new(&[first.clone(), invalid]);
        assert!(native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
    fs::write(&dest, b"existing").unwrap();
    let f = Fixture::new(&[first]);
    assert!(native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest).is_err());
    assert_eq!(fs::read(dest).unwrap(), b"existing");
}

#[test]
fn streamed_store_reclaims_interrupted_writes_only_under_lock() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(&[layer(&[("a", b'0', "first")])]);
    let dir = private_output();
    let dest = dir.path().join("store.tar");
    let partial = dir.path().join(".ww-oci-store-partial");
    let run = || native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest);
    let lock = fs::File::open(dir.path()).unwrap();
    lock.try_lock().unwrap();
    fs::write(&partial, b"active").unwrap();
    assert!(run().is_err());
    assert_eq!(fs::read(&partial).unwrap(), b"active");
    assert!(!dest.exists());
    drop(lock);
    assert_eq!(run().unwrap(), f.prepare().unwrap().store_digest());
    assert!(!partial.exists());
    assert_eq!(
        fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o400
    );
    // Simulate interruption between linking the completed store and unlinking staging.
    fs::hard_link(&dest, &partial).unwrap();
    assert!(run().is_err());
    assert!(!partial.exists());
    assert_eq!(fs::read(&dest).unwrap(), f.prepare().unwrap().store_tar());
}

#[test]
fn streamed_store_checks_integrity_before_publication() {
    let dir = private_output();
    let dest = dir.path().join("store.tar");
    let mut f = Fixture::new(&[layer(&[]), layer(&[("x", b'0', "payload")])]);
    let blob = f.path(&f.manifest["layers"][1]);
    let mut bytes = fs::read(&blob).unwrap();
    bytes[512] ^= 1;
    fs::write(&blob, &bytes).unwrap();
    assert!(native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest).is_err());
    f.manifest["layers"][1] = f.blob("layer.v1.tar", &bytes);
    f.pin();
    let err = native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest).unwrap_err();
    assert!(err.to_string().contains("diff ID mismatch"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn streamed_store_rejects_unrepresentable_metadata() {
    let mut gnu = Header::new_gnu();
    gnu.set_path("x").unwrap();
    gnu.set_size(0);
    gnu.set_mode(0o755);
    gnu.set_uid(0);
    gnu.set_gid(0);
    gnu.set_mtime(0);
    gnu.as_gnu_mut().unwrap().set_atime(1);
    gnu.set_cksum();
    let mut bad_time = layer(&[("x", b'0', "")]);
    bad_time[..512].copy_from_slice(gnu.as_bytes());
    let mut bad_link = layer(&[("x", b'0', "ok"), ("y", b'1', "x")]);
    let mut alias = Header::from_byte_slice(&bad_link[1024..1536]).clone();
    alias.set_gid(0);
    alias.set_cksum();
    bad_link[1024..1536].copy_from_slice(alias.as_bytes());
    let dir = private_output();
    let dest = dir.path().join("store.tar");
    for invalid in [
        bad_time,
        bad_link,
        pax_symlink(&[("path", b"a"), ("path", b"b")]),
        pax_symlink(&[("linkpath", &[b'x'; 4097])]),
        pax_symlink(&[("uid", b"123")]),
    ] {
        let f = Fixture::new(&[invalid]);
        assert!(native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest).is_err());
        assert!(!dest.exists());
    }
}

#[test]
fn surviving_alias_at_ustar_limit_precedes_long_hardlinks() {
    // The store prefix is 72 bytes. Only the surviving 28-byte name fits.
    let long = "a".repeat(29);
    let other = "b".repeat(30);
    let short = "z".repeat(28);
    let base = layer(&[
        ("origin", b'0', "bytes"),
        (&long, b'1', "origin"),
        (&short, b'1', &long),
        (&other, b'1', "origin"),
    ]);
    let f = Fixture::new(&[base.clone(), layer(&[(".wh.origin", b'0', "")])]);
    let bytes = streamed_store(&f);
    assert_eq!(bytes, f.prepare().unwrap().store_tar());
    let root = PathBuf::from(&f.prepare().unwrap().descriptor().rootfs);
    let mut names = vec![];
    for entry in Archive::new(&bytes[..]).entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().into_owned();
        if !name.starts_with(&root) || name == root {
            continue;
        }
        let h = entry.header();
        assert_eq!(
            (h.uid().unwrap(), h.gid().unwrap(), h.mode().unwrap()),
            (0, 42, 0o640)
        );
        if name == root.join(&short) {
            assert!(h.entry_type().is_file());
            let mut value = String::new();
            entry.read_to_string(&mut value).unwrap();
            assert_eq!(value, "bytes");
        } else {
            assert!(h.entry_type().is_hard_link());
            assert_eq!(entry.link_name().unwrap().unwrap(), root.join(&short));
        }
        names.push(name);
    }
    assert_eq!(
        names,
        [root.join(&short), root.join(&long), root.join(&other)]
    );

    let removed = format!(".wh.{short}");
    let f = Fixture::new(&[
        base,
        layer(&[(".wh.origin", b'0', ""), (&removed, b'0', "")]),
    ]);
    let dir = private_output();
    let dest = dir.path().join("store.tar");
    assert!(native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest).is_err());
    assert!(!dest.exists());
}

#[test]
fn prepared_store_verifies_without_layout_or_registry() {
    use native_oci::verify_store;
    use std::fs::File;
    use std::io::{Seek, SeekFrom};

    let dir = private_output();
    let path = dir.path().join("store.tar");
    let pin = {
        let f = Fixture::new(&[layer(&[("a", b'0', "bytes")])]);
        native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &path).unwrap()
    };
    let bytes = fs::read(&path).unwrap();
    let len = bytes.len() as u64;
    let open = || File::open(&path).unwrap();
    assert!(verify_store(open(), len - 1, &pin).is_err());
    assert!(verify_store(open(), len + 1, &pin).is_err());
    assert!(verify_store(open(), len, &digest(b"wrong")).is_err());
    let mut file = open();
    file.seek(SeekFrom::End(0)).unwrap();
    let mut checked = verify_store(file, len, &pin).unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, vec![0; bytes.len()]).unwrap();
    assert!(verify_store(open(), len, &pin).is_err());
    let mut actual = vec![];
    checked.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
}

#[test]
fn execution_identity_uses_exact_manifest_bytes_across_distribution_pins() {
    use native_oci::{pinned, verify_cached, ContainerImage};
    let mut f = Fixture::new(&[layer(&[("a", b'0', "payload")])]);
    let raw = serde_json::to_vec_pretty(&f.manifest).unwrap();
    let mut manifest = f.blob("manifest.v1+json", &raw);
    manifest["platform"] = json!({"architecture":"arm64","os":"linux","variant":"v8"});
    let index = f.blob(
        "index.v1+json",
        json!({"schemaVersion":2,"manifests":[manifest]})
            .to_string()
            .as_bytes(),
    );
    fs::write(
        f.dir.path().join("index.json"),
        json!({"schemaVersion":2,"manifests":[index,manifest]}).to_string(),
    )
    .unwrap();

    let reference = format!(
        "example.org:5000/org/name@{}",
        index["digest"].as_str().unwrap()
    );
    let (repo, pin) = pinned(&reference).unwrap();
    assert_eq!(repo, "example.org:5000/org/name");
    assert_eq!(pin, index["digest"]);
    let selected = verify_cached(f.dir.path(), &reference, PLATFORM).unwrap();
    let image = selected.container_image().unwrap();
    let mut wire = vec![1, 0x55, 0x12, 32];
    wire.extend(Sha256::digest(&raw));
    assert_eq!(image.manifest().to_bytes(), wire);
    assert_eq!(image.platform(), PLATFORM);
    assert_eq!(ContainerImage::from_wire(&wire, PLATFORM).unwrap(), image);

    f.reference = reference;
    let by_index = f.prepare().unwrap();
    assert_eq!(by_index.descriptor().container_image().unwrap(), image);
    assert_eq!(by_index.store_tar(), streamed_store(&f));
    f.reference = f.reference.replace("example.org:5000", "mirror.test");
    let mirror = f.prepare().unwrap();
    assert_eq!(mirror.descriptor().container_image().unwrap(), image);
    assert_eq!(mirror.descriptor().rootfs, by_index.descriptor().rootfs);
    assert_ne!(mirror.store_digest(), by_index.store_digest());
    f.reference = format!("mirror.test/org/name@{}", selected.manifest_digest);
    let direct = f.prepare().unwrap();
    assert_eq!(direct.descriptor().container_image().unwrap(), image);
    assert_ne!(direct.descriptor().rootfs, by_index.descriptor().rootfs);
    assert_ne!(direct.store_digest(), mirror.store_digest());
}

#[test]
fn rejects_noncanonical_container_identities_and_unpinned_inputs() {
    use native_oci::{pinned, ContainerImage};
    let digest = digest(b"manifest");
    let bytes = ContainerImage::from_digest(&digest, PLATFORM)
        .unwrap()
        .manifest()
        .to_bytes();
    for platform in ["", "linux/amd64", "linux/arm64/v8", "Linux/arm64"] {
        assert!(ContainerImage::from_wire(&bytes, platform).is_err());
        assert!(ContainerImage::from_digest(&digest, platform).is_err());
    }
    for (i, value) in [(0, 0), (1, 0x70), (2, 0x1e), (3, 31)] {
        let mut bad = bytes.clone();
        bad[i] = value;
        assert!(ContainerImage::from_wire(&bad, PLATFORM).is_err());
    }
    for bad in [
        &bytes[2..],
        &bytes[..35],
        &[&bytes[..], &[0]].concat(),
        &[&[0x81, 0][..], &bytes[1..]].concat(),
        digest.as_bytes(),
    ] {
        assert!(ContainerImage::from_wire(bad, PLATFORM).is_err());
    }
    for bad in [
        digest.to_uppercase(),
        digest[7..].to_string(),
        format!("{digest}0"),
        "sha256:00".into(),
    ] {
        assert!(ContainerImage::from_digest(&bad, PLATFORM).is_err());
        assert!(pinned(&format!("example.test/image@{bad}")).is_err());
    }
    for bad in [
        "image",
        "example.test/image:tag",
        "example.test/../image",
        "https://example.test/image",
    ] {
        assert!(pinned(&format!("{bad}@{digest}")).is_err());
    }
    assert!(pinned("example.test/image:tag").is_err());
}

#[test]
fn store_header_limit_includes_three_directories_and_descriptor() {
    let names: Vec<_> = (0..32_765).map(|i| format!("file{i}")).collect();
    let entries: Vec<_> = names.iter().map(|name| (name.as_str(), b'0', "")).collect();
    for count in [32_764, 32_765] {
        let f = Fixture::new(&[layer(&entries[..count])]);
        let dir = private_output();
        let dest = dir.path().join("store.tar");
        let result = native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest);
        if count == 32_764 {
            result.unwrap();
            let mut archive = Archive::new(fs::File::open(dest).unwrap());
            assert_eq!(
                archive
                    .entries()
                    .unwrap()
                    .raw(true)
                    .map(Result::unwrap)
                    .count(),
                32_768
            );
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("store entry limit"));
            assert!(!dest.exists());
        }
    }
}

#[test]
fn descriptor_limit_applies_to_the_serialized_store_record() {
    let mut f = Fixture::new(&[layer(&[])]);
    f.config["config"]["Labels"] = json!({"value":""});
    f.pin();
    // Increasing this plain string changes only fixed-width digests and the
    // value itself. The compact input config still fits below the JSON cap.
    let overhead = serde_json::to_vec_pretty(f.prepare().unwrap().descriptor())
        .unwrap()
        .len();
    for size in [1 << 20, (1 << 20) + 1] {
        f.config["config"]["Labels"]["value"] = json!("x".repeat(size - overhead));
        f.pin();
        assert!(f.config.to_string().len() < 1 << 20);
        let dir = private_output();
        let dest = dir.path().join("store.tar");
        let result = native_oci::prepare_to(f.dir.path(), &f.reference, PLATFORM, &dest);
        if size == 1 << 20 {
            result.unwrap();
            let mut archive = Archive::new(fs::File::open(dest).unwrap());
            let descriptor = archive.entries().unwrap().last().unwrap().unwrap();
            assert_eq!(descriptor.size(), size as u64);
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("store descriptor limit"));
            assert!(!dest.exists());
        }
    }
}
