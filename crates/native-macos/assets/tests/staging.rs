use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::fs::{self, Permissions};
use std::io::Write;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use tempfile::TempDir;
use ww_native_macos_assets::{materialize, BootAssets, Pin, Pins};

const LAUNCHER: &[u8] = b"signed bytes";
const KERNEL: &[u8] = b"Image";
const INITRD: &[u8] = &[42; 131073];
const GZIP_PATH: &str = "native/linux-arm64/initramfs.gz";

fn pin(data: &[u8]) -> Pin {
    Pin {
        bytes: data.len() as u64,
        sha256: Sha256::digest(data).into(),
    }
}

fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

struct Fixture {
    _root: TempDir,
    cache: PathBuf,
    fhs: PathBuf,
    pins: Pins,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let cache = base.join("cache");
        fs::create_dir(&cache).unwrap();
        fs::set_permissions(&cache, Permissions::from_mode(0o700)).unwrap();
        let fhs = base.join("fhs");
        for arch in ["macos-arm64", "linux-arm64"] {
            fs::create_dir_all(fhs.join("native").join(arch)).unwrap();
        }
        let gzip = compress(INITRD);
        let kernel = compress(KERNEL);
        fs::write(fhs.join("native/macos-arm64/vzlauncher"), LAUNCHER).unwrap();
        fs::write(fhs.join("native/linux-arm64/kernel.gz"), &kernel).unwrap();
        fs::write(fhs.join(GZIP_PATH), &gzip).unwrap();
        Self {
            _root: root,
            cache,
            fhs,
            pins: Pins {
                launcher: pin(LAUNCHER),
                kernel: pin(KERNEL),
                kernel_gzip: pin(&kernel),
                initramfs_gzip: pin(&gzip),
                initramfs: pin(INITRD),
            },
        }
    }

    fn boot(&self) -> std::io::Result<BootAssets> {
        Ok(materialize(Some(&self.pins), &self.fhs, &self.cache)?.unwrap())
    }
}

#[test]
fn client_only_never_touches_missing_paths() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent");
    assert_eq!(materialize(None, &absent, &absent).unwrap(), None);
    assert!(!absent.exists());
}

#[test]
fn verified_copy_and_offline_reuse() {
    let f = Fixture::new();
    let boot = f.boot().unwrap();
    for (path, expected, mode) in [
        (&boot.launcher, LAUNCHER, 0o500),
        (&boot.kernel, KERNEL, 0o400),
        (&boot.initramfs, INITRD, 0o400),
    ] {
        assert_eq!(fs::read(path).unwrap(), expected);
        assert_eq!(path.metadata().unwrap().mode() & 0o7777, mode);
    }
    let ino = boot.initramfs.metadata().unwrap().ino();
    fs::remove_dir_all(&f.fhs).unwrap();
    assert_eq!(f.boot().unwrap(), boot);
    assert_eq!(boot.initramfs.metadata().unwrap().ino(), ino);
}

#[test]
fn reject_tamper_of_any_pin_and_leave_no_partial_release() {
    for mutate in [
        |p: &mut Pins| p.launcher.sha256[0] ^= 1,
        |p: &mut Pins| p.kernel.bytes += 1,
        |p: &mut Pins| p.kernel_gzip.sha256[0] ^= 1,
        |p: &mut Pins| p.initramfs_gzip.sha256[0] ^= 1,
        |p: &mut Pins| p.initramfs.sha256[0] ^= 1,
        |p: &mut Pins| p.initramfs.bytes = 4,
        |p: &mut Pins| p.initramfs_gzip.bytes = 0,
    ] {
        let mut f = Fixture::new();
        mutate(&mut f.pins);
        assert!(f.boot().is_err());
        assert_eq!(fs::read_dir(f.cache).unwrap().count(), 0);
    }
}

