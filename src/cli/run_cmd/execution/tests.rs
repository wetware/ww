//! Exercise the client over a real two-party Terminal. The policy controls
//! issuance and the Host owns the only filesystem cleanup root.
use super::*;
use crate::auth_cmd::tests::{exercise_client, serve};
use authority::{Epoch, EpochGuard, RegisteredPolicy, TerminalServer, UserId};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::{watch, Notify};
use ww::launcher::issuance::{ExecutionCeiling, ExecutionFactory};
use ww::system_capnp::{auth_policy, executable, membrane};

const COMMAND: &str = include_str!("../../../../tests/fixtures/counted-start-component.wat");
const SPIN: &str = include_str!("../../../../tests/fixtures/spinning-component.wat");

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    Success,
    CompileOnly,
    RefuseLoad,
    Retire,
    Substitute,
    WrongOutcome,
    UnexpectedSource,
    AbsentOutcome,
    Missing,
    Directory,
    CancelBeforeLoad,
    CancelLoad,
    CancelInspect,
    CancelSpawn,
    CancelStreams,
    WithholdKillReply,
    DisconnectLoad,
    DisconnectSpawn,
    DisconnectWait,
    RefuseSpawn,
    CancelRunning,
    Disconnect,
}

#[derive(Default)]
struct Calls {
    logins: Cell<usize>,
    loads: Cell<usize>,
    spawn_attempts: Cell<usize>,
    started: Cell<bool>,
    retained: Cell<Option<process::Client>>,
    killed: Cell<bool>,
    kill_sent: Notify,
    waited: Cell<bool>,
    signals: Arc<Signals>,
}

// Only the byte buffer and phase gates cross the client/Host boundary.
#[derive(Default)]
struct Signals {
    accepted: OnceLock<Vec<u8>>,
    input: AtomicBool,
    cancel: Notify,
    interrupted: Notify,
    connection: OnceLock<rpc::managed_rpc::ManagedRpcShutdown>,
}

struct Policy {
    peer: PeerId,
    owner: UserId,
    case: Case,
    calls: Rc<Calls>,
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        self.calls.logins.set(self.calls.logins.get() + 1);
        let runtime = if self.case == Case::CompileOnly {
            None
        } else {
            let offer = params.get()?.get_execution()?;
            let reply = offer.runtime_request().send().promise.await?;
            Some(capnp_rpc::new_client(Loader {
                issued: reply.get()?.get_runtime()?,
                case: self.case,
                calls: self.calls.clone(),
            }))
        };
        let mut grant = results.get().init_decision().init_granted();
        grant
            .reborrow()
            .init_user_id()
            .set_bytes(&self.owner.to_bytes());
        grant.set_session(capnp_rpc::new_client(Session(self.peer, runtime)));
        Ok(())
    }
}

struct Session(PeerId, Option<runtime::Client>);

impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.0.to_bytes());
        if let Some(runtime) = &self.1 {
            grant.set_runtime(runtime.clone());
        }
        Ok(())
    }
}

struct Loader {
    issued: runtime::Client,
    case: Case,
    calls: Rc<Calls>,
}

impl runtime::Server for Loader {
    async fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        mut results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        self.calls.loads.set(self.calls.loads.get() + 1);
        let executable::Bytecode(bytes) = params.get()?.get_executable()?.which()? else {
            panic!("expected inline bytecode");
        };
        let bytes = bytes?;
        assert_eq!(bytes, self.calls.signals.accepted.get().unwrap());
        let mut load = self.issued.load_request();
        match self.case {
            Case::RefuseLoad => return Err(capnp::Error::failed("policy refused load".into())),
            Case::CancelLoad => {
                self.calls.signals.cancel.notify_one();
                return std::future::pending().await;
            }
            Case::DisconnectLoad => {
                self.calls.signals.connection.get().unwrap().shutdown();
                return std::future::pending().await;
            }
            Case::AbsentOutcome => return Ok(()),
            Case::Missing => {
                results.get().init_outcome().set_missing(());
                return Ok(());
            }
            Case::Directory => {
                let directory = cid::Cid::new_v1(0x70, *cell::routing_key::derive(bytes).hash());
                results
                    .get()
                    .init_outcome()
                    .init_directory()
                    .set_bytes(&directory.to_bytes());
                return Ok(());
            }
            Case::Substitute => load
                .get()
                .init_executable()
                .set_bytecode(&wat::parse_str(SPIN).unwrap()),
            _ => load.get().init_executable().set_bytecode(bytes),
        }
        let response = load.send().promise.await?;
        let reply = response.get()?;
        let issued = reply.get_executor()?;
        match self.case {
            // Exercise the two independent identities. A matching outcome
            // cannot authorize a different Executor, or vice versa.
            Case::Substitute | Case::WrongOutcome | Case::UnexpectedSource => {
                let cid = if self.case == Case::WrongOutcome {
                    cell::routing_key::derive(&wat::parse_str(SPIN).unwrap())
                } else {
                    cell::routing_key::derive(bytes)
                };
                let mut loaded = results.get().init_outcome().init_loaded();
                loaded
                    .reborrow()
                    .init_bytecode_cid()
                    .set_bytes(&cid.to_bytes());
                if self.case == Case::UnexpectedSource {
                    loaded.init_source_file().set_bytes(&cid.to_bytes());
                }
            }
            _ => results.get().set_outcome(reply.get_outcome()?)?,
        }
        let probe = capnp_rpc::new_client(AdmissionProbe {
            issued,
            loader: self,
        });
        results.get().set_executor(probe);
        Ok(())
    }
}

