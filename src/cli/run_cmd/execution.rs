//! One launch from an explicit grant. The caller retains the session until
//! this operation returns, including during interruption and cleanup.
use super::RunArgs;
use crate::auth_cmd::{interruptible, Interrupt, UserSession};
use crate::client_transport::SETUP_TIMEOUT;
use anyhow::{bail, ensure, Context, Result};
use cell::executable::{Executable, LoadOutcome};
use cid::Cid;
use libp2p::PeerId;
use std::future::Future;
use std::process::ExitCode;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{timeout, timeout_at, Instant};
use ww::system_capnp::{byte_stream, executor, process, runtime};

const CHUNK: usize = 16 * 1024;
pub(super) const COMMAND_EXECUTOR: &str = "command.executor";

pub(super) struct CommandIo<'a> {
    pub stdin: &'a mut (dyn AsyncRead + Unpin),
    pub stdout: &'a mut (dyn AsyncWrite + Unpin),
    pub stderr: &'a mut (dyn AsyncWrite + Unpin),
    pub terminal: bool,
}

enum Grant {
    Image(executor::Client),
    Runtime(runtime::Client),
}

pub(super) struct Execution<'a> {
    peer: PeerId,
    grant: Grant,
    interrupt: Interrupt<'a>,
}

// Select execution only after the caller has accepted the component. The
// configured user policy may withhold execution even after a successful build.
impl<'a> TryFrom<UserSession<'a>> for Execution<'a> {
    type Error = anyhow::Error;

    fn try_from(session: UserSession<'a>) -> Result<Self> {
        // Only the program designation participates. Tool Executors and
        // aliases cannot stand in for it, even with identical bytecode.
        let mut image = None;
        for extra in session.grant.get_extras()? {
            if extra.get_name()?.to_str()? == COMMAND_EXECUTOR {
                ensure!(image.is_none(), "launch denied: duplicate command.executor");
                ensure!(extra.has_cap(), "launch denied: empty command.executor");
                image = Some(extra.get_cap().get_as_capability()?);
            }
        }
        let grant = match (image, session.grant.has_runtime()) {
            (Some(executor), false) => Grant::Image(executor),
            (None, true) => Grant::Runtime(session.grant.get_runtime()?),
            (None, false) => anyhow::bail!("launch denied: session lacks execution authority"),
            (Some(_), true) => anyhow::bail!("launch denied: ambiguous execution authority"),
        };
        Ok(Self {
            peer: session.peer,
            grant,
            interrupt: session.interrupt,
        })
    }
}

impl<'a> Execution<'a> {
    #[cfg(native_cells)]
    pub(super) async fn run_container(
        self,
        manifest: Cid,
        mut command: RunArgs,
        io: CommandIo<'_>,
    ) -> Result<ExitCode> {
        let mut interrupt = self.interrupt;
        let executor = match self.grant {
            Grant::Image(executor) => executor,
            Grant::Runtime(runtime) => interruptible(interrupt.as_mut(), async {
                let mut load = runtime.load_request();
                let mut image = load.get().init_executable().init_container();
                image.set_manifest(&manifest.to_bytes());
                image.set_platform("linux/arm64");
                let response = timeout(SETUP_TIMEOUT, load.send().promise)
                    .await
                    .context("Host timed out loading prepared container")?
                    .context("Host refused to load prepared container")?;
                let reply = response.get()?;
                let ww::system_capnp::load_outcome::Loaded(loaded) =
                    reply.get_outcome()?.which()?
                else {
                    bail!("expected a loaded container");
                };
                ensure!(
                    reply.has_executor()
                        && !loaded.has_source_file()
                        && loaded.get_executable_cid()? == manifest.to_bytes(),
                    "invalid container load outcome"
                );
                // Older prepared-only Hosts omit the resolved branch.
                if loaded.has_resolved_container() {
                    let resolved = loaded.get_resolved_container()?;
                    ensure!(
                        resolved.get_manifest()? == manifest.to_bytes()
                            && resolved.get_platform()?.to_str()? == native_oci::PLATFORM,
                        "resolved container differs from the prepared grant"
                    );
                }
                Ok(reply.get_executor()?)
            })
            .await
            .context("command not dispatched")?,
        };
        // The reference selects a grant. Empty argv uses the Host-approved command.
        command.argv.remove(0);
        run_selected(self.peer, executor, manifest, command, io, interrupt).await
    }

