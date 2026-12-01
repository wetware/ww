//! Exercise fuel authority through native Cap'n Proto clients and real Process handoff.
use super::*;
use cell::engine::runtime_engine;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use system_capnp::{executor, membrane, process};

const COMMAND: &str = include_str!("../tests/fixtures/counted-start-component.wat");

async fn derive(
    executor: &executor::Client,
    lifetime: Option<u64>,
    per_epoch: Option<u64>,
) -> capnp::Result<executor::Client> {
    let mut request = executor.with_limits_request();
    if let Some(n) = lifetime {
        request.get().init_lifetime().set_restrict_to(n);
    }
    if let Some(n) = per_epoch {
        request.get().init_per_epoch().set_restrict_to(n);
    }
    request.send().promise.await?.get()?.get_executor()
}

#[derive(Copy, Clone)]
enum Policy {
    Omitted,
    Scheduled,
    Oneshot(u64),
}

async fn spawn(
    executor: &executor::Client,
    membrane: &membrane::Client,
    policy: Policy,
    pipe_stderr: bool,
) -> capnp::Result<process::Client> {
    let mut request = executor.spawn_request();
    request.get().set_membrane(membrane.clone());
    request.get().set_pipe_stderr(pipe_stderr);
    match policy {
        Policy::Omitted => {}
        Policy::Scheduled => request.get().init_fuel_policy().set_scheduled(()),
        Policy::Oneshot(total) => request
            .get()
            .init_fuel_policy()
            .init_oneshot()
            .set_total_budget(total),
    }
    tokio::time::timeout(Duration::from_secs(10), request.send().promise)
        .await
        .expect("spawn did not complete its Process handoff")?
        .get()?
        .get_process()
}

async fn exit_code(process: process::Client) -> i32 {
    let wait = process.wait_request().send();
    tokio::time::timeout(Duration::from_secs(5), wait.promise)
        .await
        .expect("child did not terminate")
        .unwrap()
        .get()
        .unwrap()
        .get_exit_code()
}

