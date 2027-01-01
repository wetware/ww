//! Disposable Host trial over the unified public Executor and private supervisor.
//! Test-only. No production issuer, environment switch or installed credential.
mod authority_job;
mod caller_loss;
mod simulated;
mod vectors;
use super::{Job, Trial, TrialImage, EVENTS};
use crate::{
    launcher::issuance::{ExecutionCeiling, ExecutionFactory},
    native_capnp::native_executor as backend,
    services::{Host, Service},
    system_capnp::{auth_policy, byte_stream, executor, membrane, process},
};
use anyhow::{bail, ensure, Context, Result};
use authority::{
    auth_capnp::{terminal, LoginStatus},
    Epoch, EpochGuard, ExecutionIssuer, RegisteredPolicy, TerminalServer, UserId,
};
use libp2p::PeerId;
use rpc::managed_rpc::{ManagedRpc, ManagedRpcSystem};
use simulated::Shutdown;
use std::{
    future::Future,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{duplex, AsyncWriteExt, DuplexStream},
    sync::watch,
    time::timeout,
};
use tokio_util::compat::TokioAsyncReadCompatExt;

const EXPORT: &str = "command.executor";
const PLATFORM: &str = "linux/arm64";
type Terminal = terminal::Client<membrane::Owned>;
struct UserSession<'a> {
    grant: membrane::graft_results::Reader<'a>,
}
fn manifest(image: TrialImage) -> Vec<u8> {
    image.job().identity().expect("pinned manifest").to_bytes()
}

const REF: &str = Trial::ALPINE.reference;
const MANIFEST: &str = Trial::ALPINE.manifest_digest;
const CONFIG: &str = Trial::ALPINE.config_digest;
const SCRIPT: &str = r#"[ "$(stat -c '%u:%g:%a' /etc/shadow)" = 0:42:640 ] && [ ! -e /proc/self/fd/3 ] && [ $(ulimit -n) = 128 ] || exit 99; printf 'out\000'; printf 'err\377' >&2; exit 23"#;
const MISSING: &str = "/bin/ww-missing-trial-executable";
const BLOCK_IO: &str = "sleep 60 & printf R >&2; wait";
const TREE: &str = "sleep 60 & printf R; wait";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    IsolationA,
    IsolationB,
    Authority,
    Cargo,
    ForcedIo,
    CallerGone,
    WrongAdapter,
    WrongIndex,
    Exit,
    Withheld,
    WrongUser,
    WrongArgs,
    WrongImage,
    Kill,
    Release,
    CleanupError,
    StartupError,
    HandoffError,
    OrphanUnconfirmed,
    CleanRefusal,
    ConflictingRefusal,
    Streams,
    NoDeadline,
    WrongPlatform,
    WrongManifest,
    WrongConfig,
    Repeat,
    InvalidLimits,
    Timeout,
}

impl Case {
    fn image(self) -> TrialImage {
        match self {
            Self::Cargo | Self::Authority => Trial::RUST_BOOKWORM,
            _ => Trial::ALPINE,
        }
    }

    fn job(self) -> Job {
        let mut job = self.image().job();
        match self {
            Self::Authority => job.limits.memory_bytes = 2304 << 20,
            Self::InvalidLimits => job.limits.pids_max = 0,
            Self::Timeout => job.limits.wall_millis = 1000,
            _ => {}
        }
        job
    }

    fn script(self) -> &'static str {
        match self {
            Self::Kill | Self::Release | Self::Timeout | Self::CallerGone | Self::ForcedIo => TREE,
            Self::Streams => BLOCK_IO,
            _ => SCRIPT,
        }
    }
}

struct Policy {
    peer: PeerId,
    owner: UserId,
    case: Case,
    _root: RootProbe,
}

struct RootProbe(Arc<AtomicBool>);

