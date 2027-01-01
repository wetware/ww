//! Materialization of an operator-pinned native-oci ustar snapshot.
//! No registry resolution, ownership translation or layer merge happens here.
use crate::image::ImageMetadata;
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use crate::idmap::IDS;
const MAX_ARCHIVE: u64 = 1792 << 20;
const MAX_FILE: u64 = 192 << 20;

pub struct Store {
    bytes: Vec<u8>,
    entries: Vec<Node>,
}

enum Kind {
    Directory,
    File(Range<usize>),
    HardLink(PathBuf),
    Symlink(PathBuf),
}

struct Node {
    path: PathBuf,
    uid: u32,
    gid: u32,
    mode: u32,
    mtime: i64,
    kind: Kind,
}

fn relative(path: &Path) -> Result<()> {
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_))),
        "invalid archive path {path:?}"
    );
    Ok(())
}

fn id(n: u64) -> Result<u32> {
    ensure!(n < u64::from(IDS), "unmapped image ID {n}");
    Ok(n as u32)
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Store {
    pub fn open(
        dir: &Path,
        pin: &str,
        reference: &str,
        guest: bool,
    ) -> Result<(Self, ImageMetadata)> {
        ensure!(digest(pin), "invalid prepared store pin");
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join("store.tar"))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_ARCHIVE,
            "unsupported store size or type"
        );
        // Parse and retain only the bytes we hashed. Never reopen the source
        // or depend on the share staying unchanged after admission.
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(meta.len() as usize + 1)?;
        (&file).take(meta.len() + 1).read_to_end(&mut bytes)?;
        if guest {
            // The guest has a private archive. Eviction is advisory only.
            // SAFETY: the read-only descriptor stays open through the call.
            let _ =
                unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        }
        drop(file);
        ensure!(
            bytes.len() as u64 == meta.len() && hex::encode(Sha256::digest(&bytes)) == pin,
            "prepared store digest mismatch"
        );
        Self::parse(bytes, reference)
    }

    fn parse(bytes: Vec<u8>, reference: &str) -> Result<(Self, ImageMetadata)> {
        let (repo, index) = reference
            .split_once("@sha256:")
            .context("expected pinned image")?;
        ensure!(
            repo.contains('/') && digest(index),
            "invalid image reference"
        );
        let root = Path::new("rootfs").join(index);
        let descriptor = Path::new("images").join(format!("{index}.json"));
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        let mut dirs = HashSet::new();
        let mut files = HashSet::new();
        let mut image = None;
        let mut archive = tar::Archive::new(bytes.as_slice());
        for (i, entry) in archive.entries()?.raw(true).enumerate() {
            ensure!(i < 32768, "too many store entries");
            let entry = entry?;
            let h = entry.header();
            ensure!(h.as_ustar().is_some(), "expected prepared ustar");
            let name = h.path()?.into_owned();
            relative(&name)?;
            ensure!(seen.insert(name.clone()), "duplicate store entry");
            let start = usize::try_from(entry.raw_file_position())?;
            ensure!(entry.size() <= MAX_FILE, "oversize store entry");
            let data = start..start + entry.size() as usize;
            ensure!(data.end <= bytes.len(), "truncated archive");
            let ty = h.entry_type();
            if name == descriptor {
                ensure!(
                    ty.is_file() && entry.size() <= 1 << 20,
                    "invalid descriptor"
                );
                image = Some(serde_json::from_slice::<ImageMetadata>(&bytes[data])?);
                continue;
            }
            if name == Path::new("images") || name == Path::new("rootfs") {
                ensure!(ty.is_dir(), "invalid store layout");
                continue;
            }
            let path = name.strip_prefix(&root)?.to_owned();
            // The producer emits parents before children. No operation can
            // descend through an archive symlink, including hard link lookup.
            if let Some(parent) = path.parent() {
                ensure!(dirs.contains(parent), "missing directory for {path:?}");
            } else {
                ensure!(ty.is_dir(), "root must be a directory");
            }
            let kind = if ty.is_dir() {
                dirs.insert(path.clone());
                Kind::Directory
            } else if ty.is_file() {
                files.insert(path.clone());
                Kind::File(data)
            } else if ty.is_symlink() || ty.is_hard_link() {
                let target = h.link_name()?.context("missing target")?.into_owned();
                if ty.is_symlink() {
                    Kind::Symlink(target)
                } else {
                    relative(&target)?;
                    let target = target.strip_prefix(&root)?.to_owned();
                    ensure!(files.contains(&target), "hard link must name a prior file");
                    Kind::HardLink(target)
                }
            } else {
                bail!("unsupported store entry {name:?}");
            };
            let mode = h.mode()?;
            ensure!(mode <= 0o7777, "unsupported mode");
            entries.push(Node {
                path,
                uid: id(h.uid()?)?,
                gid: id(h.gid()?)?,
                mode,
                mtime: h.mtime()?.try_into()?,
                kind,
            });
        }
        let image = image.context("missing prepared descriptor")?;
        ensure!(
            image.reference == reference
                && image.platform == "linux/arm64"
                && image.index_digest == format!("sha256:{index}")
                && image.rootfs == root
                && [&image.manifest_digest, &image.config_digest]
                    .iter()
                    .all(|v| v.strip_prefix("sha256:").is_some_and(digest)),
            "wrong prepared image identity"
        );
        ensure!(
            image.config.is_object()
                && matches!(image.config.get("User"), Some(serde_json::Value::Null)),
            "profile requires the default image user"
        );
        ensure!(dirs.contains(Path::new("")), "missing root");
        Ok((Self { bytes, entries }, image))
    }

    pub fn populate(
        &self,
        root: &Path,
        prepare_targets: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        for node in &self.entries {
            let path = root.join(&node.path);
            match &node.kind {
                Kind::Directory if node.path.as_os_str().is_empty() => {}
                Kind::Directory => fs::create_dir(&path)?,
                Kind::File(data) => {
                    File::create_new(&path)?.write_all(&self.bytes[data.clone()])?
                }
                Kind::Symlink(target) => symlink(target, &path)?,
                Kind::HardLink(target) => fs::hard_link(root.join(target), &path)?,
            }
        }
        // Add mount points before finalizing parent mtimes and modes.
        prepare_targets(root)?;
        for node in self.entries.iter().rev() {
            if !matches!(node.kind, Kind::HardLink(_)) {
                node.restore(&root.join(&node.path))
                    .with_context(|| format!("restore {:?}", node.path))?;
            }
        }
        self.verify(root)
    }

    fn verify(&self, root: &Path) -> Result<()> {
        let mut links = HashMap::new();
        let mut owners = std::collections::BTreeSet::new();
        let mut special = 0;
        let mut buffer = vec![0; 128 * 1024];
        for node in &self.entries {
            let path = root.join(&node.path);
            let m = fs::symlink_metadata(&path)?;
            ensure!(
                (
                    m.uid(),
                    m.gid(),
                    m.mode() & 0o7777,
                    m.mtime(),
                    m.mtime_nsec()
                ) == (node.uid, node.gid, node.mode, node.mtime, 0),
                "metadata mismatch {:?}",
                node.path
            );
            owners.insert((m.uid(), m.gid()));
            special += usize::from(m.mode() & 0o6000 != 0);
            match &node.kind {
                Kind::Directory => ensure!(m.is_dir(), "directory mismatch"),
                Kind::Symlink(target) => ensure!(
                    m.is_symlink() && fs::read_link(path)?.as_os_str() == target.as_os_str(),
                    "symlink mismatch"
                ),
                Kind::File(data) => {
                    ensure!(m.is_file() && m.len() == data.len() as u64, "file mismatch");
                    let mut file = File::open(path)?;
                    for chunk in self.bytes[data.clone()].chunks(buffer.len()) {
                        file.read_exact(&mut buffer[..chunk.len()])?;
                        ensure!(&buffer[..chunk.len()] == chunk, "file data mismatch");
                    }
                    links.insert(&node.path, (m.ino(), m.nlink(), 1u64));
                }
                Kind::HardLink(target) => {
                    let group = links.get_mut(target).context("missing hard link group")?;
                    ensure!(m.is_file() && m.ino() == group.0, "hard link mismatch");
                    group.2 += 1;
                }
            }
        }
        ensure!(
            links.values().all(|(_, n, count)| n == count),
            "wrong link count"
        );
        eprintln!(
            "verified snapshot paths={} owners={owners:?} setid={special} hardlink_groups={}",
            self.entries.len(),
            links.values().filter(|(_, n, _)| *n > 1).count()
        );
        Ok(())
    }
}

