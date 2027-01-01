use super::super::fuel_tests::{spawn, Policy, COMMAND};
use super::*;
use authority::Epoch;
use cell::engine::runtime_engine;
use tokio::sync::watch;

fn owner() -> UserId {
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    UserId::from_public_key(&key.verifying_key()).unwrap()
}

fn factory(
    guard: EpochGuard,
    ceiling: ExecutionCeiling,
    tx: Option<mpsc::Sender<CompileRequest>>,
) -> ExecutionFactory {
    let (engine, _publisher) = runtime_engine().unwrap();
    ExecutionFactory::new(
        false,
        guard,
        engine,
        tx,
        CachePolicy::Shared,
        crate::services::test_filesystem_resources(),
        None,
        OutboundRegistry::default(),
        ceiling,
    )
}

async fn image(
    issuer_client: &execution_issuer::Client,
    bytes: &[u8],
) -> capnp::Result<executor::Client> {
    let mut request = issuer_client.executor_request();
    request.get().init_executable().set_bytecode(bytes);
    request.send().promise.await?.get()?.get_executor()
}

async fn runtime(issuer_client: &execution_issuer::Client) -> capnp::Result<runtime::Client> {
    let mut request = issuer_client.runtime_request();
    request.get().init_scope().init_wasm().set_any(());
    request.send().promise.await?.get()?.get_runtime()
}

#[tokio::test]
async fn only_exact_bytes_pass_the_intersection_of_both_ceilings() {
    let bytes = wat::parse_str(COMMAND).unwrap();
    let cid = cell::routing_key::derive(&bytes);
    let mut message = capnp::message::Builder::new_default();
    let mut wire = message.init_root::<crate::registration_capnp::execution_ceiling::Builder>();
    let guard = EpochGuard::fixed(Epoch::zero());
    let host = ExecutionCeiling::images(
        [cid],
        FuelLimits {
            lifetime: Some(0),
            per_epoch: None,
        },
    );
    let omitted = ExecutionCeiling::decode(wire.reborrow_as_reader()).unwrap();
    assert!(factory(guard.clone(), host.intersect(&omitted), None)
        .begin()
        .is_err());
    wire.reborrow()
        .init_direct()
        .init_wasm()
        .init_only(1)
        .set(0, b"bad");
    assert!(ExecutionCeiling::decode(wire.reborrow_as_reader()).is_err());
    let mut images = wire.reborrow().init_direct().init_wasm().init_only(2);
    images.set(0, &cid.to_bytes());
    images.set(1, &cell::routing_key::derive(b"other").to_bytes());
    wire.reborrow()
        .get_limits()
        .unwrap()
        .get_wasm()
        .unwrap()
        .init_per_interval()
        .set_restrict_to(0);
    assert!(ExecutionCeiling::decode(wire.reborrow_as_reader()).is_err());
    wire.reborrow()
        .get_limits()
        .unwrap()
        .get_wasm()
        .unwrap()
        .init_per_interval()
        .set_restrict_to(3);
    let policy = ExecutionCeiling::decode(wire.into_reader()).unwrap();
    let ceiling = host.intersect(&policy);
    assert_eq!(ceiling.limits.lifetime, Some(0));
    assert_eq!(ceiling.limits.per_epoch, NonZeroU64::new(3));
    let attempt = factory(guard, ceiling, None).begin().unwrap();
    assert!(runtime(&attempt.issuer).await.is_err());
    assert!(image(&attempt.issuer, b"other").await.is_err());
    let grant = image(&attempt.issuer, &bytes).await.unwrap();
    let retained = attempt.issuer.clone();
    let sealed = attempt.seal();
    assert!(image(&retained, &bytes).await.is_err());
    assert!(grant.executable_cid_request().send().promise.await.is_err());
    sealed.commit_for_test(owner(), || Ok(())).unwrap();
    assert!(image(&retained, &bytes).await.is_err());
    let reply = grant.executable_cid_request().send().promise.await.unwrap();
    assert_eq!(reply.get().unwrap().get_cid().unwrap(), cid.to_bytes());
}

#[tokio::test]
async fn neither_issuance_nor_derivation_can_widen_execution_fuel() {
    use super::super::fuel_tests::{derive, exit_code, load};
    tokio::task::LocalSet::new()
        .run_until(async {
            let guard = EpochGuard::fixed(Epoch::zero());
            let child = authority::membrane_client(guard.receiver.clone(), b"child");
            let bytes = wat::parse_str(COMMAND).unwrap();
            let issuer = factory(
                guard,
                ExecutionCeiling::general(FuelLimits {
                    lifetime: Some(0),
                    per_epoch: None,
                }),
                None,
            );
            let attempt = issuer.begin().unwrap();
            let mut req = attempt.issuer.executor_request();
            req.get().init_executable().set_bytecode(&bytes);
            req.get()
                .get_limits()
                .unwrap()
                .get_wasm()
                .unwrap()
                .init_lifetime()
                .set_restrict_to(u64::MAX);
            let scoped = req
                .send()
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_executor()
                .unwrap();
            let general = runtime(&attempt.issuer).await.unwrap();
            attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
            for grant in [scoped, load(&general, &bytes).await] {
                let wider = derive(&grant, Some(u64::MAX), None).await.unwrap();
                let process = spawn(&wider, &child, Policy::Oneshot(u64::MAX), false)
                    .await
                    .unwrap();
                assert_eq!(exit_code(process).await, 1);
            }
        })
        .await;
}

#[tokio::test]
async fn bounds_count_and_cumulative_bytes_per_attempt_even_after_client_release() {
    let issuer = factory(
        EpochGuard::fixed(Epoch::zero()),
        ExecutionCeiling::general(FuelLimits::default()),
        None,
    );
    let first = issuer.begin().unwrap();
    let second = issuer.begin().unwrap();
    let mut invalid = first.issuer.runtime_request();
    invalid.get().init_scope().init_wasm().set_any(());
    invalid
        .get()
        .get_limits()
        .unwrap()
        .get_wasm()
        .unwrap()
        .init_per_interval()
        .set_restrict_to(0);
    assert!(invalid.send().promise.await.is_err());
    for _ in 0..MAX_PENDING_GRANTS {
        drop(runtime(&first.issuer).await.unwrap());
    }
    assert!(image(&first.issuer, b"x").await.is_err());
    let bytes = vec![0; cell::sched::MAX_COMPONENT_BYTES];
    for _ in 0..MAX_PENDING_BYTES / bytes.len() {
        drop(image(&second.issuer, &bytes).await.unwrap());
    }
    assert!(image(&second.issuer, b"x").await.is_err());
    assert!(runtime(&second.issuer).await.is_ok());
}

