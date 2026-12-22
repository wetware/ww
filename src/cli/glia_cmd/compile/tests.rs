//! The in-process Terminal controls the retirement watch. The installed
//! owner test inspects the actual policy over a pinned loopback connection.
use super::super::output::AcceptedArtifact;
use super::*;
use crate::{
    auth_cmd::tests::{exercise_client, serve},
    installation::startup,
};
use authority::{Epoch, RegisteredPolicy, TerminalServer, UserId};
use libp2p::PeerId;
use tokio::sync::watch;
use ww::{
    cell::{image::GuestTarget, mount::Mount},
    launcher::issuance::{ExecutionCeiling, ExecutionFactory},
    services::{CompilationService, Service},
};

// Match deployment::Retirement. Epoch invalidation takes the write lock
// before the final sender can disappear, including on early test failure.
struct EpochOwner(watch::Sender<Epoch>);
impl Drop for EpochOwner {
    fn drop(&mut self) {
        self.0.send_modify(|epoch| {
            epoch.seq += 1;
            epoch.root = None;
        });
    }
}

struct Policy(SourcePolicy, PeerId);
struct Session(PeerId, executor::Client);

impl auth_policy::Server for Policy {
    async fn authorize(
        self: Rc<Self>,
        p: auth_policy::AuthorizeParams,
        mut r: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let bound = self
            .0
            .bind(p.get()?)
            .await
            .map_err(|e| capnp::Error::failed(format!("{e:#}")))?;
        assert!(
            bound.bytecode_cid_request().send().promise.await.is_err(),
            "grant active before commitment"
        );
        let user = UserId::from_public_key(&self.0.recipient).unwrap();
        let mut grant = r.get().init_decision().init_granted();
        grant.reborrow().init_user_id().set_bytes(&user.to_bytes());
        grant.set_session(capnp_rpc::new_client(Session(self.1, bound)));
        Ok(())
    }
}
impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut r: membrane::GraftResults,
    ) -> capnp::Result<()> {
        r.get().set_peer_id(&self.0.to_bytes());
        let mut item = r.get().init_extras(1).get(0);
        item.set_name(GRANT);
        item.init_cap()
            .set_as_capability(self.1.client.clone().hook);
        Ok(())
    }
}

