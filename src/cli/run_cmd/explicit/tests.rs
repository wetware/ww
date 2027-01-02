//! Exercise authenticated explicit operand execution over a real two-party Terminal.
use super::*;
use crate::auth_cmd::tests::{exercise_client, serve};
use authority::{Epoch, TerminalServer};
use cell::executable::Executable;
use cid::Cid;
use libp2p::PeerId;
use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;
use tokio::sync::{watch, Notify};
use tokio::time::timeout;
use ww::system_capnp::{byte_stream, executor, membrane, process, runtime};

use super::super::execution::COMMAND_EXECUTOR;

fn directory(seed: u8) -> Cid {
    let hash = cid::multihash::Multihash::wrap(0x12, &[seed; 32]).unwrap();
    Cid::new_v1(0x70, hash)
}

fn bytecode() -> Cid {
    cell::routing_key::derive(b"explicit runtime component")
}

fn local_bytes() -> Vec<u8> {
    b"explicit runtime component".to_vec()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LoadInput {
    Bytecode(Vec<u8>),
    Cid(Cid),
    Unixfs { root: Cid, components: Vec<String> },
}

impl LoadInput {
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

#[derive(Default)]
struct Calls {
    loads: Cell<usize>,
    inputs: RefCell<Vec<LoadInput>>,
    inspections: Cell<usize>,
    spawns: Cell<usize>,
    args: RefCell<Vec<String>>,
    stdin: RefCell<Vec<u8>>,
    stdin_closed: Notify,
    retired: Cell<bool>,
}

#[cfg(native_cells)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Container {
    Direct,
    Runtime,
    LegacyRuntime,
    WrongManifest,
    WrongPlatform,
    Refused,
    WrongOutcome,
    WrongExecutor,
    WasmSource,
}

#[cfg(native_cells)]
fn manifest(seed: u8) -> Cid {
    Cid::new_v1(
        0x55,
        cid::multihash::Multihash::wrap(0x12, &[seed; 32]).unwrap(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Case {
    #[cfg(native_cells)]
    Container(Container),
    LocalRuntime,
    LocalImage,
    LocalImageMismatch,
    CidRuntime,
    UnixfsRuntime,
    DirectoryRuntime,
    BareCidDirectory,
    NestedDirectoryRuntime,
    MissingUnixfs,
    MissingMain,
    DirectoryMain,
    MalformedLoaded,
    RefuseLoad,
    NoAuthority,
    AmbiguousAuthority,
    DuplicateImage,
    EmptyImage,
    RetireRuntime,
    RetireImage,
}

impl Case {
    fn is_local(self) -> bool {
        matches!(
            self,
            Self::LocalRuntime | Self::LocalImage | Self::LocalImageMismatch | Self::RetireImage
        )
    }

    fn has_runtime(self) -> bool {
        #[cfg(native_cells)]
        if let Case::Container(case) = self {
            return case != Container::Direct;
        }
        matches!(
            self,
            Self::LocalRuntime
                | Self::CidRuntime
                | Self::UnixfsRuntime
                | Self::DirectoryRuntime
                | Self::BareCidDirectory
                | Self::NestedDirectoryRuntime
                | Self::MissingUnixfs
                | Self::MissingMain
                | Self::DirectoryMain
                | Self::MalformedLoaded
                | Self::RefuseLoad
                | Self::AmbiguousAuthority
                | Self::RetireRuntime
        )
    }

    fn source(self, dir: &std::path::Path) -> String {
        if self.is_local() {
            let path = dir.join("component.wasm");
            std::fs::write(&path, local_bytes()).unwrap();
            return path.to_str().unwrap().to_owned();
        }
        match self {
            #[cfg(native_cells)]
            Self::Container(_) => format!("registry.test/ns/image@sha256:{}", "07".repeat(32)),
            Self::CidRuntime => directory(9).to_string(),
            Self::UnixfsRuntime
            | Self::MissingUnixfs
            | Self::MalformedLoaded
            | Self::RefuseLoad => format!("/ipfs/{}/app.wasm", directory(1)),
            Self::DirectoryRuntime | Self::MissingMain | Self::DirectoryMain => {
                format!("/ipfs/{}", directory(1))
            }
            Self::BareCidDirectory => directory(1).to_string(),
            Self::NestedDirectoryRuntime => format!("/ipfs/{}/apps/demo", directory(1)),
            Self::RetireRuntime => format!("/ipfs/{}/file.wasm", directory(1)),
            _ => "missing.wasm".into(),
        }
    }
}

struct RuntimeProbe {
    case: Case,
    calls: Rc<Calls>,
    epochs: watch::Sender<Epoch>,
    peer: PeerId,
}

fn make_executor(reported: Cid, calls: Rc<Calls>, peer: PeerId) -> executor::Client {
    capnp_rpc::new_client(FakeExecutor {
        reported,
        peer,
        calls,
    })
}

fn loaded(
    results: &mut runtime::LoadResults,
    bytecode_cid: Cid,
    source_file: Option<Cid>,
    executor: executor::Client,
) {
    let mut reply = results.get();
    let mut outcome = reply.reborrow().init_outcome().init_loaded();
    outcome
        .reborrow()
        .set_executable_cid(&bytecode_cid.to_bytes());
    if let Some(source_file) = source_file {
        outcome.set_source_file(&source_file.to_bytes());
    }
    reply.set_executor(executor);
}

impl runtime::Server for RuntimeProbe {
    async fn load(
        self: Rc<Self>,
        params: runtime::LoadParams,
        mut results: runtime::LoadResults,
    ) -> capnp::Result<()> {
        #[cfg(native_cells)]
        if let Case::Container(case) = self.case {
            self.calls.loads.set(self.calls.loads.get() + 1);
            let ww::system_capnp::executable::Container(image) =
                params.get()?.get_executable()?.which()?
            else {
                panic!("expected container");
            };
            let image = image?;
            assert_eq!(image.get_manifest()?, manifest(7).to_bytes());
            assert_eq!(image.get_platform()?.to_str()?, "linux/arm64");
            if case == Container::Refused {
                return Err(capnp::Error::failed("container withheld".into()));
            }
            let reported = if case == Container::WrongExecutor {
                manifest(8)
            } else {
                manifest(7)
            };
            loaded(
                &mut results,
                if case == Container::WrongOutcome {
                    manifest(8)
                } else {
                    manifest(7)
                },
                (case == Container::WasmSource).then(bytecode),
                make_executor(reported, self.calls.clone(), self.peer),
            );
            if case != Container::LegacyRuntime {
                let ww::system_capnp::load_outcome::Loaded(outcome) =
                    results.get().get_outcome()?.which()?
                else {
                    unreachable!()
                };
                let mut resolved = outcome.init_resolved_container();
                resolved.set_manifest(
                    &manifest(if case == Container::WrongManifest {
                        8
                    } else {
                        7
                    })
                    .to_bytes(),
                );
                resolved.set_platform(if case == Container::WrongPlatform {
                    "linux/amd64"
                } else {
                    "linux/arm64"
                });
            }
            return Ok(());
        }
        let input = LoadInput::from_params(params)?;
        self.calls.loads.set(self.calls.loads.get() + 1);
        self.calls.inputs.borrow_mut().push(input.clone());
        if self.epochs.borrow().seq != 0 {
            return Err(authority::stale_epoch_error("execution epoch expired"));
        }
        let executor = || make_executor(bytecode(), self.calls.clone(), self.peer);
        let directory_root = directory(1);
        match (self.case, input) {
            (Case::LocalRuntime, LoadInput::Bytecode(bytes)) => {
                assert_eq!(bytes, local_bytes());
                loaded(
                    &mut results,
                    cell::routing_key::derive(&bytes),
                    None,
                    executor(),
                );
                Ok(())
            }
            (Case::CidRuntime, LoadInput::Cid(root)) if root == directory(9) => {
                loaded(&mut results, bytecode(), Some(root), executor());
                Ok(())
            }
            (Case::UnixfsRuntime, LoadInput::Unixfs { root, components })
                if root == directory_root && components == ["app.wasm"] =>
            {
                loaded(&mut results, bytecode(), Some(directory(9)), executor());
                Ok(())
            }
            (Case::DirectoryRuntime | Case::BareCidDirectory, LoadInput::Cid(root))
                if root == directory_root =>
            {
                results.get().init_outcome().set_directory(&root.to_bytes());
                Ok(())
            }
            (
                Case::DirectoryRuntime | Case::BareCidDirectory,
                LoadInput::Unixfs { root, components },
            ) if root == directory_root && components == ["main.wasm"] => {
                loaded(&mut results, bytecode(), Some(directory(9)), executor());
                Ok(())
            }
            (Case::NestedDirectoryRuntime, LoadInput::Unixfs { root, components })
                if root == directory_root && components == ["apps", "demo"] =>
            {
                results
                    .get()
                    .init_outcome()
                    .set_directory(&directory(3).to_bytes());
                Ok(())
            }
            (Case::NestedDirectoryRuntime, LoadInput::Unixfs { root, components })
                if root == directory(3) && components == ["main.wasm"] =>
            {
                loaded(&mut results, bytecode(), Some(directory(9)), executor());
                Ok(())
            }
            (Case::MissingUnixfs, LoadInput::Unixfs { .. }) => {
                results.get().init_outcome().set_missing(());
                Ok(())
            }
            (Case::MissingMain | Case::DirectoryMain, LoadInput::Cid(root))
                if root == directory_root =>
            {
                results.get().init_outcome().set_directory(&root.to_bytes());
                Ok(())
            }
            (Case::MissingMain | Case::DirectoryMain, LoadInput::Unixfs { root, components })
                if root == directory_root && components == ["main.wasm"] =>
            {
                if self.case == Case::MissingMain {
                    results.get().init_outcome().set_missing(());
                } else {
                    results
                        .get()
                        .init_outcome()
                        .set_directory(&directory(4).to_bytes());
                }
                Ok(())
            }
            (Case::MalformedLoaded, LoadInput::Unixfs { .. }) => {
                loaded(&mut results, bytecode(), None, executor());
                Ok(())
            }
            (Case::RefuseLoad, LoadInput::Unixfs { .. }) => {
                Err(capnp::Error::failed("retrieval denied".into()))
            }
            (Case::RetireRuntime, LoadInput::Unixfs { .. }) => {
                Err(authority::stale_epoch_error("execution epoch expired"))
            }
            (case, input) => panic!("unexpected load {case:?}: {input:?}"),
        }
    }
}

struct Session {
    peer: PeerId,
    runtime: Option<runtime::Client>,
    extras: Vec<(String, Option<executor::Client>)>,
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
        let mut extras = grant.reborrow().init_extras(self.extras.len() as u32);
        for (index, (name, executor)) in self.extras.iter().enumerate() {
            let mut extra = extras.reborrow().get(index as u32);
            extra.set_name(name);
            if let Some(executor) = executor {
                extra
                    .init_cap()
                    .set_as_capability(executor.client.clone().hook);
            }
        }
        Ok(())
    }
}

struct FakeExecutor {
    reported: Cid,
    peer: PeerId,
    calls: Rc<Calls>,
}

impl executor::Server for FakeExecutor {
    async fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut results: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        self.calls.inspections.set(self.calls.inspections.get() + 1);
        if self.calls.retired.get() {
            return Err(authority::stale_epoch_error("execution epoch expired"));
        }
        let mut info = results.get();
        info.set_cid(&self.reported.to_bytes());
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
        if cell::routing_key::is_canonical(&self.reported) {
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
        } else {
            assert!(!request.has_membrane());
            assert!(request.get_env()?.is_empty());
        }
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
        let tmp = tempfile::tempdir().unwrap();
        let source = self.source(tmp.path());
        let (container, expected_args) = (
            false,
            vec![source.clone(), "--flag".into(), "two words".into()],
        );
        #[cfg(native_cells)]
        let (container, expected_args) = match self {
            Case::Container(Container::Direct) => (true, vec![source.clone()]),
            Case::Container(_) => (
                true,
                vec![source.clone(), "/bin/echo".into(), "two words".into()],
            ),
            _ => (container, expected_args),
        };
        let runtime = self.has_runtime().then(|| {
            capnp_rpc::new_client(RuntimeProbe {
                case: self,
                calls: calls.clone(),
                epochs: epochs.clone(),
                peer: pin,
            })
        });
        let mut extras = Vec::new();
        match self {
            #[cfg(native_cells)]
            Case::Container(Container::Direct) => {
                extras.push((
                    COMMAND_EXECUTOR.into(),
                    Some(make_executor(manifest(7), calls.clone(), pin)),
                ));
            }
            Case::LocalImage => {
                let reported = cell::routing_key::derive(&local_bytes());
                extras.push((
                    COMMAND_EXECUTOR.into(),
                    Some(make_executor(reported, calls.clone(), pin)),
                ));
            }
            Case::LocalImageMismatch => {
                let reported = cell::routing_key::derive(b"other image");
                extras.push((
                    COMMAND_EXECUTOR.into(),
                    Some(make_executor(reported, calls.clone(), pin)),
                ));
            }
            Case::RetireImage => {
                let reported = cell::routing_key::derive(&local_bytes());
                extras.push((
                    COMMAND_EXECUTOR.into(),
                    Some(make_executor(reported, calls.clone(), pin)),
                ));
                calls.retired.set(true);
            }
            Case::AmbiguousAuthority => {
                let image = make_executor(bytecode(), calls.clone(), pin);
                extras.push((COMMAND_EXECUTOR.into(), Some(image)));
            }
            Case::DuplicateImage => {
                let image = make_executor(bytecode(), calls.clone(), pin);
                extras.push((COMMAND_EXECUTOR.into(), Some(image.clone())));
                extras.push((COMMAND_EXECUTOR.into(), Some(image)));
            }
            Case::EmptyImage => {
                extras.push((COMMAND_EXECUTOR.into(), None));
            }
            _ => {}
        }
        let terminal = TerminalServer::new(
            identity.verifying_key(),
            capnp_rpc::new_client(Session {
                peer: pin,
                runtime,
                extras,
            }),
            authority::user_terminal_domain(&pin),
            epochs.subscribe(),
        );
        let command = RunArgs {
            container,
            host: crate::auth_cmd::LocalHost::default(),
            argv: expected_args.clone(),
        };
        let retire = epochs.clone();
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
                        if self == Case::RetireRuntime {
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
                                terminal: container,
                            };
                            let manifest = command.container_manifest()?;
                            super::run(session, command, manifest, io).await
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
            #[cfg(native_cells)]
            Case::Container(case) => {
                assert_eq!(calls.loads.get(), usize::from(case != Container::Direct));
                if matches!(
                    case,
                    Container::Direct | Container::Runtime | Container::LegacyRuntime
                ) {
                    assert_eq!(result.unwrap(), ExitCode::from(7));
                    assert_eq!(calls.inspections.get(), 1);
                    assert_eq!(calls.spawns.get(), 1);
                    assert_eq!(calls.args.borrow().as_slice(), &expected_args[1..]);
                    assert_eq!(calls.stdin.borrow().as_slice(), b"hello input");
                    assert_eq!(stdout, b"out");
                    assert_eq!(stderr, b"err");
                } else {
                    assert!(result.is_err());
                    assert_eq!(
                        calls.inspections.get(),
                        usize::from(case == Container::WrongExecutor)
                    );
                    assert_eq!(calls.spawns.get(), 0);
                }
            }
            Case::LocalRuntime | Case::LocalImage => {
                assert_eq!(result.unwrap(), ExitCode::from(7), "{self:?}");
                assert_eq!(calls.spawns.get(), 1, "{self:?}");
                assert_eq!(calls.inspections.get(), 1, "{self:?}");
                assert_eq!(*calls.args.borrow(), expected_args);
                assert_eq!(calls.stdin.borrow().as_slice(), b"hello input");
                assert_eq!(stdout, b"out");
                assert_eq!(stderr, b"err");
                if self == Case::LocalRuntime {
                    assert_eq!(
                        calls.inputs.borrow().as_slice(),
                        &[LoadInput::Bytecode(local_bytes())]
                    );
                } else {
                    assert!(calls.inputs.borrow().is_empty());
                }
            }
            Case::CidRuntime | Case::UnixfsRuntime => {
                assert_eq!(result.unwrap(), ExitCode::from(7), "{self:?}");
                assert_eq!(calls.loads.get(), 1, "{self:?}");
                assert_eq!(calls.spawns.get(), 1, "{self:?}");
                assert_eq!(*calls.args.borrow(), expected_args);
                assert_eq!(stdout, b"out");
                assert_eq!(stderr, b"err");
                let expected = if self == Case::CidRuntime {
                    LoadInput::Cid(directory(9))
                } else {
                    LoadInput::Unixfs {
                        root: directory(1),
                        components: vec!["app.wasm".into()],
                    }
                };
                assert_eq!(calls.inputs.borrow().as_slice(), &[expected]);
            }
            Case::DirectoryRuntime | Case::BareCidDirectory => {
                assert_eq!(result.unwrap(), ExitCode::from(7), "{self:?}");
                assert_eq!(calls.loads.get(), 2, "{self:?}");
                assert_eq!(calls.spawns.get(), 1, "{self:?}");
                let expected = if self == Case::BareCidDirectory {
                    format!("/ipfs/{}/main.wasm", directory(1))
                } else {
                    format!("{source}/main.wasm")
                };
                let mut expected_args = expected_args.clone();
                expected_args[0] = expected;
                assert_eq!(*calls.args.borrow(), expected_args, "{self:?}");
                assert_eq!(
                    calls.inputs.borrow().as_slice(),
                    &[
                        LoadInput::Cid(directory(1)),
                        LoadInput::Unixfs {
                            root: directory(1),
                            components: vec!["main.wasm".into()],
                        },
                    ]
                );
            }
            Case::NestedDirectoryRuntime => {
                assert_eq!(result.unwrap(), ExitCode::from(7), "{self:?}");
                assert_eq!(calls.loads.get(), 2, "{self:?}");
                assert_eq!(calls.spawns.get(), 1, "{self:?}");
                let mut expected_args = expected_args.clone();
                expected_args[0] = format!("{source}/main.wasm");
                assert_eq!(*calls.args.borrow(), expected_args);
                assert_eq!(
                    calls.inputs.borrow().as_slice(),
                    &[
                        LoadInput::Unixfs {
                            root: directory(1),
                            components: vec!["apps".into(), "demo".into()],
                        },
                        LoadInput::Unixfs {
                            root: directory(3),
                            components: vec!["main.wasm".into()],
                        },
                    ]
                );
            }
            _ => {
                let (expected_error, loads, inspections, expected_inputs) = match self {
                    Case::LocalImageMismatch => ("does not match", 0, 1, vec![]),
                    Case::MissingUnixfs => (
                        "is missing",
                        1,
                        0,
                        vec![LoadInput::Unixfs {
                            root: directory(1),
                            components: vec!["app.wasm".into()],
                        }],
                    ),
                    Case::MissingMain => (
                        "lacks main.wasm",
                        2,
                        0,
                        vec![
                            LoadInput::Cid(directory(1)),
                            LoadInput::Unixfs {
                                root: directory(1),
                                components: vec!["main.wasm".into()],
                            },
                        ],
                    ),
                    Case::DirectoryMain => (
                        "must be a file",
                        2,
                        0,
                        vec![
                            LoadInput::Cid(directory(1)),
                            LoadInput::Unixfs {
                                root: directory(1),
                                components: vec!["main.wasm".into()],
                            },
                        ],
                    ),
                    Case::MalformedLoaded => (
                        "inconsistent executable source",
                        1,
                        0,
                        vec![LoadInput::Unixfs {
                            root: directory(1),
                            components: vec!["app.wasm".into()],
                        }],
                    ),
                    Case::RefuseLoad => (
                        "retrieval denied",
                        1,
                        0,
                        vec![LoadInput::Unixfs {
                            root: directory(1),
                            components: vec!["app.wasm".into()],
                        }],
                    ),
                    Case::NoAuthority => ("session lacks execution authority", 0, 0, vec![]),
                    Case::AmbiguousAuthority => ("ambiguous execution authority", 0, 0, vec![]),
                    Case::DuplicateImage => ("duplicate command.executor", 0, 0, vec![]),
                    Case::EmptyImage => ("empty command.executor", 0, 0, vec![]),
                    Case::RetireRuntime => (
                        "epoch",
                        1,
                        0,
                        vec![LoadInput::Unixfs {
                            root: directory(1),
                            components: vec!["file.wasm".into()],
                        }],
                    ),
                    Case::RetireImage => ("epoch", 0, 1, vec![]),
                    _ => unreachable!(),
                };
                let error = format!("{:#}", result.unwrap_err());
                assert!(error.contains(expected_error), "{self:?}: {error}");
                assert_eq!(calls.loads.get(), loads, "{self:?}");
                assert_eq!(calls.inspections.get(), inspections, "{self:?}");
                assert_eq!(calls.spawns.get(), 0, "{self:?}");
                assert_eq!(calls.inputs.borrow().as_slice(), expected_inputs.as_slice());
            }
        }
    }
}

#[tokio::test]
async fn explicit_operands_use_authenticated_execution_and_preserve_unixfs_conventions() {
    for case in [
        Case::LocalRuntime,
        Case::LocalImage,
        Case::CidRuntime,
        Case::UnixfsRuntime,
        Case::DirectoryRuntime,
        Case::BareCidDirectory,
        Case::NestedDirectoryRuntime,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}

#[tokio::test]
async fn explicit_operands_fail_closed_on_denial_malformed_and_retirement() {
    for case in [
        Case::LocalImageMismatch,
        Case::MissingUnixfs,
        Case::MissingMain,
        Case::DirectoryMain,
        Case::MalformedLoaded,
        Case::RefuseLoad,
        Case::NoAuthority,
        Case::AmbiguousAuthority,
        Case::DuplicateImage,
        Case::EmptyImage,
        Case::RetireRuntime,
        Case::RetireImage,
    ] {
        timeout(SETUP_TIMEOUT, case.run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}

#[cfg(native_cells)]
#[tokio::test]
async fn container_requires_exact_manifest_and_never_falls_back() {
    for case in [
        Container::Direct,
        Container::Runtime,
        Container::LegacyRuntime,
        Container::WrongManifest,
        Container::WrongPlatform,
        Container::WrongOutcome,
        Container::WrongExecutor,
        Container::WasmSource,
        Container::Refused,
    ] {
        timeout(SETUP_TIMEOUT, Case::Container(case).run())
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?}"));
    }
}