#[tokio::test]
async fn aborted_and_stale_attempts_never_load_or_reopen() {
    let (epochs, receiver) = watch::channel(Epoch::zero());
    let (tx, mut rx) = mpsc::channel(1);
    let issuer = factory(
        EpochGuard {
            issued_seq: 0,
            receiver,
        },
        ExecutionCeiling::general(FuelLimits::default()),
        Some(tx),
    );
    let bytes = wat::parse_str(COMMAND).unwrap();
    let attempt = issuer.begin().unwrap();
    let issuer_client = attempt.issuer.clone();
    let grant = runtime(&issuer_client).await.unwrap();
    let try_load = || {
        let mut req = grant.load_request();
        req.get().init_executable().set_bytecode(&bytes);
        req.send().promise
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), try_load())
            .await
            .unwrap()
            .is_err()
    );
    drop(attempt);
    assert!(runtime(&issuer_client).await.is_err());
    assert!(try_load().await.is_err());
    let other = issuer.begin().unwrap();
    let abandoned = image(&other.issuer, &bytes).await.unwrap();
    drop(other.seal());
    assert!(abandoned
        .executable_cid_request()
        .send()
        .promise
        .await
        .is_err());
    let stale = issuer.begin().unwrap();
    let retained = stale.issuer.clone();
    let pending = image(&retained, &bytes).await.unwrap();
    epochs.send_modify(|epoch| epoch.seq += 1);
    assert!(runtime(&retained).await.is_err());
    assert!(issuer.begin().is_err());
    assert!(stale
        .seal()
        .commit_for_test(owner(), || panic!("stale install"))
        .is_err());
    assert!(pending
        .executable_cid_request()
        .send()
        .promise
        .await
        .is_err());
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn retirement_during_compilation_rejects_load_and_image_spawn() {
    tokio::task::LocalSet::new()
        .run_until(async {
            for bound in [false, true] {
                let (epochs, receiver) = watch::channel(Epoch::zero());
                let child = authority::membrane_client(receiver.clone(), b"child");
                let (tx, mut rx) = mpsc::channel(1);
                let issuer = factory(
                    EpochGuard {
                        issued_seq: 0,
                        receiver,
                    },
                    ExecutionCeiling::general(FuelLimits::default()),
                    Some(tx),
                );
                let bytes = wat::parse_str(COMMAND).unwrap();
                let attempt = issuer.begin().unwrap();
                let general = runtime(&attempt.issuer).await.unwrap();
                let scoped = image(&attempt.issuer, &bytes).await.unwrap();
                attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
                assert!(rx.try_recv().is_err());
                let call = async {
                    if bound {
                        // Both aliases reach the same cold image. Retirement must
                        // not let the waiter retry a stale compilation.
                        let (first, second) = tokio::join!(
                            spawn(&scoped, &child, Policy::Omitted, false),
                            spawn(&scoped, &child, Policy::Omitted, false)
                        );
                        assert!(first.is_err() && second.is_err());
                    } else {
                        let mut request = general.load_request();
                        request.get().init_executable().set_bytecode(&bytes);
                        assert!(request.send().promise.await.is_err());
                    }
                };
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    tokio::pin!(call);
                    let request = tokio::select! {
                        biased;
                        _ = &mut call => panic!("execution finished before compilation"),
                        request = rx.recv() => request.unwrap(),
                    };
                    epochs.send_modify(|e| e.seq += 1);
                    let compiled =
                        cell::engine::compile_component(&request.engine, &request.bytecode)
                            .unwrap();
                    assert!(request.result_tx.send(Ok(compiled)).is_ok());
                    tokio::select! {
                        _ = call => (),
                        Some(_) = rx.recv() => panic!("stale waiter retried compilation"),
                    }
                    assert!(rx.try_recv().is_err());
                })
                .await
                .unwrap();
            }
        })
        .await;
}

#[tokio::test]
async fn pipelined_calls_fail_while_pending_and_resolved_grants_work_after_commit() {
    use super::super::{
        compat_tests::connect,
        fuel_tests::{exit_code, load},
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            let guard = EpochGuard::fixed(Epoch::zero());
            let child = authority::membrane_client(guard.receiver.clone(), b"child");
            let attempt = factory(
                guard,
                ExecutionCeiling::general(FuelLimits::default()),
                None,
            )
            .begin()
            .unwrap();
            let issuer_client: execution_issuer::Client = connect(attempt.issuer.client.clone());
            let bytes = wat::parse_str(COMMAND).unwrap();

            // Send both chains over two-party RPC before awaiting either issuer reply.
            let mut req = issuer_client.executor_request();
            req.get().init_executable().set_bytecode(&bytes);
            let scoped = req.send();
            let mut direct = scoped.pipeline.get_executor().spawn_request();
            direct.get().set_membrane(child.clone());
            let direct = direct.send();

            let mut request = issuer_client.runtime_request();
            request.get().init_scope().init_wasm().set_any(());
            let general = request.send();
            let pending_runtime = general.pipeline.get_runtime().with_limits_request().send();
            let pending_limits = scoped.pipeline.get_executor().with_limits_request().send();
            let pending_identity = scoped
                .pipeline
                .get_executor()
                .executable_cid_request()
                .send();
            let mut req = general.pipeline.get_runtime().load_request();
            req.get().init_executable().set_bytecode(&bytes);
            let loaded = req.send();
            let mut dependent = loaded.pipeline.get_executor().spawn_request();
            dependent.get().set_membrane(child.clone());
            let dependent = dependent.send();

            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                assert!(direct.promise.await.is_err());
                assert!(pending_runtime.promise.await.is_err());
                assert!(pending_limits.promise.await.is_err());
                assert!(pending_identity.promise.await.is_err());
                assert!(loaded.promise.await.is_err());
                assert!(dependent.promise.await.is_err());
            })
            .await
            .expect("pending calls must fail without awaiting commitment");
            let scoped = scoped
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_executor()
                .unwrap();
            let general = general
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_runtime()
                .unwrap();
            attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
            for grant in [scoped, load(&general, &bytes).await] {
                let process = spawn(&grant, &child, Policy::Omitted, false).await.unwrap();
                assert_eq!(exit_code(process).await, 0);
            }
        })
        .await;
}

#[tokio::test]
async fn general_wasm_authority_withholds_native_execution() {
    let issuer = factory(
        EpochGuard::fixed(Epoch::zero()),
        ExecutionCeiling::general(Default::default()),
        None,
    );
    let attempt = issuer.begin().unwrap();
    let mut req = attempt.issuer.runtime_request();
    req.get().init_scope().init_containers().set_any(());
    assert!(req.send().promise.await.is_err());
    let mut req = attempt.issuer.executor_request();
    req.get().init_executable().init_container();
    assert!(req.send().promise.await.is_err());
    assert!(runtime(&attempt.issuer).await.is_ok());
}

#[tokio::test]
async fn executable_identity_and_derivation_do_not_prepare_pending_or_abandoned_images() {
    let (tx, mut rx) = mpsc::channel(1);
    let issuer = factory(
        EpochGuard::fixed(Epoch::zero()),
        ExecutionCeiling::general(Default::default()),
        Some(tx),
    );
    let attempt = issuer.begin().unwrap();
    let pending = image(&attempt.issuer, b"wetware").await.unwrap();
    let retained = attempt.issuer.clone();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        for grant in [&pending, &pending.clone()] {
            assert!(grant.executable_cid_request().send().promise.await.is_err());
            assert!(grant.with_limits_request().send().promise.await.is_err());
        }
        drop(attempt);
        assert!(pending
            .executable_cid_request()
            .send()
            .promise
            .await
            .is_err());
        assert!(image(&retained, b"wetware").await.is_err());
        let fresh = issuer.begin().unwrap();
        let current = image(&fresh.issuer, b"wetware").await.unwrap();
        fresh.seal().commit_for_test(owner(), || Ok(())).unwrap();
        assert!(pending
            .executable_cid_request()
            .send()
            .promise
            .await
            .is_err());
        assert!(pending.with_limits_request().send().promise.await.is_err());
        let derived = super::super::fuel_tests::derive(&current, None, None)
            .await
            .unwrap();
        let reply = derived
            .executable_cid_request()
            .send()
            .promise
            .await
            .unwrap();
        let cid = ipfs::cid_identity::decode_cid(reply.get().unwrap().get_cid().unwrap()).unwrap();
        assert_eq!(
            cid.to_string(),
            "bafkr4id4izs4xqbbbmlhwbc7gu5bl3ogbclvqyepzdqfxgjpyoovqmqtnm"
        );
        assert_eq!(
            cid.to_bytes(),
            cell::routing_key::derive(b"wetware").to_bytes()
        );
        assert!(rx.try_recv().is_err());
    })
    .await
    .expect("pending grants must not queue");
}

