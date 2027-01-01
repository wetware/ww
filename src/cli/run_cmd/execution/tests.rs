//! Exercise the client over a real two-party Terminal. The policy controls
//! issuance and the Host owns the only filesystem cleanup root.
use super::*;
use crate::auth_cmd::tests::{exercise_client, serve};
use crate::run_cmd::local::LocalOperand;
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
const ERROR_EXIT: &str = include_str!("../../../../tests/fixtures/error-exit-component.wat");

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    Success,
    ExitStatus,
    CompileOnly,
    RefuseLoad,
    Retire,
    Substitute,
    WrongOutcome,
    UnexpectedSource,
    UnexpectedContainer,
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
    CompileFailed,
    CancelBeforeCompile,
    CancelCompile,
    InterruptConsumed,
    EmptyDesignation,
    Image(Image),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Image {
    Exact,
    ZeroFuel,
    Mismatch,
    Retired,
    Duplicate,
    Ambiguous,
    Unrelated,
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
        let mut extras = Vec::new();
        if let Case::Image(image) = self.case {
            let issuer = params.get()?.get_execution()?;
            let code = if image == Image::Mismatch {
                SPIN
            } else {
                COMMAND
            };
            let mut request = issuer.executor_request();
            request
                .get()
                .init_executable()
                .set_bytecode(&wat::parse_str(code).unwrap());
            if image == Image::ZeroFuel {
                request
                    .get()
                    .init_limits()
                    .init_wasm()
                    .init_lifetime()
                    .set_restrict_to(0);
            }
            let issued = request.send().promise.await?.get()?.get_executor()?;
            let program: executor::Client = capnp_rpc::new_client(AdmissionProbe {
                issued,
                case: self.case,
                calls: self.calls.clone(),
            });
            if image == Image::Duplicate {
                extras.push(("command.executor", program.clone()));
            }
            if matches!(image, Image::Unrelated | Image::ZeroFuel) {
                // Same image, no fuel restriction. This capability must never
                // substitute for a missing or more restricted program grant.
                let mut other = issuer.executor_request();
                other
                    .get()
                    .init_executable()
                    .set_bytecode(&wat::parse_str(COMMAND).unwrap());
                extras.push((
                    "command",
                    other.send().promise.await?.get()?.get_executor()?,
                ));
            }
            if image != Image::Unrelated {
                extras.push(("command.executor", program));
            }
        }
        let runtime = if self.case == Case::CompileOnly
            || matches!(self.case, Case::Image(image) if image != Image::Ambiguous)
        {
            None
        } else {
            let issuer = params.get()?.get_execution()?;
            let mut request = issuer.runtime_request();
            request.get().init_scope().init_wasm().set_any(());
            let reply = request.send().promise.await?;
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
        grant.set_session(capnp_rpc::new_client(Session {
            peer: self.peer,
            runtime,
            extras,
            empty_designation: self.case == Case::EmptyDesignation,
        }));
        Ok(())
    }
}

struct Session {
    peer: PeerId,
    runtime: Option<runtime::Client>,
    extras: Vec<(&'static str, executor::Client)>,
    empty_designation: bool,
}

impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer.to_bytes());
        if let Some(runtime) = &self.runtime {
            grant.set_runtime(runtime.clone());
        }
        if self.empty_designation {
            grant.init_extras(1).get(0).set_name("command.executor");
            return Ok(());
        }
        let mut extras = grant.init_extras(self.extras.len() as u32);
        for (i, (name, executor)) in self.extras.iter().enumerate() {
            let mut entry = extras.reborrow().get(i as u32);
            entry.set_name(*name);
            entry
                .init_cap()
                .set_as_capability(executor.client.clone().hook);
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
                    .set_directory(&directory.to_bytes());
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
            Case::Substitute
            | Case::WrongOutcome
            | Case::UnexpectedSource
            | Case::UnexpectedContainer => {
                let cid = if self.case == Case::WrongOutcome {
                    cell::routing_key::derive(&wat::parse_str(SPIN).unwrap())
                } else {
                    cell::routing_key::derive(bytes)
                };
                let mut loaded = results.get().init_outcome().init_loaded();
                loaded.reborrow().set_executable_cid(&cid.to_bytes());
                if self.case == Case::UnexpectedSource {
                    loaded.set_source_file(&cid.to_bytes());
                } else if self.case == Case::UnexpectedContainer {
                    loaded.init_resolved_container();
                }
            }
            _ => results.get().set_outcome(reply.get_outcome()?)?,
        }
        let probe = capnp_rpc::new_client(AdmissionProbe {
            issued,
            calls: self.calls.clone(),
            case: self.case,
        });
        results.get().set_executor(probe);
        Ok(())
    }
}