async fn load(runtime: &system_capnp::runtime::Client, bytes: &[u8]) -> executor::Client {
    let mut load = runtime.load_request();
    load.get().set_wasm(bytes);
    load.send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_executor()
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn each_spawn_admits_an_independent_store_with_the_effective_limits() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let bytes = wat::parse_str(COMMAND).unwrap();
            let (engine, _publisher) = runtime_engine().unwrap();
            let metrics = engine.fuel_metrics();
            let guard = EpochGuard::fixed(authority::Epoch::zero());
            let membrane = authority::membrane_client(guard.receiver.clone(), b"test");
            let runtime = create_runtime_client(
                false,
                guard,
                engine,
                None,
                CachePolicy::Isolated,
                crate::services::test_filesystem_resources(),
            );
            let parent = load(&runtime, &bytes).await;
            let calibration = spawn(&parent, &membrane, Policy::Omitted, false)
                .await
                .unwrap();
            assert_eq!(exit_code(calibration).await, 0);
            let cost = metrics.snapshot().scheduled_settled_units;
            assert!(cost > 100);
            // Leave room for the short command tail after the counted start function.
            let limit = cost + 100;
            for (lifetime, epoch) in [
                (None, None),
                (Some(limit), None),
                (None, Some(limit)),
                (Some(limit), Some(limit)),
            ] {
                let view = derive(&parent, lifetime, epoch).await.unwrap();
                let mut inherit = view.with_limits_request();
                inherit.get().init_lifetime().set_inherit(());
                inherit.get().init_per_epoch().set_inherit(());
                let inherited = inherit
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_executor()
                    .unwrap();
                let select = |sample: cell::metrics::FuelSnapshotByLimits| match (lifetime, epoch) {
                    (None, None) => sample.none,
                    (Some(_), None) => sample.lifetime,
                    (None, Some(_)) => sample.epoch,
                    (Some(_), Some(_)) => sample.both,
                };
                let before = select(metrics.snapshot_by_limits());
                // Neither Store can renew epoch authority: the publisher never ticks.
                let (first, second) = tokio::join!(
                    spawn(&view, &membrane, Policy::Omitted, false),
                    spawn(&inherited, &membrane, Policy::Scheduled, true),
                );
                assert_eq!(
                    tokio::join!(exit_code(first.unwrap()), exit_code(second.unwrap())),
                    (0, 0)
                );
                let after = select(metrics.snapshot_by_limits());
                assert_eq!(after.settled_units - before.settled_units, 2 * cost);
                assert!(2 * cost > limit);
                let before = metrics.snapshot_by_limits().both;
                let process = spawn(&view, &membrane, Policy::Oneshot(limit), false)
                    .await
                    .unwrap();
                assert_eq!(exit_code(process).await, 0);
                assert_eq!(
                    metrics.snapshot_by_limits().both.settled_units - before.settled_units,
                    cost
                );
            }
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn derived_views_share_only_the_issued_image_and_keep_the_original_epoch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let bytes = wat::parse_str(COMMAND).unwrap();
            for policy in [CachePolicy::Shared, CachePolicy::Isolated] {
                let (engine, _publisher) = runtime_engine().unwrap();
                let metrics = engine.fuel_metrics();
                let (epoch_tx, epoch_rx) = tokio::sync::watch::channel(authority::Epoch::zero());
                let membrane = authority::membrane_client(epoch_rx.clone(), b"test");
                let guard = EpochGuard {
                    issued_seq: 0,
                    receiver: epoch_rx,
                };
                let (tx, mut rx) = mpsc::channel::<CompileRequest>(1);
                let compilations = Rc::new(Cell::new(0));
                let observed = compilations.clone();
                tokio::task::spawn_local(async move {
                    while let Some(request) = rx.recv().await {
                        observed.set(observed.get() + 1);
                        let component =
                            cell::engine::compile_component(&request.engine, &request.bytecode);
                        assert!(request
                            .result_tx
                            .send(component.map_err(anyhow::Error::from))
                            .is_ok());
                    }
                });
                let runtime = create_runtime_client(
                    false,
                    guard,
                    engine,
                    Some(tx),
                    policy,
                    crate::services::test_filesystem_resources(),
                );
                let parent = load(&runtime, &bytes).await;
                let mut view = derive(&parent, Some(0), Some(u64::MAX)).await.unwrap();
                for _ in 0..100 {
                    view = derive(&view, Some(u64::MAX), None).await.unwrap();
                }
                let cid =
                    |executor: &executor::Client| executor.bytecode_cid_request().send().promise;
                let (a, b) = tokio::join!(cid(&parent), cid(&view));
                assert_eq!(
                    a.unwrap().get().unwrap().get_cid().unwrap(),
                    b.unwrap().get().unwrap().get_cid().unwrap()
                );
                assert_eq!(compilations.get(), 1);
                assert_eq!(metrics.snapshot(), cell::metrics::FuelSnapshot::default());
                let reloaded = load(&runtime, &bytes).await;
                assert_eq!(
                    compilations.get(),
                    if matches!(policy, CachePolicy::Shared) {
                        1
                    } else {
                        2
                    }
                );
                for p in [
                    Policy::Omitted,
                    Policy::Scheduled,
                    Policy::Oneshot(u64::MAX),
                ] {
                    assert_eq!(
                        exit_code(spawn(&view, &membrane, p, false).await.unwrap()).await,
                        1
                    );
                }
                let err = spawn(&view, &membrane, Policy::Omitted, true)
                    .await
                    .err()
                    .unwrap();
                assert!(err.to_string().contains("failed to initialize"));
                assert_eq!(
                    exit_code(
                        spawn(&reloaded, &membrane, Policy::Omitted, true)
                            .await
                            .unwrap()
                    )
                    .await,
                    0
                );

                let mut invalid = parent.with_limits_request();
                invalid.get().init_lifetime().set_restrict_to(0);
                invalid.get().init_per_epoch().set_restrict_to(0);
                let derivation = invalid.send();
                let promised = derivation.pipeline.get_executor();
                let mut dependent = promised.spawn_request();
                dependent.get().set_membrane(membrane.clone());
                let before = metrics.snapshot();
                let dependent = dependent.send();
                assert!(derivation.promise.await.is_err());
                assert!(dependent.promise.await.is_err());
                assert_eq!(metrics.snapshot(), before);

                epoch_tx.send_modify(|epoch| epoch.seq += 1);
                assert!(derive(&view, None, None).await.is_err());
                assert!(cid(&view).await.is_err());
                assert!(spawn(&view, &membrane, Policy::Omitted, false)
                    .await
                    .is_err());
            }
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn strict_native_derivation_releases_intermediate_views() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let guard = EpochGuard::fixed(authority::Epoch::zero());
            let membrane = authority::membrane_client(guard.receiver.clone(), b"test");
            let image = Rc::new(ExecutorImage {
                bytecode: Arc::new(wat::parse_str(COMMAND).unwrap()),
                component: None,
                runtime_engine: engine,
                wasm_debug: false,
                guard,
                pinset_cache: None,
                diagnostics: None,
                fuel_observer: None,
                filesystem_resources: crate::services::test_filesystem_resources(),
                outbound_registry: OutboundRegistry::default(),
            });
            let parent = Rc::new(ExecutorImpl {
                image: image.clone(),
                limits: FuelLimits::default(),
            });
            let weak = Rc::downgrade(&parent);
            let mut current = capnp_rpc::new_client_from_rc(parent);
            for n in (1..=100).rev() {
                current = derive(&current, Some(n), None).await.unwrap();
                assert!(weak.upgrade().is_none());
                assert_eq!(
                    Rc::strong_count(&image),
                    2,
                    "only the retained view owns this image alongside the test"
                );
            }
            assert_eq!(
                exit_code(
                    spawn(&current, &membrane, Policy::Omitted, false)
                        .await
                        .unwrap()
                )
                .await,
                1
            );
            drop(current);
            assert_eq!(Rc::strong_count(&image), 1);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn epoch_only_view_parks_a_legacy_spawn_until_a_new_epoch() {
    use futures::FutureExt;
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, mut publisher) = runtime_engine().unwrap();
            let metrics = engine.fuel_metrics();
            let fuel = FuelObserver::default();
            let guard = EpochGuard::fixed(authority::Epoch::zero());
            let membrane = authority::membrane_client(guard.receiver.clone(), b"test");
            let runtime = create_runtime_client_with_fuel_observer(
                false,
                guard,
                engine,
                None,
                CachePolicy::Shared,
                fuel.clone(),
                crate::services::test_filesystem_resources(),
            );
            let root = load(&runtime, &wat::parse_str(COMMAND).unwrap()).await;
            let bounded = derive(&root, None, Some(10_000)).await.unwrap();
            let nested = derive(&bounded, None, Some(u64::MAX)).await.unwrap();
            let process = spawn(&nested, &membrane, Policy::Scheduled, false)
                .await
                .unwrap();
            let wait = process.wait_request().send();
            fuel.wait_for_suspension(1).await;
            assert!(wait.promise.now_or_never().is_none());
            assert_eq!(metrics.snapshot_by_limits().epoch.decisions.suspend, 1);
            publisher.tick();
            assert_eq!(exit_code(process).await, 0);
        })
        .await;
}