#[tokio::test]
async fn wasm_single_use_is_shared_only_by_restricted_descendants() {
    use super::super::fuel_tests::{derive, exit_code};
    tokio::task::LocalSet::new()
        .run_until(async {
            let guard = EpochGuard::fixed(Epoch::zero());
            let child = authority::membrane_client(guard.receiver.clone(), b"child");
            let issuer = factory(guard, ExecutionCeiling::general(Default::default()), None);
            let runtime = issuer.0.runtime(owner(), Default::default());
            let bytes = Arc::new(wat::parse_str(COMMAND).unwrap());
            let root = runtime.executor(
                content::Binding::supplied(cell::routing_key::derive(&bytes), bytes),
                tokio::sync::OnceCell::new(),
                None,
            );
            let once = root.restrict(Default::default(), true);
            let alias: executor::Client =
                capnp_rpc::new_client(once.restrict(Default::default(), true));
            let grant = capnp_rpc::new_client(once);
            let descendant = derive(&grant, None, None).await.unwrap();
            assert!(alias.spawn_request().send().promise.await.is_err());
            let (a, b) = tokio::join!(
                spawn(&alias, &child, Policy::Omitted, false),
                spawn(&descendant, &child, Policy::Omitted, false)
            );
            let process = match (a, b) {
                (Ok(process), Err(e)) | (Err(e), Ok(process)) => {
                    assert!(e.to_string().contains("allocation exhausted"));
                    process
                }
                _ => panic!("expected exactly one dispatch"),
            };
            assert_eq!(exit_code(process).await, 0);
            assert!(spawn(&grant, &child, Policy::Omitted, false).await.is_err());
            let exhausted = root.restrict(
                FuelLimits {
                    lifetime: Some(0),
                    per_epoch: None,
                },
                true,
            );
            let failed = capnp_rpc::new_client(exhausted);
            assert!(spawn(&failed, &child, Policy::Scheduled, true)
                .await
                .is_err());
            assert!(spawn(&failed, &child, Policy::Scheduled, false)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("allocation exhausted"));
            let parent = capnp_rpc::new_client(root);
            for _ in 0..2 {
                assert_eq!(
                    exit_code(
                        spawn(&parent, &child, Policy::Omitted, false)
                            .await
                            .unwrap()
                    )
                    .await,
                    0
                );
            }
        })
        .await;
}

#[tokio::test]
async fn source_permissions_precede_provider_cache_directory_and_compilation() {
    use super::super::content_tests::{load, pull, serve, Store};
    use cell::executable::{Executable, LoadOutcome};
    use std::sync::Mutex;
    tokio::task::LocalSet::new()
        .run_until(check_sources())
        .await;
    async fn check_sources() {
        let bytes = wat::parse_str("(component)").unwrap();
        let other = wat::parse_str(COMMAND).unwrap();
        let id = cell::routing_key::derive(&bytes);
        let other_id = cell::routing_key::derive(&other);
        let mut blocks = Store::default();
        blocks.backing.insert(id, bytes.clone());
        blocks.backing.insert(other_id, other.clone());
        let sha = blocks.insert(0x55, other.clone());
        let root = blocks.directory(sha, other.len());
        let store = Arc::new(Mutex::new(blocks));
        let (client, server) = serve(store.clone()).await;
        let reads = || store.lock().unwrap().reads;
        let issuer = factory(
            EpochGuard::fixed(Epoch::zero()),
            ExecutionCeiling::general(Default::default()),
            None,
        )
        .with_content_client(client.clone());
        let request = scope::Request {
            wasm: scope::Selection::Only(&[id]),
            acquire_wasm: true,
            #[cfg(native_pull)]
            acquire_native: false,
            #[cfg(native_cells)]
            native: scope::Selection::None,
        };
        let (attempt, issuer_client) = internal_attempt(&issuer);
        let pending = issuer_client
            .stage_runtime(&request, Default::default())
            .unwrap();
        assert!(pending.active().is_err());
        assert_eq!(issuer_client.usage.get(), (1, std::mem::size_of::<Cid>()));
        attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
        assert!(issuer_client
            .stage_runtime(&request, Default::default())
            .is_err());
        let committed = pending.active().unwrap();
        assert_eq!(committed.owner, Some(owner()));
        let restricted = committed.rights.clone();
        let raw: runtime::Client = capnp_rpc::new_client(pending);
        let path = |name: &str| Executable::Unixfs {
            root,
            components: vec![name.into()],
        };
        for warm in [false, true] {
            if warm {
                let key = ed25519_dalek::SigningKey::from_bytes(&[8; 32]);
                let other_user = UserId::from_public_key(&key.verifying_key()).unwrap();
                let broad = issuer
                    .issue_runtime(other_user, Default::default(), client.clone())
                    .await
                    .unwrap();
                load(&broad, path("app")).await.unwrap();
                load(&broad, Executable::Cid(other_id)).await.unwrap();
            }
            let before = reads();
            for input in [
                Executable::Bytecode(&other),
                Executable::Cid(sha),
                Executable::Cid(other_id),
                Executable::Cid(root),
                path("app"),
                path("missing"),
            ] {
                assert!(pull(&raw, &input).await.is_err());
                assert!(load(&raw, input).await.is_err());
            }
            assert_eq!(reads(), before);
        }
        load(&raw, Executable::Cid(id)).await.unwrap();
        let inline = restricted
            .restrict(
                Some(&scope::Request {
                    wasm: scope::Selection::Any,
                    ..Default::default()
                }),
                Default::default(),
            )
            .unwrap();
        let view = issuer.0.scoped_runtime(owner(), inline);
        assert!(view.executor_cache.borrow().is_empty());
        let limited = capnp_rpc::new_client(view);
        load(&limited, Executable::Bytecode(&bytes)).await.unwrap();
        let before = reads();
        assert!(load(&limited, Executable::Cid(id)).await.is_err());
        assert_eq!(
            reads(),
            before,
            "warm bytecode cannot authorize source access"
        );

        // Explicit traversal includes verified directory results, but
        // does not permit compiling unrelated executables under the root.
        let mut traversal = restricted;
        traversal.wasm.traversal = Scope::Images([root].into());
        let (tx, mut rx) = mpsc::channel(1);
        let mut runtime = issuer.0.scoped_runtime(owner(), traversal);
        runtime.compile_tx = Some(tx);
        let scoped = capnp_rpc::new_client(runtime);
        assert!(matches!(
            load(&scoped, path("missing")).await.unwrap(),
            LoadOutcome::Missing
        ));
        assert!(
            matches!(load(&scoped, Executable::Cid(root)).await.unwrap(), LoadOutcome::Directory(c) if c == root)
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::select! {
                result = load(&scoped, path("app")) => assert!(result.is_err()),
                _ = rx.recv() => panic!("unauthorized compilation"),
            }
        })
        .await
        .unwrap();
        assert!(reads() > before);
        assert!(rx.try_recv().is_err());
        server.abort();
    }
}

#[test]
fn direct_images_withhold_runtime_and_wasm_limits_only_narrow() {
    use scope::{Request, RestrictionsByBackend};
    let build = |ceiling| factory(EpochGuard::fixed(Epoch::zero()), ceiling, None);
    let direct = build(ExecutionCeiling::images(
        [cell::routing_key::derive(b"a")],
        Default::default(),
    ));
    assert!(direct.0.rights().template().is_none());
    let wasm = build(ExecutionCeiling::general(FuelLimits {
        lifetime: Some(12),
        per_epoch: None,
    }));
    let rights = wasm.0.rights();
    let template = rights.template().unwrap();
    assert!(matches!(template.wasm, scope::Selection::Any));
    assert!(!template.acquire_wasm);
    let child = rights
        .restrict(
            Some(&template),
            RestrictionsByBackend {
                wasm: Some(FuelLimits {
                    lifetime: Some(0),
                    per_epoch: NonZeroU64::new(1),
                }),
                #[cfg(native_cells)]
                native: None,
            },
        )
        .unwrap();
    assert_eq!(child.fuel.lifetime, Some(0));
    assert_eq!(child.fuel.per_epoch, NonZeroU64::new(1));
    assert!(child
        .restrict(Some(&Request::default()), Default::default())
        .is_err());
}

