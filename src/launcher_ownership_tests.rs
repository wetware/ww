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
    instance_id: CellInstanceId,
    owner: Option<UserId>,
    compiled: Option<std::ops::Range<*const u8>>,
    termination: tokio::sync::watch::Receiver<bool>,
    cleanup: rpc::CleanupObserver,
    at_cleanup: oneshot::Receiver<(CellInstanceId, Option<UserId>)>,
}

thread_local! {
    static NEXT: Cell<Option<oneshot::Sender<Launch>>> = const { Cell::new(None) };
}

pub(super) fn observe(
    lifecycle: &mut OwnedChildLifecycle,
    image: &ExecutorImage,
    cleanup: rpc::CleanupObserver,
) -> Option<(oneshot::Sender<Launch>, Launch)> {
    let tx = NEXT.take()?;
    let (report, at_cleanup) = oneshot::channel();
    lifecycle.identity_at_cleanup = Some(report);
    Some((
        tx,
        Launch {
            instance_id: lifecycle.instance_id,
            owner: lifecycle.administrative_owner,
            compiled: image.component.as_ref().map(|c| c.image_range()),
            termination: lifecycle.kill_rx.clone(),
            cleanup,
            at_cleanup,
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

fn read_handoff(reply: executor::spawn_results::Reader<'_>) -> (process::Client, CellInstanceId) {
    let wire_id = reply.get_instance_id().unwrap();
    assert_eq!(wire_id.total_size().unwrap().cap_count, 0);
    let id = CellInstanceId::from_spawn_result(reply).unwrap().unwrap();
    (reply.get_process().unwrap(), id)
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
    let launch = observed.try_recv().unwrap();
    let (process, id) = read_handoff(result.get().unwrap());
    assert_eq!(launch.instance_id, id);
    (process, launch)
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
            let copied_id = observation
                .instance_id
                .to_string()
                .parse::<CellInstanceId>()
                .unwrap();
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
            assert_eq!(observation.at_cleanup.await.unwrap(), (copied_id, None));
        })
        .await;
}

#[tokio::test]
async fn failed_and_cancelled_spawns_publish_no_handoff() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let guard = EpochGuard::fixed(Epoch::zero());
            let fuel = FuelObserver::default();
            let registry = OutboundRegistry::default();
            let runtime = create_runtime_client_with_options(
                false,
                guard.clone(),
                engine,
                None,
                CachePolicy::Shared,
                crate::services::test_filesystem_resources(),
                RuntimeClientOptions {
                    fuel_observer: Some(fuel.clone()),
                    outbound_registry: registry.clone(),
                    ..Default::default()
                },
            );
            let root = load(&runtime, &wat::parse_str(COMMAND).unwrap()).await;
            let child = authority::membrane_client(guard.receiver.clone(), b"test");
            let denied = derive(&root, Some(0), None).await.unwrap();
            let mut failed = observe_next();
            let error = spawn(&denied, &child, Policy::Omitted, true)
                .await
                .err()
                .unwrap();
            assert!(error.to_string().contains("failed to initialize"));
            assert!(matches!(
                failed.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
            assert!(registry.live_snapshots().is_empty());

            // Piped stderr delays handoff until the component's start function
            // finishes. Suspend it in that function, then cancel the actual RPC.
            let parked = derive(&root, None, Some(10_000)).await.unwrap();
            let cancelled = observe_next();
            let mut pending = Box::pin(spawn(&parked, &child, Policy::Omitted, true));
            tokio::select! {
                _ = fuel.wait_for_suspension(1) => {}
                _ = &mut pending => panic!("spawn completed before initialization"),
            }
            assert_eq!(registry.live_snapshots().len(), 1);
            drop(pending);
            tokio::time::timeout(Duration::from_secs(5), async {
                assert!(cancelled.await.is_err());
                while !registry.live_snapshots().is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("cancelled handoff retained a child");
            let (process, launch) = launch(&root, &guard, user(1)).await;
            assert_eq!(exit_code(process).await, 0);
            assert_eq!(launch.at_cleanup.await.unwrap(), (launch.instance_id, None));
        })
        .await;
}

// Start two independent Host launcher processes. Each starts at epoch zero
// and replaces its Runtime and Executor after the first child exits.
#[test]
fn replacement_generations_and_restarted_launchers_get_distinct_instance_ids() {
    let mut ids = std::collections::HashSet::new();
    for _ in 0..2 {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launcher::ownership_tests::generation_probe",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        for word in stdout
            .split_whitespace()
            .filter(|s| s.starts_with("ww:cell:"))
        {
            assert!(
                ids.insert(word.parse::<CellInstanceId>().unwrap()),
                "reused {word}"
            );
        }
    }
    assert_eq!(ids.len(), 4);
}

#[tokio::test]
#[ignore = "subprocess fixture for the launcher restart test"]
async fn generation_probe() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let bytes = wat::parse_str(COMMAND).unwrap();
            for issued_seq in 0..2 {
                let guard = EpochGuard {
                    issued_seq,
                    receiver: receiver.clone(),
                };
                let runtime = create_runtime_client(
                    false,
                    guard.clone(),
                    engine.clone(),
                    None,
                    CachePolicy::Shared,
                    crate::services::test_filesystem_resources(),
                );
                let executor = load(&runtime, &bytes).await;
                let (process, launch) = launch(&executor, &guard, user(1)).await;
                assert_eq!(exit_code(process).await, 0);
                assert_eq!(launch.at_cleanup.await.unwrap(), (launch.instance_id, None));
                println!("{}", launch.instance_id);
                epoch.send_modify(|e| e.seq += 1);
                assert!(executor
                    .bytecode_cid_request()
                    .send()
                    .promise
                    .await
                    .is_err());
            }
        })
        .await;
}