// Pause before ownership transfer without launching a second child or
// exposing the issued Executor as an alternative to the policy decision.
struct AdmissionProbe {
    issued: executor::Client,
    loader: Rc<Loader>,
}

impl executor::Server for AdmissionProbe {
    async fn bytecode_cid(
        self: Rc<Self>,
        _: executor::BytecodeCidParams,
        mut results: executor::BytecodeCidResults,
    ) -> capnp::Result<()> {
        if self.loader.case == Case::CancelInspect {
            self.loader.calls.signals.cancel.notify_one();
            return std::future::pending().await;
        }
        let info = self.issued.bytecode_cid_request().send().promise.await?;
        results.set(info.get()?)
    }

    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let calls = &self.loader.calls;
        calls.spawn_attempts.set(calls.spawn_attempts.get() + 1);
        let request = params.get()?;
        assert!(request.get_pipe_stderr());
        let reply = request
            .get_membrane()?
            .graft_request()
            .send()
            .promise
            .await?;
        let child = reply.get()?;
        assert!(!child.get_peer_id()?.is_empty());
        assert!(!child.has_runtime() && !child.has_identity() && !child.has_authority());
        assert!(!child.has_network() && !child.has_routing() && !child.has_stat());
        assert!(child.get_extras()?.is_empty());
        assert!(!calls.signals.input.load(Ordering::SeqCst));
        if self.loader.case == Case::RefuseSpawn {
            return Err(capnp::Error::failed("policy refused spawn".into()));
        }
        let mut spawn = self.issued.spawn_request();
        spawn.set(request)?;
        let response = spawn.send().promise.await?;
        let admitted = response.get()?;
        let process = admitted.get_process()?;
        assert!(!calls.started.replace(true));
        match self.loader.case {
            Case::DisconnectSpawn => {
                // Retain a Host reference across disconnect. The client's
                // return cannot prove that the spinning child has stopped.
                calls.retained.set(Some(process));
                calls.signals.connection.get().unwrap().shutdown();
                return std::future::pending().await;
            }
            Case::CancelSpawn => {
                calls.signals.cancel.notify_one();
                calls.signals.interrupted.notified().await;
            }
            _ => (),
        }
        results.set(admitted)?;
        if matches!(
            self.loader.case,
            Case::CancelSpawn
                | Case::CancelStreams
                | Case::DisconnectWait
                | Case::WithholdKillReply
        ) {
            results
                .get()
                .set_process(capnp_rpc::new_client(CleanupProbe {
                    process,
                    case: self.loader.case,
                    calls: calls.clone(),
                }));
        }
        Ok(())
    }
}

// Delay stream setup or lose a wait reply after an acknowledged kill.
// Keep the actual Process until the caller releases the wrapper.
struct CleanupProbe {
    process: process::Client,
    case: Case,
    calls: Rc<Calls>,
}

impl process::Server for CleanupProbe {
    async fn stdin(
        self: Rc<Self>,
        _: process::StdinParams,
        _: process::StdinResults,
    ) -> capnp::Result<()> {
        assert_ne!(self.case, Case::CancelSpawn);
        self.calls.signals.cancel.notify_one();
        std::future::pending().await
    }

    async fn stdout(
        self: Rc<Self>,
        _: process::StdoutParams,
        _: process::StdoutResults,
    ) -> capnp::Result<()> {
        std::future::pending().await
    }

