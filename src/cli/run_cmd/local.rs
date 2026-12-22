//! Local operands for the user Terminal. Public dispatch stays on the
//! existing route until named commands and legacy retirement are ready.
use super::{CommandIo, Execution, RunArgs};
use crate::auth_cmd::{interruptible, Interrupt, LocalHost, UserSession};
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
    /// Internal entry point for a local file. The compiler hook must finish
    /// its own cleanup and return only the accepted component. An inherited
    /// descriptor bypasses login entirely and cannot supply compiler grants.
    pub(crate) fn execute_local(
        self,
        host: LocalHost,
        compile_local: impl AsyncFnOnce(
            membrane::graft_results::Reader<'_>,
            &Path,
            Interrupt<'_>,
        ) -> Result<Vec<u8>>,
    ) -> Result<ExitCode> {
        use std::io::IsTerminal;

        let socket = super::inherited_socket()?;
        let local = LocalOperand::classify(self.argv.first().context("missing command source")?)?;
        let inherited = if let Some(socket) = socket {
            ensure!(
                matches!(local, LocalOperand::Component(_)),
                "inherited execution does not authorize compilation"
            );
            Some((socket, super::transport::Host::configured()?.peer))
        } else {
            None
        };
        self.execute_with(inherited, async move |command| {
            host.with_session(tokio::signal::ctrl_c(), async move |session| {
                let io = CommandIo {
                    stdin: &mut tokio::io::stdin(),
                    stdout: &mut tokio::io::stdout(),
                    stderr: &mut tokio::io::stderr(),
                    terminal: std::io::stdout().is_terminal(),
                };
                local.run(session, command, io, compile_local).await
            })
            .await
        })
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

    #[cfg(unix)]
    #[test]
    fn losing_an_inherited_grant_never_opens_a_user_session() {
        let (socket, other) = std::os::unix::net::UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        drop(other);
        let command = RunArgs {
            argv: vec!["hello.wasm".into()],
        };
        let pin = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id();
        let error = command
            .execute_with(Some((socket, pin)), async |_| {
                panic!("inherited grant loss attempted ordinary login")
            })
            .unwrap_err();
        assert!(error.to_string().contains("grant refused"), "{error:#}");
    }
}
