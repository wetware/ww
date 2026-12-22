//! Explicit compilation is the only consumer of this input descriptor.
//! A blocking Tokio stdin read could outlive both cancellation and the session.

use super::CompileArgs;
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::future::Future;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::FileTypeExt;
use tokio::net::unix::pipe::Receiver;

impl CompileArgs {
    /// Pass process stdin and the reborrowed session interrupt. File operands
    /// bypass stdin entirely, even when the descriptor cannot be duplicated.
    pub(in crate::glia_cmd) async fn read_native(
        &self,
        stdin: &impl AsFd,
        interrupt: impl Future<Output = io::Result<()>>,
    ) -> Result<Vec<u8>> {
        if self.file.is_some() {
            return self.read(&mut tokio::io::empty(), interrupt).await;
        }

        let fd = stdin.as_fd();
        let file = File::from(
            fd.try_clone_to_owned()
                .context("duplicate compiler stdin")?,
        );
        let kind = file
            .metadata()
            .context("inspect compiler stdin")?
            .file_type();
        if kind.is_file() {
            return self
                .read(&mut tokio::fs::File::from_std(file), interrupt)
                .await;
        }
        ensure!(
            kind.is_fifo(),
            "expected a pipe or regular file on compiler stdin"
        );

        // Receiver sets O_NONBLOCK on the shared open file description.
        // Arm restoration before registration, which can also fail.
        let mut mode = PipeMode::capture(fd)?;
        let result = async {
            let mut pipe = Receiver::from_file(file).context("register compiler stdin pipe")?;
            self.read(&mut pipe, interrupt).await
        }
        .await;
        mode.restore().context("restore compiler stdin mode")?;
        result
    }
}

pub(super) fn flags(fd: &impl AsFd) -> io::Result<libc::c_int> {
    // SAFETY: the descriptor is borrowed for this call. F_GETFL takes no argument.
    let flags = unsafe { libc::fcntl(fd.as_fd().as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

struct PipeMode<'a> {
    fd: BorrowedFd<'a>,
    restore_blocking: bool,
}

impl<'a> PipeMode<'a> {
    fn capture(fd: BorrowedFd<'a>) -> io::Result<Self> {
        Ok(Self {
            fd,
            restore_blocking: flags(&fd)? & libc::O_NONBLOCK == 0,
        })
    }

    fn restore(&mut self) -> io::Result<()> {
        if self.restore_blocking {
            let blocking = flags(&self.fd)? & !libc::O_NONBLOCK;
            // SAFETY: the borrow keeps the descriptor open. F_SETFL takes an int.
            if unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_SETFL, blocking) } < 0 {
                return Err(io::Error::last_os_error());
            }
            self.restore_blocking = false;
        }
        Ok(())
    }
}

impl Drop for PipeMode<'_> {
    fn drop(&mut self) {
        // Also cover a dropped session future before read_native returns.
        let _ = self.restore();
    }
}
