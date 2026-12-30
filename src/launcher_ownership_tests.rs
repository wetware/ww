//! Native observations of Cell ownership across issuance and delegation.
use super::fuel_tests::{derive, exit_code, load, spawn, Policy, COMMAND};
use super::issuance::{ExecutionCeiling, ExecutionFactory};
use super::*;
use crate::services::{CompilationService, Service};
use authority::{Epoch, ExecutionIssuer, UserId};
use cell::engine::runtime_engine;
use std::cell::Cell;
use std::time::Duration;
use system_capnp::{execution_issuer, executor, process};

pub(super) type Identity = (CellInstanceId, Option<UserId>, Option<CellInstanceId>);

// Each test uses one LocalSet and observes one successful handoff at a time.
// The observer can outlive the last Process reference without retaining it.
pub(super) struct Launch {
    pub(super) instance_id: CellInstanceId,
    pub(super) parent_id: Option<CellInstanceId>,
    pub(super) owner: Option<UserId>,
    pub(super) compiled: Option<std::ops::Range<*const u8>>,
    pub(super) termination: tokio::sync::watch::Receiver<bool>,
    pub(super) cleanup: rpc::CleanupObserver,
    pub(super) at_cleanup: oneshot::Receiver<Identity>,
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
            instance_id: lifecycle.effects.instance_id(),
            parent_id: lifecycle.parent_id,
            owner: lifecycle.administrative_owner,
            compiled: image
                .component
                .get()
                .and_then(Option::as_ref)
                .map(|c| c.image_range()),
            termination: lifecycle.kill_rx.clone(),
            cleanup,
            at_cleanup,
        },
    ))
}

pub(super) fn observe_next() -> oneshot::Receiver<Launch> {
    let (tx, rx) = oneshot::channel();
    assert!(NEXT.replace(Some(tx)).is_none());
    rx
}

fn user(seed: u8) -> UserId {
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    UserId::from_public_key(&key.verifying_key()).unwrap()
}

pub(super) fn read_handoff(
    reply: executor::spawn_results::Reader<'_>,
) -> (process::Client, CellInstanceId) {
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
    // Untrusted inputs name the wrong user and a real but unrelated Cell.
    let unrelated = OutboundRegistry::default().register().unwrap();
    let parent_claim = format!("PARENT_ID={}", unrelated.instance_id());
    let membrane = authority::membrane_client(guard.receiver.clone(), claimed.to_bytes());
    let claim = format!("OWNER={:?}", claimed.to_bytes());
    let mut request = executor.spawn_request();
    let mut args = request.get().init_args(2);
    args.set(0, claim.as_str());
    args.set(1, parent_claim.as_str());
    let mut env = request.get().init_env(2);
    env.set(0, claim.as_str());
    env.set(1, parent_claim.as_str());
    request.get().set_membrane(membrane);
    let mut observed = observe_next();
    let result = tokio::time::timeout(Duration::from_secs(5), request.send().promise)
        .await
        .unwrap()
        .unwrap();
    let launch = observed.try_recv().unwrap();
    let (process, id) = read_handoff(result.get().unwrap());
    assert_eq!(launch.instance_id, id);
    assert_eq!(launch.parent_id, None);
    (process, launch)
}

async fn request_image(issuer_client: &execution_issuer::Client, bytes: &[u8]) -> executor::Client {
    let mut request = issuer_client.executor_request();
    request.get().init_executable().set_bytecode(bytes);
    request
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_executor()
        .unwrap()
}

