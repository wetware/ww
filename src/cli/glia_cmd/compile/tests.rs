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
use std::cell::{Cell, RefCell};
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

struct Policy(VerifyingKey, PeerId);
struct Session(PeerId, executor::Client);

impl auth_policy::Server for Policy {
    async fn authorize(
        self: Rc<Self>,
        p: auth_policy::AuthorizeParams,
        mut r: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let params = p.get()?;
        assert_eq!(params.get_verifying_key()?, self.0.as_bytes());
        let bound: executor::Client = authority::get_extra(&params.get_applications()?, GRANT)?;
        assert!(
            bound.executable_cid_request().send().promise.await.is_err(),
            "grant active before commitment"
        );
        let user = UserId::from_public_key(&self.0).unwrap();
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
    let Err(error) = report.result else {
        panic!("expected a denial without the installed source grant");
    };
    // The client cannot attribute the withheld grant to a missing tool or an
    // owner policy from the session alone, so it reports the absence, not a
    // cause. Distinguishing the causes needs issuer-side support.
    assert!(
        error
            .to_string()
            .contains("session lacks installed source grant"),
        "{error:#}"
    );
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
    let installed = Arc::new(Installed::new(
        evidence.context("no signed capture")?,
        receiver.clone(),
        client,
    ));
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
    assert_eq!(installed.descriptor(), descriptor);
    for issued_seq in [0, 1] {
        if issued_seq != 0 {
            // The retiring Terminal invalidated its grant and unrooted the
            // deployment. Re-establish the signed root before a fresh login.
            assert_eq!(epochs.borrow().seq, issued_seq);
            assert!(epochs.borrow().root.is_none());
            epochs.send_modify(|current| current.root = Some(root));
        }
        let guard = EpochGuard {
            issued_seq,
            receiver: receiver.clone(),
        };
        let epochs = EpochOwner(epochs.clone());
        let key = key.clone();
        let issuer = ExecutionFactory::new(
            false,
            guard.clone(),
            pool.runtime_engine(),
            Some(compiler.clone()),
            rpc::CachePolicy::Isolated,
            resources.clone(),
            None,
            Default::default(),
            ExecutionCeiling::images(allowed.iter().copied(), Default::default()),
        );
        let issuer = issuer.with_applications(Some(policy::applications::provider(
            installed.clone(),
            recipient,
            None,
            None,
        )));
        let registration = RegisteredPolicy {
            policy: capnp_rpc::new_client(Policy(recipient, peer)),
            issuer: Some(Rc::new(issuer)),
        };
        let terminal =
            TerminalServer::with_registered_policy(peer, guard, registration).single_use();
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
                        wrong.get().get_args()?.set(1, "wat");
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
                        // A busy launch pool cannot account for this denial.
                        let error = bound
                            .executable_cid_request()
                            .send()
                            .promise
                            .await
                            .err()
                            .context("retired compiler still reports its identity")?;
                        assert_eq!(
                            authority::call_failure_code(&error),
                            Some(authority::CallFailureCode::StaleEpoch)
                        );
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
        result??;
    }
    drop(compiler);
    drop(stop);
    worker.await??;
    drop(pool);
    fs.shutdown().await?;
    Ok(())
}

fn installed_host() -> Result<crate::auth_cmd::LocalHost> {
    use clap::Parser;

    #[derive(Parser)]
    struct Args {
        #[command(flatten)]
        host: crate::auth_cmd::LocalHost,
    }
    let port = std::env::var("WW_TEST_GLIA_PORT")?;
    Ok(Args::try_parse_from(["check", "--port", &port])?.host)
}

/// Inspect a real installed policy over the pinned loopback Terminal. The
/// disposable owner identity comes from HOME, independently of the listener.
#[tokio::test]
#[ignore = "requires disposable owner HOME, WW_TEST_GLIA_PORT, WW_TEST_GLIA_ALLOWED and WW_TEST_GLIA_IMAGES"]
async fn installed_owner_grant() -> Result<()> {
    let allowed = match std::env::var("WW_TEST_GLIA_ALLOWED")?.as_str() {
        "0" => false,
        "1" => true,
        _ => anyhow::bail!("expected 0 or 1"),
    };
    installed_host()?
        .with_session(std::future::pending(), async |session| {
            let grant = session.grant;
            assert!(grant.has_stat());
            assert!(!grant.has_runtime() && !grant.has_identity() && !grant.has_authority());
            assert!(!grant.has_network() && !grant.has_routing());
            let extras = grant.get_extras()?;
            assert_eq!(extras.len(), if allowed { 2 } else { 0 });
            assert!(authority::get_extra::<executor::Client>(&extras, "command.executor").is_err());
            if !allowed {
                return Ok(());
            }
            let bound: executor::Client = authority::get_extra(&extras, GRANT)?;
            let wat: executor::Client = authority::get_extra(&extras, WAT_GRANT)?;
            let identity = bound.executable_cid_request().send().promise.await?;
            let wat_identity = wat.executable_cid_request().send().promise.await?;
            let expected = std::env::var("WW_TEST_GLIA_IMAGES")?;
            let driver = expected
                .split(',')
                .next()
                .unwrap()
                .parse::<Cid>()?
                .to_bytes();
            assert_eq!(identity.get()?.get_cid()?, driver);
            assert_eq!(wat_identity.get()?.get_cid()?, driver);
            let spawn = || {
                let mut request = bound.spawn_request();
                request.get().set_pipe_stderr(true);
                let mut argv = request.get().init_args(2);
                argv.set(0, "command-driver");
                argv.set(1, "source");
                request
            };
            let mut wrong = spawn();
            wrong.get().get_args()?.set(1, "wat");
            assert!(wrong.send().promise.await.is_err());
            let mut wrong_wat = wat.spawn_request();
            wrong_wat.get().set_pipe_stderr(true);
            let mut argv = wrong_wat.get().init_args(2);
            argv.set(0, "command-driver");
            argv.set(1, "source");
            assert!(wrong_wat.send().promise.await.is_err());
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
#[ignore = "requires build pin WW_GLIA_PROGRAM_CID, disposable owner HOME, WW_TEST_GLIA_PORT and WW_TEST_GLIA_ECHO"]
async fn installed_echo() -> Result<()> {
    let bytes = std::fs::read(std::env::var("WW_TEST_GLIA_ECHO")?)?;
    let selected = cell::routing_key::derive(&bytes);
    assert_eq!(
        selected.to_string(),
        option_env!("WW_GLIA_PROGRAM_CID").context("build with the fixed echo CID")?
    );
    for input in [0x00, 0xff] {
        installed_host()?.with_session(std::future::pending(), async |session| {
            let grant = session.grant;
            assert!(grant.has_stat() && !grant.has_runtime());
            let extras = grant.get_extras()?;
            let command: executor::Client = authority::get_extra(&extras, "command.executor")?;
            let info = command.executable_cid_request().send().promise.await?;
            let info = info.get()?;
            assert_eq!(info.get_cid()?, selected.to_bytes());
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

/// Check the actual owner grant without implementing a shell client.
/// The shell client owns the frame and interrupt protocol.
#[tokio::test]
#[ignore = "requires disposable owner HOME, WW_TEST_GLIA_PORT and WW_TEST_GLIA_SHELL"]
async fn installed_shell() -> Result<()> {
    let expected = std::env::var("WW_TEST_GLIA_SHELL")?;
    installed_host()?
        .with_session(std::future::pending(), async |session| {
            let grant = session.grant;
            assert!(grant.has_stat() && !grant.has_runtime());
            let extras = grant.get_extras()?;
            let shell = authority::get_extra::<executor::Client>(&extras, "glia.shell");
            if expected == "denied" {
                assert!(shell.is_err());
                return Ok(());
            }
            let shell = shell?;
            let reply = shell.executable_cid_request().send().promise.await?;
            let id = reply.get()?;
            assert_eq!(id.get_cid()?, expected.parse::<Cid>()?.to_bytes());
            assert!(shell.with_limits_request().send().promise.await.is_err());
            for case in 0..4 {
                let mut denied = shell.spawn_request();
                denied.get().set_pipe_stderr(true);
                match case {
                    0 => denied.get().set_pipe_stderr(false),
                    1 => denied.get().init_args(1).set(0, "source"),
                    2 => denied.get().init_env(1).set(0, "A=B"),
                    _ => denied.get().set_membrane(authority::membrane_client(
                        watch::channel(Epoch::zero()).1,
                        session.peer.to_bytes(),
                    )),
                }
                assert!(denied.send().promise.await.is_err(), "accepted case {case}");
            }

            let mut launch = shell.spawn_request();
            launch.get().set_pipe_stderr(true);
            let process = launch.send().promise.await?.get()?.get_process()?;
            let wait = process.wait_request().send().promise;
            let bootstrap = process.bootstrap_request().send().promise.await?;
            let control: ww::system_capnp::byte_stream::Client =
                bootstrap.get()?.get_cap().get_as_capability()?;
            // No active ticket. An arbitrary interrupt cannot be acknowledged.
            let mut write = control.write_request();
            write.get().set_data(&[0; 16]);
            assert!(write.send().promise.await.is_err());
            process.kill_request().send().promise.await?;
            assert_ne!(wait.await?.get()?.get_exit_code(), 0);
            Ok(())
        })
        .await
}

/// Exercise the development owner-run profile on the real installed Host.
/// Neither input requires a program pin or a pre-provisioned program block.
#[tokio::test]
#[ignore = "requires disposable owner HOME, WW_TEST_GLIA_PORT and WW_TEST_GLIA_ECHO_SOURCE"]
async fn installed_accepted_program() -> Result<()> {
    let echo = std::fs::read_to_string(std::env::var("WW_TEST_GLIA_ECHO_SOURCE")?)?;
    let edited = echo.replace(
        "perform IO::write_byte b",
        "let _ = perform IO::write_byte b in perform IO::write_byte b",
    );
    assert_ne!(echo, edited);
    let echo = echo.as_bytes();
    let edited = edited.as_bytes();
    let mut identities = Vec::new();
    for (program, other, stdin, expected) in [
        (echo, edited, &[0xff][..], &[0xff][..]),
        (edited, echo, &b"Q"[..], &b"QQ"[..]),
    ] {
        let id = installed_host()?
            .with_session(std::future::pending(), async |session| {
                check_permission(session, program, other, stdin, expected).await
            })
            .await?;
        identities.push(id);
    }
    assert_ne!(identities[0], identities[1]);
    Ok(())
}

#[tokio::test]
async fn broken_source_grant_preserves_bounded_error_over_rpc() -> Result<()> {
    let key = ww::keys::generate()?;
    let recipient = key.verifying_key();
    let peer_key = ww::keys::to_libp2p(&key)?;
    let peer = peer_key.public().to_peer_id();
    let cause = super::admission::AdmissionCause::ToolAbsent(super::admission::ToolRole::Assembler);
    let expected = super::admission::message(cause);
    let broken = super::admission::broken_source(cause);
    let shell: executor::Client = capnp_rpc::new_client(StaticExecutor);
    let delegator: executor::Client = capnp_rpc::new_client(ForwardingExecutor);
    let session: membrane::Client = capnp_rpc::new_client(StaticSession {
        peer,
        grants: vec![
            ("glia.shell", shell),
            ("delegator", delegator),
            (GRANT, broken),
        ],
    });
    let policy: auth_policy::Client = capnp_rpc::new_client(StaticPolicy { recipient, session });
    let root = cell::routing_key::derive(b"root");
    let (epochs, receiver) = watch::channel(Epoch {
        seq: 0,
        head: vec![],
        root: Some(root),
    });
    let guard = EpochGuard {
        issued_seq: 0,
        receiver,
    };
    let registration = RegisteredPolicy {
        policy,
        issuer: None,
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
                peer_key,
                std::future::pending(),
                async |mut session| {
                    let extras = session.grant.get_extras()?;
                    assert_eq!(extras.len(), 3);
                    let shell: executor::Client = authority::get_extra(&extras, "glia.shell")?;
                    let info = shell.executable_cid_request().send().promise.await?;
                    assert_eq!(
                        info.get()?.get_cid()?,
                        cell::routing_key::derive(b"static-shell").to_bytes()
                    );

                    // Delegation: pass a broken capability as an argument over
                    // another RPC hop and have that server invoke it.
                    let forwarder: executor::Client = authority::get_extra(&extras, "delegator")?;
                    let forwarded = capnp_rpc::new_future_client::<membrane::Client>(
                        std::future::ready(Err(capnp::Error::failed(expected.clone()))),
                    );
                    let mut request = forwarder.spawn_request();
                    request.get().set_membrane(forwarded);
                    let delegated = request
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("expected error")
                        .to_string();
                    assert!(delegated.contains(&expected), "{delegated}");

                    let broken: executor::Client = authority::get_extra(&extras, GRANT)?;
                    // A broken reference can still report "resolved" successfully.
                    broken.client.when_resolved().await?;
                    let first = broken
                        .executable_cid_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("expected error")
                        .to_string();
                    let second = broken
                        .executable_cid_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("expected error")
                        .to_string();
                    assert!(first.contains(&expected), "{first}");
                    assert_eq!(first, second, "repeated call changed the error");

                    let pipeline = broken
                        .spawn_request()
                        .send()
                        .pipeline
                        .get_process()
                        .wait_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("expected error")
                        .to_string();
                    assert!(pipeline.contains(&expected), "{pipeline}");

                    let report = source(
                        session.grant,
                        b"let main () =".to_vec(),
                        session.interrupt.as_mut(),
                    )
                    .await;
                    assert_eq!(report.cleanup, Cleanup::Unconfirmed);
                    assert_eq!(report.exit, None);
                    assert_eq!(report.stage, super::super::dispatch::UNCONFIRMED_DRIVER);
                    assert!(report.diagnostics.is_empty());
                    let error = report.result.err().expect("expected error");
                    assert_eq!(format!("{error:#}"), expected);

                    let cancelled = source(
                        session.grant,
                        b"let main () =".to_vec(),
                        std::pin::pin!(std::future::ready(Ok(()))),
                    )
                    .await;
                    assert_eq!(cancelled.cleanup, Cleanup::NotDispatched);
                    assert_eq!(cancelled.stage, super::super::dispatch::BEFORE_DRIVER);
                    assert!(cancelled
                        .result
                        .err()
                        .expect("expected error")
                        .to_string()
                        .contains("compilation interrupted"));

                    // Retirement replaces the admission diagnostic with the
                    // session guard's stale-epoch denial; no process lifecycle
                    // is established.
                    epochs.send_replace(Epoch {
                        seq: 1,
                        head: vec![],
                        root: Some(root),
                    });
                    let retired = source(
                        session.grant,
                        b"let main () =".to_vec(),
                        session.interrupt.as_mut(),
                    )
                    .await;
                    assert_eq!(retired.cleanup, Cleanup::Unconfirmed);
                    assert_eq!(retired.stage, super::super::dispatch::UNCONFIRMED_DRIVER);
                    let retired = retired.result.err().expect("expected error");
                    assert_eq!(format!("{retired:#}"), "The source session was retired.");
                    Ok(())
                },
            ),
        ))
    });
    let (result, closed) = host.run_until(async { tokio::join!(task, server) }).await;
    closed??;
    host.await;
    result?
}

#[tokio::test]
async fn broken_and_live_identical_exceptions_are_indistinguishable_over_rpc() -> Result<()> {
    let key = ww::keys::generate()?;
    let recipient = key.verifying_key();
    let peer_key = ww::keys::to_libp2p(&key)?;
    let peer = peer_key.public().to_peer_id();
    let cause = super::admission::AdmissionCause::ToolAbsent(super::admission::ToolRole::Assembler);
    let message = super::admission::message(cause);
    let broken = super::admission::broken_source(cause);
    let denying: executor::Client = capnp_rpc::new_client(DenyingExecutor {
        message: message.clone(),
    });
    let session: membrane::Client = capnp_rpc::new_client(StaticSession {
        peer,
        grants: vec![("live", denying), (GRANT, broken)],
    });
    let policy: auth_policy::Client = capnp_rpc::new_client(StaticPolicy { recipient, session });
    let guard = EpochGuard::fixed(Epoch::zero());
    let registration = RegisteredPolicy {
        policy,
        issuer: None,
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
                peer_key,
                std::future::pending(),
                async |session| {
                    let extras = session.grant.get_extras()?;
                    let broken: executor::Client = authority::get_extra(&extras, GRANT)?;
                    let live: executor::Client = authority::get_extra(&extras, "live")?;
                    let broken_error = broken
                        .executable_cid_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("expected error");
                    let live_error = live
                        .executable_cid_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("expected error");
                    assert_eq!(broken_error.kind, live_error.kind);
                    assert_eq!(broken_error.extra, live_error.extra);
                    assert_eq!(broken_error.to_string(), live_error.to_string());
                    assert!(broken_error.to_string().contains(&message));
                    Ok(())
                },
            ),
        ))
    });
    let (result, closed) = host.run_until(async { tokio::join!(task, server) }).await;
    closed??;
    host.await;
    result?
}