    /// Borrow the original buffer once the source reader or compiler has
    /// accepted it. Do not resolve argv[0] again or select another grant.
    pub(super) async fn run_exact(
        self,
        bytes: &[u8],
        command: RunArgs,
        io: CommandIo<'_>,
    ) -> Result<ExitCode> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= cell::sched::MAX_COMPONENT_BYTES,
            "invalid command component size"
        );
        let selected = cell::routing_key::derive(bytes);
        let mut interrupt = self.interrupt;
        let executor = match self.grant {
            Grant::Image(executor) => executor,
            Grant::Runtime(runtime) => interruptible(interrupt.as_mut(), async {
                let mut load = runtime.load_request();
                load.get().init_executable().set_bytecode(bytes);
                let response = timeout(SETUP_TIMEOUT, load.send().promise)
                    .await
                    .context("Host timed out loading command component")?
                    .context("Host refused to load command component")?;
                cell::executable::loaded_bytecode(bytes, response.get()?)
            })
            .await
            .context("command not dispatched")?,
        };
        run_selected(self.peer, executor, selected, command, io, interrupt).await
    }
}

impl<'a> Execution<'a> {
    pub(super) fn has_runtime(&self) -> bool {
        matches!(self.grant, Grant::Runtime(_))
    }

    pub(super) fn interrupt(&mut self) -> Interrupt<'_> {
        self.interrupt.as_mut()
    }

    pub(super) async fn load(
        &mut self,
        input: &Executable<'_>,
        deadline: Instant,
    ) -> Result<LoadOutcome> {
        match &self.grant {
            Grant::Runtime(runtime) => {
                load_runtime_input(runtime, input, deadline, self.interrupt.as_mut()).await
            }
            Grant::Image(_) => {
                bail!("launch denied: session lacks Runtime for immutable command search")
            }
        }
    }

    pub(super) async fn run_loaded(
        self,
        executor: executor::Client,
        selected: Cid,
        command: RunArgs,
        io: CommandIo<'_>,
    ) -> Result<ExitCode> {
        run_selected(self.peer, executor, selected, command, io, self.interrupt).await
    }

    pub(super) async fn run_immutable(
        self,
        source: &str,
        root: Cid,
        components: Vec<String>,
        mut command: RunArgs,
        io: CommandIo<'_>,
    ) -> Result<ExitCode> {
        let Execution {
            peer,
            grant,
            mut interrupt,
        } = self;
        let runtime = match grant {
            Grant::Runtime(runtime) => runtime,
            Grant::Image(_) => {
                bail!("launch denied: session lacks Runtime for immutable command source")
            }
        };
        let deadline = Instant::now() + SETUP_TIMEOUT;
        let input = if components.is_empty() {
            Executable::Cid(root)
        } else {
            Executable::Unixfs { root, components }
        };
        match load_runtime_input(&runtime, &input, deadline, interrupt.as_mut()).await? {
            LoadOutcome::Loaded {
                executor,
                bytecode_cid,
                ..
            } => run_selected(peer, executor, bytecode_cid, command, io, interrupt).await,
            LoadOutcome::Missing => bail!("UnixFS executable {source:?} is missing"),
            LoadOutcome::Directory(directory) => {
                *command.argv.first_mut().context("missing command source")? =
                    directory_argv0(source);
                let input = Executable::Unixfs {
                    root: directory,
                    components: vec![cell::resource::DIRECTORY_ENTRY.to_owned()],
                };
                match load_runtime_input(&runtime, &input, deadline, interrupt.as_mut()).await? {
                    LoadOutcome::Loaded {
                        executor,
                        bytecode_cid,
                        ..
                    } => run_selected(peer, executor, bytecode_cid, command, io, interrupt).await,
                    LoadOutcome::Missing => bail!(
                        "UnixFS directory {source:?} lacks {}",
                        cell::resource::DIRECTORY_ENTRY
                    ),
                    LoadOutcome::Directory(_) => {
                        bail!("UnixFS executable {source:?} must be a file, found a directory")
                    }
                }
            }
        }
    }
}

fn directory_argv0(source: &str) -> String {
    if source.starts_with("/ipfs/") || source.starts_with("/ipns/") {
        format!("{source}/{}", cell::resource::DIRECTORY_ENTRY)
    } else {
        format!("/ipfs/{source}/{}", cell::resource::DIRECTORY_ENTRY)
    }
}

pub(super) async fn load_runtime_input(
    runtime: &runtime::Client,
    input: &Executable<'_>,
    deadline: Instant,
    interrupt: Interrupt<'_>,
) -> Result<LoadOutcome> {
    let mut request = runtime.load_request();
    {
        let mut executable = request.get().init_executable();
        match input {
            Executable::Bytecode(bytes) => executable.set_bytecode(bytes),
            Executable::Cid(cid) => executable.set_cid(&cid.to_bytes()),
            Executable::Unixfs { root, components } => {
                let mut path = executable.init_unixfs();
                path.reborrow().set_root(&root.to_bytes());
                path.set_path(components.join("/"));
            }
        }
    }
    let response = interruptible(interrupt, async {
        timeout_at(deadline, request.send().promise)
            .await
            .context("Host timed out loading command component")?
            .context("Host refused to load command component")
    })
    .await
    .context("command not dispatched")?;
    input.read_outcome(response.get()?)
}