#[tokio::test]
async fn terminal_binds_each_launch_to_the_current_policy_decision() -> capnp::Result<()> {
    use authority::{auth_capnp, RegisteredPolicy, TerminalServer};
    use libp2p::identity::Keypair;
    use std::rc::Rc;
    use system_capnp::{auth_policy, membrane, runtime};

    fn host() -> libp2p::PeerId {
        Keypair::ed25519_from_bytes([77; 32])
            .unwrap()
            .public()
            .to_peer_id()
    }

    struct LoginPolicy {
        users: [(u8, UserId); 3],
        staged: tokio::sync::Barrier,
        image: Option<Vec<u8>>,
    }

    enum Session {
        General(runtime::Client),
        Bound(executor::Client),
    }

    impl auth_policy::Server for LoginPolicy {
        async fn authorize(
            self: Rc<Self>,
            params: auth_policy::AuthorizeParams,
            mut results: auth_policy::AuthorizeResults,
        ) -> capnp::Result<()> {
            let key = params.get()?.get_verifying_key()?;
            let Some((_, owner)) = self.users.iter().find(|(seed, _)| {
                let credential = ed25519_dalek::SigningKey::from_bytes(&[*seed; 32]);
                key == credential.verifying_key().as_bytes()
            }) else {
                results.get().init_decision().set_denied(());
                return Ok(());
            };
            let issuer_client = params.get()?.get_execution()?;
            let session = match &self.image {
                Some(image) => Session::Bound(request_image(&issuer_client, image).await),
                None => {
                    let mut request = issuer_client.runtime_request();
                    request
                        .get()
                        .set_scope(params.get()?.get_available_runtime()?)?;
                    let reply = request.send().promise.await?;
                    Session::General(reply.get()?.get_runtime()?)
                }
            };
            // All three attempts must have live grants before any can commit.
            self.staged.wait().await;
            let mut grant = results.get().init_decision().init_granted();
            grant.reborrow().init_user_id().set_bytes(&owner.to_bytes());
            grant.set_session(capnp_rpc::new_client(session));
            Ok(())
        }
    }

    impl membrane::Server for Session {
        async fn graft(
            self: Rc<Self>,
            _: membrane::GraftParams,
            mut results: membrane::GraftResults,
        ) -> capnp::Result<()> {
            let mut grant = results.get();
            grant.set_peer_id(&host().to_bytes());
            match &*self {
                Self::General(runtime) => grant.set_runtime(runtime.clone()),
                Self::Bound(executor) => {
                    let mut extra = grant.init_extras(1).get(0);
                    extra.set_name("image");
                    extra
                        .init_cap()
                        .set_as_capability(executor.client.clone().hook);
                }
            }
            Ok(())
        }
    }

    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let host = host();
            let bytes = wat::parse_str(COMMAND).unwrap();
            let (alice, bob) = (user(1), user(2));
            // Replacement rotates Alice's key 4 to 6 and reassigns key 3 to Bob.
            for (users, image, denied) in [
                ([(3, alice), (4, alice), (5, bob)], None, 6),
                ([(3, bob), (6, alice), (5, bob)], Some(bytes.clone()), 4),
            ] {
                let guard = EpochGuard {
                    issued_seq: receiver.borrow().seq,
                    receiver: receiver.clone(),
                };
                let ceiling = match &image {
                    None => ExecutionCeiling::general(FuelLimits::default()),
                    Some(bytes) => ExecutionCeiling::images(
                        [cell::routing_key::derive(bytes)],
                        FuelLimits::default(),
                    ),
                };
                let factory = ExecutionFactory::new(
                    false,
                    guard.clone(),
                    engine.clone(),
                    None,
                    CachePolicy::Shared,
                    crate::services::test_filesystem_resources(),
                    None,
                    OutboundRegistry::default(),
                    ceiling,
                );
                let general = image.is_none();
                let registration = RegisteredPolicy {
                    policy: capnp_rpc::new_client(LoginPolicy {
                        users,
                        staged: tokio::sync::Barrier::new(users.len()),
                        image,
                    }),
                    issuer: Some(Rc::new(factory)),
                };
                let login = |seed| {
                    let terminal: auth_capnp::terminal::Client<membrane::Owned> =
                        capnp_rpc::new_client(
                            TerminalServer::with_registered_policy(
                                host,
                                guard.clone(),
                                registration.clone(),
                            )
                            .single_use(),
                        );
                    let mut request = terminal.login_request();
                    let key = Keypair::ed25519_from_bytes([seed; 32]).unwrap();
                    request
                        .get()
                        .set_signer(authority::user_terminal_signer(&host, key));
                    request.send().promise
                };
                let rejected = login(denied).await?;
                assert_eq!(
                    rejected.get()?.get_status()?,
                    auth_capnp::LoginStatus::Denied
                );
                assert!(!rejected.get()?.has_session());

                let replies =
                    futures::future::try_join_all(users.map(|(seed, _)| login(seed))).await?;
                let mut views = Vec::new();
                // The observer tracks one handoff at a time. Keep both
                // original and delegated grants alive until retirement.
                for (reply, (_, owner)) in replies.iter().zip(users) {
                    let result = reply.get()?;
                    assert_eq!(result.get_status()?, auth_capnp::LoginStatus::Granted);
                    let session = result.get_session()?;
                    let reply = session.graft_request().send().promise.await?;
                    let grant = reply.get()?;
                    assert_eq!(grant.has_runtime(), general);
                    let executor = if general {
                        load(&grant.get_runtime()?, &bytes).await
                    } else {
                        authority::get_extra(&grant.get_extras()?, "image")?
                    };
                    let delegated = super::compat_tests::connect(executor.client.clone());
                    let view = derive(&delegated, Some(u64::MAX), None).await?;
                    let claimed = if owner == alice { bob } else { alice };
                    let (process, observed) = launch(&view, &guard, claimed).await;
                    assert_eq!(observed.owner, Some(owner));
                    assert_eq!(exit_code(process).await, 0);
                    assert_eq!(
                        observed.at_cleanup.await.unwrap(),
                        (observed.instance_id, Some(owner), None)
                    );
                    views.extend([executor, view]);
                }

                epoch.send_modify(|e| e.seq += 1);
                for view in views {
                    let error = derive(&view, None, None).await.err().unwrap();
                    assert_eq!(
                        authority::call_failure_code(&error),
                        Some(authority::CallFailureCode::StaleEpoch)
                    );
                }
            }
            Ok(())
        })
        .await
}

