//! Trusted native provisioning. No login, public owner selector or policy Cell.
use super::fuel_tests::{derive, exit_code, load, spawn, Policy, COMMAND};
use super::*;
use crate::services::{CompilationService, Service};
use authority::{Epoch, UserId};
use cell::engine::runtime_engine;
use std::cell::Cell;
use std::time::Duration;
use system_capnp::{executor, process};

// Each test uses one LocalSet and observes one successful handoff at a time.
// The observer can outlive the last Process reference without retaining it.
pub(super) struct Launch {
    owner: Option<UserId>,
    compiled: Option<std::ops::Range<*const u8>>,
    cleanup: rpc::CleanupObserver,
}

thread_local! {
    static NEXT: Cell<Option<oneshot::Sender<Launch>>> = const { Cell::new(None) };
}

pub(super) fn observe(
    lifecycle: &OwnedChildLifecycle,
    image: &ExecutorImage,
    cleanup: rpc::CleanupObserver,
) -> Option<(oneshot::Sender<Launch>, Launch)> {
    let tx = NEXT.take()?;
    Some((
        tx,
        Launch {
            owner: lifecycle.administrative_owner,
            compiled: image.component.as_ref().map(|c| c.image_range()),
            cleanup,
        },
    ))
}

fn observe_next() -> oneshot::Receiver<Launch> {
    let (tx, rx) = oneshot::channel();
    assert!(NEXT.replace(Some(tx)).is_none());
    rx
}

fn user(seed: u8) -> UserId {
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    UserId::from_public_key(&key.verifying_key()).unwrap()
}

async fn launch(
    executor: &executor::Client,
    guard: &EpochGuard,
    claimed: UserId,
) -> (process::Client, Launch) {
    // All three untrusted inputs name the wrong user.
    let membrane = authority::membrane_client(guard.receiver.clone(), claimed.to_bytes());
    let claim = format!("OWNER={:?}", claimed.to_bytes());
    let mut request = executor.spawn_request();
    request.get().init_args(1).set(0, claim.as_str());
    request.get().init_env(1).set(0, claim.as_str());
    request.get().set_membrane(membrane);
    let mut observed = observe_next();
    let result = tokio::time::timeout(Duration::from_secs(5), request.send().promise)
        .await
        .unwrap()
        .unwrap();
    (
        result.get().unwrap().get_process().unwrap(),
        observed.try_recv().unwrap(),
    )
}

#[tokio::test]
async fn independent_grants_share_compilation_and_preserve_attribution() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let bytes = wat::parse_str(COMMAND).unwrap();
            let (tx, request_rx) = mpsc::channel(4);
            let (shutdown, shutdown_rx) = tokio::sync::watch::channel(());
            let compiler = tokio::task::spawn_blocking(move || {
                CompilationService { request_rx }.run(shutdown_rx)
            });
            let alice = user(1);
            let service = user(2);
            for policy in [CachePolicy::Shared, CachePolicy::Isolated] {
                let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
                let guard = EpochGuard {
                    issued_seq: 0,
                    receiver,
                };
                let issue = |owner: UserId, lifetime: Option<u64>| {
                    create_runtime_client_with_options(
                        false,
                        guard.clone(),
                        engine.clone(),
                        Some(tx.clone()),
                        policy,
                        crate::services::test_filesystem_resources(),
                        RuntimeClientOptions {
                            grant: ExecutionGrant {
                                owner: Some(owner),
                                limits: FuelLimits {
                                    lifetime,
                                    per_epoch: None,
                                },
                            },
                            ..Default::default()
                        },
                    )
                };
                let restricted = issue(alice, Some(0));
                let full = issue(alice, None);
                // Give the service just its image-bound Executor.
                let bound = load(&issue(service, None), &bytes).await;
                let (root, other) = tokio::join!(load(&restricted, &bytes), load(&full, &bytes));
                let reload = load(&restricted, &bytes).await;
                let ptr = |e: &executor::Client| e.client.hook.get_ptr();
                assert_ne!(ptr(&root), ptr(&other));
                assert_eq!(
                    ptr(&root) == ptr(&reload),
                    matches!(policy, CachePolicy::Shared)
                );

                let mut view = root.clone();
                for _ in 0..100 {
                    view = derive(&view, Some(u64::MAX), None).await.unwrap();
                }
                // Keep all Executors live. Equal nonempty Wasmtime image ranges
                // then demonstrate reuse of the same compiled allocation.
                let mut compiled = None;
                for (executor, owner, code) in [
                    (&root, alice, 1),
                    (&bound, service, 0),
                    (&other, alice, 0),
                    (&view, alice, 1),
                    (&reload, alice, 1),
                ] {
                    let claimed = if owner == alice { service } else { alice };
                    let (process, launch) = launch(executor, &guard, claimed).await;
                    assert_eq!(launch.owner, Some(owner));
                    assert_eq!(exit_code(process).await, code);
                    let image = launch.compiled.unwrap();
                    assert!(!image.is_empty());
                    assert_eq!(&image, compiled.get_or_insert_with(|| image.clone()));
                }
                epoch.send_modify(|e| e.seq += 1);
                let membrane = authority::membrane_client(guard.receiver.clone(), b"test");
                assert!(spawn(&view, &membrane, Policy::Omitted, false)
                    .await
                    .is_err());
                assert!(derive(&bound, None, None).await.is_err());
                let mut stale = full.load_request();
                stale.get().set_wasm(&bytes);
                assert!(stale.send().promise.await.is_err());
            }
            shutdown.send(()).unwrap();
            compiler.await.unwrap().unwrap();
        })
        .await;
}

#[tokio::test]
async fn legacy_execution_has_no_owner_and_observation_does_not_keep_it_alive() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let guard = EpochGuard::fixed(Epoch::zero());
            let fuel = FuelObserver::default();
            let runtime = create_runtime_client_with_fuel_observer(
                false,
                guard.clone(),
                engine,
                None,
                CachePolicy::Shared,
                fuel.clone(),
                crate::services::test_filesystem_resources(),
            );
            let root = load(&runtime, &wat::parse_str(COMMAND).unwrap()).await;
            let parked = derive(&root, None, Some(10_000)).await.unwrap();
            let (process, observation) = launch(&parked, &guard, user(1)).await;
            assert_eq!(observation.owner, None);
            tokio::time::timeout(Duration::from_secs(5), fuel.wait_for_suspension(1))
                .await
                .unwrap();
            assert_eq!(observation.cleanup.state(), rpc::CleanupState::Running);
            drop(process);
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(5), observation.cleanup.wait())
                    .await
                    .unwrap(),
                Ok(137)
            );
        })
        .await;
}