#[tokio::test]
async fn working_source_invokes_spawn_without_preflight() -> Result<()> {
    use capnp::traits::ImbueMut;
    let bytecode_calls = Rc::new(std::cell::Cell::new(0));
    let spawn_calls = Rc::new(std::cell::Cell::new(0));
    let executor: executor::Client = capnp_rpc::new_client(CountedExecutor {
        bytecode_calls: bytecode_calls.clone(),
        spawn_calls: spawn_calls.clone(),
    });
    let mut table = Vec::new();
    let mut msg = capnp::message::Builder::new_default();
    let mut grant = msg.init_root::<membrane::graft_results::Builder>();
    grant.imbue_mut(&mut table);
    grant.set_peer_id(b"test");
    let mut entry = grant.reborrow().init_extras(1).get(0);
    entry.set_name(GRANT);
    entry
        .init_cap()
        .set_as_capability(executor.client.clone().hook);
    let report = source(
        grant.into_reader(),
        b"let main () = ()".to_vec(),
        std::pin::pin!(std::future::pending()),
    )
    .await;
    assert_eq!(report.cleanup, Cleanup::Unconfirmed);
    assert_eq!(report.exit, None);
    assert_eq!(report.stage, super::super::dispatch::UNCONFIRMED_DRIVER);
    assert_eq!(bytecode_calls.get(), 0, "unexpected preflight RPC");
    assert_eq!(spawn_calls.get(), 1, "spawn was not invoked exactly once");
    let error = report.result.err().expect("expected error");
    assert_eq!(format!("{error:#}"), "spawn rejected");
    Ok(())
}