impl Node {
    fn restore(&self, path: &Path) -> Result<()> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: name is terminated. Never follow the final symlink.
        if unsafe { libc::lchown(name.as_ptr(), self.uid, self.gid) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // chown may clear set-ID bits. Restore the exact mode afterwards.
        if !matches!(self.kind, Kind::Symlink(_)) {
            fs::set_permissions(path, fs::Permissions::from_mode(self.mode))?;
        }
        let times = [libc::timespec {
            tv_sec: self.mtime,
            tv_nsec: 0,
        }; 2];
        // SAFETY: times contains both required timestamps.
        if unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                name.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tar::{Builder, EntryType, Header};

    fn fixture(entries: &[(&str, EntryType, u64, &str)]) -> Result<Vec<u8>> {
        let mut builder = Builder::new(Vec::new());
        for &(name, kind, owner, link) in entries {
            let mut h = Header::new_ustar();
            h.set_entry_type(kind);
            h.set_uid(owner);
            h.set_gid(42);
            h.set_mode(0o755);
            h.set_mtime(0);
            h.set_size(0);
            if !link.is_empty() {
                h.set_link_name(link)?;
            }
            builder.append_data(&mut h, format!("rootfs/{:064}/{name}", 0), &[][..])?;
        }
        Ok(builder.into_inner()?)
    }

    fn failure(entries: &[(&str, EntryType, u64, &str)]) -> String {
        let bytes = fixture(entries).unwrap();
        Store::parse(bytes, &format!("example/image@sha256:{:064}", 0))
            .err()
            .unwrap()
            .to_string()
    }

    #[test]
    #[ignore = "requires pinned original Alpine and Rust stores plus descriptors"]
    fn original_stores() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("WW_TEST_ARCHIVES").context("WW_TEST_ARCHIVES")?);
        for (name, pin) in [
            (
                "alpine",
                "c2fd2d92094a5bae298f9420c88b873a9318064faaa58948b1fa7517d703bc1c",
            ),
            (
                "rust-bookworm",
                "c29b7534f21b6e2e62768812d9c29c2570165b48ff453225611ddfb3f857aba9",
            ),
        ] {
            let dir = root.join(name);
            let trusted: ImageMetadata =
                serde_json::from_slice(&fs::read(dir.join("descriptor.json"))?)?;
            let (store, image) = Store::open(&dir, pin, &trusted.reference, false)?;
            assert_eq!(image.manifest_digest, trusted.manifest_digest);
            assert_eq!(image.config_digest, trusted.config_digest);
            assert_eq!(image.platform, trusted.platform);
            let owners: std::collections::BTreeSet<_> =
                store.entries.iter().map(|e| (e.uid, e.gid)).collect();
            let expected: &[(u32, u32)] = if name == "alpine" {
                &[(0, 0), (0, 42)]
            } else {
                &[
                    (0, 0),
                    (0, 4),
                    (0, 8),
                    (0, 42),
                    (0, 43),
                    (0, 50),
                    (0, 101),
                    (42, 0),
                ]
            };
            assert_eq!(
                owners,
                expected.iter().copied().collect(),
                "unexpected owner set for {name}"
            );
            if name == "alpine" {
                let shadow = store
                    .entries
                    .iter()
                    .find(|e| e.path == Path::new("etc/shadow"))
                    .context("missing shadow")?;
                assert_eq!((shadow.uid, shadow.gid, shadow.mode), (0, 42, 0o640));
                eprintln!("etc/shadow 0:42 0640");
            }
            eprintln!(
                "{name} {pin} bytes={} nodes={} manifest={} config={}",
                store.bytes.len(),
                store.entries.len(),
                image.manifest_digest,
                image.config_digest
            );
        }
        Ok(())
    }

    #[test]
    fn refuses_out_of_range_owners() {
        assert_eq!(id(65535).unwrap(), 65535);
        assert!(failure(&[("", EntryType::Directory, 65536, "")]).contains("unmapped"));
    }

    #[test]
    fn rejects_symlink_parents_and_non_file_hard_links() {
        let root = ("", EntryType::Directory, 0, "");
        let link = ("dir", EntryType::Symlink, 0, "/tmp");
        assert!(
            failure(&[root, link, ("dir/file", EntryType::Regular, 0, "")])
                .contains("missing directory")
        );
        let target = format!("rootfs/{:064}/dir", 0);
        assert!(
            failure(&[root, link, ("file", EntryType::Link, 0, &target)]).contains("prior file")
        );
    }

    #[test]
    fn rejects_duplicate_paths_and_wrong_pin() {
        let root = ("", EntryType::Directory, 0, "");
        assert!(failure(&[root, root]).contains("duplicate"));
        let dir = std::env::temp_dir().join(format!("ww-pin-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("store.tar");
        File::create_new(&file)
            .unwrap()
            .write_all(b"wrong")
            .unwrap();
        let result = Store::open(&dir, &"0".repeat(64), "", false);
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("digest mismatch"));
    }
}
