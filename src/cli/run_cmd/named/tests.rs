//! Exercise named command resolution over a real two-party Terminal.
use super::*;
use crate::auth_cmd::tests::{exercise_client, serve};
use crate::run_cmd::search::{PathPattern, SearchPath};
use authority::{Epoch, TerminalServer};
use cid::Cid;
use libp2p::PeerId;
use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;
use tokio::sync::{watch, Notify};
use tokio::time::timeout;
use ww::system_capnp::{byte_stream, executor, membrane, process, runtime};

fn directory(seed: u8) -> Cid {
    let hash = cid::multihash::Multihash::wrap(0x12, &[seed; 32]).unwrap();
    Cid::new_v1(0x70, hash)
}

fn bytecode() -> Cid {
    cell::routing_key::derive(b"named command component")
}

fn other_bytecode() -> Cid {
    cell::routing_key::derive(b"different component")
}

#[derive(Default)]
struct Calls {
    loads: Cell<usize>,
    inspections: Cell<usize>,
    spawns: Cell<usize>,
    roots: RefCell<Vec<Cid>>,
    args: RefCell<Vec<String>>,
    stdin: RefCell<Vec<u8>>,
    stdin_closed: Notify,
    cancel: Notify,
    retired: Cell<bool>,
    path_inputs: RefCell<Vec<PathInput>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PathInput {
    Bytecode(Vec<u8>),
    Cid(Cid),
    Unixfs { root: Cid, components: Vec<String> },
}

impl PathInput {
    fn from_params(params: runtime::LoadParams) -> capnp::Result<Self> {
        match Executable::read(params.get()?.get_executable()?)
            .map_err(|error| capnp::Error::failed(error.to_string()))?
        {
            Executable::Bytecode(bytes) => Ok(Self::Bytecode(bytes.to_vec())),
            Executable::Cid(cid) => Ok(Self::Cid(cid)),
            Executable::Unixfs { root, components } => Ok(Self::Unixfs { root, components }),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Case {
    Success,
    MissingFirst,
    EmptyPath,
    NoAuthority,
    NoRuntime,
    AllMissing,
    Directory,
    MalformedOutcome,
    MissingWithExecutor,
    RefuseFirst,
    Substitute,
    InvalidPath,
    RetireBeforeLoad,
    RetireBetween,
    RetireAfterLoad,
    CancelLoad,
}

impl Case {
    fn path(self) -> Vec<Vec<u8>> {
        let first = directory(1);
        let second = directory(2);
        match self {
            Self::EmptyPath => vec![],
            Self::InvalidPath => vec![vec![1, 0x55, 0x12, 32]],
            _ => vec![first.to_bytes(), second.to_bytes()],
        }
    }

    fn has_runtime(self) -> bool {
        self != Self::NoRuntime && self != Self::NoAuthority
    }
}

struct RuntimeProbe {
    case: Case,
    calls: Rc<Calls>,
    epochs: watch::Sender<Epoch>,
    peer: PeerId,
}

fn executor_client(reported: String, calls: Rc<Calls>, peer: PeerId) -> executor::Client {
    capnp_rpc::new_client(FakeExecutor {
        reported,
        peer,
        calls,
    })
}

fn make_executor(case: Case, calls: Rc<Calls>, peer: PeerId) -> executor::Client {
    let reported = if case == Case::Substitute {
        other_bytecode().to_string()
    } else {
        bytecode().to_string()
    };
    executor_client(reported, calls, peer)
}

impl runtime::Server for RuntimeProbe {
    async fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        mut results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        let (root, components) = match Executable::read(params.get()?.get_executable()?)
            .map_err(|error| capnp::Error::failed(error.to_string()))?
        {
            Executable::Unixfs { root, components } => (root, components),
            _ => return Err(capnp::Error::failed("expected Unixfs executable".into())),
        };
        assert!(components.len() == 1 && components[0] == "welcome.wasm");
        self.calls.loads.set(self.calls.loads.get() + 1);
        self.calls.roots.borrow_mut().push(root);
        if self.case == Case::RetireBeforeLoad || self.epochs.borrow().seq != 0 {
            return Err(authority::stale_epoch_error("execution epoch expired"));
        }
        let first = directory(1);
        match self.case {
            Case::CancelLoad => {
                self.calls.cancel.notify_one();
                std::future::pending().await
            }
            Case::AllMissing => {
                results.get().init_outcome().set_missing(());
                Ok(())
            }
            Case::RefuseFirst if root == first => {
                Err(capnp::Error::failed("named retrieval failed".into()))
            }
            Case::MissingFirst | Case::RetireBetween if root == first => {
                if self.case == Case::RetireBetween {
                    self.epochs.send_modify(|epoch| epoch.seq += 1);
                }
                results.get().init_outcome().set_missing(());
                Ok(())
            }
            Case::Directory if root == first => {
                results
                    .get()
                    .init_outcome()
                    .init_directory()
                    .set_bytes(&directory(3).to_bytes());
                Ok(())
            }
            Case::MalformedOutcome if root == first => {
                let executor = make_executor(self.case, self.calls.clone(), self.peer);
                let mut reply = results.get();
                let mut loaded = reply.reborrow().init_outcome().init_loaded();
                loaded
                    .reborrow()
                    .init_bytecode_cid()
                    .set_bytes(&bytecode().to_bytes());
                reply.set_executor(executor);
                Ok(())
            }
            Case::MissingWithExecutor if root == first => {
                let executor = make_executor(self.case, self.calls.clone(), self.peer);
                results.get().init_outcome().set_missing(());
                results.get().set_executor(executor);
                Ok(())
            }
            _ => {
                let executor = make_executor(self.case, self.calls.clone(), self.peer);
                let mut reply = results.get();
                let mut loaded = reply.reborrow().init_outcome().init_loaded();
                loaded
                    .reborrow()
                    .init_bytecode_cid()
                    .set_bytes(&bytecode().to_bytes());
                loaded
                    .init_source_file()
                    .set_bytes(&directory(9).to_bytes());
                reply.set_executor(executor);
                if self.case == Case::RetireAfterLoad {
                    self.calls.retired.set(true);
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PathCase {
    LocalOnly,
    LocalWinsOverHost,
    HostWinsOverLocal,
    LocalMissingThenHost,
    LocalMalformedStops,
    HostFailureStops,
    MissingLocalDirectory,
    LocalEntryNotDirectory,
    EmptyPathDisabled,
    LocalImageExecutor,
    LocalImageMismatch,
}

struct PathRuntime {
    case: PathCase,
    calls: Rc<Calls>,
    peer: PeerId,
}

impl runtime::Server for PathRuntime {
    async fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        mut results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        let input = PathInput::from_params(params)?;
        self.calls.loads.set(self.calls.loads.get() + 1);
        self.calls.path_inputs.borrow_mut().push(input.clone());
        match input {
            PathInput::Bytecode(bytes) => {
                if self.case == PathCase::LocalMalformedStops {
                    return Err(capnp::Error::failed("malformed local component".into()));
                }
                let cid = cell::routing_key::derive(&bytes);
                let executor = executor_client(cid.to_string(), self.calls.clone(), self.peer);
                let mut reply = results.get();
                let mut loaded = reply.reborrow().init_outcome().init_loaded();
                loaded
                    .reborrow()
                    .init_bytecode_cid()
                    .set_bytes(&cid.to_bytes());
                reply.set_executor(executor);
                Ok(())
            }
            PathInput::Unixfs { .. } => {
                if self.case == PathCase::HostFailureStops {
                    return Err(capnp::Error::failed("host retrieval failed".into()));
                }
                let executor =
                    executor_client(bytecode().to_string(), self.calls.clone(), self.peer);
                let mut reply = results.get();
                let mut loaded = reply.reborrow().init_outcome().init_loaded();
                loaded
                    .reborrow()
                    .init_bytecode_cid()
                    .set_bytes(&bytecode().to_bytes());
                loaded
                    .init_source_file()
                    .set_bytes(&directory(9).to_bytes());
                reply.set_executor(executor);
                Ok(())
            }
            PathInput::Cid(_) => Err(capnp::Error::failed("unexpected CID input".into())),
        }
    }
}

struct Session {
    peer: PeerId,
    runtime: Option<runtime::Client>,
    path: Vec<Vec<u8>>,
    image: Option<executor::Client>,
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
        let mut entries = grant.reborrow().init_command_path(self.path.len() as u32);
        for (index, bytes) in self.path.iter().enumerate() {
            entries.reborrow().get(index as u32).set_bytes(bytes);
        }
        if let Some(executor) = &self.image {
            let mut extra = grant.reborrow().init_extras(1).get(0);
            extra.set_name("command.executor");
            extra
                .init_cap()
                .set_as_capability(executor.client.clone().hook);
        }
        Ok(())
    }
}

struct FakeExecutor {
    reported: String,
    peer: PeerId,
    calls: Rc<Calls>,
}

impl executor::Server for FakeExecutor {
    async fn bytecode_cid(
        self: Rc<Self>,
        _: executor::BytecodeCidParams,
        mut results: executor::BytecodeCidResults,
    ) -> capnp::Result<()> {
        self.calls.inspections.set(self.calls.inspections.get() + 1);
        if self.calls.retired.get() {
            return Err(authority::stale_epoch_error("execution epoch expired"));
        }
        let mut info = results.get();
        info.set_cid(&self.reported);
        info.set_supports_piped_stderr(true);
        Ok(())
    }

    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let calls = &self.calls;
        calls.spawns.set(calls.spawns.get() + 1);
        let request = params.get()?;
        assert!(request.get_pipe_stderr());
        let mut args = Vec::new();
        for arg in request.get_args()? {
            args.push(arg?.to_str()?.to_owned());
        }
        *calls.args.borrow_mut() = args;
        let child = request
            .get_membrane()?
            .graft_request()
            .send()
            .promise
            .await?;
        let child = child.get()?;
        assert_eq!(child.get_peer_id()?, self.peer.to_bytes());
        assert!(!child.has_runtime() && !child.has_identity() && !child.has_authority());
        assert!(!child.has_network() && !child.has_routing() && !child.has_stat());
        assert!(child.get_extras()?.is_empty());
        assert!(authority::command_path(child)?.is_empty());
        results
            .get()
            .set_process(capnp_rpc::new_client(FakeProcess {
                calls: calls.clone(),
            }));
        results.get().init_instance_id().set_bytes(&[7; 32]);
        Ok(())
    }
}

struct FakeProcess {
    calls: Rc<Calls>,
}

impl process::Server for FakeProcess {
    async fn stdin(
        self: Rc<Self>,
        _: process::StdinParams,
        mut results: process::StdinResults,
    ) -> capnp::Result<()> {
        results.get().set_stream(capnp_rpc::new_client(FakeInput {
            calls: self.calls.clone(),
        }));
        Ok(())
    }

    async fn stdout(
        self: Rc<Self>,
        _: process::StdoutParams,
        mut results: process::StdoutResults,
    ) -> capnp::Result<()> {
        results.get().set_stream(capnp_rpc::new_client(FakeOutput {
            data: b"out".to_vec(),
            offset: Cell::new(0),
        }));
        Ok(())
    }

    async fn stderr(
        self: Rc<Self>,
        _: process::StderrParams,
        mut results: process::StderrResults,
    ) -> capnp::Result<()> {
        results.get().set_stream(capnp_rpc::new_client(FakeOutput {
            data: b"err".to_vec(),
            offset: Cell::new(0),
        }));
        Ok(())
    }

    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut results: process::WaitResults,
    ) -> capnp::Result<()> {
        self.calls.stdin_closed.notified().await;
        results.get().set_exit_code(7);
        Ok(())
    }

    async fn kill(
        self: Rc<Self>,
        _: process::KillParams,
        _: process::KillResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

struct FakeInput {
    calls: Rc<Calls>,
}

impl byte_stream::Server for FakeInput {
    async fn read(
        self: Rc<Self>,
        _: byte_stream::ReadParams,
        mut results: byte_stream::ReadResults,
    ) -> capnp::Result<()> {
        results.get().set_data(&[]);
        Ok(())
    }

    async fn write(
        self: Rc<Self>,
        params: byte_stream::WriteParams,
        _: byte_stream::WriteResults,
    ) -> capnp::Result<()> {
        self.calls
            .stdin
            .borrow_mut()
            .extend_from_slice(params.get()?.get_data()?);
        Ok(())
    }

    async fn close(
        self: Rc<Self>,
        _: byte_stream::CloseParams,
        _: byte_stream::CloseResults,
    ) -> capnp::Result<()> {
        self.calls.stdin_closed.notify_one();
        Ok(())
    }
}

struct FakeOutput {
    data: Vec<u8>,
    offset: Cell<usize>,
}

impl byte_stream::Server for FakeOutput {
    async fn read(
        self: Rc<Self>,
        params: byte_stream::ReadParams,
        mut results: byte_stream::ReadResults,
    ) -> capnp::Result<()> {
        let max = params.get()?.get_max_bytes() as usize;
        let start = self.offset.get();
        let end = start.saturating_add(max).min(self.data.len());
        let data = if start < end {
            &self.data[start..end]
        } else {
            &[]
        };
        self.offset.set(end);
        results.get().set_data(data);
        Ok(())
    }

    async fn write(
        self: Rc<Self>,
        _: byte_stream::WriteParams,
        _: byte_stream::WriteResults,
    ) -> capnp::Result<()> {
        Ok(())
    }

    async fn close(
        self: Rc<Self>,
        _: byte_stream::CloseParams,
        _: byte_stream::CloseResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

impl Case {
    async fn run(self) {
        let identity = ww::keys::generate().unwrap();
        let key = ww::keys::to_libp2p(&identity).unwrap();
        let pin = key.public().to_peer_id();
        let calls = Rc::new(Calls::default());
        let (epochs, _) = watch::channel(Epoch::zero());
        let runtime = self.has_runtime().then(|| {
            capnp_rpc::new_client(RuntimeProbe {
                case: self,
                calls: calls.clone(),
                epochs: epochs.clone(),
                peer: pin,
            })
        });
        let image = (self == Case::NoRuntime).then(|| make_executor(self, calls.clone(), pin));
        let terminal = TerminalServer::new(
            identity.verifying_key(),
            capnp_rpc::new_client(Session {
                peer: pin,
                runtime,
                path: self.path(),
                image,
            }),
            authority::user_terminal_domain(&pin),
            epochs.subscribe(),
        );
        let command = RunArgs {
            host: crate::auth_cmd::LocalHost::default(),
            argv: ["welcome", "--flag", "two words"].map(String::from).into(),
        };
        let signals = calls.clone();
        let retire = epochs.clone();
        let (result, stdout, stderr) = tokio::task::LocalSet::new()
            .run_until(async move {
                let (client, stream) = tokio::io::duplex(8192);
                let server = serve(capnp_rpc::new_client(terminal), stream);
                let interrupt = async {
                    signals.cancel.notified().await;
                    Ok(())
                };
                let result = exercise_client(client, pin, key, interrupt, async move |session| {
                    if self == Case::RetireBeforeLoad {
                        retire.send_modify(|epoch| epoch.seq += 1);
                    }
                    let mut input = b"hello input".as_slice();
                    let mut stdout = Vec::new();
                    let mut stderr = Vec::new();
                    let result = {
                        let io = CommandIo {
                            stdin: &mut input,
                            stdout: &mut stdout,
                            stderr: &mut stderr,
                            terminal: false,
                        };
                        run(
                            session,
                            "welcome",
                            command,
                            io,
                            SearchPath::Patterns(vec![PathPattern::Host]),
                        )
                        .await
                    };
                    Ok((result, stdout, stderr))
                })
                .await
                .unwrap();
                let closed = tokio::time::timeout(SETUP_TIMEOUT, server).await;
                assert!(closed.is_ok(), "Terminal server did not close: {self:?}");
                closed.unwrap().unwrap().unwrap();
                result
            })
            .await;
        match self {
            Case::Success | Case::MissingFirst => {
                assert_eq!(result.unwrap(), ExitCode::from(7), "{self:?}");
                let expected_loads = if self == Case::MissingFirst { 2 } else { 1 };
                assert_eq!(calls.loads.get(), expected_loads, "{self:?}");
                assert_eq!(calls.inspections.get(), 1, "{self:?}");
                assert_eq!(calls.spawns.get(), 1, "{self:?}");
                let roots = calls.roots.borrow();
                if self == Case::MissingFirst {
                    assert_eq!(roots.as_slice(), &[directory(1), directory(2)]);
                } else {
                    assert_eq!(roots.as_slice(), &[directory(1)]);
                }
                assert_eq!(
                    calls.args.borrow().as_slice(),
                    ["welcome", "--flag", "two words"]
                );
                assert_eq!(calls.stdin.borrow().as_slice(), b"hello input");
                assert_eq!(stdout, b"out");
                assert_eq!(stderr, b"err");
            }
            _ => {
                let (expected, loads, inspections, spawns, roots) = match self {
                    Case::EmptyPath => ("not found", 0, 0, 0, vec![]),
                    Case::NoAuthority => ("session lacks execution authority", 0, 0, 0, vec![]),
                    Case::NoRuntime => (
                        "session lacks Runtime for immutable command search",
                        0,
                        0,
                        0,
                        vec![],
                    ),
                    Case::AllMissing => ("not found", 2, 0, 0, vec![directory(1), directory(2)]),
                    Case::Directory => ("directory", 1, 0, 0, vec![directory(1)]),
                    Case::MalformedOutcome => (
                        "inconsistent executable source",
                        1,
                        0,
                        0,
                        vec![directory(1)],
                    ),
                    Case::MissingWithExecutor => {
                        ("invalid load outcome", 1, 0, 0, vec![directory(1)])
                    }
                    Case::RefuseFirst => (
                        "Host refused to load command component",
                        1,
                        0,
                        0,
                        vec![directory(1)],
                    ),
                    Case::Substitute => ("does not match", 1, 1, 0, vec![directory(1)]),
                    Case::InvalidPath => ("invalid command directory CID", 0, 0, 0, vec![]),
                    Case::RetireBeforeLoad => ("epoch", 1, 0, 0, vec![directory(1)]),
                    Case::RetireBetween => ("epoch", 2, 0, 0, vec![directory(1), directory(2)]),
                    Case::RetireAfterLoad => ("epoch", 1, 1, 0, vec![directory(1)]),
                    Case::CancelLoad => ("cancelled", 1, 0, 0, vec![directory(1)]),
                    Case::Success | Case::MissingFirst => unreachable!(),
                };
                let error = format!("{:#}", result.unwrap_err());
                assert!(error.contains(expected), "{self:?}: {error}");
                assert_eq!(calls.loads.get(), loads, "{self:?}");
                assert_eq!(calls.inspections.get(), inspections, "{self:?}");
                assert_eq!(calls.spawns.get(), spawns, "{self:?}");
                assert_eq!(calls.roots.borrow().as_slice(), roots.as_slice());
            }
        }
    }
}

#[tokio::test]
async fn named_commands_resolve_only_through_disclosed_ordered_directories() {
    for case in [
        Case::Success,
        Case::MissingFirst,
        Case::EmptyPath,
        Case::NoAuthority,
        Case::NoRuntime,
        Case::AllMissing,
        Case::Directory,
        Case::MalformedOutcome,
        Case::MissingWithExecutor,
        Case::RefuseFirst,
        Case::Substitute,
        Case::InvalidPath,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}

#[tokio::test]
async fn named_command_resolution_respects_retirement_and_cancellation() {
    for case in [
        Case::RetireBeforeLoad,
        Case::RetireBetween,
        Case::RetireAfterLoad,
        Case::CancelLoad,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}

fn local_named_bytes() -> Vec<u8> {
    b"local named command".to_vec()
}

fn host_named_input() -> PathInput {
    PathInput::Unixfs {
        root: directory(1),
        components: vec!["welcome.wasm".into()],
    }
}

impl PathCase {
    async fn run(self) {
        let identity = ww::keys::generate().unwrap();
        let key = ww::keys::to_libp2p(&identity).unwrap();
        let pin = key.public().to_peer_id();
        let calls = Rc::new(Calls::default());
        let (epochs, _) = watch::channel(Epoch::zero());
        let temp = tempfile::tempdir().unwrap();
        let local_dir = temp.path().join("bin");
        std::fs::create_dir_all(&local_dir).unwrap();
        let local_file = local_dir.join("welcome.wasm");
        match self {
            Self::LocalOnly
            | Self::LocalWinsOverHost
            | Self::HostWinsOverLocal
            | Self::HostFailureStops
            | Self::LocalImageExecutor
            | Self::LocalImageMismatch => {
                std::fs::write(&local_file, local_named_bytes()).unwrap();
            }
            Self::LocalMalformedStops => {
                std::fs::write(&local_file, b"malformed local component").unwrap();
            }
            Self::LocalMissingThenHost => {}
            Self::MissingLocalDirectory => {}
            Self::LocalEntryNotDirectory => {
                std::fs::write(temp.path().join("not-dir"), b"file").unwrap();
            }
            Self::EmptyPathDisabled => {}
        }
        let config = match self {
            Self::LocalOnly => SearchPath::Patterns(vec![PathPattern::Local(local_dir.clone())]),
            Self::LocalWinsOverHost => SearchPath::Patterns(vec![
                PathPattern::Local(local_dir.clone()),
                PathPattern::Host,
            ]),
            Self::HostWinsOverLocal | Self::HostFailureStops => SearchPath::Patterns(vec![
                PathPattern::Host,
                PathPattern::Local(local_dir.clone()),
            ]),
            Self::LocalMissingThenHost => SearchPath::Patterns(vec![
                PathPattern::Local(local_dir.clone()),
                PathPattern::Host,
            ]),
            Self::LocalMalformedStops => SearchPath::Patterns(vec![
                PathPattern::Local(local_dir.clone()),
                PathPattern::Host,
            ]),
            Self::MissingLocalDirectory => SearchPath::Patterns(vec![
                PathPattern::Local(temp.path().join("absent")),
                PathPattern::Host,
            ]),
            Self::LocalEntryNotDirectory => SearchPath::Patterns(vec![
                PathPattern::Local(temp.path().join("not-dir")),
                PathPattern::Host,
            ]),
            Self::EmptyPathDisabled => SearchPath::Disabled,
            Self::LocalImageExecutor | Self::LocalImageMismatch => {
                SearchPath::Patterns(vec![PathPattern::Local(local_dir.clone())])
            }
        };
        let no_host = matches!(
            self,
            Self::LocalOnly
                | Self::EmptyPathDisabled
                | Self::LocalImageExecutor
                | Self::LocalImageMismatch
        );
        let command_path = if no_host {
            // Local-only configurations must not read or validate policy paths.
            vec![vec![1, 0x55, 0x12, 32]]
        } else {
            vec![directory(1).to_bytes()]
        };
        let image = match self {
            Self::LocalImageExecutor => Some(executor_client(
                cell::routing_key::derive(&local_named_bytes()).to_string(),
                calls.clone(),
                pin,
            )),
            Self::LocalImageMismatch => Some(executor_client(
                other_bytecode().to_string(),
                calls.clone(),
                pin,
            )),
            _ => None,
        };
        let runtime =
            (!matches!(self, Self::LocalImageExecutor | Self::LocalImageMismatch)).then(|| {
                capnp_rpc::new_client(PathRuntime {
                    case: self,
                    calls: calls.clone(),
                    peer: pin,
                })
            });
        let terminal = TerminalServer::new(
            identity.verifying_key(),
            capnp_rpc::new_client(Session {
                peer: pin,
                runtime,
                path: command_path,
                image,
            }),
            authority::user_terminal_domain(&pin),
            epochs.subscribe(),
        );
        let command = RunArgs {
            host: crate::auth_cmd::LocalHost::default(),
            argv: ["welcome", "--flag", "two words"].map(String::from).into(),
        };
        let (result, stdout, stderr) = tokio::task::LocalSet::new()
            .run_until(async move {
                let (client, stream) = tokio::io::duplex(8192);
                let server = serve(capnp_rpc::new_client(terminal), stream);
                let result = exercise_client(
                    client,
                    pin,
                    key,
                    std::future::pending(),
                    async move |session| {
                        let mut input = b"hello input".as_slice();
                        let mut stdout = Vec::new();
                        let mut stderr = Vec::new();
                        let result = {
                            let io = CommandIo {
                                stdin: &mut input,
                                stdout: &mut stdout,
                                stderr: &mut stderr,
                                terminal: false,
                            };
                            run(session, "welcome", command, io, config).await
                        };
                        Ok((result, stdout, stderr))
                    },
                )
                .await
                .unwrap();
                let closed = tokio::time::timeout(SETUP_TIMEOUT, server).await;
                assert!(closed.is_ok(), "Terminal server did not close: {self:?}");
                closed.unwrap().unwrap().unwrap();
                result
            })
            .await;
        match self {
            Self::LocalOnly
            | Self::LocalWinsOverHost
            | Self::HostWinsOverLocal
            | Self::LocalMissingThenHost
            | Self::LocalImageExecutor => {
                assert_eq!(result.unwrap(), ExitCode::from(7), "{self:?}");
                assert_eq!(calls.spawns.get(), 1, "{self:?}");
                assert_eq!(
                    *calls.args.borrow(),
                    vec!["welcome", "--flag", "two words"],
                    "{self:?}"
                );
                assert_eq!(stdout, b"out");
                assert_eq!(stderr, b"err");
                match self {
                    Self::LocalOnly | Self::LocalWinsOverHost => {
                        assert_eq!(calls.loads.get(), 1);
                        assert_eq!(
                            calls.path_inputs.borrow().as_slice(),
                            &[PathInput::Bytecode(local_named_bytes())]
                        );
                    }
                    Self::HostWinsOverLocal | Self::LocalMissingThenHost => {
                        assert_eq!(calls.loads.get(), 1);
                        assert_eq!(calls.path_inputs.borrow().as_slice(), &[host_named_input()]);
                    }
                    Self::LocalImageExecutor => {
                        assert_eq!(calls.loads.get(), 0);
                        assert_eq!(calls.inspections.get(), 1);
                        assert!(calls.path_inputs.borrow().is_empty());
                    }
                    _ => unreachable!(),
                }
            }
            _ => {
                let (expected, loads, inspections) = match self {
                    Self::LocalMalformedStops => ("malformed local component", 1, 0),
                    Self::HostFailureStops => ("host retrieval failed", 1, 0),
                    Self::MissingLocalDirectory => ("inspect command search directory", 0, 0),
                    Self::LocalEntryNotDirectory => ("is not a directory", 0, 0),
                    Self::EmptyPathDisabled => ("disabled by empty WW_PATH", 0, 0),
                    Self::LocalImageMismatch => ("does not match", 0, 1),
                    _ => unreachable!(),
                };
                let error = format!("{:#}", result.unwrap_err());
                assert!(error.contains(expected), "{self:?}: {error}");
                assert_eq!(calls.loads.get(), loads, "{self:?}");
                assert_eq!(calls.inspections.get(), inspections, "{self:?}");
                assert_eq!(calls.spawns.get(), 0, "{self:?}");
                let expected_inputs = match self {
                    Self::LocalMalformedStops => {
                        vec![PathInput::Bytecode(b"malformed local component".to_vec())]
                    }
                    Self::HostFailureStops => vec![host_named_input()],
                    _ => Vec::new(),
                };
                assert_eq!(
                    calls.path_inputs.borrow().as_slice(),
                    expected_inputs.as_slice()
                );
            }
        }
    }
}

#[tokio::test]
async fn ww_path_composition_controls_order_and_verified_absence() {
    for case in [
        PathCase::LocalOnly,
        PathCase::LocalWinsOverHost,
        PathCase::HostWinsOverLocal,
        PathCase::LocalMissingThenHost,
        PathCase::LocalMalformedStops,
        PathCase::HostFailureStops,
        PathCase::MissingLocalDirectory,
        PathCase::LocalEntryNotDirectory,
        PathCase::EmptyPathDisabled,
        PathCase::LocalImageExecutor,
        PathCase::LocalImageMismatch,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}