async fn raw(
    issuer: &execution_issuer::Client,
    id: Cid,
    acquire: bool,
    single_use: bool,
) -> capnp::Result<executor::Client> {
    let mut request = issuer.executor_request();
    request.get().init_executable().set_cid(&id.to_bytes());
    request.get().set_acquire(acquire);
    request.get().set_single_use(single_use);
    request.send().promise.await?.get()?.get_executor()
}

// Inspect internal retention charges and scope intersections.
fn internal_attempt(issuer: &ExecutionFactory) -> (ExecutionAttempt, Rc<LoginIssuer>) {
    let mut slot = None;
    let attempt = ExecutionAttempt::new(issuer.0.guard.clone(), |pending| {
        let issuer_client = Rc::new(LoginIssuer {
            resources: issuer.0.clone(),
            pending,
            usage: Cell::default(),
        });
        slot = Some(issuer_client.clone());
        capnp_rpc::new_client_from_rc(issuer_client)
    });
    (attempt, slot.unwrap())
}

#[tokio::test]
async fn direct_raw_binding_requires_independent_authority_and_coalesces_first_use() {
    use super::super::{
        content_tests::{serve, Store},
        fuel_tests::{derive, exit_code},
    };
    tokio::task::LocalSet::new().run_until(probe()).await;
    async fn probe() {
        let bytes = wat::parse_str(COMMAND).unwrap();
        let id = cell::routing_key::derive(&bytes);
        let mut blocks = Store::default();
        let sha = blocks.insert(0x55, bytes.clone());
        blocks.backing.insert(id, bytes);
        let store = Arc::new(std::sync::Mutex::new(blocks));
        let (client, server) = serve(store.clone()).await;
        let guard = EpochGuard::fixed(Epoch::zero());
        let child = authority::membrane_client(guard.receiver.clone(), b"child");
        let mut issuer = factory(
            guard,
            ExecutionCeiling::images([id], Default::default()),
            None,
        )
        .with_content_client(client);
        let denied = issuer.begin().unwrap();
        assert!(raw(&denied.issuer, id, true, false).await.is_err());
        drop(denied);
        let ceiling = ExecutionCeiling::general(Default::default()).intersect(
            &ExecutionCeiling::images(
                [id, cell::routing_key::derive(b"sibling")],
                Default::default(),
            )
            .with_direct_acquisition(id),
        );
        Rc::make_mut(&mut issuer.0).ceiling = ceiling;
        let attempt = issuer.begin().unwrap();
        let issuer_client = attempt.issuer.clone();
        assert!(raw(
            &issuer_client,
            cell::routing_key::derive(b"sibling"),
            true,
            false
        )
        .await
        .is_err());
        assert!(raw(&issuer_client, id, false, false).await.is_err());
        assert!(raw(&issuer_client, sha, true, false).await.is_err());
        assert!(raw(
            &issuer_client,
            cell::routing_key::derive(b"other"),
            true,
            false
        )
        .await
        .is_err());
        let mut inline = issuer_client.executor_request();
        inline.get().init_executable().set_bytecode(b"x");
        inline.get().set_acquire(true);
        assert!(inline.send().promise.await.is_err());
        let grant = raw(&issuer_client, id, true, false).await.unwrap();
        assert!(grant.executable_cid_request().send().promise.await.is_err());
        attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
        assert!(raw(&issuer_client, id, true, false).await.is_err());
        let alias = derive(&grant, None, None).await.unwrap();
        let reply = alias.executable_cid_request().send().promise.await.unwrap();
        assert_eq!(reply.get().unwrap().get_cid().unwrap(), id.to_bytes());
        assert_eq!(store.lock().unwrap().reads, 0);
        let (a, b) = tokio::join!(
            spawn(&grant, &child, Policy::Scheduled, false),
            spawn(&alias, &child, Policy::Scheduled, false)
        );
        assert_eq!(exit_code(a.unwrap()).await, 0);
        assert_eq!(exit_code(b.unwrap()).await, 0);
        assert_eq!(store.lock().unwrap().reads, 1);
        server.abort();
    }
}

#[tokio::test]
async fn direct_materialization_cancels_without_consuming_and_rechecks_bytes() {
    use super::super::fuel_tests::exit_code;
    use tokio::io::AsyncWriteExt;
    tokio::task::LocalSet::new()
        .run_until(async {
            tokio::time::timeout(std::time::Duration::from_secs(10), probe())
                .await
                .unwrap()
        })
        .await;
    async fn probe() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let bytes = wat::parse_str(COMMAND).unwrap();
        let id = cell::routing_key::derive(&bytes);
        let (epoch, receiver) = watch::channel(Epoch::zero());
        let child = authority::membrane_client(receiver.clone(), b"child");
        let guard = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let issuer = factory(guard, ExecutionCeiling::general(Default::default()), None)
            .with_content_client(client);
        let attempt = issuer.begin().unwrap();
        let grant: executor::Client = super::super::compat_tests::connect(
            raw(&attempt.issuer, id, true, true).await.unwrap().client,
        );
        let retiring: executor::Client = super::super::compat_tests::connect(
            raw(&attempt.issuer, id, true, true).await.unwrap().client,
        );
        attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
        let launch = |target: &executor::Client| {
            let mut req = target.spawn_request();
            req.get().set_membrane(child.clone());
            req.send().promise
        };
        let pending = launch(&grant);
        let (mut socket, _) = listener.accept().await.unwrap();
        drop(pending);
        use tokio::io::AsyncReadExt;
        socket.read_to_end(&mut Vec::new()).await.unwrap();
        for (status, body) in [
            ("404 Not Found", b"missing".as_slice()),
            ("200 OK", b"wrong".as_slice()),
            ("200 OK", bytes.as_slice()),
        ] {
            let call = launch(&grant);
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            assert!(socket.read(&mut buffer).await.unwrap() > 0);
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(body).await.unwrap();
            socket.shutdown().await.unwrap();
            if body != bytes {
                assert!(call.await.is_err());
            } else {
                let process = call.await.unwrap().get().unwrap().get_process().unwrap();
                assert_eq!(exit_code(process).await, 0);
            }
        }
        assert!(launch(&grant).await.is_err());
        let pending = launch(&retiring);
        let (mut socket, _) = listener.accept().await.unwrap();
        epoch.send_modify(|e| e.seq += 1);
        let err = pending.await.err().unwrap();
        assert_eq!(
            authority::call_failure_code(&err),
            Some(authority::CallFailureCode::StaleEpoch)
        );
        socket.read_to_end(&mut Vec::new()).await.unwrap();
    }
}

#[tokio::test]
async fn runtime_subsets_validate_before_staging_and_template_hides_inventory() {
    use scope::{Request, Selection};
    let issuer = factory(
        EpochGuard::fixed(Epoch::zero()),
        ExecutionCeiling::general(Default::default()),
        None,
    );
    let (attempt, issuer_client) = internal_attempt(&issuer);
    let ids: Vec<_> = (0..129u8)
        .map(|i| cell::routing_key::derive(&[i]))
        .collect();
    let issue = |ids: &[Cid]| {
        issuer_client.stage_runtime(
            &Request {
                wasm: Selection::Only(ids),
                ..Default::default()
            },
            Default::default(),
        )
    };
    assert!(issue(&[]).is_err());
    assert!(issue(&ids).is_err());
    assert!(issue(&[ids[0], ids[0]]).is_err());
    assert_eq!(issuer_client.usage.get(), (0, 0));
    let pending = issue(&ids[..128]).unwrap();
    attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
    let grant = pending.active().unwrap();
    let rights = &grant.rights;
    let template = rights.template().unwrap();
    assert!(matches!(template.wasm, Selection::Any));
    assert!(!template.acquire_wasm);
    let derived = rights
        .restrict(Some(&template), Default::default())
        .unwrap();
    assert!(derived.wasm.execute(&ids[0]).is_ok());
    assert!(derived.wasm.execute(&ids[128]).is_err());
    assert!(derived
        .restrict(
            Some(&Request {
                wasm: Selection::Only(&[ids[0], ids[128]]),
                ..Default::default()
            }),
            Default::default()
        )
        .is_err());
    assert!(derived
        .restrict(
            Some(&Request {
                acquire_wasm: true,
                ..template
            }),
            Default::default()
        )
        .is_err());
}

