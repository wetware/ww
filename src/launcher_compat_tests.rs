//! Exercise both generations of Executor over two-party RPC.
use super::*;
use crate::legacy_executor_capnp::executor as legacy;
use capnp::capability::{FromClientHook, Rc};
use capnp::traits::HasTypeId;
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork, RpcSystem};
use std::cell::Cell;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

#[path = "runtime_compat_tests.rs"]
mod runtime;

pub(super) fn connect<C: FromClientHook>(bootstrap: capnp::capability::Client) -> C {
    let (server, client) = tokio::io::duplex(4096);
    let network = |stream, side| {
        let (read, write) = tokio::io::split(stream);
        VatNetwork::new(
            read.compat(),
            write.compat_write(),
            side,
            Default::default(),
        )
    };
    let server = RpcSystem::new(Box::new(network(server, Side::Server)), Some(bootstrap));
    let mut client = RpcSystem::new(Box::new(network(client, Side::Client)), None);
    let remote = client.bootstrap(Side::Server);
    tokio::task::spawn_local(server);
    tokio::task::spawn_local(client);
    remote
}

struct LegacyServer(Rc<Cell<usize>>);

impl legacy::Server for LegacyServer {
    async fn spawn(
        self: Rc<Self>,
        _: legacy::SpawnParams,
        _: legacy::SpawnResults,
    ) -> capnp::Result<()> {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
}

#[tokio::test]
async fn legacy_server_rejects_derivation_and_dependent_spawn() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let spawns = Rc::new(Cell::new(0));
            let server: legacy::Client = capnp_rpc::new_client(LegacyServer(spawns.clone()));
            let executor: system_capnp::executor::Client = connect(server.client);
            let derive = executor.with_limits_request().send();
            let dependent = derive.pipeline.get_executor().spawn_request().send();
            assert_eq!(
                derive.promise.await.err().unwrap().kind,
                capnp::ErrorKind::Unimplemented
            );
            assert_eq!(
                dependent.promise.await.err().unwrap().kind,
                capnp::ErrorKind::Unimplemented
            );
            assert_eq!(spawns.get(), 0);
        })
        .await;
}

#[test]
fn accepted_fuel_schema_ids() {
    use system_capnp::executor;
    assert_ne!(executor::Client::TYPE_ID, legacy::Client::TYPE_ID);
    assert_eq!(executor::Client::TYPE_ID, 0xe558_1b54_d7e0_a7a9);
    assert_eq!(
        system_capnp::cell_instance_id::Reader::TYPE_ID,
        0xcb57_eaac_a83b_fe86
    );
}

fn native_runtime(
    content_client: Option<ipfs::HttpClient>,
) -> (
    system_capnp::runtime::Client,
    system_capnp::membrane::Client,
    cell::engine::EpochPublisher,
    rpc::outbound::OutboundRegistry,
) {
    let (engine, publisher) = cell::engine::runtime_engine().unwrap();
    let guard = authority::EpochGuard::fixed(authority::Epoch::zero());
    let membrane = authority::membrane_client(guard.receiver.clone(), b"legacy");
    let registry = rpc::outbound::OutboundRegistry::default();
    let runtime = create_runtime_client_with_options(
        false,
        guard,
        engine,
        None,
        CachePolicy::Isolated,
        crate::services::test_filesystem_resources(),
        RuntimeClientOptions {
            content_client,
            outbound_registry: registry.clone(),
            ..RuntimeClientOptions::default()
        },
    );
    (runtime, membrane, publisher, registry)
}

fn component() -> Vec<u8> {
    wat::parse_str(include_str!(
        "../tests/fixtures/counted-start-component.wat"
    ))
    .unwrap()
}

async fn native_executor() -> capnp::Result<(
    system_capnp::executor::Client,
    system_capnp::membrane::Client,
    cell::engine::EpochPublisher,
    rpc::outbound::OutboundRegistry,
)> {
    let (runtime, membrane, publisher, registry) = native_runtime(None);
    let bytes = component();
    let mut load = runtime.load_request();
    load.get().init_executable().set_bytecode(&bytes);
    let response = load.send().promise.await?;
    let native = cell::executable::loaded_bytecode(&bytes, response.get()?).unwrap();
    Ok((native, membrane, publisher, registry))
}