impl Drop for RootProbe {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        let verified =
            ed25519_dalek::VerifyingKey::from_bytes(p.get_verifying_key()?.try_into().unwrap())
                .unwrap();
        if UserId::from_public_key(&verified).unwrap() != self.owner {
            results.get().init_decision().set_denied(());
            return Ok(());
        }
        assert_eq!(p.has_available_runtime(), self.case == Case::Exit);
        assert!(!p.has_applications());
        let offer = p.get_execution()?;
        let mut runtime = offer.runtime_request();
        let scoped = if self.case == Case::Exit {
            let template = p.get_available_runtime()?;
            assert!(!template.has_wasm() && !template.get_acquire_containers());
            runtime.get().set_scope(template)?;
            let grant = runtime.send().promise.await?.get()?.get_runtime()?;
            assert!(grant.with_limits_request().send().promise.await.is_err());
            Some(grant)
        } else {
            runtime.get().init_scope().init_containers().set_any(());
            assert!(runtime.send().promise.await.is_err());
            None
        };
        let mut wasm = offer.executor_request();
        wasm.get().init_executable().set_bytecode(b"withheld");
        assert!(wasm.send().promise.await.is_err());
        let image = self.case.image();
        let request = |bytes: &[u8], platform: &str| {
            let mut r = offer.executor_request();
            r.get().set_single_use(self.case == Case::Authority);
            let mut c = r.get().init_executable().init_container();
            c.set_manifest(bytes);
            c.set_platform(platform);
            r
        };
        let cid = manifest(image);
        let grant = match self.case {
            Case::Withheld => None,
            Case::Exit => {
                assert!(request(&cid, PLATFORM).send().promise.await.is_err());
                None
            }
            Case::WrongImage => {
                assert!(request(&manifest(Trial::RUST_BOOKWORM), PLATFORM)
                    .send()
                    .promise
                    .await
                    .is_err());
                None
            }
            _ => {
                let reply = request(&cid, PLATFORM).send().promise.await?;
                let grant = reply.get()?.get_executor()?;
                assert!(
                    grant.executable_cid_request().send().promise.await.is_err(),
                    "pending grant active"
                );
                assert!(
                    grant.spawn_request().send().promise.await.is_err(),
                    "uncommitted dispatch"
                );
                Some(grant)
            }
        };
        let mut out = results.get().init_decision().init_granted();
        out.reborrow()
            .init_user_id()
            .set_bytes(&self.owner.to_bytes());
        out.set_session(capnp_rpc::new_client(Session(self.peer, grant, scoped)));
        Ok(())
    }
}
struct Session(
    PeerId,
    Option<executor::Client>,
    Option<crate::system_capnp::runtime::Client>,
);
impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        results.get().set_peer_id(&self.0.to_bytes());
        if let Some(runtime) = &self.2 {
            results.get().set_runtime(runtime.clone());
        }
        if let Some(executor) = &self.1 {
            let mut export = results.get().init_extras(1).get(0);
            export.set_name(EXPORT);
            export
                .init_cap()
                .set_as_capability(executor.client.hook.add_ref());
        }
        Ok(())
    }
}

enum Control {
    Guest(std::os::unix::net::UnixStream),
    Linux,
    Simulated,
}

struct Fixture<S> {
    policy: Policy,
    root_dropped: Arc<AtomicBool>,
    job: Job,
    resources: Arc<cache::HostResources>,
    supervisor: S,
    control: Control,
    terminal: tokio::net::UnixStream,
}