#[test]
fn present_failure_sanitizes_opaque_text_and_preserves_control_failures() {
    let role = super::admission::ToolRole::Assembler;
    let cause = super::admission::AdmissionCause::ToolAbsent(role);
    let canonical = super::admission::message(cause);
    let remote = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: format!("remote exception: {canonical}"),
    };
    // Canonical issuer prose is displayed as opaque sanitized text, not
    // recognized or reconstructed as a cause.
    assert_eq!(format!("{:#}", present_failure(remote)), canonical);

    let malformed = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: "remote exception: session lacks installed source grant: the installed generation lacks ../secret".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(malformed)),
        "session lacks installed source grant: the installed generation lacks ../secret"
    );

    let arbitrary = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: "remote exception: arbitrary\nserver\u{202e}\u{1b}[31m detail\u{feff}".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(arbitrary)),
        "arbitrary\\nserver\\u{202e}\\u{1b}[31m detail\\u{feff}"
    );

    let independent = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: "remote exception: policy-specific guidance outside any canonical wording".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(independent)),
        "policy-specific guidance outside any canonical wording"
    );

    let invalid = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: "remote exception: <malformed utf-8 in error reason>".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(invalid)),
        "<malformed utf-8 in error reason>"
    );

    for extra in ["remote exception: ", "remote exception: \t\n "] {
        let empty = capnp::Error {
            kind: capnp::ErrorKind::Failed,
            extra: extra.into(),
        };
        assert_eq!(
            format!("{:#}", present_failure(empty)),
            super::admission::message(super::admission::AdmissionCause::Unavailable)
        );
    }

    let stale = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: "remote exception: wetware/call-guard/staleEpoch: retired".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(stale)),
        "The source session was retired."
    );

    let disconnected = capnp::Error {
        kind: capnp::ErrorKind::Disconnected,
        extra: "remote exception: peer closed".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(disconnected)),
        "Lost connection while starting the compiler."
    );
    let overloaded = capnp::Error {
        kind: capnp::ErrorKind::Overloaded,
        extra: "remote exception: busy".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(overloaded)),
        "The compiler is busy."
    );
    let unimplemented = capnp::Error {
        kind: capnp::ErrorKind::Unimplemented,
        extra: "remote exception: unsupported".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(unimplemented)),
        "The installed compiler does not support source compilation."
    );
    let unexpected = capnp::Error {
        kind: capnp::ErrorKind::BufferNotLargeEnough,
        extra: "unexpected detail".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(unexpected)),
        "An unexpected error occurred while starting the compiler."
    );
    let denied = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: "remote exception: ww-membrane/permission-denied interface=0x1 ordinal=0: secret"
            .into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(denied)),
        "Source access was denied."
    );
    let revoked = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: "remote exception: wetware/call-guard/target-revoked: secret".into(),
    };
    assert_eq!(
        format!("{:#}", present_failure(revoked)),
        "The source grant was revoked."
    );

    let huge = capnp::Error {
        kind: capnp::ErrorKind::Failed,
        extra: format!("remote exception: {}", "a".repeat(1 << 20)),
    };
    let bounded = format!("{:#}", present_failure(huge));
    assert!(bounded.len() <= DIAGNOSTIC_DISPLAY_LIMIT);
    assert!(bounded.ends_with(DIAGNOSTIC_TRUNCATED));
    assert_eq!(bounded.matches("[truncated]").count(), 1);
}

