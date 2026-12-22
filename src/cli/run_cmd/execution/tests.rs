//! Exercise the client over a real two-party Terminal. The policy controls
//! issuance and the Host owns the only filesystem cleanup root.
use super::*;
use crate::auth_cmd::tests::exercise;
use authority::{Epoch, EpochGuard, RegisteredPolicy, TerminalServer, UserId};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use tokio::sync::{watch, Notify};
use ww::launcher::issuance::{ExecutionCeiling, ExecutionFactory};
use ww::system_capnp::{auth_policy, membrane};

const COMMAND: &str = include_str!("../../../../tests/fixtures/counted-start-component.wat");
const SPIN: &str = include_str!("../../../../tests/fixtures/spinning-component.wat");

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    Success,
    CompileOnly,
    RefuseLoad,
    Retire,
    Substitute,
    CancelBeforeLoad,
    CancelLoad,
    CancelInspect,
    CancelSpawn,
    RefuseSpawn,
    CancelRunning,
    Disconnect,
}

#[derive(Default)]
struct Calls {
    logins: Cell<usize>,
    accepted: OnceCell<Vec<u8>>,
    loads: Cell<usize>,
    spawn_attempts: Cell<usize>,
    input: Cell<bool>,
    cancel: Notify,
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
        let bytes = params.get()?.get_wasm()?;
        assert_eq!(bytes, self.calls.accepted.get().unwrap());
        let mut load = self.issued.load_request();
        match self.case {
            Case::RefuseLoad => return Err(capnp::Error::failed("policy refused load".into())),
            Case::CancelLoad => {
                self.calls.cancel.notify_one();
                return std::future::pending().await;
            }
            Case::Substitute => load.get().set_wasm(&wat::parse_str(SPIN).unwrap()),
            _ => load.get().set_wasm(bytes),
        }
        let response = load.send().promise.await?;
        let issued = response.get()?.get_executor()?;
        let executor = match self.case {
            Case::CancelInspect | Case::CancelSpawn | Case::RefuseSpawn => {
                capnp_rpc::new_client(AdmissionProbe {
                    issued,
                    loader: self,
                })
            }
            _ => issued,
        };
        results.get().set_executor(executor);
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
            self.loader.calls.cancel.notify_one();
            return std::future::pending().await;
        }
        let info = self.issued.bytecode_cid_request().send().promise.await?;
        results.set(info.get()?)
    }

    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        _: executor::SpawnResults,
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
        assert!(!calls.input.get());
        if self.loader.case == Case::CancelSpawn {
            calls.cancel.notify_one();
            return std::future::pending().await;
        }
        Err(capnp::Error::failed("policy refused spawn".into()))
    }
}

impl Case {
    fn component(self) -> &'static str {
        match self {
            Self::CancelRunning | Self::Disconnect => SPIN,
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
        let interrupt = async {
            calls.cancel.notified().await;
            Ok(())
        };
        let result = exercise(
            capnp_rpc::new_client(terminal),
            peer,
            key,
            interrupt,
            async |session, connection| {
                // A successful in-memory WAT build stands in for the accepted
                // output of the installed toolchain. The launcher gets no path.
                let bytes = wat::parse_str(self.component())?;
                let features = wasmparser::WasmFeatures::default()
                    | wasmparser::WasmFeatures::CM_ASYNC_STACKFUL;
                wasmparser::Validator::new_with_features(features).validate_all(&bytes)?;
                calls.accepted.set(bytes).expect("only one accepted output");
                let bytes = calls.accepted.get().unwrap();
                if self == Self::Retire {
                    epochs.send_modify(|e| e.seq += 1);
                }
                if self == Self::CancelBeforeLoad {
                    calls.cancel.notify_one();
                }
                let execution = Execution::try_from(session)?;
                // Reading input proves spawn returned and all streams opened.
                let mut input = futures::stream::poll_fn(|_| {
                    if !calls.input.replace(true) && self != Self::Success {
                        assert!(resources.try_filesystem_scope().is_err());
                        match self {
                            Self::CancelRunning => calls.cancel.notify_one(),
                            Self::Disconnect => connection.shutdown(),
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
                let result = execution
                    .run_exact(
                        bytes,
                        RunArgs {
                            argv: vec!["hello.glia".into()],
                        },
                        io,
                    )
                    .await;
                // Keep driving the Host even when the caller can no longer wait.
                loop {
                    if let Ok((scope, owner, finalizer, _)) = resources.try_filesystem_scope() {
                        drop((scope, owner));
                        finalizer.run().await.unwrap();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                result
            },
        )
        .await;
        fs.shutdown().await.unwrap();
        assert_eq!(calls.logins.get(), 1);
        assert!(calls.accepted.get().is_some());
        let admitted = matches!(self, Self::Success | Self::CancelRunning | Self::Disconnect);
        let loaded = !matches!(
            self,
            Self::CompileOnly | Self::Retire | Self::CancelBeforeLoad
        );
        assert_eq!(calls.loads.get(), usize::from(loaded));
        assert_eq!(
            calls.spawn_attempts.get(),
            usize::from(matches!(self, Self::CancelSpawn | Self::RefuseSpawn))
        );
        if self != Self::Success {
            assert_eq!(calls.input.get(), admitted);
        }
        let expected = match self {
            Self::Success => return assert_eq!(result.unwrap(), ExitCode::SUCCESS),
            Self::CompileOnly => "session lacks execution authority",
            Self::RefuseLoad => "policy refused load",
            Self::RefuseSpawn => "policy refused spawn",
            Self::Retire => "epoch",
            Self::Substitute => "does not match",
            Self::CancelBeforeLoad
            | Self::CancelLoad
            | Self::CancelInspect
            | Self::CancelSpawn
            | Self::CancelRunning => "cancelled",
            Self::Disconnect => "cleanup unconfirmed",
        };
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains(expected), "{self:?}: {error}");
        if self == Self::CancelRunning {
            assert!(!error.contains("unconfirmed"), "{error}");
        }
    }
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
        Case::CancelRunning,
        Case::Disconnect,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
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
