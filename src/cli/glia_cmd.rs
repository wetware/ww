//! Native client for the authenticated installed Glia toolchain.

#[cfg(unix)]
mod descriptor;
#[cfg(unix)]
mod dispatch;
#[cfg(unix)]
mod shell;

mod input;
mod output;

#[cfg(unix)]
mod compile;
#[cfg(unix)]
pub(crate) use compile::policy::configure;
#[cfg(unix)]
pub(crate) use dispatch::compile_local;

#[cfg(unix)]
#[derive(clap::Subcommand)]
pub(super) enum Action {
    /// Edit and evaluate Glia phrases in an installed interactive session.
    Shell(crate::auth_cmd::LocalHost),
    /// Compile Glia source to a WebAssembly component.
    ///
    /// The component replaces the `-o` destination atomically only after final
    /// validation; failure or cancellation before the commit preserves the
    /// previous file. Omit `-o` to write the component to binary standard
    /// output. Compiler diagnostics stay on standard error. Compilation
    /// confers no authority to run the result; executing the bytes requires a
    /// separate authorization.
    Compile {
        #[command(flatten)]
        host: crate::auth_cmd::LocalHost,
        #[command(flatten)]
        source: input::Source,
    },
}

#[cfg(unix)]
impl Action {
    pub(super) async fn run(self) -> anyhow::Result<()> {
        match self {
            Self::Shell(host) => shell::run(host).await,
            Self::Compile { host, source } => {
                let args: input::CompileArgs = source.into();
                if args.from_wat {
                    dispatch::wat(host, args, compile::wat).await
                } else {
                    dispatch::source(host, args, compile::source).await
                }
            }
        }
    }
}

/// Returning Err from main prints synchronously. A stalled diagnostics
/// pipe could then block forever after the user cancelled the transfer.
#[cfg(unix)]
pub(super) fn exit(result: anyhow::Result<std::process::ExitCode>) -> std::process::ExitCode {
    use std::process::ExitCode;
    match result {
        Ok(code) => code,
        Err(error) => {
            // The final status line is best effort. Never retry a failed
            // stderr write through the process's blocking error reporter.
            let _ = write_error(std::io::stderr().lock(), &error);
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn write_error(
    mut stderr: impl std::io::Write + std::os::fd::AsFd,
    error: &anyhow::Error,
) -> std::io::Result<()> {
    use std::os::fd::AsFd;
    let fd = stderr.as_fd().try_clone_to_owned()?;
    let mut mode = descriptor::Mode::nonblocking(fd.as_fd())?;
    let result = writeln!(stderr, "Error: {error:#}");
    mode.restore()?;
    result
}

#[cfg(all(test, unix))]
#[test]
fn final_error_does_not_block_or_leave_stderr_nonblocking() {
    use std::io::{self, Read};
    use std::os::fd::AsFd;
    let (mut reader, mut writer) = io::pipe().unwrap();
    let error = anyhow::anyhow!("cancelled").context("read compiler input");
    write_error(&mut writer, &error).unwrap();
    let expected = b"Error: read compiler input: cancelled\n";
    let mut line = vec![0; expected.len()];
    reader.read_exact(&mut line).unwrap();
    assert_eq!(&line, expected);
    let initial = descriptor::flags(&writer).unwrap();
    let fd = writer.as_fd().try_clone_to_owned().unwrap();
    let mut mode = descriptor::Mode::nonblocking(fd.as_fd()).unwrap();
    let full = std::io::copy(&mut io::repeat(1), &mut writer).unwrap_err();
    assert_eq!(full.kind(), io::ErrorKind::WouldBlock);
    mode.restore().unwrap();
    assert_eq!(
        write_error(&mut writer, &error).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(descriptor::flags(&writer).unwrap(), initial);
}