#[tokio::test]
async fn wire_runtime_scope_stays_finite_across_derivation_and_rejects_unsupported_limits() {
    let bytes = wat::parse_str(COMMAND).unwrap();
    let id = cell::routing_key::derive(&bytes);
    let mut m = capnp::message::Builder::new_default();
    let mut wire = m.init_root::<execution_ceiling::Builder>();
    wire.reborrow()
        .init_runtime()
        .init_wasm()
        .init_only(1)
        .set(0, &id.to_bytes());
    let ceiling = ExecutionCeiling::decode(wire.into_reader()).unwrap();
    let issuer = factory(EpochGuard::fixed(Epoch::zero()), ceiling, None);
    let attempt = issuer.begin().unwrap();
    assert_eq!(attempt.wasm_runtime, Some(false));
    assert!(image(&attempt.issuer, &bytes).await.is_err());
    assert!(attempt
        .issuer
        .runtime_request()
        .send()
        .promise
        .await
        .is_err());
    for len in [0, 2, 129] {
        let mut req = attempt.issuer.runtime_request();
        let mut images = req.get().init_scope().init_wasm().init_only(len);
        for n in 0..len {
            images.set(n, &id.to_bytes());
        }
        assert!(req.send().promise.await.is_err());
    }
    let mut unsupported = attempt.issuer.runtime_request();
    unsupported.get().init_scope().init_wasm().set_any(());
    unsupported.get().init_limits().init_native();
    assert!(unsupported.send().promise.await.is_err());
    let parent = runtime(&attempt.issuer).await.unwrap();
    attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
    let mut child = parent.with_limits_request();
    child.get().init_scope().init_wasm().set_any(());
    child
        .get()
        .init_limits()
        .init_wasm()
        .init_lifetime()
        .set_restrict_to(0);
    let view = child.send();
    let mut load = view.pipeline.get_runtime().load_request();
    load.get().init_executable().set_bytecode(&bytes);
    let loaded = load.send().promise.await.unwrap();
    let grant = loaded.get().unwrap().get_executor().unwrap();
    let mut invalid = grant.with_limits_request();
    invalid.get().init_limits().init_native();
    assert!(invalid.send().promise.await.is_err());
    let view = view
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_runtime()
        .unwrap();
    for target in [parent, view] {
        let mut load = target.load_request();
        load.get().init_executable().set_bytecode(b"wrong");
        let err = load.send().promise.await.err().unwrap();
        assert!(err.to_string().contains("outside grant"));
        for mode in ["empty", "native", "acquire", "unknown", "wrong-limit"] {
            let mut req = target.with_limits_request();
            let mut scope = req.get().init_scope();
            match mode {
                "empty" => {}
                "native" => scope.init_containers().set_any(()),
                "acquire" => {
                    scope.reborrow().init_wasm().set_any(());
                    scope.set_acquire_wasm(true);
                }
                "unknown" => scope
                    .init_wasm()
                    .init_only(1)
                    .set(0, &cell::routing_key::derive(b"wrong").to_bytes()),
                _ => {
                    scope.init_wasm().set_any(());
                    req.get().init_limits().init_native();
                }
            }
            let denied = req.send();
            let mut load = denied.pipeline.get_runtime().load_request();
            load.get().init_executable().set_bytecode(&bytes);
            let dependent = load.send();
            assert!(denied.promise.await.is_err(), "{mode}");
            assert!(dependent.promise.await.is_err(), "{mode}");
        }
    }
}

#[tokio::test]
async fn wire_direct_and_attenuated_single_use_share_consumption_through_aliases() {
    use super::super::fuel_tests::{derive, exit_code};
    tokio::task::LocalSet::new()
        .run_until(async {
            let guard = EpochGuard::fixed(Epoch::zero());
            let child = authority::membrane_client(guard.receiver.clone(), b"child");
            let bytes = wat::parse_str(COMMAND).unwrap();
            let issuer = factory(
                guard,
                ExecutionCeiling::images([cell::routing_key::derive(&bytes)], Default::default()),
                None,
            );
            for direct in [true, false] {
                let attempt = issuer.begin().unwrap();
                assert_eq!(attempt.wasm_runtime, None);
                let mut req = attempt.issuer.executor_request();
                req.get().init_executable().set_bytecode(&bytes);
                req.get().set_single_use(direct);
                let parent = req
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_executor()
                    .unwrap();
                attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
                let mut narrow = parent.with_limits_request();
                narrow.get().set_single_use(true);
                let view = narrow
                    .send()
                    .promise
                    .await
                    .unwrap()
                    .get()
                    .unwrap()
                    .get_executor()
                    .unwrap();
                let alias = derive(&view, None, None).await.unwrap();
                let (a, b) = tokio::join!(
                    spawn(&view, &child, Policy::Scheduled, false),
                    spawn(&alias, &child, Policy::Scheduled, false)
                );
                assert_ne!(a.is_ok(), b.is_ok());
                assert_eq!(exit_code(a.or(b).unwrap()).await, 0);
                let again = spawn(&parent, &child, Policy::Omitted, false).await;
                if direct {
                    assert!(again.is_err());
                } else {
                    assert_eq!(exit_code(again.unwrap()).await, 0);
                }
            }
        })
        .await;
}

#[tokio::test]
async fn application_offers_share_commitment_but_do_not_consume_policy_rpc_capacity() {
    struct Probe(ApplicationImages);
    impl executor::Server for Probe {
        async fn executable_cid(
            self: Rc<Self>,
            _: executor::ExecutableCidParams,
            mut r: executor::ExecutableCidResults,
        ) -> capnp::Result<()> {
            assert_eq!(self.0.user, owner());
            assert!(self
                .0
                .executor(0, b"wrong".to_vec(), Default::default())
                .is_err());
            let client = self.0.executor(0, b"image".to_vec(), Default::default())?;
            let reply = client.executable_cid_request().send().promise.await?;
            r.set(reply.get()?)
        }
    }
    let verified = ed25519_dalek::SigningKey::from_bytes(&[8; 32]).verifying_key();
    let cid = cell::routing_key::derive(b"image");
    let (epochs, receiver) = watch::channel(Epoch::zero());
    let make = |issued_seq| {
        factory(
            EpochGuard {
                issued_seq,
                receiver: receiver.clone(),
            },
            ExecutionCeiling::images([cid], Default::default()),
            None,
        )
        .with_applications(Some(Arc::new(move |offer, key| {
            assert_eq!(key, verified);
            assert!(offer
                .application(vec![(cell::routing_key::derive(b"other"), 5)], Probe)
                .is_err());
            let grant = offer
                .application(vec![(cid, 5); MAX_PENDING_GRANTS], Probe)
                .unwrap();
            assert!(offer.application(vec![(cid, 5)], Probe).is_err());
            vec![("probe", grant.client)]
        })))
    };
    let begin = |issuer: &ExecutionFactory| {
        let attempt = issuer.begin_for(verified).unwrap();
        let grant = executor::Client {
            client: attempt.applications[0].1.clone(),
        };
        (attempt, grant)
    };
    let issuer = make(0);
    let (cancelled, inert) = begin(&issuer);
    drop(cancelled.seal());
    assert!(inert.executable_cid_request().send().promise.await.is_err());
    let (attempt, old) = begin(&issuer);
    for _ in 0..MAX_PENDING_GRANTS {
        drop(image(&attempt.issuer, b"image").await.unwrap());
    }
    assert!(image(&attempt.issuer, b"image").await.is_err());
    // Local RPC dispatch starts on poll. A pending call must fail without
    // waiting for the login to complete.
    let pending = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        old.executable_cid_request().send().promise,
    )
    .await
    .unwrap();
    assert!(pending.is_err_and(|e| e.to_string().contains("inactive execution grant")));
    attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
    assert_eq!(
        old.executable_cid_request()
            .send()
            .promise
            .await
            .unwrap()
            .get()
            .unwrap()
            .get_cid()
            .unwrap(),
        cid.to_bytes()
    );
    epochs.send_modify(|e| e.seq += 1);
    assert!(old.executable_cid_request().send().promise.await.is_err());
    assert!(issuer.begin_for(verified).is_err());
    let (replacement, fresh) = begin(&make(1));
    replacement
        .seal()
        .commit_for_test(owner(), || Ok(()))
        .unwrap();
    assert!(fresh.executable_cid_request().send().promise.await.is_ok());
}

