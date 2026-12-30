//! Upstream Youki runs external host mapping helpers for multi-line maps.
//! We already possess the outer namespace. Write its delegated IDs directly,
//! then give Youki an existing per-Cell user namespace via OCI namespaces.path.
use crate::idmap;
use anyhow::{ensure, Context, Result};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

pub fn split_namespace() -> Result<Option<File>> {
    let uid = idmap::identity(&fs::read_to_string("/proc/self/uid_map")?, false)?;
    let gid = idmap::identity(&fs::read_to_string("/proc/self/gid_map")?, false)?;
    if uid.lines().count() == 1 && gid.lines().count() == 1 {
        return Ok(None);
    }
    create(&uid, &gid).map(Some)
}

fn create(uid: &str, gid: &str) -> Result<File> {
    let (mut parent, child) = UnixStream::pair()?;
    // The supervisor is single-threaded. This runs synchronously before
    // Youki starts. No reactor task can reap this helper in the interim.
    // SAFETY: child only uses raw syscalls and exits without Rust destructors.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if pid == 0 {
        let fd = child.as_raw_fd();
        let mut byte = 1u8;
        // SAFETY: both descriptors and byte are live until _exit. Closing
        // the parent endpoint also makes parent death unblock the read.
        unsafe {
            libc::close(parent.as_raw_fd());
            if libc::unshare(libc::CLONE_NEWUSER) != 0
                || libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) != 0
                || libc::write(fd, (&byte as *const u8).cast(), 1) != 1
            {
                libc::_exit(1);
            }
            libc::read(fd, (&mut byte as *mut u8).cast(), 1);
            libc::_exit(0);
        }
    }
    drop(child);
    let result = (|| -> Result<File> {
        parent
            .read_exact(&mut [0])
            .context("create nested user namespace")?;
        let proc = format!("/proc/{pid}");
        let ns = File::open(format!("{proc}/ns/user"))?;
        fs::write(format!("{proc}/setgroups"), "deny").context("deny child setgroups")?;
        fs::write(format!("{proc}/uid_map"), uid).context("map nested UIDs")?;
        fs::write(format!("{proc}/gid_map"), gid).context("map nested GIDs")?;
        Ok(ns)
    })();
    drop(parent);
    let mut status = 0;
    loop {
        // SAFETY: pid is our positive child PID and status is writable.
        if unsafe { libc::waitpid(pid, &mut status, 0) } == pid {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err.into());
        }
    }
    let ns = result?;
    ensure!(status == 0, "nested namespace helper failed");
    Ok(ns)
}