impl<S> Service for Fixture<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    fn run(self, mut shutdown: watch::Receiver<()>) -> Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(tokio::task::LocalSet::new().run_until(async move {
            let peer = self.policy.peer;
            let case = self.policy.case;
            let owner = self.policy.owner;
            EVENTS.replace(Default::default());
            let guard = EpochGuard::fixed(Epoch::zero());
            let (engine, _publisher) = cell::engine::runtime_engine()?;
            let factory = ExecutionFactory::new(
                false,
                guard.clone(),
                engine,
                None,
                rpc::CachePolicy::Shared,
                self.resources,
                None,
                Default::default(),
                ExecutionCeiling::default(),
            );
            assert!(factory.begin().is_err());
            let root_dropped = self.root_dropped.clone();
            let run = |allocation| async move {
                let registration = RegisteredPolicy {
                    policy: capnp_rpc::new_client(self.policy),
                    issuer: Some(Rc::new(if case == Case::Exit {
                        factory.with_native_runtime(allocation)
                    } else {
                        factory.with_native_direct(allocation)
                    })),
                };
                let terminal =
                    TerminalServer::with_registered_policy(peer, guard, registration).single_use();
                let mut server = serve(capnp_rpc::new_client(terminal), self.terminal);
                tokio::select! {
                    result = &mut server => result??,
                    _ = shutdown.changed() => server.shutdown_and_join().await??,
                }
                ensure!(
                    root_dropped.load(Ordering::SeqCst),
                    "public Host RPC root retained"
                );
                Ok(())
            };
            let stream = self.supervisor.compat();
            if let Control::Guest(control) = self.control {
                self.job
                    .run_controlled(stream, tokio::net::UnixStream::from_std(control)?, run)
                    .await?;
            } else if matches!(self.control, Control::Linux) {
                self.job.run_supervised(stream, run).await?;
            } else {
                return run(self.job.connect(stream).await?).await;
            }
            let observed = EVENTS.take();
            eprintln!("Host reservation case={case:?} {observed:?}");
            let exit = match case {
                Case::WrongUser | Case::WrongArgs | Case::WrongImage | Case::Withheld => None,
                Case::Exit | Case::CleanRefusal | Case::HandoffError => Some(23),
                Case::IsolationA | Case::IsolationB | Case::Cargo | Case::Authority => Some(0),
                _ => Some(137),
            };
            let refusals = usize::from(case == Case::CleanRefusal);
            // A failed stream handoff cleans the unpublished child before retry.
            let waits = if case == Case::HandoffError {
                2
            } else {
                usize::from(exit.is_some())
            };
            ensure!(
                observed
                    == super::Events {
                        dispatches: waits + refusals,
                        refusals,
                        waits,
                        exit,
                        closed: true
                    },
                "unexpected reservation or cleanup"
            );
            if waits > 0 {
                ensure!(
                    super::CLEANED_IDENTITY.get() == Some((owner, None)),
                    "wrong committed owner"
                );
            }
            Ok(())
        }))
    }
}