// A retained Process survives credential rotation and policy replacement.
// Its administrative owner is copied at the original spawn and never follows
// the replacement policy or the Process holder.
#[tokio::test]
async fn retained_process_keeps_attribution_across_policy_replacement_and_rotation(
) -> capnp::Result<()> {
    use crate::launcher::tests::RemoteProcessOwner;
    use authority::{auth_capnp, RegisteredPolicy, TerminalServer};
    use libp2p::identity::Keypair;
    use std::rc::Rc;
    use system_capnp::{auth_policy, membrane, runtime};

    fn host() -> libp2p::PeerId {
        Keypair::ed25519_from_bytes([77; 32])
            .unwrap()
            .public()
            .to_peer_id()
    }

    struct LoginPolicy {
        users: Vec<(u8, UserId)>,
        image: Option<Vec<u8>>,
    }

    enum Session {
        General(runtime::Client),
        Bound(executor::Client),
    }

    impl auth_policy::Server for LoginPolicy {
        async fn authorize(
            self: Rc<Self>,
            params: auth_policy::AuthorizeParams,
            mut results: auth_policy::AuthorizeResults,
        ) -> capnp::Result<()> {
            let key = params.get()?.get_verifying_key()?;
            let Some((_, owner)) = self.users.iter().find(|(seed, _)| {
                let credential = ed25519_dalek::SigningKey::from_bytes(&[*seed; 32]);
                key == credential.verifying_key().as_bytes()
            }) else {
                results.get().init_decision().set_denied(());
                return Ok(());
            };
            let issuer_client = params.get()?.get_execution()?;
            let session = match &self.image {
                Some(image) => Session::Bound(request_image(&issuer_client, image).await),
                None => {
                    let mut request = issuer_client.runtime_request();
                    request
                        .get()
                        .set_scope(params.get()?.get_available_runtime()?)?;
                    let reply = request.send().promise.await?;
                    Session::General(reply.get()?.get_runtime()?)
                }
            };
            let mut grant = results.get().init_decision().init_granted();
            grant.reborrow().init_user_id().set_bytes(&owner.to_bytes());
            grant.set_session(capnp_rpc::new_client(session));
            Ok(())
        }
    }

    impl membrane::Server for Session {
        async fn graft(
            self: Rc<Self>,
            _: membrane::GraftParams,
            mut results: membrane::GraftResults,
        ) -> capnp::Result<()> {
            let mut grant = results.get();
            grant.set_peer_id(&host().to_bytes());
            match &*self {
                Self::General(runtime) => grant.set_runtime(runtime.clone()),
                Self::Bound(executor) => {
                    let mut extra = grant.init_extras(1).get(0);
                    extra.set_name("image");
                    extra
                        .init_cap()
                        .set_as_capability(executor.client.clone().hook);
                }
            }
            Ok(())
        }
    }

    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let host = host();
            let armed = wat::parse_str(include_str!("../tests/fixtures/armed-timer.wat")).unwrap();
            let command = wat::parse_str(COMMAND).unwrap();
            let (alice, bob) = (user(1), user(2));
            let anchor = RemoteProcessOwner::new();
            let mut retained = None;
            let mut sibling = None;
            for (users, image, denied) in [
                (vec![(3, alice), (5, bob)], None, 6),
                // Replacement rotates Alice's credential 3 to 6 and reassigns 3 to Bob.
                (
                    vec![(3, bob), (6, alice), (5, bob)],
                    Some(command.clone()),
                    4,
                ),
            ] {
                let guard = EpochGuard {
                    issued_seq: receiver.borrow().seq,
                    receiver: receiver.clone(),
                };
                let ceiling = match &image {
                    None => ExecutionCeiling::general(FuelLimits::default()),
                    Some(bytes) => ExecutionCeiling::images(
                        [cell::routing_key::derive(bytes)],
                        FuelLimits::default(),
                    ),
                };
                let factory = ExecutionFactory::new(
                    false,
                    guard.clone(),
                    engine.clone(),
                    None,
                    CachePolicy::Shared,
                    crate::services::test_filesystem_resources(),
                    None,
                    OutboundRegistry::default(),
                    ceiling,
                );
                let general = image.is_none();
                let registration = RegisteredPolicy {
                    policy: capnp_rpc::new_client(LoginPolicy {
                        users: users.clone(),
                        image: image.clone(),
                    }),
                    issuer: Some(Rc::new(factory)),
                };
                let login = |seed| {
                    let terminal: auth_capnp::terminal::Client<membrane::Owned> =
                        capnp_rpc::new_client(
                            TerminalServer::with_registered_policy(
                                host,
                                guard.clone(),
                                registration.clone(),
                            )
                            .single_use(),
                        );
                    let mut request = terminal.login_request();
                    let key = Keypair::ed25519_from_bytes([seed; 32]).unwrap();
                    request
                        .get()
                        .set_signer(authority::user_terminal_signer(&host, key));
                    request.send().promise
                };
                let rejected = login(denied).await?;
                assert_eq!(
                    rejected.get()?.get_status()?,
                    auth_capnp::LoginStatus::Denied
                );
                assert!(!rejected.get()?.has_session());

                let replies =
                    futures::future::try_join_all(users.iter().map(|(seed, _)| login(*seed)))
                        .await?;
                let mut views = Vec::new();
                for (reply, (_, owner)) in replies.iter().zip(&users) {
                    let result = reply.get()?;
                    assert_eq!(result.get_status()?, auth_capnp::LoginStatus::Granted);
                    let session = result.get_session()?;
                    let reply = session.graft_request().send().promise.await?;
                    let grant = reply.get()?;
                    assert_eq!(grant.has_runtime(), general);
                    let executor = if general {
                        load(&grant.get_runtime()?, &armed).await
                    } else {
                        authority::get_extra(&grant.get_extras()?, "image")?
                    };
                    let delegated = super::compat_tests::connect(executor.client.clone());
                    let view = derive(&delegated, Some(u64::MAX), None).await?;
                    let claimed = if *owner == alice { bob } else { alice };
                    let (process, observed) = launch(&view, &guard, claimed).await;
                    assert_eq!(observed.owner, Some(*owner));
                    if general {
                        // Keep one child live in the stand-in and one sibling direct.
                        if *owner == alice {
                            let remote = anchor.acquire(process.clone()).await;
                            drop(process);
                            retained = Some((remote, observed));
                        } else {
                            sibling = Some((process, observed));
                        }
                    } else {
                        assert_eq!(exit_code(process).await, 0);
                        assert_eq!(
                            observed.at_cleanup.await.unwrap(),
                            (observed.instance_id, Some(*owner), None)
                        );
                    }
                    views.extend([executor, view]);
                }

                if general {
                    // The retained Process remains usable until the epoch retires.
                    let (remote, _) = retained.as_ref().unwrap();
                    let response = remote.stdout_request().send().promise.await?;
                    let stream = response.get()?.get_stream()?;
                    let mut read = stream.read_request();
                    read.get().set_max_bytes(1);
                    assert_eq!(
                        read.send().promise.await?.get()?.get_data()?,
                        b"T",
                        "the retained child must have started"
                    );
                }
                epoch.send_modify(|e| e.seq += 1);
                for view in views {
                    let error = derive(&view, None, None).await.err().unwrap();
                    assert_eq!(
                        authority::call_failure_code(&error),
                        Some(authority::CallFailureCode::StaleEpoch)
                    );
                }
                let (_remote, observed) = retained.as_ref().unwrap();
                assert_eq!(observed.cleanup.state(), rpc::CleanupState::Running);
                assert!(!*observed.termination.borrow());
                assert_eq!(
                    sibling.as_ref().unwrap().1.cleanup.state(),
                    rpc::CleanupState::Running
                );
            }

            let (remote, mut observed) = retained.take().unwrap();
            drop(remote);
            observed
                .termination
                .wait_for(|requested| *requested)
                .await
                .unwrap();
            assert_eq!(observed.cleanup.wait().await, Ok(137));
            assert_eq!(
                observed.at_cleanup.await.unwrap(),
                (observed.instance_id, Some(alice), None)
            );

            let (process, mut sibling_observed) = sibling.take().unwrap();
            assert!(!*sibling_observed.termination.borrow());
            assert_eq!(sibling_observed.cleanup.state(), rpc::CleanupState::Running);
            drop(process);
            sibling_observed
                .termination
                .wait_for(|requested| *requested)
                .await
                .unwrap();
            assert_eq!(sibling_observed.cleanup.wait().await, Ok(137));
            assert_eq!(
                sibling_observed.at_cleanup.await.unwrap(),
                (sibling_observed.instance_id, Some(bob), None)
            );
            drop(anchor);
            Ok(())
        })
        .await
}

