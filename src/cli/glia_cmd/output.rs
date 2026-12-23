//! Delivery starts after the provisioner has made its terminal decision.
//! This layer never prints diagnostics. The caller reports errors on stderr.

use cell::sched::MAX_COMPONENT_BYTES;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use tokio_util::sync::CancellationToken;

/// Implement only for #867's single-use success result. Driver stdout, even
/// with a zero exit, is insufficient evidence of acceptance.
pub(super) trait AcceptedArtifact {
    fn into_bytes(self) -> Vec<u8>;
}

pub(super) enum Destination<'a, W = &'a mut dyn Write> {
    Stdout(W),
    File(&'a Path),
}

#[derive(Debug)]
pub(super) enum Failure {
    Compilation(anyhow::Error),
    Transfer(io::Error),
    Commit(io::Error),
    Cancelled,
}

/// Consume the handoff once. Delivery failure never retries the build.
/// This is blocking I/O. The caller must wait for the outcome on cancellation.
pub(super) fn deliver(
    result: anyhow::Result<impl AcceptedArtifact>,
    destination: Destination<'_>,
    cancel: &CancellationToken,
) -> Result<(), Failure> {
    let bytes = checked(result)?;
    check_cancel(cancel)?;
    match destination {
        Destination::Stdout(writer) => transfer(writer, &bytes, cancel),
        Destination::File(path) => {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            // New and replacement files keep tempfile's private permissions.
            // Never create parents or open the destination for writing.
            let mut staged = NamedTempFile::new_in(parent).map_err(Failure::Transfer)?;
            transfer(&mut staged, &bytes, cancel)?;
            staged.as_file().sync_all().map_err(Failure::Transfer)?;
            commit(staged, path, cancel)
        }
    }
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), Failure> {
    if cancel.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    Ok(())
}

// Cancellation can stop subsequent writes. Bytes already sent to stdout
// cannot be withdrawn. Never replay a prefix after a partial write or flush.
fn transfer(
    writer: &mut dyn Write,
    mut bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<(), Failure> {
    while !bytes.is_empty() {
        check_cancel(cancel)?;
        match writer.write(bytes) {
            Ok(0) => return Err(Failure::Transfer(io::ErrorKind::WriteZero.into())),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Failure::Transfer(e)),
        }
    }
    check_cancel(cancel)?;
    writer.flush().map_err(Failure::Transfer)
}

fn commit(staged: NamedTempFile, path: &Path, cancel: &CancellationToken) -> Result<(), Failure> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || meta.permissions().readonly() => {
            return Err(Failure::Commit(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "destination must be a writable regular file",
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(Failure::Commit(e)),
    }
    // The final cancellation check admits the indivisible rename. Once
    // admitted, report persist's actual result even if cancellation races it.
    check_cancel(cancel)?;
    staged.persist(path).map_err(|e| Failure::Commit(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(unix)]
pub(super) mod native;

pub(super) fn checked(result: anyhow::Result<impl AcceptedArtifact>) -> Result<Vec<u8>, Failure> {
    let bytes = result.map_err(Failure::Compilation)?.into_bytes();
    if bytes.is_empty() || bytes.len() > MAX_COMPONENT_BYTES {
        return Err(Failure::Transfer(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid accepted component length",
        )));
    }
    Ok(bytes)
}