pub(super) async fn run_selected(
    peer: PeerId,
    executor: executor::Client,
    selected: cid::Cid,
    command: RunArgs,
    io: CommandIo<'_>,
    mut interrupt: Interrupt<'_>,
) -> Result<ExitCode> {
    let granted = interruptible(
        interrupt.as_mut(),
        executor_info(&executor, command.container),
    )
    .await
    .context("command not dispatched")?;
    ensure!(
        granted == selected,
        "launch denied: granted Executor does not match the selected executable ({selected})"
    );

    let process = spawn(peer, &executor, command, io.terminal, interrupt.as_mut()).await?;
    run_process(process, io, interrupt).await
}

async fn run_process(
    process: process::Client,
    io: CommandIo<'_>,
    interrupt: Interrupt<'_>,
) -> Result<ExitCode> {
    // The Process owns execution. Keep it through both output drains and wait.
    match interruptible(interrupt, stream_command(&process, io)).await {
        Ok(code) => Ok(code),
        Err(error) => Err(terminate(error, std::future::ready(Ok(process))).await),
    }
}

// A reply can still transfer the owning Process after interruption. Bound
// the whole drain, kill and wait together. Only wait certifies termination.
async fn terminate(
    error: anyhow::Error,
    process: impl Future<Output = Result<process::Client>>,
) -> anyhow::Error {
    let cleanup = timeout(SETUP_TIMEOUT, async {
        let process = process.await?;
        // A lost kill acknowledgement does not invalidate a live wait.
        // Keep both requests alive, even when the acknowledgement stalls.
        let kill = process.kill_request().send().promise;
        let mut wait = process.wait_request().send().promise;
        tokio::select! {
            biased;
            _ = kill => wait.await,
            status = &mut wait => status,
        }?
        .get()?;
        Ok::<_, anyhow::Error>(())
    })
    .await;
    match cleanup {
        Ok(Ok(())) => error.context("command termination confirmed"),
        _ => error.context("command cleanup unconfirmed"),
    }
}