#[test]
fn diagnostic_prose_is_one_bounded_terminal_safe_line() {
    let controls = "a\nb\rc\td\0e\u{061c}\u{200e}\u{200f}\u{2028}\u{2029}\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}\u{feff}f\u{1b}[31mg";
    let expected = "a\\nb\\rc\\td\\0e\\u{61c}\\u{200e}\\u{200f}\\u{2028}\\u{2029}\\u{202a}\\u{202b}\\u{202c}\\u{202d}\\u{202e}\\u{2066}\\u{2067}\\u{2068}\\u{2069}\\u{feff}f\\u{1b}[31mg";
    let clean = sanitize_diagnostic(controls).expect("displayable");
    assert_eq!(clean, expected);
    assert!(!clean.chars().any(char::is_control));
    for forbidden in ['\u{2028}', '\u{2029}', '\u{202e}', '\u{feff}'] {
        assert!(!clean.contains(forbidden), "{clean}");
    }
    assert_eq!(
        sanitize_diagnostic("é界😀e\u{301}"),
        Some("é界😀e\u{301}".into())
    );
    assert_eq!(sanitize_diagnostic(""), None);
    assert_eq!(sanitize_diagnostic(" \t\n "), None);

    let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    let oversized = family.repeat(100);
    let bounded = sanitize_diagnostic(&oversized).expect("bounded");
    assert!(bounded.len() <= DIAGNOSTIC_DISPLAY_LIMIT);
    assert!(bounded.ends_with(DIAGNOSTIC_TRUNCATED));
    assert_eq!(bounded.matches("[truncated]").count(), 1);
    let body = bounded.strip_suffix(DIAGNOSTIC_TRUNCATED).unwrap();
    assert_eq!(body.len() % family.len(), 0, "split a grapheme");
    assert!(oversized.starts_with(body));

    let huge = "a".repeat(1 << 20);
    let bounded = sanitize_diagnostic(&huge).expect("bounded");
    assert!(bounded.len() <= DIAGNOSTIC_DISPLAY_LIMIT);
    assert!(bounded.ends_with(DIAGNOSTIC_TRUNCATED));
    assert_eq!(bounded.matches("[truncated]").count(), 1);

    assert_eq!(DIAGNOSTIC_DISPLAY_LIMIT, 1024);
    let huge_escape = "\u{202e}".repeat(200);
    let bounded = sanitize_diagnostic(&huge_escape).expect("bounded");
    assert!(bounded.len() <= DIAGNOSTIC_DISPLAY_LIMIT);
    assert!(bounded.ends_with(DIAGNOSTIC_TRUNCATED));
    assert_eq!(bounded.matches("[truncated]").count(), 1);
    assert!(!bounded.contains('\u{202e}'));
    assert!(bounded.is_ascii());

    let giant_grapheme = format!("a{}", "\u{301}".repeat(1000));
    assert_eq!(
        sanitize_diagnostic(&giant_grapheme).as_deref(),
        Some(DIAGNOSTIC_TRUNCATED)
    );

    // Processing is bounded independently of rendered output and preserves
    // complete UTF-8/grapheme boundaries.
    assert_eq!(DIAGNOSTIC_INSPECT_LIMIT, 4 * 1024);
    let wide = "é".repeat(DIAGNOSTIC_INSPECT_LIMIT);
    let bounded = sanitize_diagnostic(&wide).expect("bounded");
    assert!(bounded.len() <= DIAGNOSTIC_DISPLAY_LIMIT);
    assert!(bounded.ends_with(DIAGNOSTIC_TRUNCATED));
    assert_eq!(bounded.matches("[truncated]").count(), 1);
    let body = bounded.strip_suffix(DIAGNOSTIC_TRUNCATED).unwrap();
    assert_eq!(body.len() % 'é'.len_utf8(), 0);
    assert!(body.chars().all(|ch| ch == 'é'));

    let giant_overscan = format!("a{}", "\u{301}".repeat(DIAGNOSTIC_INSPECT_LIMIT));
    assert_eq!(
        sanitize_diagnostic(&giant_overscan).as_deref(),
        Some(DIAGNOSTIC_TRUNCATED)
    );

    // A complete prefix followed by a cluster that crosses the inspection
    // window keeps the complete prefix and omits the partial trailing cluster.
    let mut boundary = "a".repeat(10);
    boundary.push('界');
    boundary.push_str(&"\u{301}".repeat(DIAGNOSTIC_INSPECT_LIMIT));
    let bounded = sanitize_diagnostic(&boundary).expect("bounded");
    assert_eq!(bounded, format!("aaaaaaaaaa{}", DIAGNOSTIC_TRUNCATED));

    let whitespace_overscan = " ".repeat(DIAGNOSTIC_INSPECT_LIMIT * 4);
    assert_eq!(sanitize_diagnostic(&whitespace_overscan), None);
    let mixed_whitespace = " \t\n".repeat(DIAGNOSTIC_INSPECT_LIMIT);
    assert_eq!(sanitize_diagnostic(&mixed_whitespace), None);
    let full_window_whitespace = " ".repeat(DIAGNOSTIC_INSPECT_LIMIT - 1);
    assert_eq!(sanitize_diagnostic(&full_window_whitespace), None);

    // Never append a second marker when retained prose already supplied one.
    let prose_marker = format!("prefix [truncated] {}", "a".repeat(2000));
    let bounded = sanitize_diagnostic(&prose_marker).expect("bounded");
    assert!(bounded.len() <= DIAGNOSTIC_DISPLAY_LIMIT);
    assert_eq!(bounded.matches("[truncated]").count(), 1);
    assert!(bounded.starts_with("prefix [truncated] "));
    let trailing_marker = format!("{} [truncated]", "a".repeat(2000));
    let bounded = sanitize_diagnostic(&trailing_marker).expect("bounded");
    assert!(bounded.ends_with(DIAGNOSTIC_TRUNCATED));
    assert_eq!(bounded.matches("[truncated]").count(), 1);
}

