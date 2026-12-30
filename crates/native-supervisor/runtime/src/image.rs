//! Validate paths within a private prepared root.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
pub struct ImageMetadata {
    pub reference: String,
    pub platform: String,
    pub index_digest: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub rootfs: PathBuf,
    pub config: serde_json::Value,
}

/// Resolve symlinks against the same private root the workload will see.
/// Fail missing commands before returning a Process for the adapter.
pub fn check_command(root: &Path, command: &str, cwd: &str) -> Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let root = fs::File::open(root)?;
    let lookup = |path: &str| -> Result<fs::Metadata> {
        let path = std::ffi::CString::new(path)?;
        // SAFETY: Linux defines zero defaults for every field in open_how.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
        how.resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS;
        // SAFETY: both pointers are live and root owns the directory fd.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                root.as_raw_fd(),
                path.as_ptr(),
                &how,
                std::mem::size_of_val(&how),
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: openat2 returned a new descriptor.
        Ok(unsafe { fs::File::from_raw_fd(fd as i32) }.metadata()?)
    };
    let executable = lookup(command).context("resolve image executable")?;
    ensure!(
        executable.is_file() && executable.mode() & 0o100 != 0,
        "not an executable"
    );
    ensure!(
        lookup(cwd).context("resolve image cwd")?.is_dir(),
        "not a directory"
    );
    Ok(())
}