/// Isolate spawn dispatch and Process handoff on the same precompiled component.
/// Alternate sample order to reduce warmup and time-order bias.
#[tokio::test(flavor = "current_thread")]
#[ignore = "opt-in native depth measurement, no latency threshold"]
async fn measure_spawn_after_one_and_one_hundred_derivations() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let guard = EpochGuard::fixed(authority::Epoch::zero());
            let membrane = authority::membrane_client(guard.receiver.clone(), b"test");
            let bytecode = Arc::new(wat::parse_str(COMMAND).unwrap());
            let component = cell::engine::compile_component(&engine.engine(), &bytecode).unwrap();
            let root = capnp_rpc::new_client(ExecutorImpl {
                image: Rc::new(ExecutorImage {
                    bytecode,
                    component: Some(Arc::new(component)),
                    runtime_engine: engine,
                    guard,
                    wasm_debug: false,
                    pinset_cache: None,
                    filesystem_resources: crate::services::test_filesystem_resources(),
                    diagnostics: None,
                    fuel_observer: None,
                    outbound_registry: OutboundRegistry::default(),
                }),
                limits: FuelLimits::default(),
            });
            let shallow = derive(&root, Some(100_000), None).await.unwrap();
            let mut deep = root;
            for lifetime in (100_000..100_100).rev() {
                deep = derive(&deep, Some(lifetime), None).await.unwrap();
            }
            for sample in 0..22 {
                let mut pair = [(1, &shallow), (100, &deep)];
                if sample % 2 == 1 {
                    pair.reverse();
                }
                for (depth, view) in pair {
                    let started = std::time::Instant::now();
                    let process = spawn(view, &membrane, Policy::Omitted, false)
                        .await
                        .unwrap();
                    let elapsed = started.elapsed();
                    assert_eq!(exit_code(process).await, 0);
                    if sample >= 2 {
                        println!(
                            "sample={} depth={depth} spawn_ns={}",
                            sample - 2,
                            elapsed.as_nanos()
                        );
                    }
                }
            }
        })
        .await;
}