// Observe the actual owner Cell's decisions inside the launcher. Neither
// administrative ownership nor the issuer is visible to the login client.
#[tokio::test]
#[ignore = "requires make owner-policy"]
async fn owner_runtime_is_per_login_and_retires_with_the_epoch() -> capnp::Result<()> {
    use authority::{auth_capnp, RegisteredPolicy, TerminalServer};
    use libp2p::identity::Keypair;
    use system_capnp::{auth_policy, membrane, stat};

    struct Bootstrap(libp2p::PeerId);
    impl stat::Server for Bootstrap {}
    impl authority::GraftBuilder for Bootstrap {
        fn build(
            &self,
            _: &EpochGuard,
            mut result: membrane::graft_results::Builder<'_>,
        ) -> capnp::Result<()> {
            result.set_peer_id(&self.0.to_bytes());
            result.set_stat(capnp_rpc::new_client(Bootstrap(self.0)));
            Ok(())
        }
    }

    tokio::task::LocalSet::new()
        .run_until(async {
            let key = Keypair::ed25519_from_bytes([1; 32]).unwrap();
            let host = key.public().to_peer_id();
            let (engine, _publisher) = runtime_engine().unwrap();
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let guard = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let root = create_runtime_client(
                false,
                guard.clone(),
                engine.clone(),
                None,
                CachePolicy::Shared,
                crate::services::test_filesystem_resources(),
            );
            let wasm = std::fs::read("target/owner-policy.wasm").expect("make owner-policy");
            let executor = load(&root, &wasm).await;
            let bootstrap = capnp_rpc::new_client(authority::MembraneServer::new(
                guard.receiver.clone(),
                Bootstrap(host),
            ));
            let process = spawn(&executor, &bootstrap, Policy::Omitted, false).await?;
            let export = process.bootstrap_request().send().promise.await?;
            let policy: auth_policy::Client = export.get()?.get_cap().get_as_capability()?;
            let bytes = wat::parse_str(COMMAND).unwrap();
            let mut sessions = Vec::new();

            // Distinct ceilings expose accidental reuse of either login's Runtime.
            for (lifetime, expected_exit) in [(None, 0), (Some(0), 1)] {
                let issuer = ExecutionFactory::new(
                    false,
                    guard.clone(),
                    engine.clone(),
                    None,
                    CachePolicy::Shared,
                    crate::services::test_filesystem_resources(),
                    None,
                    OutboundRegistry::default(),
                    ExecutionCeiling::general(FuelLimits {
                        lifetime,
                        ..Default::default()
                    }),
                );
                let registration = RegisteredPolicy {
                    policy: policy.clone(),
                    issuer: Some(std::rc::Rc::new(issuer)),
                };
                let terminal: auth_capnp::terminal::Client<membrane::Owned> = capnp_rpc::new_client(
                    TerminalServer::with_registered_policy(host, guard.clone(), registration)
                        .single_use(),
                );
                let mut login = terminal.login_request();
                login
                    .get()
                    .set_signer(authority::user_terminal_signer(&host, key.clone()));
                let reply = login.send().promise.await?;
                assert_eq!(reply.get()?.get_status()?, auth_capnp::LoginStatus::Granted);
                sessions.push((reply.get()?.get_session()?, expected_exit));
            }

            // Graft after both logins so a shared mutable session would fail.
            let mut retained = Vec::new();
            for (session, expected_exit) in sessions {
                let graft = session.graft_request().send().promise.await?;
                let runtime = graft.get()?.get_runtime()?;
                let loaded = load(&runtime, &bytes).await;
                let limited = derive(&loaded, Some(1_000_000), None).await?;
                let (child, observed) = launch(&limited, &guard, user(2)).await;
                assert_eq!(observed.owner, Some(user(1)));
                assert_eq!(exit_code(child).await, expected_exit);
                retained.push((session, runtime, limited));
            }
            epoch.send_modify(|current| current.seq += 1);
            for (session, runtime, executor) in retained {
                let mut request = runtime.load_request();
                request.get().init_executable().set_bytecode(&bytes);
                for error in [
                    session.graft_request().send().promise.await.err(),
                    request.send().promise.await.err(),
                    derive(&executor, None, None).await.err(),
                ] {
                    assert_eq!(
                        authority::call_failure_code(&error.expect("grant survived retirement")),
                        Some(authority::CallFailureCode::StaleEpoch)
                    );
                }
            }
            Ok(())
        })
        .await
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
                let factory = |ceiling| {
                    ExecutionFactory::new(
                        false,
                        guard.clone(),
                        engine.clone(),
                        Some(tx.clone()),
                        policy,
                        crate::services::test_filesystem_resources(),
                        None,
                        OutboundRegistry::default(),
                        ceiling,
                    )
                };
                // Two Runtime grants in a single attempt must still have distinct caches.
                let general = factory(ExecutionCeiling::general(FuelLimits::default()));
                let attempt = general.begin().unwrap();
                let mut request = attempt.issuer.runtime_request();
                request.get().init_scope().init_wasm().set_any(());
                request
                    .get()
                    .get_limits()
                    .unwrap()
                    .get_wasm()
                    .unwrap()
                    .init_lifetime()
                    .set_restrict_to(0);
                let response = request.send().promise.await.unwrap();
                let restricted = response.get().unwrap().get_runtime().unwrap();
                let mut request = attempt.issuer.runtime_request();
                request.get().init_scope().init_wasm().set_any(());
                let response = request.send().promise.await.unwrap();
                let full = response.get().unwrap().get_runtime().unwrap();
                attempt.seal().commit_for_test(alice, || Ok(())).unwrap();
                // Warm the shared compiler before issuing the same bytes to the service.
                let root = load(&restricted, &bytes).await;
                let images = factory(ExecutionCeiling::images(
                    [cell::routing_key::derive(&bytes)],
                    FuelLimits::default(),
                ));
                let attempt = images.begin().unwrap();
                let bound = request_image(&attempt.issuer, &bytes).await;
                attempt.seal().commit_for_test(service, || Ok(())).unwrap();
                let (other, reload) = tokio::join!(load(&full, &bytes), load(&restricted, &bytes));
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
                stale.get().init_executable().set_bytecode(&bytes);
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
            assert_eq!(
                observation.at_cleanup.await.unwrap(),
                (copied_id, None, None)
            );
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
            assert_eq!(
                launch.at_cleanup.await.unwrap(),
                (launch.instance_id, None, None)
            );
        })
        .await;
}