// Pause before ownership transfer without launching a second child or
// exposing the issued Executor as an alternative to the policy decision.
struct AdmissionProbe {
    issued: executor::Client,
    calls: Rc<Calls>,
    case: Case,
}

impl executor::Server for AdmissionProbe {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut results: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        if self.case == Case::CancelInspect {
            self.calls.signals.cancel.notify_one();
            return std::future::pending().await;
        }
        let info = self.issued.executable_cid_request().send().promise.await?;
        results.set(info.get()?)
    }

    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let calls = &self.calls;
        calls.spawn_attempts.set(calls.spawn_attempts.get() + 1);
        let request = params.get()?;
        assert!(request.get_pipe_stderr());
        let args = request.get_args()?;
        assert_eq!(args.len(), 3);
        assert_eq!(args.get(0)?.to_str()?, "hello.glia");
        assert_eq!(args.get(1)?.to_str()?, "--flag");
        assert_eq!(args.get(2)?.to_str()?, "two words");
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
        if self.case == Case::RefuseSpawn {
            return Err(capnp::Error::failed("policy refused spawn".into()));
        }
        let mut spawn = self.issued.spawn_request();
        spawn.set(request)?;
        let response = spawn.send().promise.await?;
        let admitted = response.get()?;
        let process = admitted.get_process()?;
        assert!(!calls.started.replace(true));
        match self.case {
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
            self.case,
            Case::CancelSpawn
                | Case::CancelStreams
                | Case::DisconnectWait
                | Case::WithholdKillReply
        ) {
            results
                .get()
                .set_process(capnp_rpc::new_client(CleanupProbe {
                    process,
                    case: self.case,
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
            Self::ExitStatus => ERROR_EXIT,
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
                    // Reading input proves spawn returned and all streams opened.
                    let mut input = futures::stream::poll_fn(|_| {
                        if !signals.input.swap(true, Ordering::SeqCst)
                            && !matches!(
                                self,
                                Self::Success | Self::Image(Image::Exact) | Self::ExitStatus
                            )
                        {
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
                    let command = RunArgs {
                        container: false,
                        host: crate::auth_cmd::LocalHost::default(),
                        argv: ["hello.glia", "--flag", "two words"]
                            .map(String::from)
                            .into(),
                    };
                    let local = LocalOperand::classify(&command.argv[0])?;
                    if self == Self::CancelBeforeCompile {
                        signals.cancel.notify_one();
                    }
                    local
                        .run(session, command, io, async |grant, path, interrupt| {
                            assert_ne!(self, Self::CancelBeforeCompile);
                            assert_eq!(grant.get_peer_id()?, peer.to_bytes());
                            assert_eq!(path, std::path::Path::new("hello.glia"));
                            assert!(!signals.input.load(Ordering::SeqCst));
                            if self == Self::CompileFailed {
                                anyhow::bail!("compiler refused source");
                            }
                            if self == Self::CancelCompile {
                                signals.cancel.notify_one();
                                interrupt.await?;
                                anyhow::bail!("compiler cancelled after cleanup");
                            }
                            // Validate a real component in place of the installed compiler.
                            let bytes = wat::parse_str(self.component())?;
                            let features = wasmparser::WasmFeatures::default()
                                | wasmparser::WasmFeatures::CM_ASYNC_STACKFUL;
                            wasmparser::Validator::new_with_features(features)
                                .validate_all(&bytes)?;
                            signals
                                .accepted
                                .set(bytes.clone())
                                .expect("only one accepted output");
                            if matches!(self, Self::Retire | Self::Image(Image::Retired)) {
                                epochs.send_modify(|e| e.seq += 1);
                            }
                            if self == Self::CancelBeforeLoad {
                                signals.cancel.notify_one();
                            }
                            // Completion can race a compiler that already
                            // observed the shared signal while draining work.
                            if self == Self::InterruptConsumed {
                                signals.cancel.notify_one();
                                interrupt.await?;
                            }
                            Ok(bytes)
                        })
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
        let compiled = !matches!(
            self,
            Self::CompileFailed | Self::CancelBeforeCompile | Self::CancelCompile
        );
        assert_eq!(calls.signals.accepted.get().is_some(), compiled);
        let running = matches!(self, Self::CancelRunning | Self::Disconnect);
        let cleanup = matches!(
            self,
            Self::CancelSpawn
                | Self::CancelStreams
                | Self::DisconnectWait
                | Self::WithholdKillReply
        );
        let completed = matches!(
            self,
            Self::Success | Self::Image(Image::Exact) | Self::ExitStatus
        );
        let admitted = running || cleanup || completed || self == Self::DisconnectSpawn;
        let loaded = compiled
            && !matches!(
                self,
                Self::CompileOnly
                    | Self::Retire
                    | Self::CancelBeforeLoad
                    | Self::InterruptConsumed
                    | Self::Image(_)
                    | Self::EmptyDesignation
            );
        assert_eq!(calls.loads.get(), usize::from(loaded));
        assert_eq!(
            calls.spawn_attempts.get(),
            usize::from(
                admitted || matches!(self, Self::RefuseSpawn | Self::Image(Image::ZeroFuel))
            ),
            "{self:?}: {result:?}"
        );
        assert_eq!(calls.started.get(), admitted, "{self:?}: {result:?}");
        assert_eq!(calls.killed.get(), cleanup);
        assert_eq!(calls.waited.get(), cleanup);
        if !completed {
            assert_eq!(calls.signals.input.load(Ordering::SeqCst), running);
        }
        let expected = match self {
            Self::Success | Self::Image(Image::Exact) => {
                return assert_eq!(result.unwrap(), ExitCode::SUCCESS)
            }
            // A run returning an error must surface as a non-zero exit status,
            // not a transport error, through the user-bound Runtime.
            Self::ExitStatus => {
                let code = result.unwrap();
                return assert_ne!(
                    code,
                    ExitCode::SUCCESS,
                    "expected a non-zero exit status, got {code:?}"
                );
            }
            // Piped stderr requires initialization before Process handoff.
            Self::Image(Image::ZeroFuel) => "failed to initialize",
            Self::Image(Image::Mismatch) => "does not match",
            Self::Image(Image::Duplicate) => "duplicate command.executor",
            Self::Image(Image::Ambiguous) => "ambiguous execution authority",
            Self::Image(Image::Unrelated) => "session lacks execution authority",
            Self::Image(Image::Retired) => "epoch",
            Self::CompileFailed => "compiler refused source",
            Self::CancelBeforeCompile => "user Terminal request cancelled",
            Self::CancelCompile => "compiler cancelled after cleanup",
            Self::InterruptConsumed => "compilation interrupted",
            Self::EmptyDesignation => "empty command.executor",
            Self::CompileOnly => "session lacks execution authority",
            Self::RefuseLoad => "policy refused load",
            Self::RefuseSpawn => "policy refused spawn",
            Self::Retire => "epoch",
            Self::Substitute => "does not match",
            Self::WrongOutcome => "wrong bytecode identity",
            Self::UnexpectedSource => "inconsistent executable source",
            Self::UnexpectedContainer => "unexpected container metadata",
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
            Self::InterruptConsumed
            | Self::CancelBeforeLoad
            | Self::CancelLoad
            | Self::CancelInspect
            | Self::DisconnectLoad => "command not dispatched",
            Self::CancelRunning
            | Self::CancelSpawn
            | Self::CancelStreams
            | Self::WithholdKillReply => "command termination confirmed",
            Self::Disconnect
            | Self::DisconnectSpawn
            | Self::DisconnectWait
            | Self::Image(Image::ZeroFuel) => "command cleanup unconfirmed",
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
async fn non_zero_exit_status_propagates_through_the_user_bound_runtime() {
    // The issued Runtime executes a component whose run returns an error. The
    // CLI must surface a non-zero exit status rather than a transport error.
    timeout(SETUP_TIMEOUT, Case::ExitStatus.run())
        .await
        .unwrap_or_else(|_| panic!("timeout: ExitStatus"));
}

#[tokio::test]
async fn exact_bytes_require_independent_live_execution() {
    for case in [
        Case::CompileFailed,
        Case::CancelBeforeCompile,
        Case::CancelCompile,
        Case::InterruptConsumed,
        Case::EmptyDesignation,
        Case::Success,
        Case::CompileOnly,
        Case::RefuseLoad,
        Case::RefuseSpawn,
        Case::Retire,
        Case::Substitute,
        Case::WrongOutcome,
        Case::UnexpectedSource,
        Case::UnexpectedContainer,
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
async fn only_the_designated_image_can_run_with_its_original_limits() {
    for image in [
        Image::Exact,
        Image::ZeroFuel,
        Image::Mismatch,
        Image::Retired,
        Image::Duplicate,
        Image::Ambiguous,
        Image::Unrelated,
    ] {
        timeout(SETUP_TIMEOUT, Case::Image(image).run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {image:?}"));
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
                        container: false,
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
    // These are independent invocations against one disposable listener.
    // Run the native entry points outside the duplex probe's Tokio runtime.
    #[cfg(unix)]
    tokio::task::spawn_blocking(move || owner_terminal_local_files(matches)).await??;
    let bytes = std::fs::read(std::env::var("WW_COMMAND_FIXTURE")?)?;
    let input = vec![0xab; 300_000];
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let command = RunArgs {
        container: false,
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
            LocalOperand::classify(&command.argv[0])?
                .run(session, command, io, async |_, path, _| {
                    assert_eq!(path, std::path::Path::new("hello.glia"));
                    Ok(bytes)
                })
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

#[cfg(unix)]
fn owner_terminal_local_files(matches: clap::ArgMatches) -> Result<()> {
    use crate::auth_cmd::LocalHost;
    use clap::FromArgMatches;
    use std::path::Path;
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("hello.glia");
    let wasm = dir.path().join("hello.wasm");
    let host = LocalHost::from_arg_matches(&matches)?;
    let command = |path: &Path| RunArgs {
        container: false,
        host: host.clone(),
        argv: vec![path.to_str().unwrap().into()],
    };

    // Stand in for compile_local with a local WAT file. Each invocation
    // must read the current source, without consulting an adjacent artifact.
    let wat = COMMAND;
    for (text, expected) in [
        (wat.to_owned(), ExitCode::SUCCESS),
        (wat.replace("i32.const 0", "i32.const 1"), ExitCode::FAILURE),
    ] {
        std::fs::write(&source, text)?;
        let result = command(&source).execute_local(
            LocalOperand::classify(source.to_str().unwrap())?,
            async |_, path, _| {
                assert_eq!(path, source);
                Ok(wat::parse_file(path)?)
            },
        )?;
        assert_eq!(result, expected);
        assert!(!wasm.exists());
    }
    std::fs::write(&wasm, wat::parse_str(wat)?)?;
    let result = command(&wasm).execute_local(
        LocalOperand::classify(wasm.to_str().unwrap())?,
        async |_, _, _| panic!("component selected the compiler"),
    )?;
    assert_eq!(result, ExitCode::SUCCESS);
    Ok(())
}

#[tokio::test]
async fn executor_identity_requires_canonical_binary_wasm_cid() {
    struct Id(Vec<u8>);
    impl executor::Server for Id {
        async fn executable_cid(
            self: Rc<Self>,
            _: executor::ExecutableCidParams,
            mut results: executor::ExecutableCidResults,
        ) -> capnp::Result<()> {
            results.get().set_cid(&self.0);
            Ok(())
        }
    }

    let cid = cell::routing_key::derive(b"identity");
    let valid = capnp_rpc::new_client(Id(cid.to_bytes()));
    assert_eq!(super::executor_info(&valid, false).await.unwrap(), cid);
    let mut trailing = cid.to_bytes();
    trailing.push(0);
    let manifest = [vec![1, 0x55, 0x12, 32], vec![7; 32]].concat();
    for invalid in [vec![], cid.to_string().into_bytes(), trailing, manifest] {
        let client = capnp_rpc::new_client(Id(invalid));
        assert!(super::executor_info(&client, false).await.is_err());
    }
}
