//! The supervisor gives the ordinary adapter a private status socket on fd 3.
//! Its write side closes on exec. No bootstrap is available in this mode.
mod idmap;
use std::io::{self, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() -> io::Result<()> {
    // SAFETY: single-threaded adapter. Validate fd 3 before taking ownership.
    if unsafe { libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the launcher reserves fd 3 exclusively for this handshake.
    let mut status = unsafe { UnixStream::from_raw_fd(3) };
    // SAFETY: the adapter needs only stdio and the status socket.
    if unsafe { libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0u32) } != 0 {
        return Err(io::Error::last_os_error());
    }
    verify_profile()?;
    let mut args = std::env::args_os().skip(1);
    let executable = args.next().ok_or(io::ErrorKind::InvalidInput)?;
    let mut command = Command::new(executable);
    command.args(args);
    // EOF without this marker means the adapter never reached exec.
    status.write_all(b"R")?;
    let error = command.exec();
    status.write_all(&error.raw_os_error().unwrap_or(libc::EIO).to_le_bytes())?;
    Err(error)
}

/// Check the final execution context after pivot_root and before workload exec.
fn verify_profile() -> io::Result<()> {
    for name in ["uid_map", "gid_map"] {
        let map = std::fs::read_to_string(format!("/proc/self/{name}"))?;
        if idmap::identity(&map, true).is_err() {
            return Err(io::Error::other(format!("unexpected {name}")));
        }
    }
    let status = std::fs::read_to_string("/proc/self/status")?;
    for (field, expected) in [
        ("Groups:", ""),
        ("NoNewPrivs:", "1"),
        ("Seccomp:", "2"),
        ("CapInh:", "0000000000000000"),
        ("CapPrm:", "0000000000000000"),
        ("CapEff:", "0000000000000000"),
        ("CapBnd:", "0000000000000000"),
        ("CapAmb:", "0000000000000000"),
    ] {
        if status
            .lines()
            .find_map(|line| line.strip_prefix(field))
            .map(str::trim)
            != Some(expected)
        {
            return Err(io::Error::other(format!("unexpected {field}")));
        }
    }
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: statvfs initializes stat on success.
    if unsafe { libc::statvfs(c"/".as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let required = libc::ST_NODEV | libc::ST_NOSUID;
    // SAFETY: the syscall succeeded.
    if unsafe { stat.assume_init() }.f_flag & required != required {
        return Err(io::Error::other("Cell root must be nosuid,nodev"));
    }
    Ok(())
}