// Start two independent Host launcher processes. Each starts at epoch zero
// and replaces PID0 and its Runtime after both children exit.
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
    // Two processes, two generations per process, one PID0 and two children each.
    assert_eq!(ids.len(), 12);
}

// A guest-side service accepts a request and issues a new Host-facing call.
// Only the child Membrane crosses from the original request into the new one.
struct SpawnProxy(executor::Client);

impl executor::Server for SpawnProxy {
    async fn spawn(
        self: std::rc::Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> capnp::Result<()> {
        assert!(params.hook.invocation_origin().is_some());
        let mut request = self.0.spawn_request();
        request.get().set_membrane(params.get()?.get_membrane()?);
        results.set(request.send().promise.await?.get()?)
    }
}

#[tokio::test]
#[ignore = "subprocess fixture for the launcher restart test"]
async fn generation_probe() {
    use capnp::traits::HasTypeId;
    use membrane::{membrane_with_guarded_handoff, Allowlist};
    use tokio_util::compat::TokioAsyncReadCompatExt;

    let local = tokio::task::LocalSet::new();
    tokio::time::timeout(
        Duration::from_secs(30),
        local.run_until(async {
            let (engine, _publisher) = runtime_engine().unwrap();
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let bytes = wat::parse_str(COMMAND).unwrap();
            for issued_seq in 0..2 {
                let guard = EpochGuard {
                    issued_seq,
                    receiver: receiver.clone(),
                };
                // Use the same registration and tagged root ingress as Generation::run.
                let registry = OutboundRegistry::default();
                let (publication, completion) = rpc::outbound::effects_completion();
                let pid0 = registry.register_with_completion(publication).unwrap();
                let runtime = create_runtime_client_with_outbound_registry(
                    false,
                    guard.clone(),
                    engine.clone(),
                    None,
                    CachePolicy::Shared,
                    None,
                    crate::services::test_filesystem_resources(),
                    registry.clone(),
                    None,
                );
                let methods = Allowlist::new()
                    .allow(executor::Client::TYPE_ID, 0) // spawn
                    .allow(process::Client::TYPE_ID, 3); // wait
                let transparent = membrane_with_guarded_handoff(
                    load(&runtime, &bytes).await,
                    std::rc::Rc::new(methods),
                );
                let (host, guest) = tokio::io::duplex(16 * 1024);
                let (read, write) = tokio::io::split(host);
                let (swarm, _commands) = mpsc::channel(1);
                let (_scope, registration) = tokio::sync::watch::channel(());
                let mut server = graft::build_kernel_membrane_rpc_owned(
                    read,
                    write,
                    rpc::NetworkState::new(),
                    swarm,
                    receiver.clone(),
                    Arc::new(authority::KernelReadyGate::new(receiver.clone())),
                    None,
                    libp2p_stream::Behaviour::new().new_control(),
                    None,
                    runtime,
                    rpc::NamedCapabilities::default(),
                    None,
                    rpc::http_client::HttpDialGrants::default(),
                    issued_seq,
                    registration,
                    registry.clone(),
                    pid0.origin(),
                );
                let mut dial =
                    rpc::vat_dial::connect::<_, system_capnp::membrane::Client>(guest.compat());
                let graft = dial.bootstrap.graft_request().send().promise.await.unwrap();
                let executor = load(&graft.get().unwrap().get_runtime().unwrap(), &bytes).await;
                let upstream = OutboundRegistry::default().register().unwrap();
                let proxy: executor::Client = capnp_rpc::new_client(SpawnProxy(executor.clone()));
                // The same upstream caller uses both routes. A transparent
                // Membrane preserves its origin. The proxy makes a fresh call
                // through the current PID0 connection.
                println!("{}", pid0.instance_id());
                for (target, parent) in [
                    (transparent, upstream.instance_id()),
                    (proxy, pid0.instance_id()),
                ] {
                    let mut request = target.spawn_request();
                    request
                        .hook
                        .set_invocation_origin(upstream.origin())
                        .unwrap();
                    request
                        .get()
                        .set_membrane(authority::membrane_client(receiver.clone(), b"child"));
                    let observed = observe_next();
                    let response = request.send().promise.await.unwrap();
                    let (process, id) = read_handoff(response.get().unwrap());
                    let launch = observed.await.unwrap();
                    assert_eq!(launch.instance_id, id);
                    assert_eq!(launch.parent_id, Some(parent));
                    assert_eq!(exit_code(process).await, 0);
                    assert_eq!(launch.at_cleanup.await.unwrap(), (id, None, Some(parent)));
                    println!("{id}");
                }
                epoch.send_modify(|e| e.seq += 1);
                assert!(executor
                    .executable_cid_request()
                    .send()
                    .promise
                    .await
                    .is_err());
                pid0.close();
                assert!(completion.wait().await.unwrap().closed);
                assert_eq!(registry.resolve_instance_id(&pid0.origin()), None);
                let _ = dial.driver.shutdown_and_join().await.unwrap();
                let _ = server.shutdown_and_join().await.unwrap();
            }
        }),
    )
    .await
    .expect("PID0 and its children must reach cleanup");
}

// All two-party RPC connections use in-memory transports on one LocalSet.
// The service receives restricted Executors. The Runtime stays with the issuer.
mod delegation {
    use super::*;
    use crate::launcher::{compat_tests::connect, tests::RemoteProcessOwner};
    use capnp::traits::HasTypeId;
    use membrane::{denied_method_key, membrane_with_guarded_handoff, Allowlist};
    use std::rc::Rc;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    async fn attenuate(
        runtime: system_capnp::runtime::Client,
        bytes: &[u8],
        remote: bool,
    ) -> executor::Client {
        let executor = load(&runtime, bytes).await;
        let methods = Allowlist::new()
            .allow(executor::Client::TYPE_ID, 0) // spawn
            .allow(executor::Client::TYPE_ID, 2) // withLimits
            .allow(process::Client::TYPE_ID, 1) // stdout
            .allow(process::Client::TYPE_ID, 3); // wait
        let guarded = membrane_with_guarded_handoff(executor, Rc::new(methods));
        // An extra untagged two-party hop must not serialize the Cell origin.
        let grant = if remote {
            connect(guarded.client)
        } else {
            guarded
        };
        derive(&grant, None, Some(10_000)).await.unwrap()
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
        async fn receive(remote: &system_capnp::membrane::Client) -> Self {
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

    #[tokio::test]
    async fn delegated_images_follow_only_their_own_commitment_across_rpc() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (engine, _publisher) = runtime_engine().unwrap();
                let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
                let bytes = wat::parse_str(COMMAND).unwrap();
                let registry = OutboundRegistry::default();
                let caller = registry.register().unwrap();
                let factory = ExecutionFactory::new(
                    false,
                    EpochGuard {
                        issued_seq: 0,
                        receiver: receiver.clone(),
                    },
                    engine,
                    None,
                    CachePolicy::Shared,
                    crate::services::test_filesystem_resources(),
                    None,
                    registry,
                    ExecutionCeiling::images(
                        [cell::routing_key::derive(&bytes)],
                        FuelLimits::default(),
                    ),
                );
                let alice = factory.begin().unwrap();
                let service = factory.begin().unwrap();
                let (retained, own) = tokio::join!(
                    request_image(&alice.issuer, &bytes),
                    request_image(&service.issuer, &bytes)
                );
                let grants = ServiceGrants {
                    delegated: retained.clone(),
                    own,
                };
                let bootstrap =
                    capnp_rpc::new_client(authority::MembraneServer::new(receiver.clone(), grants));
                let (host, guest) = tokio::io::duplex(4096);
                let (read, write) = tokio::io::split(host);
                let (mut server, _export) =
                    graft::build_child_membrane_rpc_owned(read, write, bootstrap, caller.origin());
                let mut dial = rpc::vat_dial::connect(guest.compat());
                let grants = ServiceGrants::receive(&dial.bootstrap).await;
                let child = authority::membrane_client(receiver, user(2).to_bytes());

                // A sealed attempt and an open one both reject use without waiting for commit.
                let commitment = alice.seal();
                tokio::time::timeout(Duration::from_secs(5), async {
                    for grant in [&retained, &grants.delegated, &grants.own] {
                        assert!(spawn(grant, &child, Policy::Omitted, false).await.is_err());
                        assert!(derive(grant, None, None).await.is_err());
                    }
                })
                .await
                .expect("pending execution must reject calls without waiting for commit");
                drop(service);
                commitment.commit_for_test(user(1), || Ok(())).unwrap();
                assert!(spawn(&grants.own, &child, Policy::Omitted, false)
                    .await
                    .is_err());
                // The same references now work locally and through the service's tagged ingress.
                for (grant, parent) in [
                    (&retained, None),
                    (&grants.delegated, Some(caller.instance_id())),
                ] {
                    let view = if parent.is_some() {
                        grant.clone()
                    } else {
                        derive(grant, None, None).await.unwrap()
                    };
                    let observed = observe_next();
                    let process = spawn(&view, &child, Policy::Omitted, false).await.unwrap();
                    let launch = observed.await.unwrap();
                    assert_eq!(launch.owner, Some(user(1)));
                    assert_eq!(launch.parent_id, parent);
                    assert_eq!(exit_code(process).await, 0);
                    assert_eq!(
                        launch.at_cleanup.await.unwrap(),
                        (launch.instance_id, Some(user(1)), parent)
                    );
                }
                epoch.send_modify(|e| e.seq += 1);
                for grant in [&retained, &grants.delegated] {
                    assert!(spawn(grant, &child, Policy::Omitted, false).await.is_err());
                }
                let _ = dial.driver.shutdown_and_join().await.unwrap();
                let _ = server.shutdown_and_join().await.unwrap();
            })
            .await;
    }