#[tokio::test]
async fn no_compilation_from_ambient_or_program_authority() -> Result<()> {
    // Check the CLI registration expression without opening a session.
    let _registration = |host, args| super::super::dispatch::source(host, args, source);
    use capnp::traits::ImbueMut;
    let mut table = Vec::new();
    let mut msg = capnp::message::Builder::new_default();
    let mut grant = msg.init_root::<membrane::graft_results::Builder>();
    grant.imbue_mut(&mut table);
    struct Unused;
    impl ww::system_capnp::runtime::Server for Unused {}
    grant.set_runtime(capnp_rpc::new_client(Unused));
    grant
        .reborrow()
        .init_extras(1)
        .get(0)
        .set_name("command.executor");
    let report = source(
        grant.into_reader(),
        vec![],
        std::pin::pin!(std::future::pending()),
    )
    .await;
    assert!(report.result.is_err());
    assert_eq!(report.cleanup, Cleanup::NotDispatched);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable signed installation, independent keyring, expected descriptor and isolated Kubo"]
async fn installed_source_terminal() -> Result<()> {
    let descriptor = std::env::var("WW_TEST_GLIA_DESCRIPTOR")?.parse()?;
    let client = ipfs::HttpClient::new(std::env::var("IPFS_API")?);
    let home = dirs::home_dir().unwrap();
    let mount = Mount {
        source: home.join(".ww/fhs").to_string_lossy().into_owned(),
        target: GuestTarget::root(),
    };
    let (fs, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::default(),
    )?;
    let (scope, owner, finalizer, _) = resources.try_filesystem_scope()?;
    let tx = resources.try_foreground_transaction(resources.try_logical_io()?, &[&scope])?;
    let (_keep, mut cancel) = watch::channel(false);
    let boot = ipfs::BootClient::one_attempt(client.clone(), Duration::from_secs(30));
    let (resolved, evidence) =
        startup::resolve(&[mount], true, &boot, &tx, false, &mut cancel).await?;
    let root =
        ww::image::compose_root(None, resolved.mounts.first(), &[], &boot, &mut cancel).await?;
    drop((tx, scope, owner));
    finalizer.run().await?;
    let (epochs, receiver) = watch::channel(Epoch {
        seq: 0,
        root: Some(root),
        head: vec![],
    });
    let epochs = EpochOwner(epochs);
    let installed = Installed::new(
        evidence.context("no signed capture")?,
        receiver.clone(),
        client,
    );
    let guard = EpochGuard {
        issued_seq: 0,
        receiver,
    };
    let key = ww::keys::generate()?;
    let recipient = key.verifying_key();
    let key = ww::keys::to_libp2p(&key)?;
    let peer = key.public().to_peer_id();
    let (stop, shutdown) = watch::channel(());
    let pool = ww::services::ExecutorPool::new(1, shutdown.clone(), resources.clone());
    let (compiler, request_rx) = tokio::sync::mpsc::channel(4);
    let worker =
        tokio::task::spawn_blocking(move || CompilationService { request_rx }.run(shutdown));
    let allowed = std::env::var("WW_TEST_GLIA_IMAGES")?
        .split(',')
        .map(str::parse)
        .collect::<Result<Vec<Cid>, _>>()?;
    assert_eq!(allowed.len(), 3);
    let issuer = ExecutionFactory::new(
        false,
        guard.clone(),
        pool.runtime_engine(),
        Some(compiler),
        rpc::CachePolicy::Isolated,
        resources.clone(),
        None,
        Default::default(),
        ExecutionCeiling::images(allowed, Default::default()),
    );
    let policy = SourcePolicy {
        installed: Arc::new(installed),
        guard: guard.clone(),
        descriptor,
        root,
        recipient,
    };
    let registration = RegisteredPolicy {
        policy: capnp_rpc::new_client(Policy(policy, peer)),
        issuer: Some(Rc::new(issuer)),
    };
    let terminal = TerminalServer::with_registered_policy(peer, guard, registration).single_use();
    let (client, stream) = tokio::io::duplex(8192);
    let host = tokio::task::LocalSet::new();
    let server = {
        let _enter = host.enter();
        serve(capnp_rpc::new_client(terminal), stream)
    };
    let task = tokio::task::spawn_blocking(move || {
        tokio::runtime::Handle::current().block_on(tokio::task::LocalSet::new().run_until(
            exercise_client(
                client,
                peer,
                key,
                std::future::pending(),
                async |mut session| {
                    assert!(!session.grant.has_runtime());
                    assert_eq!(session.grant.get_extras()?.len(), 1);
                    let input =
                        include_bytes!("../../../../tests/glia/conformance/m1/unit-main.glia");
                    let report =
                        source(session.grant, input.to_vec(), session.interrupt.as_mut()).await;
                    eprintln!(
                        "source exit={:?} cleanup={:?} diagnostic bytes={}",
                        report.exit,
                        report.cleanup,
                        report.diagnostics.len()
                    );
                    let bytes = report.result?.into_bytes();
                    assert_eq!((report.exit, report.cleanup), (Some(0), Cleanup::Confirmed));
                    assert!(wasmparser::Parser::is_component(&bytes));
                    use wasmparser::WasmFeatures as Features;
                    wasmparser::Validator::new_with_features(
                        Features::WASM3
                            | Features::COMPONENT_MODEL
                            | Features::CM_ASYNC
                            | Features::CM_ASYNC_STACKFUL
                            | Features::CM_THREADING,
                    )
                    .validate_all(&bytes)?;
                    eprintln!(
                        "accepted {} bytes {}",
                        bytes.len(),
                        cell::routing_key::derive(&bytes)
                    );
                    let bad = source(
                        session.grant,
                        b"let main = (".to_vec(),
                        session.interrupt.as_mut(),
                    )
                    .await;
                    eprintln!(
                        "negative exit={:?} cleanup={:?} diagnostic bytes={}",
                        bad.exit,
                        bad.cleanup,
                        bad.diagnostics.len()
                    );
                    assert!(bad.result.is_err() && !bad.diagnostics.is_empty());
                    assert_eq!(bad.cleanup, Cleanup::Confirmed);
                    let cancelled = source(
                        session.grant,
                        input.to_vec(),
                        std::pin::pin!(std::future::ready(Ok(()))),
                    )
                    .await;
                    assert!(cancelled.result.is_err());
                    assert_eq!(cancelled.cleanup, Cleanup::NotDispatched);
                    let bound: executor::Client =
                        authority::get_extra(&session.grant.get_extras()?, GRANT)?;
                    let launch = || {
                        let mut q = bound.spawn_request();
                        q.get().set_pipe_stderr(true);
                        let mut argv = q.get().init_args(2);
                        argv.set(0, "command-driver");
                        argv.set(1, "source");
                        q
                    };
                    let mut wrong = launch();
                    wrong.get().get_args()?.set(1, "core");
                    assert!(wrong.send().promise.await.is_err());
                    // Hold stdin open. Cleanup must not require input or a free slot.
                    let stalled = launch().send().promise.await?.get()?.get_process()?;
                    assert!(launch().send().promise.await.is_err());
                    let wait = stalled.wait_request().send().promise;
                    stalled.kill_request().send().promise.await?;
                    assert_ne!(wait.await?.get()?.get_exit_code(), 0);
                    assert_eq!(binding::LAUNCHES.available_permits(), 3);
                    eprintln!("blocked input cancelled, wait confirmed, capacity restored");
                    let _pending = launch().send().promise.await?.get()?.get_process()?;
                    drop(epochs);
                    let stale =
                        source(session.grant, input.to_vec(), session.interrupt.as_mut()).await;
                    assert!(stale.result.is_err());
                    Ok(())
                },
            ),
        ))
    });
    let (result, closed) = host.run_until(async { tokio::join!(task, server) }).await;
    closed??;
    host.await;
    assert_eq!(binding::LAUNCHES.available_permits(), 3);
    drop(stop);
    worker.await??;
    drop(pool);
    fs.shutdown().await?;
    result?
}

/// Inspect a real installed policy over the pinned loopback Terminal. The
/// disposable owner identity comes from HOME, independently of the listener.
#[tokio::test]
#[ignore = "requires disposable owner HOME, WW_TEST_GLIA_PORT, WW_TEST_GLIA_ALLOWED and WW_TEST_GLIA_IMAGES"]
async fn installed_owner_grant() -> Result<()> {
    use clap::Parser;

    #[derive(Parser)]
    struct Args {
        #[command(flatten)]
        host: crate::auth_cmd::LocalHost,
    }
    let port = std::env::var("WW_TEST_GLIA_PORT")?;
    let allowed = match std::env::var("WW_TEST_GLIA_ALLOWED")?.as_str() {
        "0" => false,
        "1" => true,
        _ => anyhow::bail!("expected 0 or 1"),
    };
    let args = Args::try_parse_from(["check", "--port", &port])?;
    args.host
        .with_session(std::future::pending(), async |session| {
            let grant = session.grant;
            assert!(grant.has_stat());
            assert!(!grant.has_runtime() && !grant.has_identity() && !grant.has_authority());
            assert!(!grant.has_network() && !grant.has_routing());
            let extras = grant.get_extras()?;
            assert_eq!(extras.len(), u32::from(allowed));
            assert!(authority::get_extra::<executor::Client>(&extras, "command.executor").is_err());
            if !allowed {
                return Ok(());
            }
            let bound: executor::Client = authority::get_extra(&extras, GRANT)?;
            let identity = bound.bytecode_cid_request().send().promise.await?;
            let expected = std::env::var("WW_TEST_GLIA_IMAGES")?;
            assert_eq!(
                identity.get()?.get_cid()?.to_str()?,
                expected.split(',').next().unwrap()
            );
            let spawn = || {
                let mut request = bound.spawn_request();
                request.get().set_pipe_stderr(true);
                let mut argv = request.get().init_args(2);
                argv.set(0, "command-driver");
                argv.set(1, "source");
                request
            };
            let mut wrong = spawn();
            wrong.get().get_args()?.set(1, "core");
            assert!(wrong.send().promise.await.is_err());
            let blocked = spawn().send().promise.await?.get()?.get_process()?;
            assert!(spawn().send().promise.await.is_err());
            let wait = blocked.wait_request().send().promise;
            blocked.kill_request().send().promise.await?;
            assert_ne!(wait.await?.get()?.get_exit_code(), 0);
            Ok(())
        })
        .await
}

/// Exercise the installed Host with an independently authorized, immutable
/// echo command. Never select a tool grant or request Runtime.load here.
#[tokio::test]
#[ignore = "requires disposable owner HOME, WW_TEST_GLIA_PORT and WW_TEST_GLIA_ECHO"]
async fn installed_echo() -> Result<()> {
    use clap::Parser;

    #[derive(Parser)]
    struct Args {
        #[command(flatten)]
        host: crate::auth_cmd::LocalHost,
    }
    let port = std::env::var("WW_TEST_GLIA_PORT")?;
    let bytes = std::fs::read(std::env::var("WW_TEST_GLIA_ECHO")?)?;
    assert_eq!(bytes.len(), 2364);
    let selected = cell::routing_key::derive(&bytes);
    for input in [0x00, 0xff] {
        let args = Args::try_parse_from(["check", "--port", &port])?;
        args.host.with_session(std::future::pending(), async |session| {
            let grant = session.grant;
            assert!(grant.has_stat() && !grant.has_runtime());
            let extras = grant.get_extras()?;
            let command: executor::Client = authority::get_extra(&extras, "command.executor")?;
            let info = command.bytecode_cid_request().send().promise.await?;
            let info = info.get()?;
            assert_eq!(info.get_cid()?.to_str()?, selected.to_string());
            assert!(info.get_supports_piped_stderr());
            let (_, epoch) = watch::channel(Epoch::zero());
            let mut spawn = command.spawn_request();
            spawn.get().set_membrane(authority::membrane_client(epoch, session.peer.to_bytes()));
            spawn.get().set_pipe_stderr(true);
            spawn.get().init_args(1).set(0, "hello.wasm");
            let reply = spawn.send().promise.await?;
            let process = reply.get()?.get_process()?;
            // No pipelined input. The first write is after owning Process handoff.
            let mut stderr = Vec::new();
            let (exit, stdout) = transfer(&process, &[input], &mut stderr).await?;
            assert_eq!(exit, 0);
            assert!(stderr.is_empty());
            assert_eq!(stdout, [input]);
            eprintln!("installed {selected} after spawn {input:02x} -> {input:02x}, stderr empty, wait {exit}");
            Ok(())
        }).await?;
    }
    Ok(())
}
