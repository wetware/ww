//! Exercise the independently generated guest, native and frozen Runtime bindings.
use super::{component, connect, native_runtime};
use crate::legacy_executor_capnp::runtime as frozen;
use crate::system_capnp::{executor, process, runtime, runtime_v2};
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

// A closed set of preselected objects. No block store or ambient path lookup.
// Delegate compilation and execution to the existing bytecode-only provider.
struct Provider(runtime::Client);

impl runtime_v2::Server for Provider {
    async fn load(
        self: Rc<Self>,
        params: runtime_v2::LoadParams,
        mut results: runtime_v2::LoadResults,
    ) -> capnp::Result<()> {
        let input = Executable::read(params.get()?.get_executable()?)
            .map_err(|e| capnp::Error::failed(e.to_string()))?;
        let image = component();
        let unavailable = || capnp::Error::failed("unavailable block".into());
        let (bytes, source) = match input {
            Executable::Bytecode(bytes) => (bytes, None),
            Executable::Cid(cid) if cid == raw() || cid == file() => (image.as_slice(), Some(cid)),
            Executable::Cid(cid) if cid == root() => {
                results
                    .get()
                    .init_outcome()
                    .init_directory()
                    .set_bytes(&cid.to_bytes());
                return Ok(());
            }
            Executable::Unixfs {
                root: cid,
                components,
            } if cid == root() => {
                if components == ["bin", "app"] {
                    (image.as_slice(), Some(file()))
                } else if components == ["offline"] {
                    // The directory contains the link, but its target is unavailable.
                    return Err(unavailable());
                } else if components == ["limited"] {
                    return Err(capnp::Error::overloaded("retrieval budget".into()));
                } else if components == ["absent"] {
                    results.get().init_outcome().set_missing(());
                    return Ok(());
                } else {
                    return Err(unavailable());
                }
            }
            _ => return Err(unavailable()),
        };
        let mut load = self.0.load_request();
        load.get().set_wasm(bytes);
        let executor = load.send().promise.await?.get()?.get_executor()?;
        let mut reply = results.get();
        let mut loaded = reply.reborrow().init_outcome().init_loaded();
        loaded
            .reborrow()
            .init_bytecode_cid()
            .set_bytes(&routing_key::derive(bytes).to_bytes());
        if let Some(cid) = source {
            loaded.init_source_file().set_bytes(&cid.to_bytes());
        }
        reply.set_executor(executor);
        Ok(())
    }
}

#[tokio::test]
async fn guest_pipelines_spawn_for_all_inputs() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (runtime, membrane, _publisher, _registry) = native_runtime();
            let provider: runtime_v2::Client = capnp_rpc::new_client(Provider(runtime));
            let methods = Allowlist::new()
                .allow(runtime_v2::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 1)
                .allow(process::Client::TYPE_ID, 3);
            let scoped = membrane_with_guarded_handoff(provider, Rc::new(methods));
            let client: guest::runtime_v2::Client = connect(scoped.client);
            let expected = routing_key::derive(&component());
            for (path, source) in [
                (false, None),
                (false, Some(raw())),
                (false, Some(file())),
                (true, Some(file())),
            ] {
                let mut request = client.load_request();
                let mut input = request.get().init_executable();
                if path {
                    let mut selected = input.init_unixfs();
                    selected
                        .reborrow()
                        .init_root()
                        .set_bytes(&root().to_bytes());
                    selected.set_path("bin/app");
                } else if let Some(cid) = source {
                    input.init_cid().set_bytes(&cid.to_bytes());
                } else {
                    input.set_bytecode(&component());
                }

                let load = request.send();
                let executor = load.pipeline.get_executor();
                let mut spawn = executor.spawn_request();
                spawn.get().set_membrane(membrane.clone().cast_to());
                let started = spawn.send();
                let identity = executor.bytecode_cid_request().send();
                let response = load.promise.await?;
                let reply = response.get()?;
                let guest::load_outcome::Loaded(loaded) = reply.get_outcome()?.which()? else {
                    panic!("expected a loaded image");
                };
                assert!(reply.has_executor());
                assert_eq!(loaded.get_bytecode_cid()?.get_bytes()?, expected.to_bytes());
                assert_eq!(loaded.has_source_file(), source.is_some());
                if let Some(cid) = source {
                    assert_ne!(cid, expected);
                    assert_eq!(loaded.get_source_file()?.get_bytes()?, cid.to_bytes());
                }
                assert_eq!(
                    identity.promise.await?.get()?.get_cid()?.to_str()?,
                    expected.to_string()
                );
                let process = started.promise.await?.get()?.get_process()?;
                assert_eq!(super::fuel_tests::exit_code(process.cast_to()).await, 0);
            }
            Ok(())
        })
        .await
}

