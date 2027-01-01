//! Native Executor Cap'n Proto server and supervisor startup.

use crate::container::{create_container, Limits, RootMount, SpecConfig};
use crate::diagnostics::{Sink, Trigger};
use crate::process::{
    spawn_cleanup, spawn_reaper, PidRegistry, ProcessImpl, ProcessRegistry, ProcessShared,
};
use crate::stream::{AsyncPipe, ByteStreamImpl, StreamMode};
use crate::{archive::Store, image, linux};
use anyhow::{anyhow, bail, Context, Result};
use capnp::capability::Promise;
use capnp_rpc::rpc_twoparty_capnp::Side;
use capnp_rpc::twoparty::VatNetwork;
use native_runtime::{native_capnp, system_capnp};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

pub struct ExecutorRuntime {
    pub image: image::ImageMetadata,
    sink: Sink,
    pub archive: Store,
    pub state_dir: PathBuf,
    pub containers_root: PathBuf,
    pub bundles_root: PathBuf,
    pub shim_dir: PathBuf,
    pub cell_sha256: String,
    pub devnull: OwnedFd,
    pub host_uid: u32,
    pub host_gid: u32,
    pub cgroup_base: String,
    pub pids: PidRegistry,
    pub processes: ProcessRegistry,
    // A create without a returned handle cannot prove that init was reaped.
    // Keep its identity for shutdown and refuse further work.
    creating: RefCell<Option<String>>,
    starting: Cell<bool>,
    counter: Cell<u64>,
}

struct Starting<'a>(&'a Cell<bool>);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

struct Fd3Guard {
    devnull: RawFd,
}

impl Drop for Fd3Guard {
    fn drop(&mut self) {
        unsafe {
            libc::dup2(self.devnull, 3);
        }
    }
}

struct AbortOnDrop {
    shared: Option<Rc<ProcessShared>>,
}

impl AbortOnDrop {
    fn new(shared: Rc<ProcessShared>) -> Self {
        Self {
            shared: Some(shared),
        }
    }

    fn disarm(&mut self) {
        self.shared.take();
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            shared.request_kill(Trigger::StartupCancelled);
        }
    }
}

