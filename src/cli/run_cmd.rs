//! Native command resolution and execution. Authority never comes from the operand.
mod execution;
#[cfg(unix)]
mod explicit;
#[cfg(unix)]
mod named;
#[cfg(unix)]
mod search;
mod transport;

#[cfg(unix)]
use std::io::{self, IsTerminal};
use std::process::ExitCode;

use crate::auth_cmd::LocalHost;
use crate::client_transport::SETUP_TIMEOUT;
use anyhow::{ensure, Context, Result};
use ww::system_capnp::{executor, membrane};

use execution::{executor_info, CommandIo, Execution};

#[derive(clap::Args)]
#[command(override_usage = "ww run [--port <PORT>] <SOURCE> [ARG]...")]
pub(super) struct RunArgs {
    /// Local Host port for commands authenticated through the user Terminal.
    #[command(flatten)]
    pub(super) host: LocalHost,
    /// Host command name (searched through WW_PATH), local component, UnixFS path or CID, followed by Cell arguments.
    #[arg(required = true, num_args = 1.., trailing_var_arg = true, value_name = "SOURCE [ARG]...")]
    pub argv: Vec<String>,
}

impl RunArgs {
    fn is_named(&self) -> bool {
        self.argv
            .first()
            .is_some_and(|source| is_command_name(source))
    }

    #[cfg(unix)]
    pub(super) fn execute(self) -> Result<ExitCode> {
        let socket = inherited_socket()?;
        if let Some(socket) = socket {
            let host = transport::Host::configured()?;
            return self.execute_with(Some((socket, host.peer)), async |_| -> Result<ExitCode> {
                anyhow::bail!("inherited execution does not use ordinary admission")
            });
        }
        if self.is_named() {
            return self.execute_with(None, async move |command| command.run_named().await);
        }
        self.execute_with(None, async move |command| command.run_explicit().await)
    }

    #[cfg(unix)]
    fn execute_with(
        self,
        inherited: Option<(std::os::unix::net::UnixStream, libp2p::PeerId)>,
        ordinary: impl AsyncFnOnce(Self) -> Result<ExitCode>,
    ) -> Result<ExitCode> {
        use tokio_util::compat::TokioAsyncReadCompatExt;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(tokio::task::LocalSet::new().run_until(async {
            let Some((socket, peer)) = inherited else {
                return ordinary(self).await;
            };
            let socket = tokio::net::UnixStream::from_std(socket)?;
            let vat = rpc::vat_dial::connect::<_, membrane::Client>(socket.compat());
            self.run(vat.bootstrap, peer, vat.driver).await
        }));
        // A command may finish without consuming terminal stdin. Tokio implements
        // stdin with a blocking read that can outlive its cancelled Future.
        runtime.shutdown_background();
        result
    }

    #[cfg(unix)]
    async fn run_named(self) -> Result<ExitCode> {
        let host = self.host;
        let source = self
            .argv
            .first()
            .cloned()
            .context("missing command source")?;
        ensure!(is_command_name(&source), "invalid command name {source:?}");
        let path = search::from_env()?;
        ensure!(
            !matches!(path, search::SearchPath::Disabled),
            "launch denied: named command search is disabled by empty WW_PATH"
        );
        host.with_session(tokio::signal::ctrl_c(), async move |session| {
            let mut stdin = tokio::io::stdin();
            let mut stdout = tokio::io::stdout();
            let mut stderr = tokio::io::stderr();
            let terminal = io::stdout().is_terminal();
            let io = CommandIo {
                stdin: &mut stdin,
                stdout: &mut stdout,
                stderr: &mut stderr,
                terminal,
            };
            named::run(session, &source, self, io, path).await
        })
        .await
    }

    #[cfg(unix)]
    async fn run_explicit(self) -> Result<ExitCode> {
        let host = self.host;
        host.with_session(tokio::signal::ctrl_c(), async move |session| {
            let mut stdin = tokio::io::stdin();
            let mut stdout = tokio::io::stdout();
            let mut stderr = tokio::io::stderr();
            let terminal = io::stdout().is_terminal();
            let io = CommandIo {
                stdin: &mut stdin,
                stdout: &mut stdout,
                stderr: &mut stderr,
                terminal,
            };
            explicit::run(session, self, io).await
        })
        .await
    }

