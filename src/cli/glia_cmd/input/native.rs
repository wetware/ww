//! Explicit compilation is the only consumer of this input descriptor.
//! A blocking Tokio stdin read could outlive both cancellation and the session.

use super::CompileArgs;
use crate::glia_cmd::descriptor::Mode;
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::future::Future;
use std::io;
use std::os::fd::AsFd;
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
        if self.source.file.is_some() {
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
        let mut mode = Mode::capture(fd)?;
        let result = async {
            let mut pipe = Receiver::from_file(file).context("register compiler stdin pipe")?;
            self.read(&mut pipe, interrupt).await
        }
        .await;
        mode.restore().context("restore compiler stdin mode")?;
        result
    }
}
