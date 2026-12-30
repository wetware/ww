//! Materialize Host-authorized Native Cell assets from a staged FHS.
//!
//! The Host authenticates pins independently of the cache and any
//! application overlay. It owns the cache directory and keeps its ancestors
//! and published entries protected through VM teardown.

use flate2::bufread::GzDecoder;
use rustix::fs::{openat, renameat_with, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use rustix::process::geteuid;
use sha2::{Digest, Sha256};
use std::fs::{File, Permissions};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Clone, Copy, Debug)]
pub struct Pin {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

/// The launcher pin must cover its final, signed bytes.
#[derive(Clone, Copy, Debug)]
pub struct Pins {
    pub launcher: Pin,
    pub kernel: Pin,
    pub kernel_gzip: Pin,
    pub initramfs_gzip: Pin,
    pub initramfs: Pin,
}

impl Pins {
    fn directory(&self) -> io::Result<String> {
        let mut hash = Sha256::new();
        hash.update(b"ww/native/macos-arm64/v1\0");
        for pin in [
            self.launcher,
            self.kernel,
            self.kernel_gzip,
            self.initramfs_gzip,
            self.initramfs,
        ] {
            if pin.bytes == 0 {
                return Err(io::Error::other("empty boot asset"));
            }
            hash.update(pin.bytes.to_be_bytes());
            hash.update(pin.sha256);
        }
        Ok(hex::encode(hash.finalize()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct BootAssets {
    pub launcher: PathBuf,
    pub kernel: PathBuf,
    pub initramfs: PathBuf,
}

/// Pass `None` on client-only Hosts. This performs no filesystem operations.
///
/// For lending, pass current operator-approved pins and a dedicated, existing
/// 0700 cache owned by this user. Paths must be absolute and free of symlinks.
/// Only a cache miss reads the staged FHS. Reject a corrupt cache entry rather
/// than repairing a release that another VM might be using.
pub fn materialize(
    approved: Option<&Pins>,
    fhs: &Path,
    cache: &Path,
) -> io::Result<Option<BootAssets>> {
    let Some(pins) = approved else {
        return Ok(None);
    };
    let name = pins.directory()?;
    let parent = directory(cache)?;
    private(&parent, 0o700)?;

    let release = match openat(&parent, &name, DIRECTORY, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => {
            stage(pins, fhs, cache, &parent, &name)?;
            File::from(openat(&parent, &name, DIRECTORY, Mode::empty())?)
        }
        Err(e) => return Err(e.into()),
    };
    private(&release, 0o700)?;
    for (file, pin, mode) in [
        ("vzlauncher", pins.launcher, 0o500),
        ("kernel", pins.kernel, 0o400),
        ("initramfs", pins.initramfs, 0o400),
    ] {
        let input = regular(&release, file)?;
        private(&input, mode)?;
        transfer(input, io::sink(), pin)?;
    }
    let root = cache.join(name);
    Ok(Some(BootAssets {
        launcher: root.join("vzlauncher"),
        kernel: root.join("kernel"),
        initramfs: root.join("initramfs"),
    }))
}

fn stage(pins: &Pins, fhs: &Path, cache: &Path, parent: &File, name: &str) -> io::Result<()> {
    publish(cache, parent, name, |dir, path| {
        fill_boot(pins, fhs, dir, path)
    })
}

fn fill_boot(pins: &Pins, fhs: &Path, dir: &File, path: &Path) -> io::Result<()> {
    let mac = directory(&fhs.join("native/macos-arm64"))?;
    let linux = directory(&fhs.join("native/linux-arm64"))?;
    write(
        dir,
        "vzlauncher",
        regular(&mac, "vzlauncher")?,
        pins.launcher,
        0o500,
    )?;
    for (name, compressed_pin, expanded_pin) in [
        ("kernel", pins.kernel_gzip, pins.kernel),
        ("initramfs", pins.initramfs_gzip, pins.initramfs),
    ] {
        expand(&linux, dir, path, name, compressed_pin, expanded_pin, 0o400)?;
    }
    Ok(())
}

fn expand(
    source_dir: &File,
    dir: &File,
    path: &Path,
    name: &str,
    compressed_pin: Pin,
    expanded_pin: Pin,
    mode: u32,
) -> io::Result<()> {
    // Decode the exact bytes verified here even if staging changes.
    let mut compressed = tempfile::tempfile_in(path)?;
    let source = regular(source_dir, &format!("{name}.gz"))?;
    transfer(source, &mut compressed, compressed_pin)?;
    compressed.rewind()?;
    let mut decoder = GzDecoder::new(BufReader::new(compressed));
    write(dir, name, &mut decoder, expanded_pin, mode)?;
    if !decoder.into_inner().fill_buf()?.is_empty() {
        return Err(io::Error::other("trailing data after gzip member"));
    }
    Ok(())
}

fn publish(
    cache: &Path,
    parent: &File,
    name: &str,
    fill: impl FnOnce(&File, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let temp = tempfile::Builder::new()
        .prefix(".boot-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(cache)?;
    let dir = directory(temp.path())?;
    private(&dir, 0o700)?;
    fill(&dir, temp.path())?;
    dir.sync_all()?;

    // A competing Host can finish first. Always reopen and verify the winner.
    let from = temp.path().file_name().expect("temporary directory name");
    match renameat_with(parent, from, parent, name, RenameFlags::NOREPLACE) {
        Ok(()) => {
            let _ = temp.keep();
            parent.sync_all()?;
        }
        Err(Errno::EXIST) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn directory(path: &Path) -> io::Result<File> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(io::Error::other("expected an absolute directory"));
    }
    let mut dir = File::open("/")?;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(io::Error::other("unexpected directory component"));
        };
        dir = File::from(openat(&dir, name, DIRECTORY, Mode::empty())?);
    }
    Ok(dir)
}

fn private(file: &File, mode: u32) -> io::Result<()> {
    let meta = file.metadata()?;
    if meta.uid() != geteuid().as_raw() || meta.mode() & 0o7777 != mode {
        return Err(io::Error::other("unexpected cache owner or permissions"));
    }
    Ok(())
}

fn regular(dir: &File, name: &str) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let input = File::from(openat(dir, name, flags, Mode::empty())?);
    let meta = input.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other("expected a single-link regular file"));
    }
    Ok(input)
}

fn write(dir: &File, name: &str, input: impl Read, pin: Pin, mode: u32) -> io::Result<()> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let mut file = File::from(openat(dir, name, flags, Mode::RUSR | Mode::WUSR)?);
    transfer(input, &mut file, pin)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all()
}

fn transfer(mut input: impl Read, mut output: impl Write, pin: Pin) -> io::Result<()> {
    let mut remaining = pin.bytes;
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    while remaining > 0 {
        let n = remaining.min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..n];
        input.read_exact(chunk)?;
        hash.update(&*chunk);
        output.write_all(chunk)?;
        remaining -= n as u64;
    }
    if input.read(&mut [0])? != 0 || <[u8; 32]>::from(hash.finalize()) != pin.sha256 {
        return Err(io::Error::other("boot asset length or digest mismatch"));
    }
    Ok(())
}

mod distribution;
pub use distribution::{install_linux, install_mac, remove, LinuxAssets, MacAssets, Platform};
#[cfg(all(feature = "host", target_os = "macos", target_arch = "aarch64"))]
mod host;
#[cfg(all(feature = "host", target_os = "macos", target_arch = "aarch64"))]
pub use host::{run_guest, verify_guest, Guest, MAX_WALL_MILLIS};