    async fn stderr(
        self: Rc<Self>,
        _: process::StderrParams,
        _: process::StderrResults,
    ) -> capnp::Result<()> {
        std::future::pending().await
    }

    async fn kill(
        self: Rc<Self>,
        _: process::KillParams,
        _: process::KillResults,
    ) -> capnp::Result<()> {
        assert!(!self.calls.killed.replace(true));
        self.process.kill_request().send().promise.await?;
        self.calls.kill_sent.notify_one();
        if self.case == Case::WithholdKillReply {
            return std::future::pending().await;
        }
        Ok(())
    }

    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut results: process::WaitResults,
    ) -> capnp::Result<()> {
        assert!(!self.calls.waited.replace(true));
        self.calls.kill_sent.notified().await;
        if self.case == Case::DisconnectWait {
            self.calls.signals.connection.get().unwrap().shutdown();
            return std::future::pending().await;
        }
        let reply = self.process.wait_request().send().promise.await?;
        results.set(reply.get()?)
    }
}

impl Case {
    fn component(self) -> &'static str {
        match self {
            Self::CancelRunning
            | Self::Disconnect
            | Self::CancelSpawn
            | Self::CancelStreams
            | Self::WithholdKillReply
            | Self::DisconnectWait
            | Self::DisconnectSpawn => SPIN,
            _ => COMMAND,
        }
    }

    async fn run(self) {
        let key = ww::keys::generate().unwrap();
        let owner = UserId::from_public_key(&key.verifying_key()).unwrap();
        let key = ww::keys::to_libp2p(&key).unwrap();
        let peer = key.public().to_peer_id();
        let calls = Rc::new(Calls::default());
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let guard = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let (fs, resources) = cache::HostFsOwner::start(
            tokio::runtime::Handle::current(),
            cache::HostLimits::new(64, 8, 1).unwrap(),
        )
        .unwrap();
        let (engine, _publisher) = cell::engine::runtime_engine().unwrap();
        let issuer = ExecutionFactory::new(
            false,
            guard.clone(),
            engine,
            None,
            rpc::CachePolicy::Shared,
            resources.clone(),
            None,
            Default::default(),
            ExecutionCeiling::general(Default::default()),
        );
        let registration = RegisteredPolicy {
            policy: capnp_rpc::new_client(Policy {
                peer,
                owner,
                case: self,
                calls: calls.clone(),
            }),
            issuer: Some(Rc::new(issuer)),
        };
        let terminal =
            TerminalServer::with_registered_policy(peer, guard, registration).single_use();
        let (client_stream, stream) = tokio::io::duplex(8192);
        let host = tokio::task::LocalSet::new();
        let server = {
            let _entered = host.enter();
            serve(capnp_rpc::new_client(terminal), stream)
        };
        let signals = calls.signals.clone();
        assert!(signals.connection.set(server.shutdown_handle()).is_ok());
        let client_resources = resources.clone();
        let client = tokio::task::spawn_blocking(move || {
            let client = tokio::task::LocalSet::new();
            let interrupt = async {
                signals.cancel.notified().await;
                signals.interrupted.notify_one();
                Ok(())
            };
            tokio::runtime::Handle::current().block_on(client.run_until(exercise_client(
                client_stream,
                peer,
                key,
                interrupt,
                async |session| {
                    // A successful in-memory WAT build stands in for the accepted
                    // output of the installed toolchain. The launcher gets no path.
                    let bytes = wat::parse_str(self.component())?;
                    let features = wasmparser::WasmFeatures::default()
                        | wasmparser::WasmFeatures::CM_ASYNC_STACKFUL;
                    wasmparser::Validator::new_with_features(features).validate_all(&bytes)?;
                    signals
                        .accepted
                        .set(bytes)
                        .expect("only one accepted output");
                    let bytes = signals.accepted.get().unwrap();
                    if self == Self::Retire {
                        epochs.send_modify(|e| e.seq += 1);
                    }
                    if self == Self::CancelBeforeLoad {
                        signals.cancel.notify_one();
                    }
                    let execution = Execution::try_from(session)?;
                    // Reading input proves spawn returned and all streams opened.
                    let mut input = futures::stream::poll_fn(|_| {
                        if !signals.input.swap(true, Ordering::SeqCst) && self != Self::Success {
                            assert_root_charged(&client_resources);
                            match self {
                                Self::CancelRunning => signals.cancel.notify_one(),
                                Self::Disconnect => signals.connection.get().unwrap().shutdown(),
                                _ => (),
                            }
                        }
                        std::task::Poll::<Option<std::io::Result<bytes::Bytes>>>::Pending
                    });
                    let mut input = tokio_util::io::StreamReader::new(&mut input);
                    let io = CommandIo {
                        stdin: &mut input,
                        stdout: &mut tokio::io::sink(),
                        stderr: &mut tokio::io::sink(),
                        terminal: false,
                    };
                    execution
                        .run_exact(
                            bytes,
                            RunArgs {
                                host: crate::auth_cmd::LocalHost::default(),
                                argv: vec!["hello.glia".into()],
                            },
                            io,
                        )
                        .await
                },
            )))
        });
        // Keep polling the Host after disconnect without requesting shutdown.
        // Every lifecycle, RPC and filesystem worker must finish on its own.
        let (result, closed) = host.run_until(async { tokio::join!(client, server) }).await;
        let result = result.unwrap();
        closed.unwrap().unwrap();
        if self == Self::DisconnectSpawn {
            let retained = calls.retained.take().expect("Host still owns the child");
            assert_root_charged(&resources);
            drop(retained);
        }
        host.await;
        // The native reaper can outlive the last Host LocalSet worker.
        resources.wait_for_cleanup_capacity().await;
        let (scope, owner, finalizer, _) = resources
            .try_filesystem_scope()
            .expect("Host recovered its only cleanup root");
        drop((scope, owner));
        finalizer.run().await.unwrap();
        fs.shutdown().await.unwrap();
        assert_eq!(calls.logins.get(), 1);
        assert!(calls.signals.accepted.get().is_some());
        let running = matches!(self, Self::CancelRunning | Self::Disconnect);
        let cleanup = matches!(
            self,
            Self::CancelSpawn
                | Self::CancelStreams
                | Self::DisconnectWait
                | Self::WithholdKillReply
        );
        let admitted = running || cleanup || matches!(self, Self::Success | Self::DisconnectSpawn);
        let loaded = !matches!(
            self,
            Self::CompileOnly | Self::Retire | Self::CancelBeforeLoad
        );
        assert_eq!(calls.loads.get(), usize::from(loaded));
        assert_eq!(
            calls.spawn_attempts.get(),
            usize::from(admitted || self == Self::RefuseSpawn)
        );
        assert_eq!(calls.started.get(), admitted);
        assert_eq!(calls.killed.get(), cleanup);
        assert_eq!(calls.waited.get(), cleanup);
        if self != Self::Success {
            assert_eq!(calls.signals.input.load(Ordering::SeqCst), running);
        }
        let expected = match self {
            Self::Success => return assert_eq!(result.unwrap(), ExitCode::SUCCESS),
            Self::CompileOnly => "session lacks execution authority",
            Self::RefuseLoad => "policy refused load",
            Self::RefuseSpawn => "policy refused spawn",
            Self::Retire => "epoch",
            Self::Substitute => "does not match",
            Self::WrongOutcome => "wrong bytecode identity",
            Self::UnexpectedSource => "inconsistent executable source",
            Self::Missing | Self::AbsentOutcome => "invalid load outcome",
            Self::Directory => "inconsistent directory",
            Self::CancelBeforeLoad
            | Self::CancelLoad
            | Self::CancelInspect
            | Self::CancelSpawn
            | Self::CancelStreams
            | Self::WithholdKillReply
            | Self::DisconnectWait
            | Self::CancelRunning => "cancelled",
            Self::DisconnectLoad => "command not dispatched",
            Self::Disconnect | Self::DisconnectSpawn => "cleanup unconfirmed",
        };
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains(expected), "{self:?}: {error}");
        let outcome = match self {
            Self::CancelBeforeLoad
            | Self::CancelLoad
            | Self::CancelInspect
            | Self::DisconnectLoad => "command not dispatched",
            Self::CancelRunning
            | Self::CancelSpawn
            | Self::CancelStreams
            | Self::WithholdKillReply => "command termination confirmed",
            Self::Disconnect | Self::DisconnectSpawn | Self::DisconnectWait => {
                "command cleanup unconfirmed"
            }
            _ => return,
        };
        assert!(error.starts_with(outcome), "{self:?}: {error}");
    }
}