#[tokio::test]
async fn only_verified_absence_is_missing() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (runtime, _membrane, _publisher, _registry) = native_runtime();
            let provider: runtime_v2::Client = capnp_rpc::new_client(Provider(runtime));
            let client: runtime_v2::Client = connect(provider.client);
            for path in ["absent", "offline", "limited", "../bad", ""] {
                let mut request = client.load_request();
                let mut selected = request.get().init_executable().init_unixfs();
                selected
                    .reborrow()
                    .init_root()
                    .set_bytes(&root().to_bytes());
                selected.set_path(path);
                let load = request.send();
                let dependent = load.pipeline.get_executor().bytecode_cid_request().send();
                let response = load.promise.await;
                if path == "absent" {
                    let input = Executable::Unixfs {
                        root: root(),
                        components: vec![path.to_owned()],
                    };
                    let outcome = input.read_outcome(response?.get()?).unwrap();
                    assert!(matches!(outcome, LoadOutcome::Missing));
                } else {
                    let error = response.err().unwrap();
                    if path == "limited" {
                        assert_eq!(error.kind, capnp::ErrorKind::Overloaded);
                    }
                }
                assert!(dependent.promise.await.is_err());
            }
            let mut request = client.load_request();
            let unavailable = Cid::new_v1(0x55, hash(b"offline"));
            request
                .get()
                .init_executable()
                .init_cid()
                .set_bytes(&unavailable.to_bytes());
            assert!(request.send().promise.await.is_err());

            let mut request = client.load_request();
            request
                .get()
                .init_executable()
                .init_cid()
                .set_bytes(&root().to_bytes());
            let load = request.send();
            let dependent = load.pipeline.get_executor().spawn_request().send();
            let reply = load.promise.await?;
            let outcome = Executable::Cid(root()).read_outcome(reply.get()?).unwrap();
            assert!(matches!(outcome, LoadOutcome::Directory(cid) if cid == root()));
            assert!(dependent.promise.await.is_err());
            Ok(())
        })
        .await
}

struct FrozenProvider(executor::Client);

impl frozen::Server for FrozenProvider {
    async fn load(
        self: Rc<Self>,
        params: frozen::LoadParams,
        mut results: frozen::LoadResults,
    ) -> capnp::Result<()> {
        assert_eq!(params.get()?.get_wasm()?, component());
        results.get().set_executor(self.0.clone().cast_to());
        Ok(())
    }
}

