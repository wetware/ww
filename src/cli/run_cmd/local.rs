//! Local Glia source compilation through the authenticated user Terminal.
//! Saved components use the ordinary explicit operand path.
use super::execution::{CommandIo, Execution};
use super::RunArgs;
use crate::auth_cmd::{interruptible, Interrupt, UserSession};
use anyhow::{ensure, Context, Result};
use futures::{future::FusedFuture, FutureExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use ww::system_capnp::membrane;

pub(super) enum LocalOperand {
    Component(PathBuf),
    Glia(PathBuf),
}

impl LocalOperand {
    pub(super) fn classify(source: &str) -> Result<Self> {
        ensure!(
            !super::is_command_name(source),
            "expected a local file, got a command name"
        );
        let path = cell::resource::local_path(source)?.context("expected a local file")?;
        Ok(if path.extension().is_some_and(|ext| ext == "glia") {
            Self::Glia(path)
        } else {
            Self::Component(path)
        })
    }

    pub(super) async fn run(
        self,
        mut session: UserSession<'_>,
        command: RunArgs,
        io: CommandIo<'_>,
        compile_local: impl AsyncFnOnce(
            membrane::graft_results::Reader<'_>,
            &Path,
            Interrupt<'_>,
        ) -> Result<Vec<u8>>,
    ) -> Result<ExitCode> {
        let bytes = match self {
            Self::Component(path) => {
                interruptible(
                    session.interrupt.as_mut(),
                    cell::resource::read_local_component(path),
                )
                .await?
            }
            Self::Glia(path) => {
                // Once started, the compiler owns cancellation through cleanup.
                // Do not race its future against a second Ctrl-C listener.
                interruptible(session.interrupt.as_mut(), std::future::ready(Ok(()))).await?;
                let mut interrupt = std::pin::pin!(session.interrupt.as_mut().fuse());
                let accepted = compile_local(session.grant, &path, interrupt.as_mut()).await?;
                // A hook can observe interruption while completing its last
                // wait. Never poll a consumed signal again or execute its output.
                ensure!(
                    !interrupt.is_terminated(),
                    "command not dispatched: compilation interrupted"
                );
                accepted
            }
        };
        Execution::try_from(session)?
            .run_exact(&bytes, command, io)
            .await
    }
}

#[cfg(unix)]
impl RunArgs {
    /// Internal entry point for local Glia source. The compiler hook must
    /// finish its own cleanup and return only the accepted component. The same
    /// authenticated user Terminal session authorizes execution of those bytes.
    pub(super) fn execute_local(
        self,
        local: LocalOperand,
        compile_local: impl AsyncFnOnce(
            membrane::graft_results::Reader<'_>,
            &Path,
            Interrupt<'_>,
        ) -> Result<Vec<u8>>,
    ) -> Result<ExitCode> {
        use std::io::IsTerminal;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(tokio::task::LocalSet::new().run_until(async move {
            let host = self.host.clone();
            host.with_session(tokio::signal::ctrl_c(), async move |session| {
                let mut stdin = tokio::io::stdin();
                let mut stdout = tokio::io::stdout();
                let mut stderr = tokio::io::stderr();
                let io = CommandIo {
                    stdin: &mut stdin,
                    stdout: &mut stdout,
                    stderr: &mut stderr,
                    terminal: std::io::stdout().is_terminal(),
                };
                local.run(session, self, io, compile_local).await
            })
            .await
        }));
        // A command may finish without consuming terminal stdin. Tokio implements
        // stdin with a blocking read that can outlive its cancelled Future.
        runtime.shutdown_background();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_glia_paths_select_the_compiler() {
        for source in [
            "hello.glia",
            "./hello.glia",
            "dir/hello.glia",
            "/tmp/hello.glia",
        ] {
            assert!(
                matches!(LocalOperand::classify(source), Ok(LocalOperand::Glia(path)) if path == Path::new(source))
            );
        }
        for source in [
            "./welcome",
            "hello.wasm",
            "hello.glia.wasm",
            "dir.glia/hello",
        ] {
            assert!(matches!(
                LocalOperand::classify(source),
                Ok(LocalOperand::Component(_))
            ));
        }
        let cid = cell::routing_key::derive(b"source").to_string();
        for source in [
            "",
            "welcome",
            &cid,
            &format!("/ipfs/{cid}/hello.glia"),
            "/ipfs/invalid/hello.glia",
            "/ipns/site/hello.glia",
            "/ipld/hello.glia",
        ] {
            assert!(LocalOperand::classify(source).is_err(), "{source}");
        }
    }
}