    async fn spawn_from_view(
        view: &executor::Client,
        child: &system_capnp::membrane::Client,
    ) -> (process::Client, CellInstanceId) {
        // Dispatch both calls before awaiting either result. For a promised
        // Executor both calls therefore target the unresolved pipeline.
        let denied = view.executable_cid_request().send();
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
            .expect("executableCid stays withheld");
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
        request
            .get()
            .get_limits()
            .unwrap()
            .get_wasm()
            .unwrap()
            .init_per_interval()
            .set_restrict_to(u64::MAX);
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

    fn issue(
        guard: &EpochGuard,
        engine: &cell::engine::RuntimeEngine,
        fuel: &FuelObserver,
        owner: UserId,
    ) -> system_capnp::runtime::Client {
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
    }

    struct ProbeGrant {
        executor: executor::Client,
        child: Cell<Option<oneshot::Sender<Launch>>>,
    }

    impl authority::GraftBuilder for ProbeGrant {
        fn build(
            &self,
            _: &EpochGuard,
            mut result: system_capnp::membrane::graft_results::Builder<'_>,
        ) -> capnp::Result<()> {
            // The parent has launched. Arm the child observation before the
            // guest can receive the Executor, even if the parent reply is pending.
            assert!(NEXT.replace(self.child.take()).is_none());
            result.set_peer_id(b"test-host");
            let mut entry = result.init_extras(1).get(0);
            entry.set_name("restricted-executor");
            entry
                .init_cap()
                .set_as_capability(self.executor.clone().client.hook);
            Ok(())
        }
    }

    #[tokio::test]
    async fn guest_spawn_uses_the_parent_wire_id_until_cleanup_after_parent_exit() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let probe = std::fs::read(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/target/authority-probe/wasm32-wasip3/release/authority_probe.wasm"
                ))
                .expect("build the guest with make authority-probe");
                let guard = EpochGuard::fixed(Epoch::zero());
                let (engine, _held) = runtime_engine().unwrap();
                let service = user(2);
                let parent = load(
                    &issue(&guard, &engine, &FuelObserver::default(), service),
                    &probe,
                )
                .await;