#[tokio::test]
async fn current_caller_rejects_legacy_spawn_before_dispatch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let spawns = Rc::new(Cell::new(0));
            let old: legacy::Client = capnp_rpc::new_client(LegacyServer(spawns.clone()));
            let current: system_capnp::executor::Client = connect(old.client);
            let err = current.spawn_request().send().promise.await.err().unwrap();
            assert_eq!(err.kind, capnp::ErrorKind::Unimplemented);
            assert_eq!(spawns.get(), 0);
        })
        .await;
}

#[test]
fn present_instance_id_requires_exactly_32_bytes() -> capnp::Result<()> {
    use system_capnp::executor::spawn_results;
    for len in [0, 1, 31, 32, 33, 64] {
        let mut message = capnp::message::Builder::new_default();
        let mut result = message.init_root::<spawn_results::Builder>();
        let mut id = result.reborrow().init_instance_id();
        if len != 0 {
            id.set_bytes(&vec![0x42; len]);
        }
        let decoded = CellInstanceId::from_spawn_result(result.into_reader());
        if len == 32 {
            assert_eq!(decoded?.unwrap().as_bytes(), &[0x42; 32]);
        } else {
            assert!(decoded.is_err(), "accepted {len} bytes");
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum MalformedList {
    List,
    Element,
}

#[tokio::test]
async fn spawn_rejects_malformed_argument_and_environment_lists_before_admission() {
    tokio::task::LocalSet::new()
        .run_until(async {
            use crate::legacy_executor_capnp::raw_spawn_params;
            use system_capnp::executor;

            let (native, membrane, _publisher, registry) = native_executor().await.unwrap();
            let root: executor::Client = connect(native.client);

            for (field, malformed) in [
                ("args", MalformedList::List),
                ("args", MalformedList::Element),
                ("env", MalformedList::List),
                ("env", MalformedList::Element),
            ] {
                let mut request = root
                    .client
                    .new_call::<raw_spawn_params::Owned, executor::spawn_results::Owned>(
                        executor::Client::TYPE_ID,
                        0,
                        None,
                    );
                let mut params = request.get();
                params
                    .reborrow()
                    .get_membrane()
                    .set_as_capability(membrane.clone().into_client_hook());
                let mut target = if field == "args" {
                    params.reborrow().get_args()
                } else {
                    params.reborrow().get_env()
                };
                match malformed {
                    MalformedList::List => {
                        target
                            .set_as::<capnp::data::Owned>(&b"not a text list"[..])
                            .unwrap();
                    }
                    MalformedList::Element => {
                        let mut list = target.initn_as::<capnp::text_list::Builder<'_>>(2);
                        list.set(0, "first");
                        list.set(1, capnp::text::Reader::from(&[0xff][..]));
                    }
                }

                let error = request
                    .send()
                    .promise
                    .await
                    .err()
                    .unwrap_or_else(|| panic!("{field} malformed input was accepted"));
                assert!(
                    matches!(error.kind, capnp::ErrorKind::Failed),
                    "{field} malformed input returned {error:?}"
                );
                assert!(
                    registry.live_snapshots().is_empty(),
                    "{field} malformed input admitted a child"
                );
            }
        })
        .await;
}

#[tokio::test]
async fn legacy_spawn_rejected_on_derived_wasm_executor_over_rpc() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            use crate::legacy_executor_capnp::{raw_params, raw_tag};
            use system_capnp::executor;
            let (native, membrane, _publisher, registry) = native_executor().await?;
            let root: executor::Client = connect(native.client);

            for lifetime in [true, false] {
                for unknown_tag in [true, false] {
                    let mut request = root
                        .client
                        .new_call::<raw_params::Owned, executor::with_limits_results::Owned>(
                            executor::Client::TYPE_ID,
                            2,
                            None,
                        );
                    let limits = request
                        .get()
                        .get_lifetime()
                        .init_as::<raw_params::Builder>();
                    let wasm = limits.get_lifetime().init_as::<raw_params::Builder>();
                    let mut pointer = if lifetime {
                        wasm.get_lifetime()
                    } else {
                        wasm.get_per_epoch()
                    };
                    if unknown_tag {
                        pointer.init_as::<raw_tag::Builder>().set_discriminant(99);
                    } else {
                        pointer.set_as::<capnp::data::Owned>(&b"wrong pointer type"[..])?;
                    }
                    let result = request.send();
                    let dependent = result
                        .pipeline
                        .get_executor()
                        .executable_cid_request()
                        .send();
                    assert!(result.promise.await.is_err());
                    assert!(dependent.promise.await.is_err());
                }
            }
            for lifetime in [100_000, 0] {
                let mut request = root.with_limits_request();
                request
                    .get()
                    .get_limits()
                    .unwrap()
                    .get_wasm()
                    .unwrap()
                    .init_lifetime()
                    .set_restrict_to(lifetime);
                let result = request.send();
                let promised: legacy::Client = result.pipeline.get_executor().cast_to();
                let mut spawn = promised.spawn_request();
                spawn
                    .get()
                    .get_membrane()
                    .set_as_capability(membrane.clone().into_client_hook());
                let pending = spawn.send();
                let retained: legacy::Client =
                    result.promise.await?.get()?.get_executor()?.cast_to();
                assert_eq!(
                    pending.promise.await.err().unwrap().kind,
                    capnp::ErrorKind::Unimplemented
                );
                let mut spawn = retained.spawn_request();
                spawn
                    .get()
                    .get_membrane()
                    .set_as_capability(membrane.clone().into_client_hook());
                spawn
                    .get()
                    .init_fuel_policy()
                    .init_oneshot()
                    .set_total_budget(u64::MAX);
                assert_eq!(
                    spawn.send().promise.await.err().unwrap().kind,
                    capnp::ErrorKind::Unimplemented
                );
                assert!(registry.live_snapshots().is_empty());
            }
            Ok(())
        })
        .await
}