async fn exercise_client(
    client: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + 'static,
    peer: PeerId,
    key: libp2p::identity::Keypair,
    operation: impl AsyncFnOnce(UserSession<'_>) -> Result<()>,
) -> Result<()> {
    let mut vat = rpc::vat_dial::connect::<_, Terminal>(client.compat());
    let result = async {
        let mut login = vat.bootstrap.login_request();
        login
            .get()
            .set_signer(authority::user_terminal_signer(&peer, key));
        let reply = login.send().promise.await?;
        let status = reply.get()?.get_status()?;
        if status == LoginStatus::Denied {
            ensure!(!reply.get()?.has_session());
            bail!("authentication denied")
        }
        ensure!(
            status == LoginStatus::Granted,
            "unexpected login status {status:?}"
        );
        let graft = reply
            .get()?
            .get_session()?
            .graft_request()
            .send()
            .promise
            .await?;
        let grant = graft.get()?;
        ensure!(grant.get_peer_id()? == peer.to_bytes());
        operation(UserSession { grant }).await
    }
    .await;
    let cleanup = vat.driver.shutdown_and_join().await;
    cleanup??;
    result
}
fn serve(terminal: Terminal, stream: tokio::net::UnixStream) -> ManagedRpc {
    let (read, write) = futures::AsyncReadExt::split(stream.compat());
    let network = capnp_rpc::twoparty::VatNetwork::new(
        read,
        write,
        capnp_rpc::rpc_twoparty_capnp::Side::Server,
        Default::default(),
    );
    ManagedRpc::spawn(ManagedRpcSystem::new(
        Box::new(network),
        Some(terminal.client),
    ))
}

async fn checked_grant(session: &UserSession<'_>, image: TrialImage) -> Result<executor::Client> {
    let extras = session.grant.get_extras()?;
    let grant: executor::Client = if session.grant.has_runtime() {
        ensure!(extras.is_empty());
        let mut load = session.grant.get_runtime()?.load_request();
        let mut selected = load.get().init_executable().init_container();
        selected.set_manifest(&manifest(image));
        selected.set_platform(PLATFORM);
        let response = load.send().promise.await?;
        let reply = response.get()?;
        let crate::system_capnp::load_outcome::Loaded(loaded) = reply.get_outcome()?.which()?
        else {
            bail!("expected loaded container")
        };
        ensure!(!loaded.has_source_file() && loaded.get_executable_cid()? == manifest(image));
        reply.get_executor()?
    } else {
        ensure!(extras.len() == 1);
        authority::get_extra(&extras, EXPORT)?
    };
    let id = grant.executable_cid_request().send().promise.await?;
    ensure!(
        id.get()?.get_cid()? == manifest(image),
        "wrong executable identity"
    );
    Ok(grant)
}
async fn launch(executor: &executor::Client, script: &str) -> capnp::Result<process::Client> {
    let mut spawn = executor.spawn_request();
    spawn.get().set_pipe_stderr(true);
    let mut args = spawn.get().init_args(3);
    args.set(0, "/bin/sh");
    args.set(1, "-c");
    args.set(2, script);
    let reply = spawn.send().promise.await?;
    let result = reply.get()?;
    let id = rpc::CellInstanceId::from_bytes(result.get_instance_id()?.get_bytes()?)
        .map_err(super::failed)?;
    eprintln!("instance={:02x?}", id.as_bytes());
    result.get_process()
}
async fn close_streams(child: &process::Client) -> Result<()> {
    let stderr = child
        .stderr_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let mut ready = stderr.read_request();
    ready.get().set_max_bytes(1);
    ensure!(ready.send().promise.await?.get()?.get_data()? == b"R");
    let stdin = child
        .stdin_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let stdout = child
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let read = || {
        let mut req = stdout.read_request();
        req.get().set_max_bytes(1);
        req.send().promise
    };
    let mut pending = read();
    let mut write = stdin.write_request();
    write.get().set_data(&vec![1; 512 * 1024]);
    let mut blocked = write.send().promise;
    ensure!(timeout(Duration::from_millis(40), &mut pending)
        .await
        .is_err());
    ensure!(timeout(Duration::from_millis(40), &mut blocked)
        .await
        .is_err());
    timeout(Duration::from_secs(2), async {
        for _ in 0..2 {
            stdout.close_request().send().promise.await?;
            stdin.close_request().send().promise.await?;
        }
        ensure!(pending.await?.get()?.get_data()?.is_empty());
        ensure!(read().await?.get()?.get_data()?.is_empty());
        ensure!(blocked.await.is_err());
        for data in [b"".as_slice(), b"x"] {
            let mut write = stdin.write_request();
            write.get().set_data(data);
            ensure!(write.send().promise.await.is_err());
        }
        anyhow::Ok(())
    })
    .await
    .context("close blocked behind pending I/O")??;
    child.kill_request().send().promise.await?;
    ensure!(
        child
            .wait_request()
            .send()
            .promise
            .await?
            .get()?
            .get_exit_code()
            == 137
    );
    Ok(())
}

async fn collect(child: &process::Client, input: &[u8]) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let (stdin, stdout, stderr) = tokio::try_join!(
        child.stdin_request().send().promise,
        child.stdout_request().send().promise,
        child.stderr_request().send().promise
    )?;
    let writer = stdin.get()?.get_stream()?;
    let send = async {
        if !input.is_empty() {
            let mut write = writer.write_request();
            write.get().set_data(input);
            write.send().promise.await?;
        }
        writer.close_request().send().promise.await?;
        anyhow::Ok(())
    };
    let wait = async {
        anyhow::Ok(
            child
                .wait_request()
                .send()
                .promise
                .await?
                .get()?
                .get_exit_code(),
        )
    };
    let ((), code, out, err) = tokio::try_join!(
        send,
        wait,
        authority_job::drain(stdout.get()?.get_stream()?),
        authority_job::drain(stderr.get()?.get_stream()?)
    )?;
    Ok((code, out, err))
}

