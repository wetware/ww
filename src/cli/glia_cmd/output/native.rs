//! Write streams without leaving a blocked writer behind. File replacement
//! instead joins the blocking operation through its final commit decision.
use super::{check_cancel, transfer, AcceptedArtifact, Destination, Failure};
use crate::auth_cmd::Interrupt;
use crate::glia_cmd::descriptor::Mode;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileTypeExt;
use tokio::io::{unix::AsyncFd, Interest};
use tokio_util::sync::CancellationToken;

pub(in crate::glia_cmd) async fn deliver(
    artifact: impl AcceptedArtifact + Send + 'static,
    destination: Destination<'_, &impl AsFd>,
    interrupt: Interrupt<'_>,
) -> Result<(), Failure> {
    match destination {
        Destination::File(path) => {
            let path = path.to_owned();
            blocking(interrupt, move |cancel| {
                super::deliver(Ok(artifact), Destination::File(&path), cancel)
            })
            .await
        }
        Destination::Stdout(stdout) => {
            let bytes = super::checked(Ok(artifact))?;
            stream(stdout, bytes, interrupt).await
        }
    }
}

pub(in crate::glia_cmd) async fn stream(
    descriptor: &impl AsFd,
    bytes: Vec<u8>,
    interrupt: Interrupt<'_>,
) -> Result<(), Failure> {
    if bytes.is_empty() {
        return Ok(());
    }
    let fd = descriptor.as_fd();
    let mut file = File::from(fd.try_clone_to_owned().map_err(Failure::Transfer)?);
    let kind = file.metadata().map_err(Failure::Transfer)?.file_type();
    if !(kind.is_fifo() || kind.is_socket() || file.is_terminal()) {
        return blocking(interrupt, move |cancel| transfer(&mut file, &bytes, cancel)).await;
    }

    let mut mode = Mode::nonblocking(fd).map_err(Failure::Transfer)?;
    let result = tokio::select! {
        biased;
        signal = interrupt => Err(interrupted(signal)),
        result = write_ready(file, &bytes) => result.map_err(Failure::Transfer),
    };
    mode.restore().map_err(Failure::Transfer)?;
    result
}

async fn write_ready(file: File, mut bytes: &[u8]) -> io::Result<()> {
    // SAFETY: AsyncFd owns this File. We never replace or close its
    // descriptor while registered, including when the future is dropped.
    let output = unsafe { AsyncFd::register_with_interest(file, Interest::WRITABLE) }?;
    while !bytes.is_empty() {
        let written = output
            .async_io(Interest::WRITABLE, |mut file| file.write(bytes))
            .await;
        match written {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    output.into_inner().flush()
}

fn interrupted(signal: io::Result<()>) -> Failure {
    match signal {
        Ok(()) => Failure::Cancelled,
        Err(e) => Failure::Transfer(e),
    }
}

async fn blocking(
    mut interrupt: Interrupt<'_>,
    work: impl FnOnce(&CancellationToken) -> Result<(), Failure> + Send + 'static,
) -> Result<(), Failure> {
    // Check an already pending interrupt before a fast worker can commit.
    if let std::task::Poll::Ready(signal) = futures::poll!(interrupt.as_mut()) {
        return Err(interrupted(signal));
    }
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    let mut worker = tokio::task::spawn_blocking(move || {
        check_cancel(&cancel)?;
        work(&cancel)
    });
    let outcome = tokio::select! {
        biased;
        result = &mut worker => result,
        signal = interrupt => {
            drop(guard);
            match worker.await {
                Ok(Err(Failure::Cancelled)) => return Err(interrupted(signal)),
                other => other,
            }
        }
    };
    outcome.map_err(|e| Failure::Transfer(io::Error::other(e)))?
}

#[cfg(test)]
mod tests;