#[test]
fn reject_truncated_corrupt_or_concatenated_gzip_even_if_pinned() {
    let mut f = Fixture::new();
    let path = f.fhs.join(GZIP_PATH);
    let valid = fs::read(&path).unwrap();
    let mut bad_crc = valid.clone();
    bad_crc[valid.len() - 8] ^= 1;
    for malformed in [valid[..valid.len() - 1].to_vec(), bad_crc, valid.repeat(2)] {
        fs::write(&path, &malformed).unwrap();
        f.pins.initramfs_gzip = pin(&malformed);
        assert!(f.boot().is_err());
        assert_eq!(fs::read_dir(&f.cache).unwrap().count(), 0);
    }
}

#[test]
fn reject_cache_bytes_modes_links_and_substituted_directories() {
    let f = Fixture::new();
    let boot = f.boot().unwrap();
    let exe = &boot.launcher;
    fs::set_permissions(exe, Permissions::from_mode(0o700)).unwrap();
    assert!(f.boot().is_err());
    fs::write(exe, vec![1; LAUNCHER.len()]).unwrap();
    fs::set_permissions(exe, Permissions::from_mode(0o500)).unwrap();
    assert!(f.boot().is_err());
    fs::remove_file(exe).unwrap();
    let real = f.cache.join("other");
    fs::write(&real, LAUNCHER).unwrap();
    fs::set_permissions(&real, Permissions::from_mode(0o500)).unwrap();
    fs::hard_link(&real, exe).unwrap();
    assert!(f.boot().is_err());
    fs::remove_file(exe).unwrap();
    symlink(&real, exe).unwrap();
    assert!(f.boot().is_err());
    fs::remove_file(exe).unwrap();
    fs::rename(&real, exe).unwrap();
    assert_eq!(f.boot().unwrap(), boot);
    let dir = exe.parent().unwrap();
    fs::rename(dir, &real).unwrap();
    symlink(&real, dir).unwrap();
    assert!(f.boot().is_err());
}

#[test]
fn reject_nonregular_input_aliased_staging_and_exposed_cache() {
    let f = Fixture::new();
    let alias = f.cache.join("fhs");
    symlink(&f.fhs, &alias).unwrap();
    assert!(materialize(Some(&f.pins), &alias, &f.cache).is_err());
    fs::set_permissions(&f.cache, Permissions::from_mode(0o755)).unwrap();
    assert!(f.boot().is_err());
    fs::set_permissions(&f.cache, Permissions::from_mode(0o700)).unwrap();
    let path = f.fhs.join(GZIP_PATH);
    fs::remove_file(&path).unwrap();
    fs::create_dir(path).unwrap();
    assert!(f.boot().is_err());
}

#[test]
fn a_new_release_preserves_the_previous_set_for_authorized_rollback() {
    let mut f = Fixture::new();
    let old = f.boot().unwrap();
    let previous = f.pins;
    f.pins.kernel = pin(b"next");
    assert!(f.boot().is_err());
    let next = compress(b"next");
    f.pins.kernel_gzip = pin(&next);
    fs::write(f.fhs.join("native/linux-arm64/kernel.gz"), next).unwrap();
    let new = f.boot().unwrap();
    assert_ne!(old, new);
    f.pins = previous;
    assert_eq!(f.boot().unwrap(), old);
    assert_eq!(fs::read(old.kernel).unwrap(), KERNEL);
}

#[test]
fn concurrent_publishers_select_one_complete_set() {
    let f = Fixture::new();
    std::thread::scope(|s| {
        let runs: Vec<_> = (0..4).map(|_| s.spawn(|| f.boot().unwrap())).collect();
        let expected = f.boot().unwrap();
        for run in runs {
            assert_eq!(run.join().unwrap(), expected);
        }
    });
    assert_eq!(fs::read_dir(f.cache).unwrap().count(), 1);
}

#[test]
fn abandoned_staging_is_never_selected_and_missing_published_files_fail_closed() {
    let f = Fixture::new();
    let partial = f.cache.join(".boot-abandoned");
    fs::create_dir(&partial).unwrap();
    fs::write(partial.join("vzlauncher"), b"partial").unwrap();
    let boot = f.boot().unwrap();
    assert_ne!(boot.launcher.parent().unwrap(), partial);
    fs::remove_file(&boot.kernel).unwrap();
    assert!(f.boot().is_err());
    assert!(!boot.kernel.exists());
}