fn assert_root_charged(resources: &Arc<cache::HostResources>) {
    use futures::FutureExt;
    assert!(matches!(
        resources.try_filesystem_scope(),
        Err(error) if error.kind() == cache::AdmissionKind::CleanupObligation
    ));
    assert!(resources
        .wait_for_cleanup_capacity()
        .now_or_never()
        .is_none());
}

#[tokio::test]
async fn exact_bytes_require_independent_live_execution() {
    for case in [
        Case::Success,
        Case::CompileOnly,
        Case::RefuseLoad,
        Case::RefuseSpawn,
        Case::Retire,
        Case::Substitute,
        Case::WrongOutcome,
        Case::UnexpectedSource,
        Case::AbsentOutcome,
        Case::Missing,
        Case::Directory,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}

#[tokio::test]
async fn interruption_and_loss_do_not_replay_execution() {
    for case in [
        Case::CancelBeforeLoad,
        Case::CancelLoad,
        Case::CancelInspect,
        Case::CancelSpawn,
        Case::CancelStreams,
        Case::CancelRunning,
        Case::DisconnectLoad,
        Case::DisconnectSpawn,
        Case::DisconnectWait,
        Case::WithholdKillReply,
        Case::Disconnect,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}

struct PendingSpawn {
    dispatched: Rc<Cell<bool>>,
    interrupt: Rc<Notify>,
}

impl executor::Server for PendingSpawn {
    async fn spawn(
        self: Rc<Self>,
        _: executor::SpawnParams,
        _: executor::SpawnResults,
    ) -> capnp::Result<()> {
        assert!(!self.dispatched.replace(true), "spawn replayed");
        self.interrupt.notify_one();
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn interruption_on_either_side_of_dispatch_respects_the_admission_deadline() {
    tokio::task::LocalSet::new()
        .run_until(async {
            for before_send in [true, false] {
                let dispatched = Rc::new(Cell::new(false));
                let interrupt = Rc::new(Notify::new());
                let executor = capnp_rpc::new_client(PendingSpawn {
                    dispatched: dispatched.clone(),
                    interrupt: interrupt.clone(),
                });
                if before_send {
                    interrupt.notify_one();
                }
                let signal = async {
                    interrupt.notified().await;
                    Ok(())
                };
                let start = tokio::time::Instant::now();
                let error = spawn(
                    PeerId::random(),
                    &executor,
                    RunArgs {
                        host: crate::auth_cmd::LocalHost::default(),
                        argv: vec!["command".into()],
                    },
                    false,
                    std::pin::pin!(signal),
                )
                .await
                .err()
                .expect("interrupted spawn returned a Process");
                assert!(format!("{error:#}").contains("cancelled"));
                assert_eq!(dispatched.get(), !before_send);
                if before_send {
                    assert_eq!(error.to_string(), "command not dispatched");
                    assert!(start.elapsed().is_zero());
                } else {
                    assert_eq!(error.to_string(), "command cleanup unconfirmed");
                    assert_eq!(start.elapsed(), SETUP_TIMEOUT);
                }
            }
        })
        .await;
}

// Use a disposable HOME and an owner-policy Host. Run the existing
// tests/fixtures/run-command.c component from the command acceptance suite.
#[tokio::test]
#[ignore = "requires a running owner-policy Host, WW_TEST_USER_PORT and WW_COMMAND_FIXTURE"]
async fn owner_terminal_duplex_command() -> Result<()> {
    use crate::auth_cmd::LocalHost;
    use clap::{Args, FromArgMatches};

    let port = std::env::var("WW_TEST_USER_PORT")?;
    let matches = LocalHost::augment_args(clap::Command::new("ww"))
        .try_get_matches_from(["ww", "--port", &port])?;
    let host = LocalHost::from_arg_matches(&matches)?;
    let bytes = std::fs::read(std::env::var("WW_COMMAND_FIXTURE")?)?;
    let input = vec![0xab; 300_000];
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let command = RunArgs {
        host: host.clone(),
        argv: ["hello.glia", "--flag", "two words", "hello.glia"]
            .map(String::from)
            .into(),
    };
    let status = host
        .with_session(tokio::signal::ctrl_c(), async |session| {
            let io = CommandIo {
                stdin: &mut input.as_slice(),
                stdout: &mut stdout,
                stderr: &mut stderr,
                terminal: false,
            };
            Execution::try_from(session)?
                .run_exact(&bytes, command, io)
                .await
        })
        .await?;
    assert_eq!(status, ExitCode::from(37));
    let block: Vec<u8> = (0..=255).cycle().take(262_144).collect();
    ensure!(stderr == block, "stderr mismatch");
    ensure!(
        stdout == [block, input].concat(),
        "stdout or stdin mismatch"
    );
    Ok(())
}
