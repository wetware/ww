//! Exercise the independently generated guest and native Runtime bindings.
use super::super::content_tests::{serve, Store};
use super::{component, connect, native_runtime};
use crate::system_capnp::{executor, process, runtime};
use capnp::capability::{FromClientHook, Rc};
use capnp::traits::HasTypeId;
use cell::executable::{Executable, LoadOutcome};
use cell::routing_key;
use cid::{multihash::Multihash, Cid};
use membrane::{
    call_failure_code, membrane_with_guarded_handoff, Allowlist, CallFailureCode, GuardedPolicy,
    RevocationGuard,
};
use sha2::{Digest, Sha256};
use system::system_capnp as guest;

fn hash(data: &[u8]) -> Multihash<64> {
    Multihash::wrap(0x12, &Sha256::digest(data)).unwrap()
}

fn root() -> Cid {
    Cid::new_v0(hash(b"fixture directory")).unwrap()
}

fn raw() -> Cid {
    Cid::new_v1(0x55, hash(&component()))
}

fn file() -> Cid {
    Cid::new_v1(0x70, hash(b"fixture UnixFS file"))
}

// A verified directory points at the same raw block even when the block is unavailable.
async fn fixture(available: bool) -> (ipfs::HttpClient, Cid, tokio::task::JoinHandle<()>) {
    let mut store = Store::default();
    if available {
        assert_eq!(store.insert(0x55, component()), raw());
    }
    let directory = store.directory(raw(), component().len());
    let (client, server) = serve(std::sync::Arc::new(std::sync::Mutex::new(store))).await;
    (client, directory, server)
}

#[tokio::test]
async fn guest_pipelines_spawn_for_all_inputs() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (client, directory, server) = fixture(true).await;
            let (provider, membrane, _publisher, _registry) = native_runtime(Some(client));
            let methods = Allowlist::new()
                .allow(runtime::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 1)
                .allow(process::Client::TYPE_ID, 3);
            let scoped = membrane_with_guarded_handoff(provider, Rc::new(methods));
            let client: guest::runtime::Client = connect(scoped.client);
            let expected = routing_key::derive(&component());
            for (path, source) in [(false, None), (false, Some(raw())), (true, Some(raw()))] {
                let mut request = client.load_request();
                let mut input = request.get().init_executable();
                if path {
                    let mut selected = input.init_unixfs();
                    selected.reborrow().set_root(&directory.to_bytes());
                    selected.set_path("app");
                } else if let Some(cid) = source {
                    input.set_cid(&cid.to_bytes());
                } else {
                    input.set_bytecode(&component());
                }

                let load = request.send();
                let executor = load.pipeline.get_executor();
                let mut spawn = executor.spawn_request();
                spawn.get().set_membrane(membrane.clone().cast_to());
                let started = spawn.send();
                let identity = executor.executable_cid_request().send();
                let response = load.promise.await?;
                let reply = response.get()?;
                let guest::load_outcome::Loaded(loaded) = reply.get_outcome()?.which()? else {
                    panic!("expected a loaded image");
                };
                assert!(reply.has_executor());
                assert_eq!(loaded.get_executable_cid()?, expected.to_bytes());
                assert!(!loaded.has_resolved_container());
                assert_eq!(loaded.has_source_file(), source.is_some());
                if let Some(cid) = source {
                    assert_ne!(cid, expected);
                    assert_eq!(loaded.get_source_file()?, cid.to_bytes());
                }
                assert_eq!(
                    identity.promise.await?.get()?.get_cid()?,
                    expected.to_bytes()
                );
                let process = started.promise.await?.get()?.get_process()?;
                assert_eq!(super::fuel_tests::exit_code(process.cast_to()).await, 0);
            }
            server.abort();
            Ok(())
        })
        .await
}

#[tokio::test]
async fn only_verified_absence_is_missing() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (client, directory, server) = fixture(false).await;
            let (provider, _membrane, _publisher, _registry) = native_runtime(Some(client));
            let client: runtime::Client = connect(provider.client);
            for path in ["absent", "app", "../bad", ""] {
                let mut request = client.load_request();
                let mut selected = request.get().init_executable().init_unixfs();
                selected.reborrow().set_root(&directory.to_bytes());
                selected.set_path(path);
                let load = request.send();
                let dependent = load.pipeline.get_executor().executable_cid_request().send();
                let response = load.promise.await;
                if path == "absent" {
                    let input = Executable::Unixfs {
                        root: directory,
                        components: vec![path.to_owned()],
                    };
                    let outcome = input.read_outcome(response?.get()?).unwrap();
                    assert!(matches!(outcome, LoadOutcome::Missing));
                } else {
                    assert!(response.is_err());
                }
                assert!(dependent.promise.await.is_err());
            }
            let mut request = client.load_request();
            let unavailable = Cid::new_v1(0x55, hash(b"offline"));
            request
                .get()
                .init_executable()
                .set_cid(&unavailable.to_bytes());
            assert!(request.send().promise.await.is_err());

            let mut request = client.load_request();
            request
                .get()
                .init_executable()
                .set_cid(&directory.to_bytes());
            let load = request.send();
            let dependent = load.pipeline.get_executor().spawn_request().send();
            let reply = load.promise.await?;
            let outcome = Executable::Cid(directory)
                .read_outcome(reply.get()?)
                .unwrap();
            assert!(matches!(outcome, LoadOutcome::Directory(cid) if cid == directory));
            assert!(dependent.promise.await.is_err());
            server.abort();
            Ok(())
        })
        .await
}

