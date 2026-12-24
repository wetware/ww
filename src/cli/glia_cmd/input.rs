//! Native arguments and opaque input for the installed driver.

use super::output::Destination;
use anyhow::{ensure, Context, Result};
use cell::sched::MAX_COMPONENT_BYTES;
use std::{future::Future, io, path::PathBuf};
use tokio::io::{AsyncRead, AsyncReadExt};

#[cfg(unix)]
mod native;

// Match the frontend and driver Cell without linking the compiler into ww.
const SOURCE_LIMIT: usize = 1 << 20;
const CHUNK: usize = 16 * 1024;

#[derive(clap::Args)]
pub(crate) struct Source {
    /// Read a local file. Omit FILE to read standard input.
    #[arg(value_name = "FILE")]
    file: Option<PathBuf>,

    /// Replace FILE after validation. Omit -o for binary standard output.
    #[arg(short = 'o', value_name = "FILE")]
    output: Option<PathBuf>,
}

// Keep the driver mode separate from the registered source-only arguments.
#[derive(clap::Args)]
pub(super) struct CompileArgs {
    #[command(flatten)]
    pub(super) source: Source,
    /// Send WebAssembly text to the driver instead of Glia source.
    #[arg(long)]
    pub(super) from_wat: bool,
}

impl From<Source> for CompileArgs {
    fn from(source: Source) -> Self {
        Self {
            source,
            from_wat: false,
        }
    }
}

impl CompileArgs {
    pub(super) fn destination<W>(&self, stdout: W) -> Destination<'_, W> {
        match &self.source.output {
            Some(path) => Destination::File(path),
            None => Destination::Stdout(stdout),
        }
    }

    /// Borrow the session interrupt. Leave program stdin untouched for files.
    pub(super) async fn read(
        &self,
        stdin: &mut (impl AsyncRead + Unpin),
        interrupt: impl Future<Output = io::Result<()>>,
    ) -> Result<Vec<u8>> {
        let limit = if self.from_wat {
            MAX_COMPONENT_BYTES
        } else {
            SOURCE_LIMIT
        };
        let Some(path) = &self.source.file else {
            return read_bounded(stdin, limit, interrupt)
                .await
                .context("read compiler stdin");
        };
        read_file(path, limit, interrupt).await
    }
}

#[cfg(unix)]
pub(super) async fn read_source(
    path: &std::path::Path,
    interrupt: crate::auth_cmd::Interrupt<'_>,
) -> Result<Vec<u8>> {
    read_file(path, SOURCE_LIMIT, interrupt).await
}

async fn read_file(
    path: &std::path::Path,
    limit: usize,
    interrupt: impl Future<Output = io::Result<()>>,
) -> Result<Vec<u8>> {
    tokio::pin!(interrupt);
    let open = async {
        let mut options = tokio::fs::OpenOptions::new();
        // As in cell::resource, a FIFO must not block opening before fstat.
        #[cfg(unix)]
        options.custom_flags(libc::O_NONBLOCK);
        let file = options.read(true).open(path).await?;
        ensure!(file.metadata().await?.is_file(), "expected a regular file");
        Ok::<_, anyhow::Error>(file)
    };
    let mut file = tokio::select! {
        biased;
        signal = &mut interrupt => return interrupted(signal),
        file = open => file.with_context(|| format!("open compiler input {}", path.display()))?,
    };
    read_bounded(&mut file, limit, interrupt)
        .await
        .with_context(|| format!("read compiler input {}", path.display()))
}

fn interrupted(signal: io::Result<()>) -> Result<Vec<u8>> {
    signal.context("listen for compiler input interruption")?;
    Err(io::Error::new(io::ErrorKind::Interrupted, "compiler input cancelled").into())
}

async fn read_bounded(
    reader: &mut (impl AsyncRead + Unpin),
    limit: usize,
    interrupt: impl Future<Output = io::Result<()>>,
) -> Result<Vec<u8>> {
    tokio::pin!(interrupt);
    let mut bytes = Vec::with_capacity(CHUNK);
    let mut chunk = [0; CHUNK];
    loop {
        // At the limit one more byte distinguishes overflow from clean EOF.
        let remaining = limit - bytes.len();
        let size = CHUNK.min(remaining + 1);
        let n = tokio::select! {
            biased;
            signal = &mut interrupt => return interrupted(signal),
            n = reader.read(&mut chunk[..size]) => n?,
        };
        if n == 0 {
            return Ok(bytes);
        }
        ensure!(n <= remaining, "compiler input exceeds {limit} bytes");
        bytes.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(test)]
mod tests;