// The provisioner, Alice, the service and the retaining stand-in use independent
// two-party RPC connections on one LocalSet. No Runtime crosses the boundary.
mod delegation {
    use super::*;
    use crate::launcher::{compat_tests::connect, tests::RemoteProcessOwner};
    use capnp::traits::HasTypeId;
    use membrane::{denied_method_key, membrane_with_guarded_handoff, Allowlist};
    use std::rc::Rc;

    async fn attenuate(runtime: system_capnp::runtime::Client, bytes: &[u8]) -> executor::Client {
        let executor = load(&runtime, bytes).await;
        let methods = Allowlist::new()
            .allow(executor::Client::TYPE_ID, 0) // spawn
            .allow(executor::Client::TYPE_ID, 2) // withLimits
            .allow(process::Client::TYPE_ID, 1) // stdout
            .allow(process::Client::TYPE_ID, 3); // wait
        let guarded = membrane_with_guarded_handoff(executor, Rc::new(methods));
        let remote = connect(guarded.client);
        derive(&remote, None, Some(10_000)).await.unwrap()
    }

    struct ServiceGrants {
        delegated: executor::Client,
        own: executor::Client,
    }

    impl authority::GraftBuilder for ServiceGrants {
        fn build(
            &self,
            _: &EpochGuard,
            mut result: system_capnp::membrane::graft_results::Builder<'_>,
        ) -> capnp::Result<()> {
            result.set_peer_id(b"test-host");
            let mut extras = result.init_extras(2);
            for (index, name, grant) in [(0, "delegated", &self.delegated), (1, "own", &self.own)] {
                let mut entry = extras.reborrow().get(index);
                entry.set_name(name);
                entry
                    .init_cap()
                    .set_as_capability(grant.clone().client.hook);
            }
            Ok(())
        }
    }

    impl ServiceGrants {
        async fn handoff(self, guard: &EpochGuard) -> Self {
            let bootstrap: system_capnp::membrane::Client =
                capnp_rpc::new_client(authority::MembraneServer::new(guard.receiver.clone(), self));
            let remote: system_capnp::membrane::Client = connect(bootstrap.client);
            let response = remote.graft_request().send().promise.await.unwrap();
            let graft = response.get().unwrap();
            assert!(!graft.has_runtime());
            let extras = graft.get_extras().unwrap();
            Self {
                delegated: authority::get_extra(&extras, "delegated").unwrap(),
                own: authority::get_extra(&extras, "own").unwrap(),
            }
        }
    }

    async fn spawn_from_view(
        view: &executor::Client,
        child: &system_capnp::membrane::Client,
    ) -> (process::Client, CellInstanceId) {
        // Dispatch both calls before awaiting either result. For a promised
        // Executor both calls therefore target the unresolved pipeline.
        let denied = view.bytecode_cid_request().send();
        let mut request = view.spawn_request();
        request.get().set_membrane(child.clone());
        let response = tokio::time::timeout(Duration::from_secs(10), request.send().promise)
            .await
            .expect("spawn did not complete its Process handoff")
            .unwrap();
        let handoff = read_handoff(response.get().unwrap());
        let error = denied
            .promise
            .await
            .err()
            .expect("bytecodeCid stays withheld");
        assert_eq!(
            denied_method_key(&error),
            Some((executor::Client::TYPE_ID, 1))
        );
        handoff
    }