#[tokio::test]
async fn restricted_profile_preserves_prederived_wasm_ceiling_and_process_guards(
) -> capnp::Result<()> {
    use membrane::{denied_method_key, Allowlist, CallFailureCode, GuardedPolicy, RevocationGuard};
    use system_capnp::{executor, process};

    tokio::task::LocalSet::new()
        .run_until(async {
            let (native, child, _publisher, _registry) = native_executor().await?;
            let mut limits = native.with_limits_request();
            limits
                .get()
                .get_limits()
                .unwrap()
                .get_wasm()
                .unwrap()
                .init_lifetime()
                .set_restrict_to(0);
            let derived = limits.send().promise.await?.get()?.get_executor()?;
            let guard = RevocationGuard::new();
            let methods = Allowlist::new()
                .allow(executor::Client::TYPE_ID, 0)
                .allow(executor::Client::TYPE_ID, 1)
                .allow(process::Client::TYPE_ID, 3); // Process.wait
            let export = membrane::membrane_with_guarded_handoff(
                derived,
                Rc::new(GuardedPolicy::new(Box::new(methods)).with_guard(guard.clone())),
            );
            let executor: executor::Client = connect(export.client);
            executor.executable_cid_request().send().promise.await?;
            let denied = executor.with_limits_request().send();
            let mut child_spawn = denied.pipeline.get_executor().spawn_request();
            child_spawn.get().set_membrane(child.clone());
            let dependent = child_spawn.send();
            let error = denied.promise.await.err().expect("profile excludes @2");
            assert_eq!(
                denied_method_key(&error),
                Some((executor::Client::TYPE_ID, 2))
            );
            assert!(dependent.promise.await.is_err());
            let mut spawn = executor.spawn_request();
            spawn.get().set_membrane(child);
            let process = spawn.send().promise.await?.get()?.get_process()?;
            assert_eq!(
                process
                    .wait_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_exit_code(),
                1
            );
            let error = process
                .kill_request()
                .send()
                .promise
                .await
                .err()
                .expect("profile denies kill");
            assert_eq!(
                denied_method_key(&error),
                Some((process::Client::TYPE_ID, 5))
            );
            guard.revoke();
            for error in [
                executor.executable_cid_request().send().promise.await.err(),
                process.wait_request().send().promise.await.err(),
            ] {
                assert_eq!(
                    membrane::call_failure_code(&error.expect("revoked")),
                    Some(CallFailureCode::TargetRevoked)
                );
            }
            Ok(())
        })
        .await
}
