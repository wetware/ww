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

async fn image(offer: &execution_offer::Client, bytes: &[u8]) -> capnp::Result<executor::Client> {
    let mut request = offer.executor_request();
    request.get().set_wasm(bytes);
    request.send().promise.await?.get()?.get_executor()
}

async fn runtime(offer: &execution_offer::Client) -> capnp::Result<runtime::Client> {
    offer
        .runtime_request()
        .send()
        .promise
        .await?
        .get()?
        .get_runtime()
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
    wire.reborrow().init_images(1).set(0, "bad");
    assert!(ExecutionCeiling::decode(wire.reborrow_as_reader()).is_err());
    let mut images = wire.reborrow().init_images(2);
    images.set(0, cid.to_string().as_str());
    images.set(1, cell::routing_key::derive(b"other").to_string().as_str());
    wire.reborrow().init_per_epoch().set_restrict_to(0);
    assert!(ExecutionCeiling::decode(wire.reborrow_as_reader()).is_err());
    wire.reborrow().init_per_epoch().set_restrict_to(3);
    let policy = ExecutionCeiling::decode(wire.into_reader()).unwrap();
    let ceiling = host.intersect(&policy);
    assert_eq!(ceiling.limits.lifetime, Some(0));
    assert_eq!(ceiling.limits.per_epoch, NonZeroU64::new(3));
    let attempt = factory(guard, ceiling, None).begin().unwrap();
    assert!(runtime(&attempt.offer).await.is_err());
    assert!(image(&attempt.offer, b"other").await.is_err());
    let grant = image(&attempt.offer, &bytes).await.unwrap();
    let retained = attempt.offer.clone();
    let sealed = attempt.seal();
    assert!(image(&retained, &bytes).await.is_err());
    assert!(grant.bytecode_cid_request().send().promise.await.is_err());
    sealed.commit_for_test(owner(), || Ok(())).unwrap();
    assert!(image(&retained, &bytes).await.is_err());
    let reply = grant.bytecode_cid_request().send().promise.await.unwrap();
    assert_eq!(
        reply.get().unwrap().get_cid().unwrap().to_str().unwrap(),
        cid.to_string()
    );
}

#[tokio::test]
async fn neither_offer_nor_derivation_can_widen_execution_fuel() {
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
            let mut req = attempt.offer.executor_request();
            req.get().set_wasm(&bytes);
            req.get().init_lifetime().set_restrict_to(u64::MAX);
            let scoped = req
                .send()
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_executor()
                .unwrap();
            let general = runtime(&attempt.offer).await.unwrap();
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
    let mut invalid = first.offer.runtime_request();
    invalid.get().init_per_epoch().set_restrict_to(0);
    assert!(invalid.send().promise.await.is_err());
    for _ in 0..MAX_PENDING_GRANTS {
        drop(runtime(&first.offer).await.unwrap());
    }
    assert!(image(&first.offer, b"x").await.is_err());
    let bytes = vec![0; cell::sched::MAX_COMPONENT_BYTES];
    for _ in 0..MAX_PENDING_BYTES / bytes.len() {
        drop(image(&second.offer, &bytes).await.unwrap());
    }
    assert!(image(&second.offer, b"x").await.is_err());
    assert!(runtime(&second.offer).await.is_ok());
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
    let offer = attempt.offer.clone();
    let grant = runtime(&offer).await.unwrap();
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
    assert!(runtime(&offer).await.is_err());
    assert!(try_load().await.is_err());
    let other = issuer.begin().unwrap();
    let abandoned = image(&other.offer, &bytes).await.unwrap();
    drop(other.seal());
    assert!(abandoned
        .bytecode_cid_request()
        .send()
        .promise
        .await
        .is_err());
    let stale = issuer.begin().unwrap();
    let retained = stale.offer.clone();
    let pending = image(&retained, &bytes).await.unwrap();
    epochs.send_modify(|epoch| epoch.seq += 1);
    assert!(runtime(&retained).await.is_err());
    assert!(issuer.begin().is_err());
    assert!(stale
        .seal()
        .commit_for_test(owner(), || panic!("stale install"))
        .is_err());
    assert!(pending.bytecode_cid_request().send().promise.await.is_err());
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
                let general = runtime(&attempt.offer).await.unwrap();
                let scoped = image(&attempt.offer, &bytes).await.unwrap();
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
            let offer: execution_offer::Client = connect(attempt.offer.client.clone());
            let bytes = wat::parse_str(COMMAND).unwrap();

            // Send both chains over two-party RPC before awaiting either offer reply.
            let mut req = offer.executor_request();
            req.get().set_wasm(&bytes);
            let scoped = req.send();
            let mut direct = scoped.pipeline.get_executor().spawn_request();
            direct.get().set_membrane(child.clone());
            let direct = direct.send();

            let general = offer.runtime_request().send();
            let mut req = general.pipeline.get_runtime().load_request();
            req.get().init_executable().set_bytecode(&bytes);
            let loaded = req.send();
            let mut dependent = loaded.pipeline.get_executor().spawn_request();
            dependent.get().set_membrane(child.clone());
            let dependent = dependent.send();

            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                assert!(direct.promise.await.is_err());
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