#[tokio::test]
async fn standalone_runtime_rejects_bad_bytecode_and_unprovisioned_retrieval() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (provider, _membrane, _publisher, _registry) = native_runtime(None);
            let client: runtime::Client = connect(provider.client);
            let mut invalid = client.load_request();
            invalid.get().init_executable().set_bytecode(b"invalid");
            let mut unavailable = client.load_request();
            unavailable
                .get()
                .init_executable()
                .set_cid(&raw().to_bytes());
            for request in [invalid, unavailable] {
                let load = request.send();
                let spawn = load.pipeline.get_executor().spawn_request().send();
                assert!(load.promise.await.is_err());
                assert!(spawn.promise.await.is_err());
            }
        })
        .await;
}

#[test]
fn native_and_guest_agree_on_runtime_id() {
    assert_eq!(runtime::Client::TYPE_ID, 0xa7d2_1406_442b_16c1);
    assert_eq!(guest::runtime::Client::TYPE_ID, runtime::Client::TYPE_ID);
}

#[tokio::test]
async fn method_guards_follow_executors() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (client, _, server) = fixture(true).await;
            let (provider, _membrane, _publisher, _registry) = native_runtime(Some(client));
            let denied = membrane_with_guarded_handoff(provider.clone(), Rc::new(Allowlist::new()));
            let error = denied.load_request().send().promise.await.err().unwrap();
            assert_eq!(
                call_failure_code(&error),
                Some(CallFailureCode::PermissionDenied)
            );

            let methods = Allowlist::new()
                .allow(runtime::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 1);
            let guard = RevocationGuard::new();
            let policy = GuardedPolicy::new(Box::new(methods)).with_guard(guard.clone());
            let scoped = membrane_with_guarded_handoff(provider, Rc::new(policy));
            let client: runtime::Client = connect(scoped.client);
            let mut request = client.load_request();
            request.get().init_executable().set_cid(&raw().to_bytes());
            let load = request.send();
            let denied = load.pipeline.get_executor().spawn_request().send();
            let response = load.promise.await?;
            assert!(Executable::Cid(file())
                .read_outcome(response.get()?)
                .is_err());
            assert!(Executable::Bytecode(&component())
                .read_outcome(response.get()?)
                .is_err());
            let outcome = Executable::Cid(raw())
                .read_outcome(response.get()?)
                .unwrap();
            let LoadOutcome::Loaded {
                executor,
                bytecode_cid,
                source_file,
            } = outcome
            else {
                panic!("expected loaded");
            };
            assert_eq!(source_file, Some(raw()));
            assert_eq!(bytecode_cid, routing_key::derive(&component()));
            assert_eq!(
                call_failure_code(&denied.promise.await.err().unwrap()),
                Some(CallFailureCode::PermissionDenied)
            );
            executor.executable_cid_request().send().promise.await?;
            guard.revoke();
            let error = executor
                .executable_cid_request()
                .send()
                .promise
                .await
                .err()
                .unwrap();
            assert_eq!(
                call_failure_code(&error),
                Some(CallFailureCode::TargetRevoked)
            );
            server.abort();
            Ok(())
        })
        .await
}

#[test]
fn rejects_malformed_inputs_before_retrieval() {
    let mut message = capnp::message::Builder::new_default();
    let rejected = |msg: &capnp::message::Builder<_>| {
        assert!(Executable::read(msg.get_root_as_reader().unwrap()).is_err());
    };
    message.init_root::<guest::executable::Builder>();
    rejected(&message);
    message
        .init_root::<guest::executable::Builder>()
        .init_bytecode(cell::sched::MAX_COMPONENT_BYTES as u32 + 1);
    rejected(&message);
    message
        .init_root::<crate::legacy_executor_capnp::raw_tag::Builder>()
        .set_discriminant(99);
    rejected(&message);

    let mut trailing = raw().to_bytes();
    trailing.push(0);
    for bytes in [
        vec![],
        trailing,
        raw().to_string().into_bytes(),
        Cid::new_v1(0x72, hash(b"mutable name")).to_bytes(),
    ] {
        message
            .init_root::<guest::executable::Builder>()
            .set_cid(&bytes);
        rejected(&message);
    }
    let deep = vec!["x"; 129].join("/");
    let long = "x".repeat(16 * 1024 + 1);
    for path in [
        "", "/bin", "bin/", "bin//x", "a/./b", "..", "a\0b", "x\n", &deep, &long,
    ] {
        let mut selected = message
            .init_root::<guest::executable::Builder>()
            .init_unixfs();
        selected.reborrow().set_root(&root().to_bytes());
        selected.set_path(path);
        rejected(&message);
    }
    let mut selected = message
        .init_root::<guest::executable::Builder>()
        .init_unixfs();
    selected.reborrow().set_root(&raw().to_bytes());
    selected.set_path("app");
    rejected(&message);
}