struct CountedExecutor {
    bytecode_calls: Rc<std::cell::Cell<usize>>,
    spawn_calls: Rc<std::cell::Cell<usize>>,
}
impl executor::Server for CountedExecutor {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        _: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        self.bytecode_calls.set(self.bytecode_calls.get() + 1);
        Err(capnp::Error::failed("unexpected preflight".into()))
    }

    async fn spawn(
        self: Rc<Self>,
        _: executor::SpawnParams,
        _: executor::SpawnResults,
    ) -> capnp::Result<()> {
        self.spawn_calls.set(self.spawn_calls.get() + 1);
        Err(capnp::Error::failed("spawn rejected".into()))
    }
}

struct FailedSpawnExecutor {
    error: capnp::Error,
}
impl executor::Server for FailedSpawnExecutor {
    async fn spawn(
        self: Rc<Self>,
        _: executor::SpawnParams,
        _: executor::SpawnResults,
    ) -> capnp::Result<()> {
        Err(self.error.clone())
    }
}

async fn spawn_failure_outcome(
    message: &str,
) -> Result<(Cleanup, Option<i32>, &'static str, String)> {
    spawn_failure_outcome_from(capnp::Error::failed(message.to_owned())).await
}

async fn spawn_failure_outcome_from(
    error: capnp::Error,
) -> Result<(Cleanup, Option<i32>, &'static str, String)> {
    let key = ww::keys::generate()?;
    let recipient = key.verifying_key();
    let peer_key = ww::keys::to_libp2p(&key)?;
    let peer = peer_key.public().to_peer_id();
    let failed: executor::Client = capnp_rpc::new_client(FailedSpawnExecutor { error });
    let session: membrane::Client = capnp_rpc::new_client(StaticSession {
        peer,
        grants: vec![(GRANT, failed)],
    });
    let policy: auth_policy::Client = capnp_rpc::new_client(StaticPolicy { recipient, session });
    let guard = EpochGuard::fixed(Epoch::zero());
    let registration = RegisteredPolicy {
        policy,
        issuer: None,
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
                peer_key,
                std::future::pending(),
                async |mut session| {
                    let report = source(
                        session.grant,
                        b"let main () =".to_vec(),
                        session.interrupt.as_mut(),
                    )
                    .await;
                    let error = report.result.err().expect("expected error");
                    Ok((
                        report.cleanup,
                        report.exit,
                        report.stage,
                        format!("{error:#}"),
                    ))
                },
            ),
        ))
    });
    let (result, closed) = host.run_until(async { tokio::join!(task, server) }).await;
    closed??;
    host.await;
    result?
}

#[tokio::test]
async fn ambiguous_spawn_failure_preserves_unconfirmed_lifecycle_and_opaque_safe_display(
) -> Result<()> {
    let canonical = super::admission::message(super::admission::AdmissionCause::ToolAbsent(
        super::admission::ToolRole::Assembler,
    ));
    let generic = super::admission::message(super::admission::AdmissionCause::Unavailable);
    let malformed =
        "session lacks installed source grant: the installed generation lacks ../secret";
    let arbitrary = "internal server detail";
    let controlled = "detail\nline\u{202e}\u{feff}end";
    let escaped = "detail\\nline\\u{202e}\\u{feff}end";
    for (message, expected) in [
        (canonical.as_str(), canonical.as_str()),
        (malformed, malformed),
        (arbitrary, arbitrary),
        (
            "policy-specific guidance outside any canonical wording",
            "policy-specific guidance outside any canonical wording",
        ),
        (controlled, escaped),
        ("", generic.as_str()),
        (" \t\n ", generic.as_str()),
        (
            "wetware/call-guard/staleEpoch: retired",
            "The source session was retired.",
        ),
    ] {
        let (cleanup, exit, stage, error) = spawn_failure_outcome(message).await?;
        assert_eq!(cleanup, Cleanup::Unconfirmed, "{message}");
        assert_eq!(exit, None, "{message}");
        assert_eq!(
            stage,
            super::super::dispatch::UNCONFIRMED_DRIVER,
            "{message}"
        );
        assert_eq!(error, expected, "{message}");
        assert!(!error.chars().any(char::is_control), "{message}: {error}");
        assert!(!error.contains('\u{202e}'), "{message}: {error}");
        assert!(!error.contains('\u{feff}'), "{message}: {error}");
        assert!(!error.contains("before driver"), "{message}: {error}");
    }
    Ok(())
}

#[tokio::test]
async fn spawn_transport_and_control_failures_render_plain_text_with_unconfirmed_lifecycle(
) -> Result<()> {
    for (error, expected) in [
        (
            capnp::Error::disconnected("peer closed".into()),
            "Lost connection while starting the compiler.",
        ),
        (
            capnp::Error {
                kind: capnp::ErrorKind::Overloaded,
                extra: "busy".into(),
            },
            "The compiler is busy.",
        ),
        (
            capnp::Error {
                kind: capnp::ErrorKind::Unimplemented,
                extra: "missing".into(),
            },
            "The installed compiler does not support source compilation.",
        ),
        (
            capnp::Error::failed(
                "ww-membrane/permission-denied interface=0x1 ordinal=0: detail".into(),
            ),
            "Source access was denied.",
        ),
        (
            capnp::Error::failed("wetware/call-guard/target-revoked: detail".into()),
            "The source grant was revoked.",
        ),
        (
            capnp::Error::failed("wetware/call-guard/staleEpoch: detail".into()),
            "The source session was retired.",
        ),
    ] {
        let (cleanup, exit, stage, rendered) = spawn_failure_outcome_from(error).await?;
        assert_eq!(cleanup, Cleanup::Unconfirmed);
        assert_eq!(exit, None);
        assert_eq!(stage, super::super::dispatch::UNCONFIRMED_DRIVER);
        assert_eq!(rendered, expected);
        assert!(!rendered.contains("before driver"));
        assert!(!rendered.contains("cleanup"));
    }
    Ok(())
}