                // The guest requests a descendant and waits for stdout. Only
                // the descendant has a per-epoch ceiling, so it stays parked.
                let fuel = FuelObserver::default();
                let alice = user(1);
                let root = load(
                    &issue(&guard, &engine, &fuel, alice),
                    &wat::parse_str(COMMAND).unwrap(),
                )
                .await;
                let (tx, child) = oneshot::channel();
                let grant = ProbeGrant {
                    executor: derive(&root, None, Some(10_000)).await.unwrap(),
                    child: Cell::new(Some(tx)),
                };
                // A new call made by the guest must identify the guest itself,
                // even while its own caller remains live.
                let grandparent = OutboundRegistry::default().register().unwrap();
                let mut request = parent.spawn_request();
                request
                    .hook
                    .set_invocation_origin(grandparent.origin())
                    .unwrap();
                let mut args = request.get().init_args(2);
                args.set(0, "authority-probe");
                args.set(1, "scratch-parent");
                request
                    .get()
                    .set_membrane(capnp_rpc::new_client(authority::MembraneServer::new(
                        guard.receiver.clone(),
                        grant,
                    )));
                let observed = observe_next();
                tokio::time::timeout(Duration::from_secs(30), async {
                    let response = request.send().promise.await.unwrap();
                    let (process, parent_id) = read_handoff(response.get().unwrap());
                    drop(response);
                    let caller = observed.await.unwrap();
                    assert_eq!(caller.instance_id, parent_id);
                    assert_eq!(caller.parent_id, Some(grandparent.instance_id()));
                    assert_eq!(caller.owner, Some(service));
                    let child = child.await.unwrap();
                    fuel.wait_for_suspension(1).await;
                    assert_eq!(child.parent_id, Some(parent_id));
                    assert_eq!(child.owner, Some(alice));
                    assert_ne!(child.instance_id, parent_id);
                    assert_eq!(child.cleanup.state(), rpc::CleanupState::Running);
                    drop(process);
                    assert_eq!(caller.cleanup.wait().await, Ok(137));
                    assert_eq!(
                        caller.at_cleanup.await.unwrap(),
                        (parent_id, Some(service), Some(grandparent.instance_id()))
                    );
                    assert_eq!(child.cleanup.wait().await, Ok(137));
                    assert_eq!(
                        child.at_cleanup.await.unwrap(),
                        (child.instance_id, Some(alice), Some(parent_id))
                    );
                })
                .await
                .expect("guest and descendant must reach cleanup");
            })
            .await;
    }

    async fn exercise(pipeline_alice: bool, remote: bool) {
        let (engine, mut publisher) = runtime_engine().unwrap();
        let guard = EpochGuard::fixed(Epoch::zero());
        let fuel = FuelObserver::default();
        let bytes = wat::parse_str(COMMAND).unwrap();
        let alice = user(1);
        let service = user(2);
        let issue = |owner| issue(&guard, &engine, &fuel, owner);
        // A service receives both grants through its own tagged Cell ingress.
        // Each grant and the service use independent local registries.
        let caller = OutboundRegistry::default().register().unwrap();
        let parent_id = (!remote).then_some(caller.instance_id());
        let grants = ServiceGrants {
            delegated: attenuate(issue(alice), &bytes, remote).await,
            own: attenuate(issue(service), &bytes, remote).await,
        };
        let bootstrap = capnp_rpc::new_client(authority::MembraneServer::new(
            guard.receiver.clone(),
            grants,
        ));
        let (host, guest) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(host);
        let (mut server, _export) =
            graft::build_child_membrane_rpc_owned(read, write, bootstrap, caller.origin());
        let mut dial = rpc::vat_dial::connect(guest.compat());
        let grants = ServiceGrants::receive(&dial.bootstrap).await;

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
        for launch in [&first, &second, &own_launch] {
            assert_eq!(launch.parent_id, parent_id);
            assert_ne!(Some(launch.instance_id), parent_id);
        }

        let anchor = RemoteProcessOwner::new();
        let retained = anchor.acquire(process.clone()).await;
        drop(process);
        // Keep the connection open after retirement to deliver a stale origin.
        caller.close_and_join().await.unwrap();
        drop(caller);
        if !remote {
            let (late, observed) = service_spawn(&grants.delegated, &child, pipeline_alice).await;
            assert_eq!(observed.parent_id, None);
            assert_eq!(observed.owner, Some(alice));
            drop(late);
            assert_eq!(observed.cleanup.wait().await, Ok(137));
            assert_eq!(
                observed.at_cleanup.await.unwrap(),
                (observed.instance_id, Some(alice), None)
            );
        }
        drop(grants);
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
            (first.instance_id, Some(alice), parent_id)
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
            (second.instance_id, Some(alice), parent_id)
        );
        assert_eq!(
            own_launch.at_cleanup.await.unwrap(),
            (own_launch.instance_id, Some(service), parent_id)
        );
        let _ = dial.driver.shutdown_and_join().await.unwrap();
        let _ = server.shutdown_and_join().await.unwrap();
    }

    #[tokio::test]
    async fn rpc_handoff_preserves_owners_and_independent_lifetimes() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for remote in [false, true] {
                    for pipeline_alice in [false, true] {
                        tokio::time::timeout(
                            Duration::from_secs(15),
                            exercise(pipeline_alice, remote),
                        )
                        .await
                        .expect("delegated children must reach cleanup");
                    }
                }
            })
            .await;
    }
}