#[test]
fn rejects_inconsistent_or_uninitialized_outcomes() {
    let mut message = capnp::message::Builder::new_default();
    let mut reply = message.init_root::<runtime::load_results::Builder>();
    let path = Executable::Unixfs {
        root: root(),
        components: vec!["app".to_owned()],
    };
    assert!(path.read_outcome(reply.reborrow_as_reader()).is_err());
    reply.reborrow().init_outcome().set_missing(());
    assert!(Executable::Cid(file())
        .read_outcome(reply.reborrow_as_reader())
        .is_err());
    reply
        .reborrow()
        .init_outcome()
        .set_directory(&raw().to_bytes());
    assert!(path.read_outcome(reply.reborrow_as_reader()).is_err());
    let mut loaded = reply.reborrow().init_outcome().init_loaded();
    loaded
        .reborrow()
        .set_executable_cid(&routing_key::derive(&component()).to_bytes());
    loaded.set_source_file(&file().to_bytes());
    assert!(path.read_outcome(reply.into_reader()).is_err());
}

#[tokio::test]
async fn stream_registration_checks_the_handed_back_target_over_rpc() -> capnp::Result<()> {
    use crate::system_capnp::{membrane as bootstrap, stream_listener};
    struct Grant(runtime::Client, stream_listener::Client);
    impl bootstrap::Server for Grant {
        async fn graft(
            self: Rc<Self>,
            _: bootstrap::GraftParams,
            mut results: bootstrap::GraftResults,
        ) -> capnp::Result<()> {
            let mut grant = results.get();
            grant.set_peer_id(b"test");
            grant.set_runtime(self.0.clone());
            grant
                .init_network()
                .get_stream()
                .set_listener(self.1.clone());
            Ok(())
        }
    }

    tokio::task::LocalSet::new()
        .run_until(async {
            let (provider, child, _publisher, _registry) = native_runtime(None);
            let methods = Allowlist::new()
                .allow(runtime::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 0);
            let scoped = membrane_with_guarded_handoff(provider, Rc::new(methods));
            let behaviour = libp2p_stream::Behaviour::new();
            let listener = capnp_rpc::new_client(rpc::stream_listener::StreamListenerImpl::new(
                behaviour.new_control(),
                authority::EpochGuard::fixed(authority::Epoch::zero()),
            ));
            let local: bootstrap::Client = capnp_rpc::new_client(Grant(scoped, listener));
            let remote: bootstrap::Client = connect(local.client);
            let response = remote.graft_request().send().promise.await?;
            let grant = response.get()?;
            let listener = grant.get_network()?.get_stream().get_listener()?;
            let listen = |target, protocol: &'static str| {
                let mut req = listener.listen_request();
                req.get().set_executor(target);
                req.get().set_protocol(protocol);
                req.get().set_membrane(child.clone());
                req.send().promise
            };
            let spawns = Rc::new(std::cell::Cell::new(0));
            let old: super::legacy::Client =
                capnp_rpc::new_client(super::LegacyServer(spawns.clone()));
            let denied = listen(old.cast_to(), "paired").await.err().unwrap();
            assert!(denied.to_string().contains("unpaired listener"));
            assert_eq!(spawns.get(), 0);

            let mut req = grant.get_runtime()?.load_request();
            req.get().init_executable().set_bytecode(&component());
            let load = req.send();
            let pipelined = listen(load.pipeline.get_executor(), "paired");
            let target = load.promise.await?.get()?.get_executor()?;
            pipelined.await?;
            listen(target.clone(), "settled").await?;
            let denied = target
                .executable_cid_request()
                .send()
                .promise
                .await
                .err()
                .unwrap();
            assert_eq!(
                call_failure_code(&denied),
                Some(CallFailureCode::PermissionDenied)
            );

            let mut stale = listener.client.new_call::<stream_listener::listen_params::Owned,
                stream_listener::listen_results::Owned>(0xb216_08b1_a223_181b, 0, None);
            stale.get().set_executor(target.clone());
            stale.get().set_protocol("obsolete");
            stale.get().set_membrane(child.clone());
            assert_eq!(
                stale.send().promise.await.err().unwrap().kind,
                capnp::ErrorKind::Unimplemented
            );
            listen(target, "obsolete").await?;
            Ok(())
        })
        .await
}