#[tokio::test]
async fn application_images_require_direct_scope_and_retain_intersected_fuel() {
    use super::super::fuel_tests::{derive, exit_code, load};
    struct Probe;
    impl executor::Server for Probe {}
    tokio::task::LocalSet::new()
        .run_until(async {
            let bytes = wat::parse_str(COMMAND).unwrap();
            let cid = cell::routing_key::derive(&bytes);
            let pins = vec![(cid, bytes.len())];
            let guard = EpochGuard::fixed(Epoch::zero());
            let child = authority::membrane_client(guard.receiver.clone(), b"child");
            let runtime_only = ExecutionCeiling::default().with_inline_runtime();
            let (_attempt, issuer) = internal_attempt(&factory(guard.clone(), runtime_only, None));
            assert!(issuer.application(pins.clone(), |_| Probe).is_err());
            let direct_only = ExecutionCeiling::images([cid], Default::default());
            let (_attempt, issuer) =
                internal_attempt(&factory(guard.clone(), direct_only.clone(), None));
            assert!(issuer.stage_inline_runtime(Default::default()).is_err());
            let capped = FuelLimits {
                lifetime: Some(0),
                per_epoch: None,
            };
            let wide = FuelLimits {
                lifetime: Some(u64::MAX),
                per_epoch: None,
            };
            for (host, requested) in [(capped, wide), (wide, capped)] {
                let ceiling = ExecutionCeiling::general(host)
                    .intersect(&direct_only.clone().with_inline_runtime());
                let (attempt, issuer) = internal_attempt(&factory(guard.clone(), ceiling, None));
                let activated = Rc::new(std::cell::RefCell::new(None));
                let target = activated.clone();
                let _retained = issuer
                    .application(pins.clone(), move |images| {
                        target.replace(Some(images));
                        Probe
                    })
                    .unwrap();
                let loader = issuer.stage_inline_runtime(requested).unwrap();
                assert!(activated.borrow().is_none());
                attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
                let images = activated.take().unwrap();
                let tool = images.executor(0, bytes.clone(), requested).unwrap();
                for grant in [tool, load(&loader, &bytes).await] {
                    let wider = derive(&grant, Some(u64::MAX), None).await.unwrap();
                    let process = spawn(&wider, &child, Policy::Oneshot(u64::MAX), false)
                        .await
                        .unwrap();
                    assert_eq!(exit_code(process).await, 1);
                }
            }
        })
        .await;
}

#[cfg(native_cells)]
#[tokio::test]
async fn native_retirement_preserves_running_owner_and_invocation_parent() {
    use crate::native::{Trial, CLEANED_IDENTITY};
    use crate::native_capnp::native_executor as backend;
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
    use rpc::managed_rpc::{ManagedRpc, ManagedRpcSystem};
    use tokio_util::compat::TokioAsyncReadCompatExt;

    struct Supervisor(rpc::CleanupObserver, watch::Sender<bool>);
    impl backend::Server for Supervisor {
        async fn image(
            self: Rc<Self>,
            _: backend::ImageParams,
            mut out: backend::ImageResults,
        ) -> capnp::Result<()> {
            let job = Trial::job();
            let mut image = out.get();
            image.set_digest(job.reference.split_once('@').unwrap().1);
            image.set_platform("linux/arm64");
            image.set_manifest_digest(job.manifest_digest);
            image.set_config_digest(job.config_digest);
            image.set_cell_sha256(job.adapter_sha256);
            image.set_supports_wall_limit(true);
            Ok(())
        }
        async fn spawn(
            self: Rc<Self>,
            _: backend::SpawnParams,
            mut out: backend::SpawnResults,
        ) -> capnp::Result<()> {
            let stream = || {
                capnp_rpc::new_client(rpc::ByteStreamImpl::new(
                    tokio::io::duplex(16).0,
                    rpc::StreamMode::ReadOnly,
                ))
            };
            let process = rpc::ProcessImpl::new(
                stream(),
                stream(),
                stream(),
                self.0.clone(),
                rpc::TerminationHandle::new(self.1.clone()),
            );
            out.get().set_process(capnp_rpc::new_client(process));
            out.get().init_instance_id().set_bytes(&[2; 32]);
            Ok(())
        }
    }

    tokio::task::LocalSet::new()
        .run_until(async {
            let (epochs, receiver) = watch::channel(Epoch::zero());
            let guard = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let (publish, cleanup) = rpc::cleanup_channel();
            let (terminate, requested) = watch::channel(false);
            let (client, server) = tokio::io::duplex(8192);
            let backend: backend::Client = capnp_rpc::new_client(Supervisor(cleanup, terminate));
            let (read, write) = futures::AsyncReadExt::split(server.compat());
            let network = VatNetwork::new(read, write, Side::Server, Default::default());
            let _server = ManagedRpc::spawn(ManagedRpcSystem::new(
                Box::new(network),
                Some(backend.client),
            ));
            let job = Trial::job();

            let allocation = job.connect(client.compat()).await.unwrap();
            // Exercise the private server directly.
            let registry = OutboundRegistry::default();
            let caller = registry.register().unwrap();
            let grant: executor::Client = capnp_rpc::new_client(crate::native::Grant::new(
                allocation.clone(),
                allocation.limits(),
                guard,
                owner(),
                registry,
            ));
            let derived = grant
                .with_limits_request()
                .send()
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_executor()
                .unwrap();
            let mut spawn = derived.spawn_request();

            spawn.hook.set_invocation_origin(caller.origin()).unwrap();
            let process = spawn
                .send()
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_process()
                .unwrap();
            // The same targeted guard applies to delegated grants and Process
            // views. Revoking a view cannot terminate an independently held owner.
            use capnp::traits::HasTypeId;
            use membrane::{
                membrane_with_guarded_handoff, Allowlist, GuardedPolicy, RevocationGuard,
            };
            let revoke = RevocationGuard::new();
            let methods = Allowlist::new()
                .allow(executor::Client::TYPE_ID, 2)
                .allow(system_capnp::process::Client::TYPE_ID, 3);
            let policy = Rc::new(GuardedPolicy::new(Box::new(methods)).with_guard(revoke.clone()));
            let delegate = membrane_with_guarded_handoff(derived.clone(), policy.clone());
            let view = membrane_with_guarded_handoff(process.clone(), policy);
            delegate.with_limits_request().send().promise.await.unwrap();
            revoke.revoke();
            for error in [
                delegate
                    .with_limits_request()
                    .send()
                    .promise
                    .await
                    .err()
                    .unwrap(),
                view.wait_request().send().promise.await.err().unwrap(),
            ] {
                assert_eq!(
                    authority::call_failure_code(&error),
                    Some(authority::CallFailureCode::TargetRevoked)
                );
            }
            drop(view);
            derived.with_limits_request().send().promise.await.unwrap();
            epochs.send_modify(|e| e.seq += 1);
            for view in [grant, derived] {
                for error in [
                    view.spawn_request().send().promise.await.err().unwrap(),
                    view.with_limits_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .unwrap(),
                ] {
                    assert_eq!(
                        authority::call_failure_code(&error),
                        Some(authority::CallFailureCode::StaleEpoch)
                    );
                }
            }
            assert!(!*requested.borrow());
            publish.cleaned(37);
            for _ in 0..2 {
                assert_eq!(
                    process
                        .wait_request()
                        .send()
                        .promise
                        .await
                        .unwrap()
                        .get()
                        .unwrap()
                        .get_exit_code(),
                    37
                );
            }
            assert_eq!(
                CLEANED_IDENTITY.take(),
                Some((owner(), Some(caller.instance_id())))
            );
        })
        .await;
}

