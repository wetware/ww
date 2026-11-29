//! Native client for an explicitly delegated, image-bound command Executor.
use std::io;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use ww::system_capnp::{byte_stream, executor, membrane, process};

const CHUNK: usize = 16 * 1024;
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(clap::Args)]
#[command(override_usage = "ww run <SOURCE> [ARG]...")]
pub(super) struct RunArgs {
    /// Component path or CID, followed by arguments passed verbatim to the Cell.
    #[arg(required = true, num_args = 1.., trailing_var_arg = true, value_name = "SOURCE [ARG]...")]
    pub argv: Vec<String>,
}

impl RunArgs {
    #[cfg(unix)]
    pub(super) fn execute(self) -> Result<ExitCode> {
        use tokio_util::compat::TokioAsyncReadCompatExt;
        let socket = inherited_socket()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(tokio::task::LocalSet::new().run_until(async {
            let socket = tokio::net::UnixStream::from_std(socket)?;
            let vat = rpc::vat_dial::connect::<_, membrane::Client>(socket.compat());
            let result = self.run(&vat.bootstrap).await;
            vat.abort();
            result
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

    async fn run(self, grant: &membrane::Client) -> Result<ExitCode> {
        let response = tokio::time::timeout(SETUP_TIMEOUT, grant.graft_request().send().promise)
            .await
            .context("Host timed out during command grant lookup")?
            .context("Host unavailable or command grant refused")?;
        let graft = response.get()?;
        let executor: executor::Client =
            authority::get_extra(&graft.get_extras()?, "command.executor")
                .context("launch denied: grant lacks command.executor")?;
        let peer_id = graft.get_peer_id()?;
        ensure!(!peer_id.is_empty(), "command grant lacks the Host peer ID");
        let (_, epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
        let child = authority::membrane_client(epoch, peer_id);

        let url = std::env::var("IPFS_API").unwrap_or_else(|_| "http://localhost:5001".into());
        let kubo = ipfs::BootClient::one_attempt(ipfs::HttpClient::new(url), SETUP_TIMEOUT);
        let source = self.argv.first().context("missing command source")?;
        let bytes = cell::resource::read_component(source, &kubo)
            .await
            .with_context(|| format!("resolve command source {source:?}"))?;
        let selected = cell::routing_key::derive(&bytes);
        let response = tokio::time::timeout(
            SETUP_TIMEOUT,
            executor.bytecode_cid_request().send().promise,
        )
        .await
        .context("Host timed out during Executor lookup")?
        .context("cannot inspect granted Executor")?;
        let info = response.get()?;
        ensure!(
            info.get_cid()?.to_str()? == selected.to_string(),
            "launch denied: granted Executor does not match the selected component ({selected})"
        );
        ensure!(
            info.get_supports_piped_stderr(),
            "Host Executor lacks command stderr support"
        );

        let mut spawn = executor.spawn_request();
        let mut params = spawn.get();
        params.set_membrane(child);
        params.set_pipe_stderr(true);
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

#[cfg(unix)]
fn inherited_socket() -> Result<std::os::unix::net::UnixStream> {
    let fd: i32 = std::env::var("WW_EXECUTOR_FD")
        .context(
            "launch denied: WW_EXECUTOR_FD must identify a provisioned Host capability stream",
        )?
        .parse()
        .context("invalid WW_EXECUTOR_FD")?;
    command_socket(fd)
}

#[cfg(unix)]
fn command_socket(fd: i32) -> Result<std::os::unix::net::UnixStream> {
    use nix::sys::socket::{
        getpeername, getsockopt, sockopt::SockType, AddressFamily, SockType::Stream, SockaddrLike,
        SockaddrStorage,
    };
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;

    ensure!(fd >= 3, "WW_EXECUTOR_FD must be separate from standard I/O");
    // Duplicate before starting Tokio. The caller can supply an invalid fd.
    // fcntl validates that number before we construct an owning Rust handle.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error()).context("duplicate WW_EXECUTOR_FD");
    }
    // SAFETY: fcntl returned a fresh descriptor owned by this process.
    let owned = unsafe { OwnedFd::from_raw_fd(duplicate) };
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
    let (stdin, stdout, stderr) = tokio::try_join!(
        process.stdin_request().send().promise,
        process.stdout_request().send().promise,
        process.stderr_request().send().promise,
    )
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
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn command_descriptor_requires_a_connected_unix_stream() {
        let (client, _peer) = UnixStream::pair().unwrap();
        assert!(command_socket(client.as_raw_fd()).is_ok());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let inet = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert!(command_socket(inet.as_raw_fd()).is_err());
        assert!(command_socket(listener.as_raw_fd()).is_err());
        assert!(command_socket(0).is_err());
    }
}