#[tokio::test]
async fn retirement_after_admission_rejects_the_pending_process_handoff() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (engine, mut scheduler) = runtime_engine().unwrap();
            let (epoch, receiver) = tokio::sync::watch::channel(Epoch::zero());
            let child = authority::membrane_client(receiver.clone(), b"child");
            let fuel = FuelObserver::default();
            let registry = OutboundRegistry::default();
            let runtime = create_runtime_client_with_options(
                false,
                EpochGuard {
                    issued_seq: 0,
                    receiver,
                },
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
            let parked = derive(&root, None, Some(10_000)).await.unwrap();
            let observed = observe_next();
            let pending = spawn(&parked, &child, Policy::Omitted, true);
            tokio::pin!(pending);
            tokio::select! {
                _ = fuel.wait_for_suspension(1) => {}
                _ = &mut pending => panic!("spawn did not park in component initialization"),
            }
            assert_eq!(registry.live_snapshots().len(), 1);
            // Retire the Host grant before allowing guest initialization to finish.
            epoch.send_modify(|current| current.seq += 1);
            scheduler.tick();
            let error = pending.await.err().expect("stale handoff");
            assert_eq!(
                authority::call_failure_code(&error),
                Some(authority::CallFailureCode::StaleEpoch)
            );
            assert!(observed.await.is_err());
            tokio::time::timeout(Duration::from_secs(5), async {
                while !registry.live_snapshots().is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("stale handoff retained the child");
        })
        .await;
}

#[path = "launcher_content_lifecycle_tests.rs"]
mod content;