    async fn service_spawn(
        grant: &executor::Client,
        child: &system_capnp::membrane::Client,
        pipelined: bool,
    ) -> (process::Client, Launch) {
        // A larger request cannot undo the grant's per-epoch ceiling.
        let mut observed = observe_next();
        let mut request = grant.with_limits_request();
        request.get().init_per_epoch().set_restrict_to(u64::MAX);
        let pending = request.send();
        let (process, instance_id) = if pipelined {
            let handoff = spawn_from_view(&pending.pipeline.get_executor(), child).await;
            pending.promise.await.unwrap();
            handoff
        } else {
            let response = pending.promise.await.unwrap();
            spawn_from_view(&response.get().unwrap().get_executor().unwrap(), child).await
        };
        drop(check_process_access(&process).await);
        let launch = observed.try_recv().unwrap();
        assert_eq!(instance_id, launch.instance_id);
        (process, launch)
    }

    async fn check_process_access(process: &process::Client) -> system_capnp::byte_stream::Client {
        let response = process.stdout_request().send().promise.await.unwrap();
        let stream = response.get().unwrap().get_stream().unwrap();
        let denied = process
            .kill_request()
            .send()
            .promise
            .await
            .err()
            .expect("kill stays withheld");
        assert_eq!(
            denied_method_key(&denied),
            Some((process::Client::TYPE_ID, 5))
        );
        stream
    }

    async fn exercise(pipeline_alice: bool) {
        let (engine, mut publisher) = runtime_engine().unwrap();
        let guard = EpochGuard::fixed(Epoch::zero());
        let fuel = FuelObserver::default();
        let bytes = wat::parse_str(COMMAND).unwrap();
        let alice = user(1);
        let service = user(2);
        let issue = |owner| {
            create_runtime_client_with_options(
                false,
                guard.clone(),
                engine.clone(),
                None,
                CachePolicy::Shared,
                crate::services::test_filesystem_resources(),
                RuntimeClientOptions {
                    grant: ExecutionGrant {
                        owner: Some(owner),
                        limits: FuelLimits::default(),
                    },
                    fuel_observer: Some(fuel.clone()),
                    ..Default::default()
                },
            )
        };
        // Both restricted Executors cross the same service connection as named
        // capabilities. Each was returned by withLimits on a separate RPC vat.
        let grants = ServiceGrants {
            delegated: attenuate(issue(alice), &bytes).await,
            own: attenuate(issue(service), &bytes).await,
        }
        .handoff(&guard)
        .await;

        let child = authority::membrane_client(guard.receiver.clone(), service.to_bytes());
        let (process, mut first) = service_spawn(&grants.delegated, &child, pipeline_alice).await;
        assert_eq!(first.owner, Some(alice));
        fuel.wait_for_suspension(1).await;
        let (own, own_launch) = service_spawn(&grants.own, &child, !pipeline_alice).await;
        assert_eq!(own_launch.owner, Some(service));
        fuel.wait_for_suspension(2).await;
        let (sibling, second) = service_spawn(&grants.delegated, &child, !pipeline_alice).await;
        assert_eq!(second.owner, Some(alice));
        fuel.wait_for_suspension(3).await;
        assert_ne!(first.instance_id, second.instance_id);
        assert_ne!(first.instance_id, own_launch.instance_id);
        assert_ne!(second.instance_id, own_launch.instance_id);
        drop(grants);

        let anchor = RemoteProcessOwner::new();
        let retained = anchor.acquire(process.clone()).await;
        drop(process);
        let stream = check_process_access(&retained).await;
        assert!(!*first.termination.borrow());
        assert_eq!(first.cleanup.state(), rpc::CleanupState::Running);
        assert_eq!(second.cleanup.state(), rpc::CleanupState::Running);

        // Only the stand-in still owns Alice's child. A stream cannot keep it alive.
        drop(retained);
        // Final Release requests termination. Only the lifecycle can certify cleanup.
        first
            .termination
            .wait_for(|requested| *requested)
            .await
            .unwrap();
        assert_eq!(first.cleanup.wait().await, Ok(137));
        assert_eq!(
            first.at_cleanup.await.unwrap(),
            (first.instance_id, Some(alice))
        );
        drop(stream);
        assert!(!*second.termination.borrow());
        assert!(!*own_launch.termination.borrow());
        assert_eq!(second.cleanup.state(), rpc::CleanupState::Running);
        assert_eq!(own_launch.cleanup.state(), rpc::CleanupState::Running);
        publisher.tick();
        assert_eq!(tokio::join!(exit_code(sibling), exit_code(own)), (0, 0));
        assert_eq!(
            second.at_cleanup.await.unwrap(),
            (second.instance_id, Some(alice))
        );
        assert_eq!(
            own_launch.at_cleanup.await.unwrap(),
            (own_launch.instance_id, Some(service))
        );
    }

    #[tokio::test]
    async fn rpc_handoff_preserves_owners_and_independent_lifetimes() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for pipeline_alice in [false, true] {
                    tokio::time::timeout(Duration::from_secs(15), exercise(pipeline_alice))
                        .await
                        .expect("delegated children must reach cleanup");
                }
            })
            .await;
    }
}
