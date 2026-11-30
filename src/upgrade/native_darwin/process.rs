//! Kernel process identity and readiness for the managed LaunchAgent.
use std::io::{Read, Write};
use std::mem::MaybeUninit;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};

use super::super::service::observe_until;

pub(super) fn incarnation(pid: u32) -> Result<Option<(u64, u64)>> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: the flavor and output buffer use the same Darwin ABI structure.
    let count = unsafe {
        libc::proc_pidinfo(
            pid.try_into()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if count <= 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(error).context("read launchd process identity");
    }
    ensure!(count == size, "incomplete process identity");
    // SAFETY: proc_pidinfo filled the complete structure.
    let info = unsafe { info.assume_init() };
    ensure!(info.pbi_pid == pid, "unexpected process identity");
    Ok(Some((info.pbi_start_tvsec, info.pbi_start_tvusec)))
}

// lsof -F0 emits NUL-terminated fields and a newline between records.
// Match on the record boundary so embedded newlines cannot create fields.
fn file_records(output: &str, pid: u32) -> Result<impl Iterator<Item = &str>> {
    let mut records = output.split_terminator("\0\n");
    ensure!(
        records.next() == Some(&format!("p{pid}")),
        "unexpected process in lsof observation"
    );
    Ok(records)
}

pub(super) fn verify_image(pid: u32, executable: &Path, deadline: Instant) -> Result<()> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable for its full declared size.
    let count =
        unsafe { libc::proc_pidpath(pid.try_into()?, path.as_mut_ptr().cast(), path.len() as u32) };
    ensure!(
        count > 0 && path.get(..count as usize) == Some(executable.as_os_str().as_bytes()),
        "launchd process executable path differs from the installed Host"
    );

    // After an atomic replacement the pathname alone can identify the new
    // directory entry while the old process still executes its original vnode.
    let metadata = std::fs::symlink_metadata(executable)?;
    ensure!(metadata.is_file(), "installed Host is not a regular file");
    let observation = observe_until(
        "/usr/sbin/lsof",
        &["-nP", "-a", "-p", &pid.to_string(), "-d", "txt", "-F0pfDin"],
        deadline,
    )?;
    ensure!(
        observation.status.success(),
        "cannot inspect mapped Host vnode"
    );
    let name = format!("n{}", executable.display());
    let device = format!("D0x{:x}", metadata.dev());
    let inode = format!("i{}", metadata.ino());
    let mut matches = file_records(&observation.stdout, pid)?
        .filter(|record| record.split('\0').any(|field| field == name));
    let record = matches
        .next()
        .context("installed Host text mapping absent")?;
    let fields: Vec<_> = record.split('\0').collect();
    ensure!(
        matches.next().is_none()
            && fields.contains(&"ftxt")
            && fields.contains(&device.as_str())
            && fields.contains(&inode.as_str()),
        "launchd process is not executing the installed Host vnode"
    );
    Ok(())
}

pub(super) fn probe_ready(pid: u32, address: SocketAddr, deadline: Instant) -> Result<()> {
    ensure!(
        address.ip().is_loopback() && address.port() != 0,
        "expected fixed loopback endpoint"
    );
    let remaining = || -> Result<Duration> {
        let budget = deadline.saturating_duration_since(Instant::now());
        ensure!(!budget.is_zero(), "launchd readiness deadline expired");
        Ok(budget.min(Duration::from_secs(1)))
    };
    let mut stream = TcpStream::connect_timeout(&address, remaining()?)?;
    let peer = stream.local_addr()?;

    // Check the accepted connection, including its ephemeral peer port. A
    // listener at the configured address alone does not identify the responder.
    let observation = observe_until(
        "/usr/sbin/lsof",
        &[
            "-nP",
            "-a",
            "-p",
            &pid.to_string(),
            &format!("-iTCP:{}", address.port()),
            "-F0n",
        ],
        deadline,
    )?;
    let connection = format!("n{address}->{peer}");
    ensure!(
        observation.status.success()
            && file_records(&observation.stdout, pid)?
                .any(|record| record.split('\0').any(|field| field == connection)),
        "managed Host does not own the readiness connection"
    );
    stream.set_write_timeout(Some(remaining()?))?;
    write!(
        stream,
        "GET /readyz HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = Vec::new();
    let mut chunk = [0; 1024];
    while !response.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
        stream.set_read_timeout(Some(remaining()?))?;
        let count = stream.read(&mut chunk)?;
        ensure!(
            count > 0 && response.len() + count <= 65536,
            "invalid readiness headers"
        );
        response.extend_from_slice(&chunk[..count]);
    }
    ensure!(
        response.starts_with(b"HTTP/1.1 200 ") || response.starts_with(b"HTTP/1.0 200 "),
        "Host /readyz does not report serving readiness"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn readiness_uses_a_connection_owned_by_the_selected_process() -> Result<()> {
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = server.local_addr()?;
        // The first connection belongs to this process, while the caller asks
        // about its parent. The probe must drop that connection before GET.
        let responder = std::thread::spawn(move || -> Result<()> {
            let (mut wrong, _) = server.accept()?;
            wrong.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut request = [0; 128];
            ensure!(wrong.read(&mut request)? == 0);
            let (mut right, _) = server.accept()?;
            right.set_read_timeout(Some(Duration::from_secs(5)))?;
            let request = std::io::BufReader::new(&mut right);
            use std::io::BufRead;
            ensure!(request.lines().next().transpose()?.as_deref() == Some("GET /readyz HTTP/1.1"));
            right.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")?;
            Ok(())
        });
        let end = Instant::now() + Duration::from_secs(10);
        // SAFETY: getppid takes no arguments.
        let parent = unsafe { libc::getppid() } as u32;
        ensure!(probe_ready(parent, address, end).is_err());
        probe_ready(std::process::id(), address, end)?;
        responder.join().expect("readiness test responder panicked")
    }

    #[test]
    fn replacement_at_same_path_does_not_identify_running_image() -> Result<()> {
        let root = tempfile::tempdir()?;
        let executable = root.path().canonicalize()?.join("sleep");
        std::fs::copy("/bin/sleep", &executable)?;
        let mut child = Command::new(&executable).arg("60").spawn()?;
        let result = (|| -> Result<()> {
            let end = Instant::now() + Duration::from_secs(10);
            let pid = child.id();
            ensure!(incarnation(pid)?.is_some());
            verify_image(pid, &executable, end)?;
            let replacement = executable.with_extension("new");
            std::fs::copy(&executable, &replacement)?;
            std::fs::rename(replacement, &executable)?;
            ensure!(verify_image(pid, &executable, end).is_err());
            Ok(())
        })();
        child.kill()?;
        child.wait()?;
        result
    }
}