fn pipe_pair() -> Result<(OwnedFd, OwnedFd)> {
    // A socket-to-pipe splice in the workload can hold a pipe lock across
    // a blocking read and stall even a nonblocking supervisor read. Use
    // one-way socketpairs so the reactor can still drive the wall deadline.
    let (reader, writer) = std::os::unix::net::UnixStream::pair()?;
    reader.shutdown(std::net::Shutdown::Write)?;
    writer.shutdown(std::net::Shutdown::Read)?;
    Ok((reader.into(), writer.into()))
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut file = fs::File::open("/dev/urandom").context("open /dev/urandom")?;
    let mut bytes = [0u8; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn validate_limits(limits: &Limits) -> Result<()> {
    anyhow::ensure!(
        (1..=i64::MAX as u64).contains(&limits.memory_bytes)
            && (1..=i64::MAX as u64).contains(&limits.pids_max)
            && (1000..=i64::MAX as u64).contains(&limits.cpu_quota_micros)
            && (1000..=1_000_000).contains(&limits.cpu_period_micros)
            && (32..=1_048_576).contains(&limits.nofile)
            && (1..=86_400_000).contains(&limits.wall_millis),
        "missing or unsupported native resource limit"
    );
    Ok(())
}

fn prepare_targets(root: &std::path::Path) -> Result<()> {
    // Never follow an image symlink while preparing mount targets.
    for target in [
        "dev",
        "opt",
        "proc",
        "sys",
        "tmp",
        "dev/pts",
        "dev/shm",
        "dev/mqueue",
        "opt/ww",
        "work",
    ] {
        let path = root.join(target);
        match fs::symlink_metadata(&path) {
            Ok(m) => anyhow::ensure!(m.is_dir(), "invalid runtime target {target}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(path)?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn workload_env(overrides: Vec<String>) -> Result<Vec<String>> {
    let mut keys = std::collections::HashSet::new();
    for entry in &overrides {
        let (key, _) = entry.split_once('=').context("expected KEY=VALUE")?;
        anyhow::ensure!(
            !key.is_empty() && !entry.contains('\0') && keys.insert(key),
            "invalid or duplicate environment name"
        );
    }
    let path = keys.contains("PATH");
    let mut env = overrides;
    if !path {
        env.push("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    }
    Ok(env)
}

async fn wait_finished(shared: &ProcessShared, timeout: Duration) -> Option<Result<i32, String>> {
    let mut rx = shared.finish_rx.clone();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let value = rx.borrow().clone();
        if value.is_some() {
            return value;
        }
        match tokio::time::timeout_at(deadline, rx.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return None,
            Err(_) => return None,
        }
    }
}

// Only the adapter writes to this socket. A ready marker followed by EOF
// indicates CLOEXEC. An exec that returns instead reports its errno.
async fn adapter_exec(socket: std::os::unix::net::UnixStream) -> Result<()> {
    use tokio::io::AsyncReadExt;
    socket.set_nonblocking(true)?;
    let mut status = tokio::net::UnixStream::from_std(socket)?;
    let marker = status
        .read_u8()
        .await
        .context("adapter did not reach exec")?;
    anyhow::ensure!(marker == b'R', "invalid adapter status");
    let mut errno = [0; 4];
    if status.read(&mut errno[..1]).await? == 0 {
        return Ok(());
    }
    status
        .read_exact(&mut errno[1..])
        .await
        .context("truncated adapter status")?;
    Err(std::io::Error::from_raw_os_error(i32::from_le_bytes(errno))).context("adapter exec")
}

impl ExecutorRuntime {
    fn idle(&self) -> bool {
        !self.starting.get()
            && self.creating.borrow().is_none()
            && self.processes.borrow().is_empty()
            && self.pids.borrow().is_empty()
    }

    pub async fn spawn(
        self: &Rc<Self>,
        args: Vec<String>,
        env: Vec<String>,
        cwd: String,
        limits: Limits,
        pipe_stderr: bool,
    ) -> Result<(system_capnp::process::Client, Vec<u8>)> {
        validate_limits(&limits)?;
        anyhow::ensure!(self.idle(), "supervisor busy or cleanup unverified");
        anyhow::ensure!(
            args.first().is_some_and(|s| s.starts_with('/')),
            "absolute command required"
        );
        anyhow::ensure!(
            !args.iter().any(|arg| arg.contains('\0')),
            "argument contains NUL"
        );
        let mut env = env;
        if let Some(defaults) = self.image.config["Env"].as_array() {
            for value in defaults {
                let entry = value.as_str().context("invalid image Env")?;
                let (key, _) = entry.split_once('=').context("invalid image variable")?;
                if !env
                    .iter()
                    .any(|e| e.split_once('=').is_some_and(|(k, _)| k == key))
                {
                    env.push(entry.to_owned());
                }
            }
        }
        let merged_env = workload_env(env)?;
        let cwd = if cwd.is_empty() { "/".to_owned() } else { cwd };
        anyhow::ensure!(
            cwd.starts_with('/') && !cwd.split('/').any(|p| p == ".."),
            "invalid working directory"
        );
        let mut cell_args = vec!["/opt/ww/cell".to_string()];
        let command = cell_args.len();
        cell_args.extend(args);
        let counter = self.counter.get();
        self.counter.set(counter + 1);
        let container_id = format!("wwc-{}-{counter}", std::process::id());
        let instance_id = random_bytes::<32>()?;
        let instance_hex = hex::encode(instance_id);

        // A fast exit can complete cleanup before the handshake future
        // resumes. Hold admission through the entire spawn response.
        self.starting.set(true);
        let _starting = Starting(&self.starting);
        let (socket, child) = std::os::unix::net::UnixStream::pair()?;
        socket.shutdown(std::net::Shutdown::Write)?;
        // SAFETY: fd 3 is reserved by run_serve. No yield until restoration.
        if unsafe { libc::dup2(child.as_raw_fd(), 3) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let guard = Fd3Guard {
            devnull: self.devnull.as_raw_fd(),
        };
        drop(child);

        let (child_stdin, sup_stdin_write) = pipe_pair()?;
        let (sup_stdout_read, child_stdout) = pipe_pair()?;
        let (sup_stderr_read, child_stderr) = pipe_pair()?;

        self.creating.replace(Some(container_id.clone()));
        let base = self.state_dir.join("overlays").join(&container_id);
        let overlay = {
            let store = &self.archive;
            let mount = RootMount::private_tmpfs(base)?;
            let prepared = store
                .populate(mount.merged(), prepare_targets)
                .and_then(|()| image::check_command(mount.merged(), &cell_args[command], &cwd));
            if let Err(err) = prepared {
                mount.cleanup()?;
                self.creating.take();
                return Err(err);
            }
            mount
        };
        let cgroups_path = if self.cgroup_base == "/" {
            format!("/{container_id}")
        } else {
            format!(
                "{}/{}",
                self.cgroup_base.trim_end_matches('/'),
                container_id
            )
        };
        let cfg = SpecConfig {
            rootfs: overlay.merged().to_path_buf(),
            args: cell_args,
            env: merged_env,
            cwd,
            host_uid: self.host_uid,
            host_gid: self.host_gid,
            limits,
            adapter_dir: self.shim_dir.clone(),
            cgroups_path: cgroups_path.clone(),
        };
        let container_result = create_container(
            &container_id,
            &self.containers_root,
            &self.bundles_root.join(&container_id),
            &cfg,
            [child_stdin, child_stdout, child_stderr],
            overlay,
        );
        drop(guard);
        let handle = container_result?;
        let shared = ProcessShared::new(
            instance_hex.clone(),
            handle,
            cfg.limits.wall_millis,
            self.sink,
        );
        self.pids.borrow_mut().insert(shared.pid, shared.clone());
        self.processes
            .borrow_mut()
            .insert(instance_hex.clone(), shared.clone());
        // From here the independent cleanup task owns every exit path,
        // including failure after Youki has notified init and RPC cancellation.
        self.creating.take();
        spawn_cleanup(shared.clone(), self.processes.clone());
        let mut abort_guard = AbortOnDrop::new(shared.clone());

        let setup = async {
            linux::verify_cgroup(&cgroups_path, &cfg.limits, shared.pid)?;
            shared.start()?;
            tokio::time::timeout_at(shared.deadline(), adapter_exec(socket))
                .await
                .context("adapter startup timed out")??;
            let stdin_client: system_capnp::byte_stream::Client = capnp_rpc::new_client(
                ByteStreamImpl::new(AsyncPipe::new(sup_stdin_write)?, StreamMode::WriteOnly),
            );
            let stdout_client: system_capnp::byte_stream::Client = capnp_rpc::new_client(
                ByteStreamImpl::new(AsyncPipe::new(sup_stdout_read)?, StreamMode::ReadOnly),
            );
            let stderr_client: system_capnp::byte_stream::Client = if pipe_stderr {
                capnp_rpc::new_client(ByteStreamImpl::new(
                    AsyncPipe::new(sup_stderr_read)?,
                    StreamMode::ReadOnly,
                ))
            } else {
                // Host metadata drain: read and discard bounded stderr bytes.
                let pipe = AsyncPipe::new(sup_stderr_read)?;
                tokio::task::spawn_local(async move {
                    let mut buffer = [0u8; 8192];
                    loop {
                        match pipe.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                });
                capnp_rpc::new_client(ByteStreamImpl::eof_read_only())
            };

            let process_impl =
                ProcessImpl::new(stdin_client, stdout_client, stderr_client, shared.clone());
            let process_client: system_capnp::process::Client = capnp_rpc::new_client(process_impl);
            Ok::<_, anyhow::Error>(process_client)
        }
        .await;

        match setup {
            Ok(process_client) => {
                abort_guard.disarm();
                Ok((process_client, instance_id.to_vec()))
            }
            Err(err) => {
                shared.request_kill(Trigger::StartupFailure);
                let finish = wait_finished(&shared, Duration::from_secs(8)).await;
                Err(match finish {
                    Some(Err(cleanup_err)) => {
                        anyhow!("{err:#}; cleanup: {cleanup_err}")
                    }
                    Some(Ok(_)) => err,
                    None => err.context("cleanup still unverified"),
                })
            }
        }
    }
}

pub struct NativeExecutorImpl {
    runtime: Rc<ExecutorRuntime>,
}

fn text_list_to_vec(reader: capnp::text_list::Reader<'_>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for item in reader.iter() {
        out.push(item?.to_str()?.to_string());
    }
    Ok(out)
}

impl native_capnp::native_executor::Server for NativeExecutorImpl {
    fn spawn(
        self: capnp::capability::Rc<Self>,
        params: native_capnp::native_executor::SpawnParams,
        mut results: native_capnp::native_executor::SpawnResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        let runtime = self.runtime.clone();
        Promise::from_future(async move {
            let reader = params.get()?;
            let args = text_list_to_vec(reader.get_args()?)
                .map_err(|e| capnp::Error::failed(format!("{e:#}")))?;
            let env = text_list_to_vec(reader.get_env()?)
                .map_err(|e| capnp::Error::failed(format!("{e:#}")))?;
            let cwd = reader.get_cwd()?.to_str()?.to_string();
            if reader.has_membrane() {
                return Err(capnp::Error::failed(
                    "Membrane does not match bootstrap profile".into(),
                ));
            }
            let limits_reader = reader.get_limits()?;
            let limits = Limits {
                memory_bytes: limits_reader.get_memory_bytes(),
                pids_max: limits_reader.get_pids_max(),
                cpu_quota_micros: limits_reader.get_cpu_quota_micros(),
                cpu_period_micros: limits_reader.get_cpu_period_micros(),
                nofile: limits_reader.get_nofile(),
                wall_millis: limits_reader.get_wall_millis(),
            };
            // A wire path is never a workspace grant. A future mount must
            // come from the supervisor's held, quota-backed lease table.
            let accepts_refusal = reader.get_accept_clean_refusal();
            let reply = if !reader.get_binds()?.is_empty() {
                Err(anyhow!("workspace lease required"))
            } else {
                runtime
                    .spawn(args, env, cwd, limits, reader.get_pipe_stderr())
                    .await
            };
            match reply {
                Ok((process, instance_id)) => {
                    results.get().set_process(process);
                    results.get().init_instance_id().set_bytes(&instance_id);
                }
                Err(err) if accepts_refusal && runtime.idle() => {
                    results
                        .get()
                        .init_clean_refusal()
                        .set_reason(format!("{err:#}"));
                }
                Err(err) => return Err(capnp::Error::failed(format!("{err:#}"))),
            }
            Ok(())
        })
    }

    fn image(
        self: capnp::capability::Rc<Self>,
        _params: native_capnp::native_executor::ImageParams,
        mut results: native_capnp::native_executor::ImageResults,
    ) -> impl std::future::Future<Output = Result<(), capnp::Error>> + 'static {
        {
            let mut r = results.get();
            r.set_digest(&self.runtime.image.index_digest);
            r.set_rootfs(self.runtime.image.rootfs.to_string_lossy());
            r.set_platform(&self.runtime.image.platform);
            r.set_manifest_digest(&self.runtime.image.manifest_digest);
            r.set_config_digest(&self.runtime.image.config_digest);
            r.set_supports_wall_limit(true);
            r.set_cell_sha256(&self.runtime.cell_sha256);
        }
        Promise::ok(())
    }
}

fn dup_high(fd: RawFd, min: i32) -> Result<i32> {
    let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, min) };
    if dup < 0 {
        bail!(
            "fcntl(F_DUPFD_CLOEXEC): {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(dup)
}

pub fn sha256_file_hex(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 128 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

pub struct ServeConfig {
    pub store: PathBuf,
    pub diagnostic_stdout: bool,
    pub store_pin: String,
    pub image_ref: String,
    pub cell_binary: PathBuf,
    pub state_dir: PathBuf,
    pub fd: RawFd,
    pub cgroup_base: String,
    pub vsock_port: Option<u32>,
    pub poweroff_on_exit: bool,
}

#[repr(C)]
struct SockaddrVm {
    svm_family: u16,
    svm_reserved1: u16,
    svm_port: u32,
    svm_cid: u32,
    svm_flags: u8,
    svm_zero: [u8; 3],
}

fn accept_vsock(port: u32) -> Result<RawFd> {
    const AF_VSOCK: i32 = 40;
    const VMADDR_CID_ANY: u32 = 0xFFFF_FFFF;
    let fd = unsafe { libc::socket(AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        bail!(
            "AF_VSOCK socket failed: {}; use inherited --fd if the guest kernel or launcher provides one",
            std::io::Error::last_os_error()
        );
    }
    let addr = SockaddrVm {
        svm_family: AF_VSOCK as u16,
        svm_reserved1: 0,
        svm_port: port,
        svm_cid: VMADDR_CID_ANY,
        svm_flags: 0,
        svm_zero: [0; 3],
    };
    if unsafe {
        libc::bind(
            fd,
            &addr as *const SockaddrVm as *const libc::sockaddr,
            std::mem::size_of::<SockaddrVm>() as libc::socklen_t,
        )
    } < 0
    {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        bail!("bind AF_VSOCK port {port}: {err}");
    }
    if unsafe { libc::listen(fd, 1) } != 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        bail!("listen AF_VSOCK port {port}: {err}");
    }
    let accepted = unsafe {
        libc::accept4(
            fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC,
        )
    };
    let err = std::io::Error::last_os_error();
    unsafe { libc::close(fd) };
    if accepted < 0 {
        bail!("accept AF_VSOCK port {port}: {err}");
    }
    Ok(accepted)
}

pub fn run_serve(cfg: ServeConfig) -> Result<()> {
    linux::ensure_pid1_mounts()?;
    let cgroup_base = linux::resolve_cgroup_base(&cfg.cgroup_base)?;
    let guest = cfg.vsock_port.is_some();
    linux::require_mapped_parent(guest)?;
    linux::enter_supervisor_namespaces()?;
    linux::validate_cgroup_base(&cgroup_base)?;
    let connection_fd = if let Some(port) = cfg.vsock_port {
        accept_vsock(port)?
    } else {
        if unsafe { libc::fcntl(cfg.fd, libc::F_GETFD) } < 0 {
            bail!(
                "inherited bootstrap fd {} is not open: {}",
                cfg.fd,
                std::io::Error::last_os_error()
            );
        }
        cfg.fd
    };
    let devnull_file = fs::File::open("/dev/null").context("open /dev/null")?;
    let devnull_high = dup_high(devnull_file.as_raw_fd(), 20)?;
    drop(devnull_file);
    let inherited_high = dup_high(connection_fd, 20)
        .with_context(|| format!("duplicate bootstrap fd {connection_fd}"))?;
    if inherited_high != connection_fd {
        unsafe {
            libc::close(connection_fd);
        }
    }
    if unsafe { libc::dup2(devnull_high, 3) } < 0 {
        bail!("reserve fd 3: {}", std::io::Error::last_os_error());
    }
    let devnull = unsafe { OwnedFd::from_raw_fd(devnull_high) };
    let std_stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(inherited_high) };
    std_stream.set_nonblocking(true)?;
    let state_dir = cfg.state_dir;
    if !state_dir.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(&state_dir)?;
    }
    let state = fs::symlink_metadata(&state_dir)?;
    anyhow::ensure!(
        state.is_dir()
            && state.uid() == unsafe { libc::geteuid() }
            && state.mode() & 0o777 == 0o700
            && fs::read_dir(&state_dir)?.next().transpose()?.is_none(),
        "expected new private empty state directory"
    );
    let state_dir = state_dir.canonicalize()?;
    let (archive, image) = Store::open(&cfg.store, &cfg.store_pin, &cfg.image_ref, guest)
        .inspect_err(|err| {
            // PID 1 cannot just exit. No RPC has been served yet.
            // The launcher sees a stop before readiness as a failure.
            if cfg.poweroff_on_exit {
                eprintln!("ww-native-supervisor: archive rejected: {err:#}");
                poweroff_guest();
            }
        })?;
    let shim_dir = state_dir.join("adapter");
    fs::create_dir(&shim_dir)?;
    let shim_path = shim_dir.join("cell");
    fs::copy(&cfg.cell_binary, &shim_path)?;
    fs::set_permissions(&shim_path, fs::Permissions::from_mode(0o555))?;
    let (cell_sha256, _) = sha256_file_hex(&shim_path)?;
    let containers_root = state_dir.join("containers");
    let bundles_root = state_dir.join("bundles");
    fs::create_dir_all(&containers_root)?;
    fs::create_dir_all(&bundles_root)?;
    fs::create_dir(state_dir.join("overlays"))?;
    let runtime = Rc::new(ExecutorRuntime {
        sink: if guest {
            Sink::Guest
        } else if cfg.diagnostic_stdout {
            Sink::Datagram
        } else {
            Sink::Disabled
        },
        image,
        archive,
        state_dir: state_dir.clone(),
        containers_root,
        bundles_root,
        shim_dir,
        cell_sha256,
        devnull,
        host_uid: unsafe { libc::geteuid() },
        host_gid: unsafe { libc::getegid() },
        cgroup_base,
        pids: Rc::new(RefCell::new(HashMap::new())),
        processes: Rc::new(RefCell::new(HashMap::new())),
        creating: RefCell::new(None),
        starting: Cell::new(false),
        counter: Cell::new(0),
    });

    let tokio_runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build current-thread tokio runtime")?;
    let local = tokio::task::LocalSet::new();
    tokio_runtime.block_on(local.run_until(async move {
        let tokio_stream = tokio::net::UnixStream::from_std(std_stream)
            .context("register inherited RPC socket")?;
        let (reader, writer) = tokio::io::split(tokio_stream);
        let rpc_network = VatNetwork::new(
            reader.compat(),
            writer.compat_write(),
            Side::Server,
            Default::default(),
        );
        let executor_client: native_capnp::native_executor::Client =
            capnp_rpc::new_client(NativeExecutorImpl {
                runtime: runtime.clone(),
            });
        let rpc_system =
            crate::managed::rpc_system(Box::new(rpc_network), Some(executor_client.client));
        let _reaper = spawn_reaper(runtime.pids.clone());
        let mut rpc = crate::managed::ManagedRpc::spawn(rpc_system);
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        let mut rpc_outcome = None;
        let stop = tokio::select! {
            result = &mut rpc => {
                rpc_outcome = Some(result);
                Trigger::Disconnect
            }
            _ = sigterm.recv() => {
                eprintln!("ww-native-supervisor: SIGTERM received");
                Trigger::Shutdown
            }
            _ = sigint.recv() => {
                eprintln!("ww-native-supervisor: SIGINT received");
                Trigger::Shutdown
            }
        };
        let live: Vec<Rc<ProcessShared>> = runtime.processes.borrow().values().cloned().collect();
        for shared in &live {
            shared.request_kill(stop);
        }
        if rpc_outcome.is_none() {
            rpc_outcome = Some(rpc.shutdown_and_join().await);
        }
        let rpc_terminalized = match rpc_outcome {
            Some(Ok(inner)) => {
                if let Err(error) = inner {
                    eprintln!("ww-native-supervisor: RPC disconnect error: {error}");
                }
                true
            }
            Some(Err(error)) => {
                eprintln!("ww-native-supervisor: RPC worker failed to join: {error}");
                false
            }
            None => false,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut failed = !rpc_terminalized;
        for shared in &live {
            let mut rx = shared.finish_rx.clone();
            loop {
                if rx.borrow().is_some() {
                    break;
                }
                match tokio::time::timeout_at(deadline, rx.changed()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => break,
                    Err(_) => {
                        eprintln!(
                            "ww-native-supervisor: timeout waiting for cleanup of {}",
                            shared.container_id
                        );
                        break;
                    }
                }
            }
            failed |= !matches!(&*rx.borrow(), Some(Ok(_)));
        }
        if let Some(id) = runtime.creating.borrow().as_ref() {
            bail!("unverified partial initialization of {id}");
        }
        anyhow::ensure!(
            !failed && runtime.processes.borrow().is_empty() && runtime.pids.borrow().is_empty(),
            "unverified cleanup during shutdown"
        );
        for name in ["containers", "bundles", "overlays"] {
            let path = state_dir.join(name);
            if path.try_exists()? {
                fs::remove_dir(path)?;
            }
        }
        fs::remove_file(state_dir.join("adapter/cell"))?;
        fs::remove_dir(state_dir.join("adapter"))?;
        Ok::<_, anyhow::Error>(())
    }))?;
    if cfg.poweroff_on_exit {
        poweroff_guest();
    }
    Ok(())
}

fn poweroff_guest() {
    if std::process::id() == 1 {
        // SAFETY: only PID 1 in an explicitly configured disposable guest
        // calls this after verified cleanup or before admitting any RPC.
        unsafe {
            libc::sync();
            let rc = libc::reboot(libc::LINUX_REBOOT_CMD_POWER_OFF);
            if rc != 0 {
                eprintln!(
                    "ww-native-supervisor: poweroff failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }
}