#[cfg(native_cells)]
#[tokio::test]
async fn runtime_template_and_independent_backend_limits_never_expand_rights() {
    use crate::native::{Restrictions, Trial};
    use scope::{Request, RestrictionsByBackend};
    let allocation = Trial::allocation();
    let id = allocation.identity().unwrap();
    assert_eq!(&id.to_bytes()[..4], &[1, 0x55, 0x12, 32]);
    assert_eq!(
        hex::encode(id.hash().digest()),
        "e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e"
    );
    let build = |ceiling| factory(EpochGuard::fixed(Epoch::zero()), ceiling, None);
    let direct = build(ExecutionCeiling::images(
        [cell::routing_key::derive(b"a")],
        Default::default(),
    ));
    assert!(direct.0.rights().template().is_none());
    let native = direct.with_native_runtime(allocation.clone()).0.rights();
    let template = native.template().unwrap();
    assert!(matches!(template.wasm, scope::Selection::None));
    for selection in [
        vec![],
        vec![(id, "linux/arm64"); 2],
        vec![(id, "linux/amd64")],
    ] {
        assert!(native
            .restrict(
                Some(&Request {
                    native: scope::Selection::Only(&selection),
                    ..Default::default()
                }),
                Default::default()
            )
            .is_err());
    }
    assert!(matches!(template.native, scope::Selection::Any));
    #[cfg(native_pull)]
    assert!(!template.acquire_native);
    assert!(native.prepared(id, "linux/amd64").is_err());
    assert!(native
        .prepared(cell::routing_key::derive(b"a"), "linux/arm64")
        .is_err());
    let wasm = build(ExecutionCeiling::general(FuelLimits {
        lifetime: Some(12),
        per_epoch: None,
    }));
    let wrong = RestrictionsByBackend {
        native: Some(Default::default()),
        ..Default::default()
    };
    assert!(wasm.0.rights().restrict(None, wrong).is_err());
    let both = wasm.with_native_runtime(allocation).0.rights();
    let mixed = both
        .restrict(
            None,
            RestrictionsByBackend {
                wasm: Some(FuelLimits {
                    lifetime: Some(0),
                    per_epoch: NonZeroU64::new(1),
                }),
                native: Some(Restrictions {
                    rate: Some((25_000, 100_000)),
                    nofile: Some(64),
                    ..Default::default()
                }),
            },
        )
        .unwrap();
    assert_eq!(mixed.fuel.lifetime, Some(0));
    let child = mixed.restrict(Some(&template), Default::default()).unwrap();
    let (_, limits) = child.prepared(id, "linux/arm64").unwrap();
    assert_eq!((limits.nofile, limits.cpu_quota_micros), (64, 25_000));
    assert!(child
        .restrict(
            None,
            RestrictionsByBackend {
                wasm: Some(Default::default()),
                native: None
            }
        )
        .is_err());
    assert!(child
        .restrict(Some(&both.template().unwrap()), Default::default())
        .is_err());
    assert!(both
        .restrict(Some(&Request::default()), Default::default())
        .is_err());
    for invalid in [
        Restrictions {
            rate: Some((25_000, 99_999)),
            ..Default::default()
        },
        Restrictions {
            rate: Some((0, 100_000)),
            ..Default::default()
        },
        Restrictions {
            nofile: Some(u64::MAX),
            ..Default::default()
        },
        Restrictions {
            wall_millis: Some(0),
            ..Default::default()
        },
        Restrictions {
            memory_bytes: Some(0),
            ..Default::default()
        },
        Restrictions {
            pids_max: Some(0),
            ..Default::default()
        },
    ] {
        assert!(mixed
            .restrict(
                None,
                RestrictionsByBackend {
                    native: Some(invalid),
                    wasm: None
                }
            )
            .is_err());
    }
}

#[cfg(native_cells)]
#[tokio::test]
async fn portable_root_cannot_replace_the_prepared_direct_binding() {
    let allocation = crate::native::Trial::allocation();
    let manifest = allocation.identity().unwrap().to_bytes();
    let issuer = factory(
        EpochGuard::fixed(Epoch::zero()),
        ExecutionCeiling::default(),
        None,
    )
    .with_native_direct(allocation);
    let attempt = issuer.begin().unwrap();
    // Even a direct manifest root requires resolution on the portable route.
    let mut portable = attempt.issuer.executor_request();
    portable
        .get()
        .init_executable()
        .set_container_root(&manifest);
    assert!(portable.send().promise.await.is_err());
    let mut exact = attempt.issuer.executor_request();
    let mut branch = exact.get().init_executable().init_container();
    branch.set_manifest(&manifest);
    branch.set_platform("linux/arm64");
    let reply = exact.send().promise.await.unwrap();
    let executor = reply.get().unwrap().get_executor().unwrap();
    attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
    let reply = executor
        .executable_cid_request()
        .send()
        .promise
        .await
        .unwrap();
    assert_eq!(reply.get().unwrap().get_cid().unwrap(), manifest);
}

#[cfg(native_cells)]
#[tokio::test]
async fn mixed_runtime_narrows_each_backend_and_retires_loaded_containers() {
    let allocation = crate::native::Trial::allocation();
    let cid = allocation.identity().unwrap().to_bytes();
    let (epoch, receiver) = watch::channel(Epoch::zero());
    let f = factory(
        EpochGuard {
            issued_seq: 0,
            receiver,
        },
        ExecutionCeiling::general(Default::default()),
        None,
    )
    .with_native_runtime(allocation);
    let attempt = f.begin().unwrap();
    assert!(attempt.container_runtime);
    assert_eq!(attempt.wasm_runtime, Some(false));
    let mut direct = attempt.issuer.executor_request();
    let mut c = direct.get().init_executable().init_container();
    c.set_platform("linux/arm64");
    c.set_manifest(&cid);
    assert!(direct.send().promise.await.is_err());
    for invalid in [true, false] {
        let mut q = attempt.issuer.runtime_request();
        let mut s = q.get().init_scope();
        s.reborrow().init_containers().set_any(());
        s.reborrow().init_wasm().set_any(());
        s.set_acquire_containers(invalid);
        s.set_acquire_wasm(!invalid);
        assert!(q.send().promise.await.is_err());
    }
    let mut q = attempt.issuer.runtime_request();
    let mut s = q.get().init_scope();
    s.reborrow().init_containers().set_any(());
    s.init_wasm().set_any(());
    let r = q
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_runtime()
        .unwrap();
    let load = |r: &runtime::Client, b: &[u8]| {
        let mut q = r.load_request();
        let mut c = q.get().init_executable().init_container();
        c.set_manifest(b);
        c.set_platform("linux/arm64");
        q.send().promise
    };
    assert!(load(&r, &cid).await.is_err());
    attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
    // Even identical digest bytes cannot turn the portable arm into a
    // prepared selector or bypass the target Host's resolution step.
    let mut portable = r.load_request();
    portable.get().init_executable().set_container_root(&cid);
    assert!(portable.send().promise.await.is_err());
    let mut q = r.with_limits_request();
    q.get().init_scope().init_wasm().set_any(());
    let w = q
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_runtime()
        .unwrap();
    assert!(load(&w, &cid).await.is_err());
    let mut q = w.with_limits_request();
    q.get().init_scope().init_containers().set_any(());
    assert!(q.send().promise.await.is_err());
    let mut q = r.with_limits_request();
    let mut image = q.get().init_scope().init_containers().init_only(1).get(0);
    image.set_manifest(&cid);
    image.set_platform("linux/arm64");
    q.get()
        .init_limits()
        .init_native()
        .init_pids_max()
        .set_restrict_to(4);
    let n = q
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_runtime()
        .unwrap();
    let mut q = n.with_limits_request();
    q.get().init_limits().init_wasm();
    assert!(q.send().promise.await.is_err());
    let mut q = n.with_limits_request();
    q.get().init_scope().init_wasm().set_any(());
    assert!(q.send().promise.await.is_err());
    let mut wrong = cid.clone();
    wrong[7] ^= 1;
    assert!(load(&n, &wrong).await.is_err());
    let res = load(&n, &cid).await.unwrap();
    let reply = res.get().unwrap();
    let crate::system_capnp::load_outcome::Loaded(loaded) =
        reply.get_outcome().unwrap().which().unwrap()
    else {
        panic!()
    };
    assert!(!loaded.has_source_file());
    assert_eq!(loaded.get_executable_cid().unwrap(), cid);
    let resolved = loaded.get_resolved_container().unwrap();
    assert_eq!(resolved.get_manifest().unwrap(), cid);
    assert_eq!(
        resolved.get_platform().unwrap().to_str().unwrap(),
        "linux/arm64"
    );
    let e = reply.get_executor().unwrap();
    assert_eq!(
        e.executable_cid_request()
            .send()
            .promise
            .await
            .unwrap()
            .get()
            .unwrap()
            .get_cid()
            .unwrap(),
        cid
    );
    epoch.send_modify(|e| e.seq += 1);
    assert!(load(&n, &cid).await.is_err());
    assert!(e.executable_cid_request().send().promise.await.is_err());
}