async fn spawn(
    peer: PeerId,
    executor: &executor::Client,
    command: RunArgs,
    terminal: bool,
    mut interrupt: Interrupt<'_>,
) -> Result<process::Client> {
    let mut spawn = executor.spawn_request();
    let mut params = spawn.get();
    // Ordinary containers receive neither a bootstrap capability nor terminal
    // overrides. A Wasm child receives only peer metadata.
    if !command.container {
        let (_, epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
        params.set_membrane(authority::membrane_client(epoch, peer.to_bytes()));
    }
    params.set_pipe_stderr(true);
    // Only the client sees the final output stream. The Cell writes to a pipe.
    if terminal && !command.container {
        let no_color = !crate::color_allowed();
        let mut env = params.reborrow().init_env(1 + u32::from(no_color));
        env.set(0, "WW_STDOUT_TTY=1");
        if no_color {
            env.set(1, "NO_COLOR=1");
        }
    }
    let mut args = params.init_args(u32::try_from(command.argv.len())?);
    for (index, arg) in command.argv.into_iter().enumerate() {
        args.set(index as u32, arg);
    }
    // Check interruption before send. After send, even a lost reply cannot
    // prove the Host did not start a child. Do not pipeline program input.
    let pending = interruptible(interrupt.as_mut(), async { Ok(spawn.send().promise) })
        .await
        .context("command not dispatched")?;
    finish_spawn(async { pending.await?.get()?.get_process() }, interrupt).await
}

async fn finish_spawn(
    pending: impl Future<Output = capnp::Result<process::Client>>,
    interrupt: Interrupt<'_>,
) -> Result<process::Client> {
    let mut reply = std::pin::pin!(async {
        timeout(SETUP_TIMEOUT, pending)
            .await
            .context("Host timed out admitting command Cell")?
            .context("Host refused to spawn command Cell")
    });
    match interruptible(interrupt, async { Ok(reply.as_mut().await) }).await {
        Ok(result) => result.context("command cleanup unconfirmed"),
        Err(error) => Err(terminate(error, reply).await),
    }
}

async fn executor_info(executor: &executor::Client, container: bool) -> Result<Cid> {
    let response = timeout(
        SETUP_TIMEOUT,
        executor.executable_cid_request().send().promise,
    )
    .await
    .context("Host timed out during Executor lookup")?
    .context("cannot inspect granted Executor")?;
    let info = response.get()?;
    if container {
        #[cfg(native_cells)]
        return Ok(
            native_oci::ContainerImage::from_wire(info.get_cid()?, "linux/arm64")?.manifest(),
        );
        #[cfg(not(native_cells))]
        bail!("container execution is unavailable in this build");
    }
    let id = ipfs::cid_identity::decode_cid(info.get_cid()?)?;
    ensure!(
        cell::routing_key::is_canonical(&id),
        "invalid Wasm executable identity"
    );
    Ok(id)
}

async fn stream_command(process: &process::Client, io: CommandIo<'_>) -> Result<ExitCode> {
    let (stdin, stdout, stderr) = timeout(SETUP_TIMEOUT, async {
        tokio::try_join!(
            process.stdin_request().send().promise,
            process.stdout_request().send().promise,
            process.stderr_request().send().promise,
        )
    })
    .await
    .context("Host timed out opening command streams")?
    .context("open command streams")?;
    let input = send_input(stdin.get()?.get_stream()?, io.stdin);
    let stdout = copy_output(stdout.get()?.get_stream()?, io.stdout);
    let stderr = copy_output(stderr.get()?.get_stream()?, io.stderr);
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

async fn send_input(
    stream: byte_stream::Client,
    stdin: &mut (dyn AsyncRead + Unpin),
) -> Result<()> {
    use tokio::io::AsyncReadExt;
    // Keep the command future small inside the nested Terminal RPC scope.
    let mut buf = vec![0; CHUNK];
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

#[cfg(test)]
mod tests;

/// Talk to an independently booted, guarded disposable Host. Only the test
/// client is special. PID0, Terminal, policy, Executor and launcher are real.
#[cfg(all(test, native_cells))]
#[tokio::test]
#[ignore = "requires an isolated HOME and a guarded Host with the Alpine once profile"]
async fn prepared_single_login() -> Result<()> {
    use crate::auth_cmd::LocalHost;
    let host = LocalHost {
        port: std::env::var("WW_TEST_NATIVE_PORT")?.parse()?,
        ..Default::default()
    };
    let key = ww::keys::load(&format!("{}/.ww/identity", std::env::var("HOME")?))?;
    let owner = authority::UserId::from_public_key(&key.verifying_key())?;
    let image = native_oci::ContainerImage::from_digest(
        "sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e",
        "linux/arm64",
    )?;
    tokio::task::LocalSet::new()
        .run_until(async {
            host.with_session(tokio::signal::ctrl_c(), async move |session| {
                let Execution {
                    grant: Grant::Image(executor),
                    ..
                } = Execution::try_from(session)?
                else {
                    bail!("expected a direct grant");
                };
                ensure!(executor_info(&executor, true).await? == image.manifest());
                let mut invalid = executor.with_limits_request();
                invalid
                    .get()
                    .init_limits()
                    .init_native()
                    .init_wall_millis()
                    .set_restrict_to(0);
                ensure!(invalid.send().promise.await.is_err());
                let mut derive = executor.with_limits_request();
                derive
                    .get()
                    .init_limits()
                    .init_native()
                    .init_wall_millis()
                    .set_restrict_to(8000);
                let derived = derive.send().promise.await?.get()?.get_executor()?;
                let mut spawn = derived.spawn_request();
                spawn.get().set_pipe_stderr(true);
                let reply = spawn.send().promise.await?;
                let id = hex::encode(reply.get()?.get_instance_id()?.get_bytes()?);
                let child = reply.get()?.get_process()?;
                let alias = child.clone();
                let input = child
                    .stdin_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_stream()?;
                input.close_request().send().promise.await?;
                let (a, b) = tokio::try_join!(
                    child.wait_request().send().promise,
                    alias.wait_request().send().promise
                )?;
                ensure!(a.get()?.get_exit_code() == 23 && b.get()?.get_exit_code() == 23);
                ensure!(
                    child
                        .wait_request()
                        .send()
                        .promise
                        .await?
                        .get()?
                        .get_exit_code()
                        == 23
                );
                for grant in [&executor, &derived] {
                    let error = grant
                        .spawn_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .context("spent grant dispatched")?;
                    ensure!(
                        error.to_string().contains("allocation exhausted"),
                        "{error}"
                    );
                }
                eprintln!(
                    "owner={} instance={id} wall_millis=8000 wait=23,23,23 spent=2",
                    hex::encode(owner.to_bytes())
                );
                Ok(())
            })
            .await
        })
        .await
}