    #[cfg(not(unix))]
    pub(super) fn execute(self) -> Result<ExitCode> {
        anyhow::bail!("ww run requires an inherited Unix socket grant")
    }

    async fn run(
        self,
        grant: membrane::Client,
        expected_host: libp2p::PeerId,
        mut driver: rpc::managed_rpc::ManagedRpc,
    ) -> Result<ExitCode> {
        let command = self.spawn_and_wait(&grant, expected_host).await;
        drop(grant);
        let cleanup = driver.shutdown_and_join().await;
        let code = command?;
        cleanup.context("join command RPC driver")??;
        Ok(code)
    }

    async fn spawn_and_wait(
        mut self,
        grant: &membrane::Client,
        expected_host: libp2p::PeerId,
    ) -> Result<ExitCode> {
        let response = tokio::time::timeout(SETUP_TIMEOUT, grant.graft_request().send().promise)
            .await
            .context("Host timed out during command grant lookup")?
            .context("Host unavailable or command grant refused")?;
        let graft = response.get()?;
        let executor: executor::Client =
            authority::get_extra(&graft.get_extras()?, execution::COMMAND_EXECUTOR)
                .context("launch denied: grant lacks command.executor")?;
        let peer_id = graft.get_peer_id()?;
        ensure!(
            peer_id == expected_host.to_bytes(),
            "launch denied: grant Host peer ID differs from the configured Host peer ID"
        );
        // A delegated command keeps its original Executor and native signal
        // handling. It never consults a user session, even on failure.
        let mut pending = std::pin::pin!(std::future::pending());
        let io = CommandIo {
            stdin: &mut tokio::io::stdin(),
            stdout: &mut tokio::io::stdout(),
            stderr: &mut tokio::io::stderr(),
            terminal: io::stdout().is_terminal(),
        };

        let source = self.argv.first_mut().context("missing command source")?;
        if is_command_name(source) {
            // Resolve only within this authenticated graft. Never spawn through
            // the named capability or fall back to a file in the caller's CWD.
            let path = format!("/bin/{source}.wasm");
            let named: executor::Client =
                authority::get_extra(&graft.get_extras()?, &format!("command:{path}")).map_err(
                    |_| anyhow::anyhow!("launch denied: command {path} not found in Host grant"),
                )?;
            let (cid, _) = executor_info(&named).await?;
            let selected = ipfs::cid_identity::parse_cid(&cid)
                .context("invalid named command bytecode CID")?;
            execution::run_selected(
                expected_host,
                executor,
                selected,
                self,
                io,
                pending.as_mut(),
            )
            .await
        } else {
            let url = std::env::var("IPFS_API").unwrap_or_else(|_| "http://localhost:5001".into());
            let kubo = ipfs::BootClient::one_attempt(ipfs::HttpClient::new(url), SETUP_TIMEOUT);
            let resolved = cell::resource::resolve_component(source, &kubo)
                .await
                .with_context(|| format!("resolve command source {source:?}"))?;
            *source = resolved.argv0;
            Execution::delegated(expected_host, executor, pending.as_mut())
                .run_exact(&resolved.bytes, self, io)
                .await
        }
    }
}

fn is_command_name(source: &str) -> bool {
    !source.is_empty()
        && source.len() <= cell::mount::MAX_MOUNT_ARGUMENT_BYTES
        && source
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && ipfs::cid_identity::parse_cid(source).is_err()
}