#[cfg(native_pull)]
#[tokio::test]
async fn runtime_container_pull_requires_activation_and_cannot_be_restored() {
    let (epoch, receiver) = watch::channel(Epoch::zero());
    let guard = EpochGuard {
        issued_seq: 0,
        receiver,
    };
    let issuer = factory(guard, ExecutionCeiling::general(Default::default()), None);
    let issue = |issuer: &execution_issuer::Client| {
        let mut request = issuer.runtime_request();
        let mut scope = request.get().init_scope();
        scope.reborrow().init_wasm().set_any(());
        scope.set_acquire_containers(true);
        scope.init_containers().set_any(());
        request.send().promise
    };
    let denied = issuer.begin().unwrap();
    assert!(!denied.acquire_containers);
    assert!(issue(&denied.issuer).await.is_err());
    let issuer = issuer.with_container_pull(crate::container_pull::Settings::new(
        None,
        "docker.io".to_owned(),
        None,
    ));
    let attempt = issuer.begin().unwrap();
    assert!(attempt.container_runtime && attempt.acquire_containers);
    let mut invalid = attempt.issuer.runtime_request();
    invalid.get().init_scope().set_acquire_containers(true);
    assert!(invalid.send().promise.await.is_err());
    let reply = issue(&attempt.issuer).await.unwrap();
    let runtime = reply.get().unwrap().get_runtime().unwrap();
    let pull = |runtime: &runtime::Client| {
        let mut request = runtime.pull_request();
        let mut source = request.get().init_source().init_container();
        source.set_platform("linux/amd64"); // stop before filesystem or network I/O
        source.set_registry("rust:bookworm");
        request.send().promise
    };
    let error = pull(&runtime).await.err().unwrap().to_string();
    assert!(error.contains("inactive"), "{error}");
    let retained = attempt.issuer.clone();
    let sealed = attempt.seal();
    sealed.commit_for_test(owner(), || Ok(())).unwrap();
    assert!(issue(&retained).await.is_err());
    let inherited = runtime
        .with_limits_request()
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_runtime()
        .unwrap();
    let error = pull(&inherited).await.err().unwrap().to_string();
    assert!(error.contains("container retrieval failed"), "{error}");
    let mut request = runtime.with_limits_request();
    request.get().init_scope().init_wasm().set_any(());
    let narrowed = request
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_runtime()
        .unwrap();
    let error = pull(&narrowed).await.err().unwrap().to_string();
    assert!(error.contains("container acquisition denied"), "{error}");
    let mut request = narrowed.with_limits_request();
    let mut scope = request.get().init_scope();
    scope.set_acquire_containers(true);
    scope.init_containers().set_any(());
    assert!(request.send().promise.await.is_err());
    epoch.send_modify(|e| e.seq += 1);
    for grant in [&runtime, &inherited] {
        assert!(pull(grant)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("epoch"));
    }
}

#[cfg(native_pull)]
#[tokio::test]
async fn runtime_pull_attributes_acquisition_to_committed_owner() {
    use crate::container_pull::Settings;
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::{registry::LookupSpan, Layer};
    struct Fields(Arc<Mutex<Vec<String>>>);
    impl Visit for Fields {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "owner" {
                self.0.lock().unwrap().push(value.to_owned());
            }
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "owner" {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{value:?}").trim_matches('"').to_owned());
            }
        }
    }
    struct Capture(Arc<Mutex<Vec<String>>>);
    impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Capture {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if event.metadata().target() == "ww::launcher::content" {
                event.record(&mut Fields(self.0.clone()));
            }
        }
    }
    let guard = EpochGuard::fixed(Epoch::zero());
    let issuer = factory(guard, ExecutionCeiling::general(Default::default()), None)
        .with_container_pull(Settings::new(None, "docker.io".to_owned(), None));
    let attempt = issuer.begin().unwrap();
    let mut request = attempt.issuer.runtime_request();
    let mut scope = request.get().init_scope();
    scope.set_acquire_containers(true);
    scope.init_containers().set_any(());
    let runtime = request
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_runtime()
        .unwrap();
    attempt.seal().commit_for_test(owner(), || Ok(())).unwrap();
    let owners = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(owners.clone()));
    let dispatch = tracing::subscriber::set_default(subscriber);
    let mut request = runtime.pull_request();
    {
        let source = request.get().init_source();
        let mut input = source.init_container();
        input.set_platform("linux/amd64");
        input.set_registry("unused");
    }
    let _ = request.send().promise.await;
    drop(dispatch);
    let owners = owners.lock().unwrap();
    let expected = hex::encode(owner().to_bytes());
    assert!(
        owners.iter().any(|value| value == &expected),
        "acquisition event omitted committed owner {expected}: {owners:?}"
    );
}

#[cfg(all(native_pull, native_cells))]
#[tokio::test]
async fn exact_prepared_profile_can_drop_but_never_restore_source_rights() {
    let allocation = crate::native::Trial::allocation();
    let manifest = allocation.identity().unwrap();
    let issuer = factory(
        EpochGuard::fixed(Epoch::zero()),
        ExecutionCeiling::default(),
        None,
    )
    .with_native_runtime(allocation)
    .with_container_pull(crate::container_pull::Settings::new(
        None,
        "docker.io".into(),
        None,
    ));
    let rights = issuer.0.rights();
    let broad = rights.template().unwrap();
    let grant = rights.restrict(Some(&broad), Default::default()).unwrap();
    assert!(grant.container_pull.is_some());
    let only = [(manifest, "linux/arm64")];
    let mut exact = scope::Request {
        native: scope::Selection::Only(&only),
        acquire_native: true,
        ..Default::default()
    };
    assert!(grant.restrict(Some(&exact), Default::default()).is_err());
    exact.acquire_native = false;
    let child = grant.restrict(Some(&exact), Default::default()).unwrap();
    assert!(child.container_pull.is_none());
    assert!(child.prepared(manifest, "linux/arm64").is_ok());
    assert!(child.restrict(Some(&broad), Default::default()).is_err());
}
