//! Native client for an explicitly delegated, image-bound command Executor.
mod transport;

#[cfg(unix)]
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use ww::system_capnp::{byte_stream, executor, membrane, process};

const CHUNK: usize = 16 * 1024;
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(clap::Args)]
#[command(override_usage = "ww run <SOURCE> [ARG]...")]
pub(super) struct RunArgs {
    /// Host command name, local file, or UnixFS path or CID, followed by Cell arguments.
    #[arg(required = true, num_args = 1.., trailing_var_arg = true, value_name = "SOURCE [ARG]...")]
    pub argv: Vec<String>,
}

impl RunArgs {
    #[cfg(unix)]
    pub(super) fn execute(self) -> Result<ExitCode> {
        use tokio_util::compat::TokioAsyncReadCompatExt;
        let socket = inherited_socket()?;
        let host = transport::Host::configured()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(tokio::task::LocalSet::new().run_until(async {
            let Some(socket) = socket else {
                return host.invoke(self).await;
            };
            let socket = tokio::net::UnixStream::from_std(socket)?;
            let vat = rpc::vat_dial::connect::<_, membrane::Client>(socket.compat());
            self.run(vat.bootstrap, host.peer, vat.driver).await
        }));
        // A command may finish without consuming terminal stdin. Tokio implements
        // stdin with a blocking read that can outlive its cancelled Future.
        runtime.shutdown_background();
        result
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
            authority::get_extra(&graft.get_extras()?, "command.executor")
                .context("launch denied: grant lacks command.executor")?;
        let peer_id = graft.get_peer_id()?;
        ensure!(
            peer_id == expected_host.to_bytes(),
            "launch denied: grant Host peer ID differs from the configured Host peer ID"
        );
        let (_, epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
        let child = authority::membrane_client(epoch, peer_id);

        let source = self.argv.first_mut().context("missing command source")?;
        let selected = if is_command_name(source) {
            // Resolve only within this authenticated graft. Never spawn through
            // the named capability or fall back to a file in the caller's CWD.
            let path = format!("/bin/{source}.wasm");
            let named: executor::Client =
                authority::get_extra(&graft.get_extras()?, &format!("command:{path}")).map_err(
                    |_| anyhow::anyhow!("launch denied: command {path} not found in Host grant"),
                )?;
            let (cid, _) = executor_info(&named).await?;
            ipfs::cid_identity::parse_cid(&cid).context("invalid named command bytecode CID")?
        } else {
            let url = std::env::var("IPFS_API").unwrap_or_else(|_| "http://localhost:5001".into());
            let kubo = ipfs::BootClient::one_attempt(ipfs::HttpClient::new(url), SETUP_TIMEOUT);
            let resolved = cell::resource::resolve_component(source, &kubo)
                .await
                .with_context(|| format!("resolve command source {source:?}"))?;
            *source = resolved.argv0;
            cell::routing_key::derive(&resolved.bytes)
        };
        let (granted, piped_stderr) = executor_info(&executor).await?;
        ensure!(
            granted == selected.to_string(),
            "launch denied: granted Executor does not match the selected component ({selected})"
        );
        ensure!(piped_stderr, "Host Executor lacks command stderr support");

        let mut spawn = executor.spawn_request();
        let mut params = spawn.get();
        params.set_membrane(child);
        params.set_pipe_stderr(true);
        // Only the client sees the final output stream. The Cell writes to a pipe.
        if io::stdout().is_terminal() {
            let no_color = !super::color_allowed();
            let mut env = params.reborrow().init_env(1 + u32::from(no_color));
            env.set(0, "WW_STDOUT_TTY=1");
            if no_color {
                env.set(1, "NO_COLOR=1");
            }
        }
        let mut args = params.init_args(u32::try_from(self.argv.len())?);
        for (index, arg) in self.argv.into_iter().enumerate() {
            args.set(index as u32, arg);
        }
        // The spawn response commits admission. Pipelining stdin here violates
        // the child initialization boundary.
        let response = tokio::time::timeout(SETUP_TIMEOUT, spawn.send().promise)
            .await
            .context("Host timed out admitting command Cell")?
            .context("Host refused to spawn command Cell")?;
        let process = response.get()?.get_process()?;
        stream_command(&process).await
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

async fn executor_info(executor: &executor::Client) -> Result<(String, bool)> {
    let response = tokio::time::timeout(
        SETUP_TIMEOUT,
        executor.bytecode_cid_request().send().promise,
    )
    .await
    .context("Host timed out during Executor lookup")?
    .context("cannot inspect granted Executor")?;
    let info = response.get()?;
    Ok((
        info.get_cid()?.to_str()?.to_owned(),
        info.get_supports_piped_stderr(),
    ))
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

async fn stream_command(process: &process::Client) -> Result<ExitCode> {
    let (stdin, stdout, stderr) = tokio::time::timeout(SETUP_TIMEOUT, async {
        tokio::try_join!(
            process.stdin_request().send().promise,
            process.stdout_request().send().promise,
            process.stderr_request().send().promise,
        )
    })
    .await
    .context("Host timed out opening command streams")?
    .context("open command streams")?;
    let input = send_input(stdin.get()?.get_stream()?);
    let stdout = copy_output(stdout.get()?.get_stream()?, tokio::io::stdout());
    let stderr = copy_output(stderr.get()?.get_stream()?, tokio::io::stderr());
    let wait = async {
        let wait = process.wait_request().send().promise;
        tokio::pin!(wait);
        let response = tokio::select! {
            biased;
            status = &mut wait => status,
            result = input => {
                result?;
                wait.await
            }
        }
        .context("lost Host while waiting for command Cell")?;
        u8::try_from(response.get()?.get_exit_code())
            .context("Host returned an invalid native exit status")
    };
    let (code, (), ()) = tokio::try_join!(wait, stdout, stderr)?;
    Ok(ExitCode::from(code))
}

async fn send_input(stream: byte_stream::Client) -> Result<()> {
    use tokio::io::AsyncReadExt;
    let mut stdin = tokio::io::stdin();
    let mut buf = [0; CHUNK];
    loop {
        let n = stdin.read(&mut buf).await.context("read native stdin")?;
        if n == 0 {
            stream
                .close_request()
                .send()
                .promise
                .await
                .context("close Cell stdin")?;
            return Ok(());
        }
        let mut write = stream.write_request();
        write.get().set_data(&buf[..n]);
        // A guest can exit without reading all input. Process.wait and the two
        // output streams observe transport loss independently.
        if let Err(error) = write.send().promise.await {
            if error.kind == capnp::ErrorKind::Disconnected {
                return Ok(());
            }
            return Err(error).context("write Cell stdin");
        }
    }
}

async fn copy_output(
    stream: byte_stream::Client,
    mut dest: impl tokio::io::AsyncWrite + Unpin,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    loop {
        let mut read = stream.read_request();
        read.get().set_max_bytes(CHUNK as u32);
        let response = read.send().promise.await.context("read command output")?;
        let bytes = response.get()?.get_data()?;
        if bytes.is_empty() {
            return Ok(());
        }
        dest.write_all(bytes)
            .await
            .context("write command output")?;
        dest.flush().await.context("flush command output")?;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::command_socket;
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;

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