#[tokio::test]
async fn frozen_runtime_interoperates_without_granting_v2() -> capnp::Result<()> {
    assert_eq!(runtime::Client::TYPE_ID, frozen::Client::TYPE_ID);
    assert_eq!(guest::runtime::Client::TYPE_ID, frozen::Client::TYPE_ID);
    assert_eq!(runtime_v2::Client::TYPE_ID, 0xe7be_fcde_172d_a491);
    assert_eq!(
        runtime_v2::Client::TYPE_ID,
        guest::runtime_v2::Client::TYPE_ID
    );
    tokio::task::LocalSet::new()
        .run_until(async {
            let (runtime, _membrane, _publisher, _registry) = native_runtime();
            let client: frozen::Client = connect(runtime.clone().client);
            let mut request = client.load_request();
            request.get().set_wasm(&component());
            let load = request.send();
            let identity = load.pipeline.get_executor().bytecode_cid_request().send();
            let executor = load.promise.await?.get()?.get_executor()?;
            let expected = routing_key::derive(&component()).to_string();
            assert_eq!(
                identity.promise.await?.get()?.get_cid()?.to_str()?,
                expected
            );

            let old: frozen::Client = capnp_rpc::new_client(FrozenProvider(executor.cast_to()));
            let guest: guest::runtime::Client = connect(old.client);
            let mut request = guest.load_request();
            request.get().set_wasm(&component());
            let load = request.send();
            let identity = load.pipeline.get_executor().bytecode_cid_request().send();
            load.promise.await?;
            assert_eq!(
                identity.promise.await?.get()?.get_cid()?.to_str()?,
                expected
            );

            // A cast cannot reinterpret a legacy bytecode grant as a general loader.
            let v2: guest::runtime_v2::Client = client.cast_to();
            let mut request = v2.load_request();
            request
                .get()
                .init_executable()
                .init_cid()
                .set_bytes(&raw().to_bytes());
            let load = request.send();
            let spawn = load.pipeline.get_executor().spawn_request().send();
            assert_eq!(
                load.promise.await.err().unwrap().kind,
                capnp::ErrorKind::Unimplemented
            );
            assert_eq!(
                spawn.promise.await.err().unwrap().kind,
                capnp::ErrorKind::Unimplemented
            );

            let provider: runtime_v2::Client = capnp_rpc::new_client(Provider(runtime));
            let old: frozen::Client = connect(provider.client);
            let mut request = old.load_request();
            request.get().set_wasm(&component());
            assert_eq!(
                request.send().promise.await.err().unwrap().kind,
                capnp::ErrorKind::Unimplemented
            );
            Ok(())
        })
        .await
}

#[tokio::test]
async fn method_guards_distinguish_runtime_ids_and_follow_executors() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (runtime, _membrane, _publisher, _registry) = native_runtime();
            let provider: runtime_v2::Client = capnp_rpc::new_client(Provider(runtime));
            let legacy_only = Allowlist::new().allow(runtime::Client::TYPE_ID, 0);
            let old = membrane_with_guarded_handoff(provider.clone(), Rc::new(legacy_only));
            let error = old.load_request().send().promise.await.err().unwrap();
            assert_eq!(
                call_failure_code(&error),
                Some(CallFailureCode::PermissionDenied)
            );

            let methods = Allowlist::new()
                .allow(runtime_v2::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 1);
            let guard = RevocationGuard::new();
            let policy = GuardedPolicy::new(Box::new(methods)).with_guard(guard.clone());
            let scoped = membrane_with_guarded_handoff(provider, Rc::new(policy));
            let client: runtime_v2::Client = connect(scoped.client);
            let mut request = client.load_request();
            request
                .get()
                .init_executable()
                .init_cid()
                .set_bytes(&raw().to_bytes());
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
            executor.bytecode_cid_request().send().promise.await?;
            guard.revoke();
            let error = executor
                .bytecode_cid_request()
                .send()
                .promise
                .await
                .err()
                .unwrap();
            assert_eq!(
                call_failure_code(&error),
                Some(CallFailureCode::TargetRevoked)
            );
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
            .init_cid()
            .set_bytes(&bytes);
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
        selected
            .reborrow()
            .init_root()
            .set_bytes(&root().to_bytes());
        selected.set_path(path);
        rejected(&message);
    }
    let mut selected = message
        .init_root::<guest::executable::Builder>()
        .init_unixfs();
    selected.reborrow().init_root().set_bytes(&raw().to_bytes());
    selected.set_path("app");
    rejected(&message);
}

#[test]
fn rejects_inconsistent_or_uninitialized_outcomes() {
    let mut message = capnp::message::Builder::new_default();
    let mut reply = message.init_root::<runtime_v2::load_results::Builder>();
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
        .init_directory()
        .set_bytes(&raw().to_bytes());
    assert!(path.read_outcome(reply.reborrow_as_reader()).is_err());
    let mut loaded = reply.reborrow().init_outcome().init_loaded();
    loaded
        .reborrow()
        .init_bytecode_cid()
        .set_bytes(&routing_key::derive(&component()).to_bytes());
    loaded.init_source_file().set_bytes(&file().to_bytes());
    assert!(path.read_outcome(reply.into_reader()).is_err());
}
