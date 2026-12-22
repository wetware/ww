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
    use system_capnp::{executor, fuel_limit};
    assert_eq!(executor::Client::TYPE_ID, legacy::Client::TYPE_ID);
    assert_eq!(
        executor::spawn_params::Reader::TYPE_ID,
        legacy::spawn_params::Reader::TYPE_ID
    );
    assert_eq!(
        executor::spawn_results::Reader::TYPE_ID,
        legacy::spawn_results::Reader::TYPE_ID
    );
    assert_eq!(
        system_capnp::cell_instance_id::Reader::TYPE_ID,
        0xcb57_eaac_a83b_fe86
    );
    assert_eq!(fuel_limit::Reader::TYPE_ID, 0x899e61d4c401bc62);
    assert_eq!(
        executor::with_limits_params::Reader::TYPE_ID,
        0xd3c38e41c5624d7f
    );
    assert_eq!(
        executor::with_limits_results::Reader::TYPE_ID,
        0xc5a0869beda1e037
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

// Use the frozen result builder so the reply really has just one pointer.
struct ProcessOnly(system_capnp::executor::Client);

impl legacy::Server for ProcessOnly {
    async fn spawn(
        self: Rc<Self>,
        params: legacy::SpawnParams,
        mut results: legacy::SpawnResults,
    ) -> capnp::Result<()> {
        let mut request = self.0.spawn_request();
        request
            .get()
            .set_membrane(params.get()?.get_membrane().get_as_capability()?);
        let process = request.send().promise.await?.get()?.get_process()?;
        results
            .get()
            .get_process()
            .set_as_capability(process.into_client_hook());
        Ok(())
    }
}

#[tokio::test]
async fn current_caller_accepts_legacy_process_without_instance_id() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (native, membrane, _publisher, _registry) = native_executor().await?;
            let old: legacy::Client = capnp_rpc::new_client(ProcessOnly(native));
            let current: system_capnp::executor::Client = connect(old.client);
            let mut request = current.spawn_request();
            request.get().set_membrane(membrane);
            let response = request.send().promise.await?;
            let reply = response.get()?;
            assert_eq!(CellInstanceId::from_spawn_result(reply)?, None);
            assert_eq!(fuel_tests::exit_code(reply.get_process()?).await, 0);
            Ok(())
        })
        .await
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
async fn legacy_spawn_uses_derived_native_executor_over_rpc() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            use crate::legacy_executor_capnp::{raw_params, raw_tag};
            use system_capnp::{executor, process};
            let (native, membrane, _publisher, _registry) = native_executor().await?;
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
                    let mut pointer = if lifetime {
                        request.get().get_lifetime()
                    } else {
                        request.get().get_per_epoch()
                    };
                    if unknown_tag {
                        pointer.init_as::<raw_tag::Builder>().set_discriminant(99);
                    } else {
                        pointer.set_as::<capnp::data::Owned>(&b"wrong pointer type"[..])?;
                    }
                    let result = request.send();
                    let dependent = result.pipeline.get_executor().bytecode_cid_request().send();
                    assert!(result.promise.await.is_err());
                    assert!(dependent.promise.await.is_err());
                }
            }
            for lifetime in [100_000, 0] {
                let mut request = root.with_limits_request();
                request.get().init_lifetime().set_restrict_to(lifetime);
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
                let process: process::Client = pending
                    .promise
                    .await?
                    .get()?
                    .get_process()
                    .get_as_capability()?;
                let status = process
                    .wait_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_exit_code();
                assert_eq!(status, if lifetime == 0 { 1 } else { 0 });
                let mut spawn = retained.spawn_request();
                spawn
                    .get()
                    .get_membrane()
                    .set_as_capability(membrane.clone().into_client_hook());
                spawn.get().set_pipe_stderr(true);
                spawn
                    .get()
                    .init_fuel_policy()
                    .init_oneshot()
                    .set_total_budget(u64::MAX);
                let response = spawn.send().promise.await;
                if lifetime == 0 {
                    assert!(response
                        .err()
                        .expect("zero lifetime rejects piped handoff")
                        .to_string()
                        .contains("failed to initialize"));
                } else {
                    let process: process::Client =
                        response?.get()?.get_process().get_as_capability()?;
                    assert_eq!(
                        process
                            .wait_request()
                            .send()
                            .promise
                            .await?
                            .get()?
                            .get_exit_code(),
                        0
                    );
                }
            }
            Ok(())
        })
        .await
}

#[tokio::test]
async fn legacy_profile_preserves_prederived_native_ceiling_and_process_guards() -> capnp::Result<()>
{
    use membrane::{denied_method_key, Allowlist, CallFailureCode, GuardedPolicy, RevocationGuard};
    use system_capnp::{executor, process};

    tokio::task::LocalSet::new()
        .run_until(async {
            let (native, child, _publisher, _registry) = native_executor().await?;
            let mut limits = native.with_limits_request();
            limits.get().init_lifetime().set_restrict_to(0);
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
            executor.bytecode_cid_request().send().promise.await?;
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
                executor.bytecode_cid_request().send().promise.await.err(),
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