async fn cargo_continuity(session: UserSession<'_>) -> Result<()> {
    let executor = checked_grant(&session, Trial::RUST_BOOKWORM).await?;
    let child = launch(&executor, include_str!("driver/offline.sh")).await?;
    let out = child
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let mut read = out.read_request();
    read.get().set_max_bytes(1);
    ensure!(
        read.send().promise.await?.get()?.get_data()? == b"R",
        "cold build or test failed"
    );
    eprintln!("cold Compiling 42, offline tests passed");
    let alias = child.clone();
    drop(child);
    let (code, stdout, stderr) = collect(&alias, b"edit\n").await?;
    eprintln!(
        "{}{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    ensure!(code == 0 && stdout == b"unchanged Fresh 42\nedited Compiling 43\n");
    ensure!(
        alias
            .wait_request()
            .send()
            .promise
            .await?
            .get()?
            .get_exit_code()
            == 0
    );
    Ok(())
}

async fn isolation(grant: &executor::Client, case: Case) -> Result<()> {
    let label = if case == Case::IsolationA {
        "isolation-a"
    } else {
        "isolation-b"
    };
    let script = format!(
        r#"set -eu
cd /work
test ! -e .ww-v5-marker
test ! -L .ww-v5-marker
/bin/sh -ec 'printf %s {label} > .ww-v5-marker'
printf R
read -r action
test "$action" = check
/bin/sh -ec 'test "$(cat .ww-v5-marker)" = {label}; printf "%s\n" {label}'
"#
    );
    let child = launch(grant, &script).await?;
    let stdout = child
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let mut read = stdout.read_request();
    read.get().set_max_bytes(1);
    ensure!(
        read.send().promise.await?.get()?.get_data()? == b"R",
        "marker already exists or writer failed"
    );
    let (code, out, err) = collect(&child, b"check\n").await?;
    ensure!(code == 0 && out == format!("{label}\n").as_bytes() && err.is_empty());
    eprintln!("{label} marker absent on entry, writer and reader agreed");
    Ok(())
}
async fn exercise(case: Case, session: UserSession<'_>) -> Result<()> {
    if case == Case::Cargo {
        return cargo_continuity(session).await;
    }
    if matches!(case, Case::WrongImage | Case::Withheld) {
        ensure!(session.grant.get_extras()?.is_empty());
        return Ok(());
    }
    let executor = checked_grant(&session, case.image()).await?;
    if matches!(case, Case::IsolationA | Case::IsolationB) {
        return isolation(&executor, case).await;
    }
    if case == Case::WrongArgs {
        let mut bad = executor.spawn_request();
        bad.get().init_args(1).set(0, "relative");
        let err = bad
            .send()
            .promise
            .await
            .err()
            .context("relative path accepted")?;
        ensure!(err.to_string().contains("native launch denied"));
        return Ok(());
    }
    let start = Instant::now();
    if matches!(case, Case::HandoffError | Case::OrphanUnconfirmed) {
        let error = launch(&executor, SCRIPT)
            .await
            .err()
            .context("unexpected Process")?;
        ensure!(error.to_string().contains("stdin unavailable"));
        let next = launch(&executor, SCRIPT).await;
        if case == Case::HandoffError {
            ensure!(
                next?
                    .wait_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_exit_code()
                    == 23
            );
        } else {
            ensure!(next
                .err()
                .context("uncertain slot reused")?
                .to_string()
                .contains("capacity exhausted"));
        }
        return Ok(());
    }
    if matches!(
        case,
        Case::StartupError | Case::Streams | Case::CleanRefusal | Case::ConflictingRefusal
    ) {
        if case == Case::Streams {
            return close_streams(&launch(&executor, BLOCK_IO).await?).await;
        }
        if case == Case::CleanRefusal {
            let mut restrict = executor.with_limits_request();
            restrict.get().set_single_use(true);
            let once = restrict.send().promise.await?.get()?.get_executor()?;
            let mut missing = once.spawn_request();
            missing.get().set_pipe_stderr(true);
            missing.get().init_args(1).set(0, MISSING);
            let error = missing
                .send()
                .promise
                .await
                .err()
                .context("unexpected Process")?;
            ensure!(
                error.to_string().contains("supervisor refused startup")
                    && !error.to_string().contains("private diagnostics")
            );
            ensure!(launch(&once, SCRIPT)
                .await
                .err()
                .context("failed dispatch restored single-use authority")?
                .to_string()
                .contains("allocation exhausted"));
            let child = launch(&executor, SCRIPT).await?;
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
            return Ok(());
        }
        let reason = if case == Case::StartupError {
            "startup outcome unknown"
        } else {
            "ambiguous native spawn result"
        };
        for reason in [reason, "capacity exhausted"] {
            let error = launch(&executor, SCRIPT)
                .await
                .err()
                .context("unexpected Process")?;
            ensure!(error.to_string().contains(reason), "{error}");
        }
        return Ok(());
    }
    if case == Case::Repeat {
        let mut invalid = executor.with_limits_request();
        invalid
            .get()
            .init_limits()
            .init_native()
            .init_wall_millis()
            .set_restrict_to(0);
        ensure!(invalid.send().promise.await.is_err());
        let mut once = executor.with_limits_request();
        once.get().set_single_use(true);
        let once = once.send().promise.await?.get()?.get_executor()?;
        let derived = once
            .with_limits_request()
            .send()
            .promise
            .await?
            .get()?
            .get_executor()?;
        let mut invalid = derived.spawn_request();
        invalid.get().set_membrane(authority::membrane_client(
            watch::channel(Epoch::zero()).1,
            b"ordinary",
        ));
        ensure!(invalid.send().promise.await.is_err());
        for grant in [&derived, &executor, &executor] {
            let process = launch(grant, SCRIPT).await?;
            ensure!(
                process
                    .wait_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_exit_code()
                    == 23
            );
            ensure!(launch(&once, SCRIPT)
                .await
                .err()
                .context("spent grant dispatched")?
                .to_string()
                .contains("allocation exhausted"));
        }
        return Ok(());
    }
    if matches!(case, Case::Kill | Case::Release | Case::Timeout) {
        let child = launch(&executor, TREE).await?;
        assert!(launch(&executor.clone(), TREE).await.is_err());
        let stream = child
            .stdout_request()
            .send()
            .promise
            .await?
            .get()?
            .get_stream()?;
        let mut read = stream.read_request();
        read.get().set_max_bytes(1);
        assert_eq!(read.send().promise.await?.get()?.get_data()?, b"R");
        eprintln!("{case:?} ready after {:?}", start.elapsed());
        // Verify the live tree stays pending while the caller retains ownership.
        ensure!(timeout(
            Duration::from_millis(75),
            child.wait_request().send().promise
        )
        .await
        .is_err());
        let first = child.wait_request().send().promise;
        let second = child.wait_request().send().promise;
        drop(child.wait_request().send().promise);
        if case == Case::Kill {
            child.kill_request().send().promise.await?;
            assert_eq!(
                child
                    .wait_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_exit_code(),
                137
            );
        }
        if case == Case::Timeout {
            // Keep the owner alive until the supervisor enforces its wall limit.
            let started = Instant::now();
            let code = timeout(Duration::from_secs(4), first)
                .await??
                .get()?
                .get_exit_code();
            ensure!(
                code == 137 && started.elapsed() >= Duration::from_millis(300),
                "unexpected timeout outcome"
            );
            return Ok(());
        }
        drop(child);
        // The ten-second wall limit must not mask failed kill or release.
        timeout(Duration::from_secs(4), async {
            for wait in [first, second] {
                assert_eq!(wait.await?.get()?.get_exit_code(), 137);
            }
            capnp::Result::Ok(())
        })
        .await??;
        eprintln!("{case:?} cleanup after {:?}", start.elapsed());
        return Ok(());
    }
    let child = launch(&executor, SCRIPT).await?;
    let result = collect(&child, b"").await;
    if case == Case::CleanupError {
        ensure!(format!("{:#}", result.unwrap_err()).contains("lifecycle owner lost"));
        return Ok(());
    }
    let (code, out, err) = result?;
    ensure!(case == Case::Exit && code == 23 && out == b"out\0" && err == b"err\xff");
    eprintln!("Alpine /etc/shadow 0:42:640, binary stdout/stderr and exit 23 verified");
    Ok(())
}
async fn trial(
    case: Case,
    supervisor: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
    control: Control,
    workload: Option<authority_job::Workload>,
) -> Result<()> {
    ensure!(
        workload.is_some() == (case == Case::Authority),
        "authority fixture mismatch"
    );
    let mut job = case.job();
    if case == Case::Exit {
        job.default_argv = vec!["/bin/sh".into(), "-c".into(), SCRIPT.into()];
        job.fixed_command = true;
    }
    if let Some(workload) = &workload {
        job.default_argv = vec!["/bin/sh".into(), "-ec".into(), workload.entry.clone()];
        job.fixed_command = true;
    }
    let root_dropped = Arc::new(AtomicBool::new(false));
    let identity = crate::keys::generate()?;
    let mut owner = UserId::from_public_key(&identity.verifying_key())?;
    let key = crate::keys::to_libp2p(&identity)?;
    let mut peer = key.public().to_peer_id();
    let (client, terminal) = tokio::net::UnixStream::pair()?;
    let (victim, client) = if case == Case::ForcedIo {
        let v = caller_loss::Caller::start(client).await?;
        owner = v.owner;
        peer = v.peer;
        (Some(v), None)
    } else {
        (None, Some(client))
    };
    let (fs, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::new(128, 65, 64)?,
    )?;
    let mut host = Host::new(resources.clone(), fs);
    host.try_spawn(
        "native-test",
        Fixture {
            policy: Policy {
                peer,
                owner: if case == Case::WrongUser {
                    UserId::from_public_key(&crate::keys::generate()?.verifying_key())?
                } else {
                    owner
                },
                case,
                _root: RootProbe(root_dropped.clone()),
            },
            root_dropped,
            resources,
            terminal,
            supervisor,
            control,
            job,
        },
    )?;
    let result = if let Some(victim) = victim {
        victim.kill_pending().await
    } else if case == Case::CallerGone {
        caller_loss::disconnect(client.unwrap(), peer, key).await
    } else {
        exercise_client(client.unwrap(), peer, key, async |session| match workload {
            Some(workload) => workload.run(session).await,
            None => exercise(case, session).await,
        })
        .await
    };
    let exit = host.next_service_exit().await.unwrap();
    host.shutdown_with_result().await?;
    let rejection = match case {
        Case::WrongAdapter
        | Case::WrongIndex
        | Case::NoDeadline
        | Case::WrongPlatform
        | Case::WrongManifest
        | Case::WrongConfig => Some("native supervisor does not match approved profile"),
        Case::InvalidLimits => Some("Failed: invalid native ceilings"),
        _ => None,
    };
    if let Some(expected) = rejection {
        ensure!(
            result.is_err() && exit.error.as_deref() == Some(expected),
            "unexpected admission result: {exit:?}"
        );
        return Ok(());
    }
    ensure!(exit.error.is_none(), "Host failed: {exit:?}");
    if case == Case::WrongUser {
        ensure!(format!("{:#}", result.unwrap_err()).contains("authentication denied"));
        return Ok(());
    }
    result
}

/// Connect only to a trusted launcher in a private directory. Each invocation
/// consumes a fresh connection. The launcher independently audits teardown.
#[tokio::test]
#[ignore = "requires a private supervisor socket, adapter pin and case"]
async fn native_cell_linux_supervisor() -> Result<()> {
    eprintln!("private v5 Host revision={}", env!("WW_BUILD_GIT_SHA"));
    let case = match std::env::var("WW_TEST_NATIVE_CASE")?.as_str() {
        "isolation-a" => Case::IsolationA,
        "isolation-b" => Case::IsolationB,
        "authority" => Case::Authority,
        "cargo" => Case::Cargo,
        "forced-io" => Case::ForcedIo,
        "caller-gone" => Case::CallerGone,
        "exit" => Case::Exit,
        "timeout" => Case::Timeout,
        "streams" => Case::Streams,
        "clean-refusal" => Case::CleanRefusal,
        "release" => Case::Release,
        "kill" => Case::Kill,
        "wrong-user" => Case::WrongUser,
        "wrong-args" => Case::WrongArgs,
        "wrong-image" => Case::WrongImage,
        "withheld" => Case::Withheld,
        _ => bail!("unsupported native test case"),
    };
    let image = case.image();
    let adapter_sha256 = std::env::var("WW_TEST_NATIVE_ADAPTER_SHA256")?;
    ensure!(
        adapter_sha256 == Trial::ADAPTER_SHA256,
        "unapproved native trial adapter"
    );
    let supervisor_sha256 = std::env::var("WW_TEST_NATIVE_SUPERVISOR_SHA256")?;
    trial_pin("supervisor", &supervisor_sha256)?;
    let workload = if case == Case::Authority {
        Some(authority_job::Workload::load()?)
    } else {
        None
    };
    let started = Instant::now();
    verify_store(image, std::env::var("WW_TEST_NATIVE_STORE_TAR")?)?;
    eprintln!(
        "verified {} bytes in {:?}",
        image.store_bytes,
        started.elapsed()
    );
    let socket = std::path::PathBuf::from(std::env::var("WW_TEST_NATIVE_SOCKET")?);
    let control = if std::env::var("WW_TEST_NATIVE_LINUX").as_deref() == Ok("1") {
        ensure!(std::env::var_os("WW_TEST_NATIVE_CONTROL").is_none());
        Trial::check_sockets(vec![socket.clone()])?;
        None
    } else {
        let control = std::path::PathBuf::from(std::env::var("WW_TEST_NATIVE_CONTROL")?);
        Trial::check_sockets(vec![socket.clone(), control.clone()])?;
        Some(control)
    };
    eprintln!("case={case:?} supervisor={supervisor_sha256} adapter={adapter_sha256} store={} manifest={} platform={PLATFORM} limits={:?}", image.store_sha256,image.manifest_digest,case.job().limits);
    let socket = tokio::net::UnixStream::connect(socket).await?;
    let control = match control {
        Some(path) => Control::Guest(tokio::net::UnixStream::connect(path).await?.into_std()?),
        None => Control::Linux,
    };
    timeout(
        Duration::from_secs(if matches!(case, Case::Cargo | Case::Authority) {
            139
        } else {
            65
        }),
        tokio::task::LocalSet::new().run_until(trial(case, socket, control, workload)),
    )
    .await?
}

fn trial_pin(name: &str, value: &str) -> Result<()> {
    ensure!(super::sha256(value), "unapproved native trial {name}");
    Ok(())
}

#[test]
fn trial_pin_accepts_any_current_sha256_and_rejects_malformed() -> Result<()> {
    trial_pin("supervisor", &"a".repeat(64))?;
    assert!(trial_pin("supervisor", &"A".repeat(64)).is_err());
    assert!(trial_pin("supervisor", &"a".repeat(63)).is_err());
    Ok(())
}

// Bound host-side input even if a staged file changes. The relay owns an
// independent wall deadline and VM limits spanning preparation and teardown.
fn verify_store(image: TrialImage, path: String) -> Result<()> {
    use ring::digest::{Context, SHA256};
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() == image.store_bytes,
        "unexpected native store size"
    );
    // The launcher readiness budget includes hashing the 1.48 GB Rust
    // archive. Use the optimized SHA-256 implementation even in debug tests.
    let mut digest = Context::new(&SHA256);
    let mut reader = file.take(image.store_bytes + 1);
    let mut buf = vec![0; 128 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    ensure!(
        reader.limit() == 1 && hex::encode(digest.finish().as_ref()) == image.store_sha256,
        "unapproved native trial store"
    );
    Ok(())
}