struct StaticPolicy {
    recipient: ed25519_dalek::VerifyingKey,
    session: membrane::Client,
}
impl auth_policy::Server for StaticPolicy {
    async fn authorize(
        self: Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let key = params.get()?.get_verifying_key()?;
        if key != self.recipient.as_bytes() {
            results.get().init_decision().set_denied(());
            return Ok(());
        }
        let user = UserId::from_public_key(&self.recipient).unwrap();
        let mut grant = results.get().init_decision().init_granted();
        grant.reborrow().init_user_id().set_bytes(&user.to_bytes());
        grant.set_session(self.session.clone());
        Ok(())
    }
}

struct StaticSession {
    peer: PeerId,
    grants: Vec<(&'static str, executor::Client)>,
}
impl membrane::Server for StaticSession {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut out = results.get();
        out.set_peer_id(&self.peer.to_bytes());
        let mut extras = out.init_extras(self.grants.len() as u32);
        for (i, (name, client)) in self.grants.iter().enumerate() {
            let mut entry = extras.reborrow().get(i as u32);
            entry.set_name(*name);
            entry
                .init_cap()
                .set_as_capability(client.client.clone().hook);
        }
        Ok(())
    }
}

struct ForwardingExecutor;
impl executor::Server for ForwardingExecutor {
    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        _: executor::SpawnResults,
    ) -> capnp::Result<()> {
        params
            .get()?
            .get_membrane()?
            .graft_request()
            .send()
            .promise
            .await?;
        Ok(())
    }
}

struct StaticExecutor;
impl executor::Server for StaticExecutor {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut results: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        results
            .get()
            .set_cid(&cell::routing_key::derive(b"static-shell").to_bytes());
        Ok(())
    }
}

struct DenyingExecutor {
    message: String,
}
impl executor::Server for DenyingExecutor {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        _: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        Err(capnp::Error::failed(self.message.clone()))
    }
}

async fn check_permission(
    mut session: crate::auth_cmd::UserSession<'_>,
    program: &[u8],
    other: &[u8],
    stdin: &[u8],
    expected: &[u8],
) -> Result<Cid> {
    let grant = session.grant;
    assert!(grant.has_stat() && !grant.has_runtime());
    let extras = grant.get_extras()?;
    let command: executor::Client = authority::get_extra(&extras, "command.executor")?;
    let compiler: executor::Client = authority::get_extra(&extras, GRANT)?;
    assert!(command
        .executable_cid_request()
        .send()
        .promise
        .await
        .is_err());
    assert!(command.with_limits_request().send().promise.await.is_err());

    let mut stalled = compiler.spawn_request();
    stalled.get().set_pipe_stderr(true);
    let mut args = stalled.get().init_args(2);
    args.set(0, "command-driver");
    args.set(1, "source");
    let build = stalled.send().promise.await?.get()?.get_process()?;
    let wait = build.wait_request().send().promise;
    build.kill_request().send().promise.await?;
    assert_ne!(wait.await?.get()?.get_exit_code(), 0);
    let bad = source(grant, b"let main () =".to_vec(), session.interrupt.as_mut()).await;
    assert!(bad.result.is_err());
    assert_eq!(bad.cleanup, Cleanup::Confirmed);
    assert!(command
        .executable_cid_request()
        .send()
        .promise
        .await
        .is_err());

    let accepted = source(grant, program.to_vec(), session.interrupt.as_mut()).await;
    assert_eq!(
        (accepted.exit, accepted.cleanup),
        (Some(0), Cleanup::Confirmed)
    );
    let bytes = accepted.result?.into_bytes();
    let id = cell::routing_key::derive(&bytes);
    let inspect = || async {
        let info = command.executable_cid_request().send().promise.await?;
        assert_eq!(info.get()?.get_cid()?, id.to_bytes());
        Ok::<_, anyhow::Error>(())
    };
    inspect().await?;
    // Another legitimate compilation cannot replace the original
    // result or authorize a second program on this grant.

    let second = source(grant, other.to_vec(), session.interrupt.as_mut()).await;
    assert_ne!(id, cell::routing_key::derive(&second.result?.into_bytes()));
    inspect().await?;

    let spawn = || {
        let mut launch = command.spawn_request();
        launch.get().set_pipe_stderr(true);
        launch.get().set_membrane(authority::membrane_client(
            watch::channel(Epoch::zero()).1,
            session.peer.to_bytes(),
        ));
        launch.get().init_args(1).set(0, "hello.glia");
        launch
    };
    let mut injected = spawn();
    injected.get().init_env(1).set(0, "OTHER=1");
    assert!(injected.send().promise.await.is_err());
    let first = spawn().send().promise;
    let replay = spawn().send().promise;
    let owner = first.await?.get()?.get_process()?;
    assert!(replay.await.is_err());
    let mut stderr = Vec::new();
    let (code, out) = transfer(&owner, stdin, &mut stderr).await?;
    assert_eq!((code, out.as_slice(), stderr.len()), (0, expected, 0));
    assert!(spawn().send().promise.await.is_err());
    assert!(command
        .executable_cid_request()
        .send()
        .promise
        .await
        .is_err());
    eprintln!(
        "accepted {} bytes {id}, post-spawn {stdin:02x?} -> {expected:02x?}, exit 0",
        bytes.len()
    );
    Ok(id)
}

struct RecordingExecutor {
    bytecode_calls: Rc<Cell<usize>>,
    spawn_calls: Rc<Cell<usize>>,
    args: Rc<RefCell<Vec<String>>>,
}
impl executor::Server for RecordingExecutor {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        _: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        self.bytecode_calls.set(self.bytecode_calls.get() + 1);
        Err(capnp::Error::failed("unexpected preflight".into()))
    }
    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        _: executor::SpawnResults,
    ) -> capnp::Result<()> {
        self.spawn_calls.set(self.spawn_calls.get() + 1);
        let args = params.get()?.get_args()?;
        let mut observed = self.args.borrow_mut();
        for index in 0..args.len() {
            observed.push(args.get(index)?.to_str()?.to_owned());
        }
        Err(capnp::Error::failed("spawn rejected".into()))
    }
}