/// Alternate the same precompiled command between disabled diagnostics and an
/// empty selection. Time handoff, execution and Process.wait cleanup together.
#[tokio::test(flavor = "current_thread")]
#[ignore = "opt-in late inspection spawn-through-cleanup measurement"]
async fn measure_unselected_spawn_through_cleanup() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let bytes = wat::parse_str(COMMAND).unwrap();
            let (engine, _publisher) = runtime_engine().unwrap();
            let guard = EpochGuard::fixed(authority::Epoch::zero());
            let membrane = authority::membrane_client(guard.receiver.clone(), b"test");
            let resources = crate::services::test_filesystem_resources();
            let (tx, mut rx) = mpsc::channel::<CompileRequest>(1);
            let compiler = tokio::task::spawn_local(async move {
                while let Some(request) = rx.recv().await {
                    let component =
                        cell::engine::compile_component(&request.engine, &request.bytecode);
                    request
                        .result_tx
                        .send(component.map_err(|e| anyhow::anyhow!("{e}")))
                        .unwrap();
                }
            });
            let mut cases = Vec::new();
            for diagnostics in [None, Some(CellDiagnostics::default())] {
                let mode = if diagnostics.is_some() {
                    "unselected"
                } else {
                    "disabled"
                };
                let runtime = create_runtime_client_with_diagnostics(
                    false,
                    guard.clone(),
                    engine.clone(),
                    Some(tx.clone()),
                    CachePolicy::Shared,
                    None,
                    resources.clone(),
                    OutboundRegistry::default(),
                    diagnostics,
                );
                cases.push((mode, load(&runtime, &bytes).await));
            }
            drop(tx);
            compiler.await.unwrap();
            for round in 0..55 {
                cases.reverse();
                for (mode, executor) in &cases {
                    let start = std::time::Instant::now();
                    let process = spawn(executor, &membrane, Policy::Omitted, false)
                        .await
                        .unwrap();
                    assert_eq!(exit_code(process).await, 0);
                    let elapsed = start.elapsed();
                    if round >= 4 {
                        println!(
                            "mode={mode} sample={} elapsed_ns={}",
                            round - 4,
                            elapsed.as_nanos()
                        );
                    }
                }
            }
        })
        .await;
}