#[cfg(unix)]
fn inherited_socket() -> Result<Option<std::os::unix::net::UnixStream>> {
    let Some(value) = std::env::var_os("WW_EXECUTOR_FD") else {
        return Ok(None);
    };
    let fd: i32 = value
        .to_str()
        .context("invalid WW_EXECUTOR_FD")?
        .parse()
        .context("invalid WW_EXECUTOR_FD")?;
    // A close-on-exec descriptor could only have been opened after exec.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags == -1 {
        return Err(io::Error::last_os_error()).context("inspect WW_EXECUTOR_FD");
    }
    ensure!(
        flags & libc::FD_CLOEXEC == 0,
        "WW_EXECUTOR_FD was not inherited"
    );
    // SAFETY: the parent transfers exclusive ownership through exec. Take it
    // before starting Tokio or opening any new descriptors.
    unsafe { command_socket(fd).map(Some) }
}

#[cfg(unix)]
/// # Safety
/// If `fd` is open and at least 3, the caller must transfer exclusive ownership.
unsafe fn command_socket(fd: i32) -> Result<std::os::unix::net::UnixStream> {
    use nix::sys::socket::{
        getpeername, getsockopt, sockopt::SockType, AddressFamily, SockType::Stream, SockaddrLike,
        SockaddrStorage,
    };
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;

    ensure!(fd >= 3, "WW_EXECUTOR_FD must be separate from standard I/O");
    // F_SETFD validates the inherited number before we adopt it and keeps
    // the grant from leaking across a subsequent exec.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error()).context("acquire WW_EXECUTOR_FD");
    }
    // SAFETY: fcntl succeeded and the caller transferred exclusive ownership.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    ensure!(
        getsockopt(&owned, SockType)? == Stream,
        "WW_EXECUTOR_FD must be a stream socket"
    );
    let peer = getpeername::<SockaddrStorage>(owned.as_raw_fd())
        .context("WW_EXECUTOR_FD must be connected")?;
    ensure!(
        peer.family() == Some(AddressFamily::Unix),
        "WW_EXECUTOR_FD must be a Unix socket"
    );
    let socket = UnixStream::from(owned);
    socket.set_nonblocking(true)?;
    Ok(socket)
}

#[cfg(all(test, unix))]
mod tests {
    use super::command_socket;
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;

    #[test]
    fn named_run_accepts_local_port_before_source_and_keeps_guest_options() {
        use clap::Parser;
        let parse = |args: &[&str]| match crate::Cli::try_parse_from(args).unwrap().command {
            crate::Commands::Run(args) => args,
            _ => panic!("expected run"),
        };
        let args = parse(&[
            "ww",
            "run",
            "--port",
            "1234",
            "welcome",
            "--flag",
            "two words",
        ]);
        assert_eq!(args.host.port.get(), 1234);
        assert_eq!(args.argv, ["welcome", "--flag", "two words"]);
        let args = parse(&["ww", "run", "welcome", "--port", "1234"]);
        assert_eq!(args.host.port.get(), 2025);
        assert_eq!(args.argv, ["welcome", "--port", "1234"]);
    }

    #[test]
    fn only_bare_names_select_host_commands() {
        assert!(super::is_command_name("welcome"));
        assert!(super::is_command_name("hello-world_2"));
        let cid = cell::routing_key::derive(b"welcome").to_string();
        for operand in [
            "",
            ".",
            "..",
            "./welcome",
            "welcome.wasm",
            "/bin/welcome",
            "sub/welcome",
            "/ipfs/x",
            "/ipns/x",
            &cid,
            &"a".repeat(cell::mount::MAX_MOUNT_ARGUMENT_BYTES + 1),
        ] {
            assert!(!super::is_command_name(operand), "{operand}");
        }
    }

    #[test]
    fn command_descriptor_requires_a_connected_unix_stream() {
        let (client, _peer) = UnixStream::pair().unwrap();
        let fd = client.into_raw_fd();
        let socket = unsafe { command_socket(fd) }.unwrap();
        assert_eq!(socket.as_raw_fd(), fd);
        assert_ne!(
            unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let inet = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert!(unsafe { command_socket(inet.into_raw_fd()) }.is_err());
        assert!(unsafe { command_socket(listener.into_raw_fd()) }.is_err());
        assert!(unsafe { command_socket(0) }.is_err());
    }
}