struct Recording {
    client: executor::Client,
    bytecode_calls: Rc<Cell<usize>>,
    spawn_calls: Rc<Cell<usize>>,
    args: Rc<RefCell<Vec<String>>>,
}

fn recording_executor() -> Recording {
    let bytecode_calls = Rc::new(Cell::new(0));
    let spawn_calls = Rc::new(Cell::new(0));
    let args = Rc::new(RefCell::new(Vec::new()));
    let client = capnp_rpc::new_client(RecordingExecutor {
        bytecode_calls: bytecode_calls.clone(),
        spawn_calls: spawn_calls.clone(),
        args: args.clone(),
    });
    Recording {
        client,
        bytecode_calls,
        spawn_calls,
        args,
    }
}

async fn one_extra_report(
    name: &'static str,
    executor: executor::Client,
    mode: Mode,
    input: Vec<u8>,
) -> Report {
    use capnp::traits::ImbueMut;
    let mut table = Vec::new();
    let mut message = capnp::message::Builder::new_default();
    let mut grant = message.init_root::<membrane::graft_results::Builder>();
    grant.imbue_mut(&mut table);
    grant.set_peer_id(b"test");
    let mut entry = grant.reborrow().init_extras(1).get(0);
    entry.set_name(name);
    entry
        .init_cap()
        .set_as_capability(executor.client.clone().hook);
    let reader = grant.into_reader();
    match mode {
        Mode::Source => source(reader, input, std::pin::pin!(std::future::pending())).await,
        Mode::Wat => wat(reader, input, std::pin::pin!(std::future::pending())).await,
    }
}

#[tokio::test]
async fn working_wat_invokes_spawn_without_preflight() -> Result<()> {
    let recording = recording_executor();
    let bytecode_calls = recording.bytecode_calls.clone();
    let spawn_calls = recording.spawn_calls.clone();
    let args = recording.args.clone();
    let report =
        one_extra_report(WAT_GRANT, recording.client, Mode::Wat, b"(module)".to_vec()).await;
    assert_eq!(report.cleanup, Cleanup::Unconfirmed);
    assert_eq!(report.exit, None);
    assert_eq!(report.stage, super::super::dispatch::UNCONFIRMED_DRIVER);
    assert_eq!(bytecode_calls.get(), 0, "unexpected preflight RPC");
    assert_eq!(spawn_calls.get(), 1, "spawn was not invoked exactly once");
    assert_eq!(
        args.borrow().as_slice(),
        ["command-driver".to_owned(), "wat".to_owned()]
    );
    let error = report.result.err().expect("expected error");
    assert_eq!(format!("{error:#}"), "spawn rejected");
    Ok(())
}

#[tokio::test]
async fn grant_names_are_not_interchangeable() -> Result<()> {
    let recording = recording_executor();
    let denied = one_extra_report(GRANT, recording.client, Mode::Wat, b"()".to_vec()).await;
    assert_eq!(denied.cleanup, Cleanup::NotDispatched);
    assert_eq!(denied.stage, super::super::dispatch::BEFORE_DRIVER);
    assert_eq!(recording.bytecode_calls.get(), 0);
    assert_eq!(recording.spawn_calls.get(), 0);
    let error = denied.result.err().expect("expected error");
    assert_eq!(format!("{error:#}"), "session lacks installed WAT grant");

    let recording = recording_executor();
    let denied = one_extra_report(WAT_GRANT, recording.client, Mode::Source, b"()".to_vec()).await;
    assert_eq!(denied.cleanup, Cleanup::NotDispatched);
    assert_eq!(denied.stage, super::super::dispatch::BEFORE_DRIVER);
    assert_eq!(recording.bytecode_calls.get(), 0);
    assert_eq!(recording.spawn_calls.get(), 0);
    let error = denied.result.err().expect("expected error");
    assert_eq!(format!("{error:#}"), "session lacks installed source grant");
    Ok(())
}

#[tokio::test]
async fn source_and_wat_keep_their_distinct_input_limits() -> Result<()> {
    let recording = recording_executor();
    let oversized = vec![0u8; cell::sched::MAX_COMPONENT_BYTES + 1];
    let report = one_extra_report(WAT_GRANT, recording.client, Mode::Wat, oversized).await;
    assert_eq!(report.cleanup, Cleanup::NotDispatched);
    assert_eq!(report.stage, super::super::dispatch::BEFORE_DRIVER);
    assert_eq!(recording.bytecode_calls.get(), 0);
    assert_eq!(recording.spawn_calls.get(), 0);
    let error = report.result.err().expect("expected error");
    assert!(format!("{error:#}").contains("WAT exceeds 8388608 bytes"));

    let recording = recording_executor();
    let oversized = vec![0u8; SOURCE_LIMIT + 1];
    let report = one_extra_report(GRANT, recording.client, Mode::Source, oversized).await;
    assert_eq!(report.cleanup, Cleanup::NotDispatched);
    assert_eq!(report.stage, super::super::dispatch::BEFORE_DRIVER);
    assert_eq!(recording.bytecode_calls.get(), 0);
    assert_eq!(recording.spawn_calls.get(), 0);
    let error = report.result.err().expect("expected error");
    assert!(format!("{error:#}").contains("source exceeds 1 MiB"));
    Ok(())
}

struct VerifyExecutor {
    cid: Cid,
    calls: Rc<Cell<usize>>,
    allow: bool,
}
impl executor::Server for VerifyExecutor {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut results: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        self.calls.set(self.calls.get() + 1);
        if !self.allow {
            return Err(capnp::Error::failed("unexpected tool verification".into()));
        }
        results.get().set_cid(&self.cid.to_bytes());
        Ok(())
    }
    async fn spawn(
        self: Rc<Self>,
        _: executor::SpawnParams,
        _: executor::SpawnResults,
    ) -> capnp::Result<()> {
        Err(capnp::Error::failed("tool spawn not used".into()))
    }
}

fn probe_tool(cid: Cid, allow: bool) -> (Tool, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0));
    let client: executor::Client = capnp_rpc::new_client(VerifyExecutor {
        cid,
        calls: calls.clone(),
        allow,
    });
    (
        Tool {
            client,
            expected: cid,
        },
        calls,
    )
}

fn test_generation() -> (
    crate::installation::startup::selection::Generation,
    watch::Sender<Epoch>,
) {
    let root = cell::routing_key::derive(b"test-root");
    let (sender, receiver) = watch::channel(Epoch {
        seq: 0,
        root: Some(root),
        head: vec![],
    });
    let guard = EpochGuard {
        issued_seq: 0,
        receiver,
    };
    (
        crate::installation::startup::selection::Generation::for_test(guard, root),
        sender,
    )
}

#[tokio::test]
async fn wat_tools_verify_only_driver_and_assembler() -> Result<()> {
    let (generation, _sender) = test_generation();
    let (driver, driver_calls) = probe_tool(cell::routing_key::derive(b"driver"), true);
    let (assembler, assembler_calls) = probe_tool(cell::routing_key::derive(b"assembler"), true);
    let (frontend, frontend_calls) = probe_tool(cell::routing_key::derive(b"frontend"), false);
    let tools = Tools {
        generation,
        mode: Mode::Wat,
        driver,
        frontend: Some(frontend),
        assembler,
        library: None,
    };
    tools.verify().await?;
    assert_eq!(driver_calls.get(), 1);
    assert_eq!(frontend_calls.get(), 0);
    assert_eq!(assembler_calls.get(), 1);
    Ok(())
}

struct BoundProbe {
    client: executor::Client,
    driver: Rc<Cell<usize>>,
    frontend: Rc<Cell<usize>>,
    assembler: Rc<Cell<usize>>,
    _sender: watch::Sender<Epoch>,
}

fn bound_probe(mode: Mode, allow: bool) -> BoundProbe {
    let (generation, sender) = test_generation();
    let (driver, driver_calls) = probe_tool(cell::routing_key::derive(b"driver"), allow);
    let (assembler, assembler_calls) = probe_tool(cell::routing_key::derive(b"assembler"), allow);
    let (frontend, frontend_calls) = probe_tool(cell::routing_key::derive(b"frontend"), allow);
    let tools = Tools {
        generation,
        mode,
        driver,
        frontend: (mode == Mode::Source).then_some(frontend),
        assembler,
        library: None,
    };
    let client: executor::Client =
        capnp_rpc::new_client(binding::Bound(Rc::new(tools), Default::default()));
    BoundProbe {
        client,
        driver: driver_calls,
        frontend: frontend_calls,
        assembler: assembler_calls,
        _sender: sender,
    }
}

async fn spawn_bound(client: &executor::Client, mode_arg: &str) -> bool {
    let mut request = client.spawn_request();
    request.get().set_pipe_stderr(true);
    let mut args = request.get().init_args(2);
    args.set(0, "command-driver");
    args.set(1, mode_arg);
    match request.send().promise.await {
        Ok(response) => response.get().is_err(),
        Err(_) => true,
    }
}

#[tokio::test]
async fn bound_mode_rejects_substituted_grants_and_wrong_argv() -> Result<()> {
    let wat = bound_probe(Mode::Wat, false);
    assert!(spawn_bound(&wat.client, "source").await);
    assert_eq!(wat.driver.get(), 0);
    assert_eq!(wat.assembler.get(), 0);
    assert!(spawn_bound(&wat.client, "wat").await);
    assert_eq!(wat.driver.get(), 1);
    assert_eq!(wat.frontend.get(), 0);
    assert_eq!(wat.assembler.get(), 0);
    assert_eq!(binding::LAUNCHES.available_permits(), 3);

    let source = bound_probe(Mode::Source, false);
    assert!(spawn_bound(&source.client, "wat").await);
    assert_eq!(source.driver.get(), 0);
    assert_eq!(source.frontend.get(), 0);
    assert_eq!(source.assembler.get(), 0);
    assert_eq!(binding::LAUNCHES.available_permits(), 3);

    let substituted = bound_probe(Mode::Source, false);
    let report = one_extra_report(
        WAT_GRANT,
        substituted.client.clone(),
        Mode::Wat,
        b"(module)".to_vec(),
    )
    .await;
    assert_eq!(report.cleanup, Cleanup::Unconfirmed);
    assert_eq!(report.stage, super::super::dispatch::UNCONFIRMED_DRIVER);
    assert_eq!(substituted.driver.get(), 0);
    assert_eq!(substituted.frontend.get(), 0);
    assert_eq!(substituted.assembler.get(), 0);
    let error = report.result.err().expect("expected error");
    assert_eq!(format!("{error:#}"), "scoped launch refused");
    assert_eq!(binding::LAUNCHES.available_permits(), 3);

    let substituted = bound_probe(Mode::Wat, false);
    let report = one_extra_report(
        GRANT,
        substituted.client.clone(),
        Mode::Source,
        b"let main () = ()".to_vec(),
    )
    .await;
    assert_eq!(report.cleanup, Cleanup::Unconfirmed);
    assert_eq!(report.stage, super::super::dispatch::UNCONFIRMED_DRIVER);
    assert_eq!(substituted.driver.get(), 0);
    assert_eq!(substituted.frontend.get(), 0);
    assert_eq!(substituted.assembler.get(), 0);
    let error = report.result.err().expect("expected error");
    assert_eq!(format!("{error:#}"), "scoped launch refused");
    assert_eq!(binding::LAUNCHES.available_permits(), 3);
    Ok(())
}

#[test]
fn wat_paths_and_limits_are_distinct_from_source() {
    assert_eq!(WAT_GRANT, admission::Grant::Wat.name());
    assert_eq!(GRANT, admission::Grant::Source.name());
    assert_ne!(WAT_GRANT, GRANT);
    assert_eq!(Mode::Wat.roles(), 2);
    assert_eq!(Mode::Source.roles(), 3);
    assert_eq!(Mode::Wat.driver_args(), ["command-driver", "wat"]);
    assert_eq!(Mode::Source.driver_args(), ["command-driver", "source"]);
    assert_eq!(Mode::Wat.input_limit(), cell::sched::MAX_COMPONENT_BYTES);
    assert_eq!(Mode::Source.input_limit(), SOURCE_LIMIT);
}

#[test]
fn wat_present_failure_uses_grant_specific_control_phrases() {
    let cases = [
        (
            capnp::Error::failed(
                "ww-membrane/permission-denied interface=0x1 ordinal=0: secret".into(),
            ),
            "WAT access was denied.",
        ),
        (
            capnp::Error::failed("wetware/call-guard/target-revoked: secret".into()),
            "The WAT grant was revoked.",
        ),
        (
            capnp::Error::failed("wetware/call-guard/staleEpoch: retired".into()),
            "The WAT session was retired.",
        ),
        (
            capnp::Error {
                kind: capnp::ErrorKind::Unimplemented,
                extra: "unsupported".into(),
            },
            "The installed compiler does not support WAT compilation.",
        ),
        (
            capnp::Error::failed(String::new()),
            "session lacks installed WAT grant",
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(
            format!("{:#}", present_failure_for(admission::Grant::Wat, error)),
            expected
        );
    }
}
