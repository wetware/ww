//! Restricted remote Native Cell lending through a replacement authorization policy.
//!
//! The personal owner policy admits only the Host key. A replacement policy must be able
//! to offer one prepared container to a selected user and withhold it from another user
//! without granting general Runtime or unrelated Wasm authority.
use super::*;
use crate::launcher::issuance::{ExecutionCeiling, ExecutionFactory};
use crate::system_capnp::{auth_policy, executor, membrane, runtime};
use authority::{
    auth_capnp, call_failure_code, CallFailureCode, Epoch, RegisteredPolicy, TerminalServer, UserId,
};
use cell::proc::FuelLimits;
use libp2p::identity::Keypair;
use std::rc::Rc;
use tokio::sync::watch;

const ALICE: u8 = 3;
const BOB: u8 = 5;
const UNKNOWN: u8 = 9;

fn host() -> libp2p::PeerId {
    Keypair::ed25519_from_bytes([77; 32])
        .unwrap()
        .public()
        .to_peer_id()
}

fn user(seed: u8) -> UserId {
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    UserId::from_public_key(&key.verifying_key()).unwrap()
}

fn manifest() -> Vec<u8> {
    Trial::allocation().identity().unwrap().to_bytes()
}

fn wrong_manifest() -> Vec<u8> {
    let mut bytes = manifest();
    *bytes.last_mut().unwrap() ^= 1;
    bytes
}

fn factory(guard: EpochGuard, ceiling: ExecutionCeiling) -> ExecutionFactory {
    let (engine, _publisher) = cell::engine::runtime_engine().unwrap();
    ExecutionFactory::new(
        false,
        guard,
        engine,
        None,
        rpc::CachePolicy::Shared,
        crate::services::test_filesystem_resources(),
        None,
        OutboundRegistry::default(),
        ceiling,
    )
}

enum Route {
    Direct,
    Runtime,
}

struct Policy {
    route: Route,
    manifest: Vec<u8>,
}

enum Session {
    Plain,
    Runtime(runtime::Client),
    Executor(executor::Client),
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let key = params.get_verifying_key()?;
        let credential = |seed: u8| {
            ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
                .verifying_key()
                .as_bytes()
                .to_vec()
        };
        let alice = key == credential(ALICE).as_slice();
        let bob = key == credential(BOB).as_slice();
        if !alice && !bob {
            results.get().init_decision().set_denied(());
            return Ok(());
        }
        let issuer = params.get_execution()?;
        let available = params.get_available_runtime()?;
        let (owner, session) = match self.route {
            Route::Direct => {
                // A direct profile advertises Wasm only; container issuance does not
                // create or disclose a Runtime template.
                if available.has_containers() {
                    return Err(capnp::Error::failed(
                        "direct route exposed a container runtime template".into(),
                    ));
                }
                if alice {
                    let mut request = issuer.executor_request();
                    let mut image = request.get().init_executable().init_container();
                    image.set_manifest(&self.manifest);
                    image.set_platform("linux/arm64");
                    let reply = request.send().promise.await?;
                    let executor = reply.get()?.get_executor()?;
                    if executor
                        .executable_cid_request()
                        .send()
                        .promise
                        .await
                        .is_ok()
                    {
                        return Err(capnp::Error::failed(
                            "uncommitted container grant was active".into(),
                        ));
                    }
                    (user(ALICE), Session::Executor(executor))
                } else {
                    let mut wrong = issuer.executor_request();
                    let mut image = wrong.get().init_executable().init_container();
                    image.set_manifest(&wrong_manifest());
                    image.set_platform("linux/arm64");
                    if wrong.send().promise.await.is_ok() {
                        return Err(capnp::Error::failed(
                            "policy selected an image outside the Host ceiling".into(),
                        ));
                    }
                    let mut acquire = issuer.executor_request();
                    acquire.get().set_acquire(true);
                    let mut image = acquire.get().init_executable().init_container();
                    image.set_manifest(&self.manifest);
                    image.set_platform("linux/arm64");
                    if acquire.send().promise.await.is_ok() {
                        return Err(capnp::Error::failed(
                            "policy acquired a container outside the Host ceiling".into(),
                        ));
                    }
                    // The policy withholds container authority from Bob.
                    (user(BOB), Session::Plain)
                }
            }
            Route::Runtime => {
                if !available.has_containers() {
                    return Err(capnp::Error::failed(
                        "runtime route omitted the prepared container template".into(),
                    ));
                }
                if alice {
                    // A policy can request exactly one prepared container without Wasm.
                    let mut request = issuer.runtime_request();
                    let scope = request.get().init_scope();
                    let mut image = scope.init_containers().init_only(1).get(0);
                    image.set_manifest(&self.manifest);
                    image.set_platform("linux/arm64");
                    let reply = request.send().promise.await?;
                    (user(ALICE), Session::Runtime(reply.get()?.get_runtime()?))
                } else {
                    // The Host still rejects invalid or widened container requests from
                    // the policy even when the selected user receives Wasm only.
                    let mut wrong = issuer.runtime_request();
                    let scope = wrong.get().init_scope();
                    let mut image = scope.init_containers().init_only(1).get(0);
                    image.set_manifest(&wrong_manifest());
                    image.set_platform("linux/arm64");
                    if wrong.send().promise.await.is_ok() {
                        return Err(capnp::Error::failed(
                            "policy loaded a container outside the Host ceiling".into(),
                        ));
                    }
                    let mut acquire = issuer.runtime_request();
                    let mut scope = acquire.get().init_scope();
                    scope.reborrow().init_containers().set_any(());
                    scope.set_retired_acquire_containers(true);
                    if acquire.send().promise.await.is_ok() {
                        return Err(capnp::Error::failed(
                            "policy acquired a container Runtime".into(),
                        ));
                    }
                    let mut wasm = issuer.runtime_request();
                    wasm.get().init_scope().init_wasm().set_any(());
                    let reply = wasm.send().promise.await?;
                    (user(BOB), Session::Runtime(reply.get()?.get_runtime()?))
                }
            }
        };
        let mut grant = results.get().init_decision().init_granted();
        grant.reborrow().init_user_id().set_bytes(&owner.to_bytes());
        grant.set_session(capnp_rpc::new_client(SessionGrant {
            host: host(),
            session,
        }));
        Ok(())
    }
}

struct SessionGrant {
    host: libp2p::PeerId,
    session: Session,
}

impl membrane::Server for SessionGrant {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.host.to_bytes());
        match &self.session {
            Session::Plain => {}
            Session::Runtime(runtime) => grant.set_runtime(runtime.clone()),
            Session::Executor(executor) => {
                let mut extra = grant.init_extras(1).get(0);
                extra.set_name("command.executor");
                extra
                    .init_cap()
                    .set_as_capability(executor.client.clone().hook);
            }
        }
        Ok(())
    }
}

async fn login(
    terminal: &auth_capnp::terminal::Client<membrane::Owned>,
    seed: u8,
) -> capnp::Result<(auth_capnp::LoginStatus, Option<membrane::Client>)> {
    let mut request = terminal.login_request();
    let key = Keypair::ed25519_from_bytes([seed; 32]).unwrap();
    request
        .get()
        .set_signer(authority::user_terminal_signer(&host(), key));
    let response = request.send().promise.await?;
    let result = response.get()?;
    let status = result.get_status()?;
    let session = if status == auth_capnp::LoginStatus::Granted {
        Some(result.get_session()?)
    } else {
        None
    };
    Ok((status, session))
}

fn terminal(
    guard: &EpochGuard,
    registration: &RegisteredPolicy,
) -> auth_capnp::terminal::Client<membrane::Owned> {
    capnp_rpc::new_client(
        TerminalServer::with_registered_policy(host(), guard.clone(), registration.clone())
            .single_use(),
    )
}

async fn load_bytecode(runtime: &runtime::Client, bytes: &[u8]) -> capnp::Result<executor::Client> {
    let mut request = runtime.load_request();
    request.get().init_executable().set_bytecode(bytes);
    let response = request.send().promise.await?;
    cell::executable::loaded_bytecode(bytes, response.get()?)
        .map_err(|error| capnp::Error::failed(error.to_string()))
}

async fn load_container(
    runtime: &runtime::Client,
    manifest: &[u8],
) -> capnp::Result<executor::Client> {
    let mut request = runtime.load_request();
    let mut image = request.get().init_executable().init_container();
    image.set_manifest(manifest);
    image.set_platform("linux/arm64");
    let response = request.send().promise.await?;
    let reply = response.get()?;
    let crate::system_capnp::load_outcome::Loaded(loaded) = reply.get_outcome()?.which()? else {
        return Err(capnp::Error::failed("expected loaded container".into()));
    };
    if loaded.has_source_file() || loaded.get_executable_cid()? != manifest {
        return Err(capnp::Error::failed(
            "unexpected loaded container identity".into(),
        ));
    }
    reply.get_executor()
}

/// Direct route: Alice receives one exact container Executor; Bob receives no
/// execution authority. Host limits reject another image or acquisition.
#[tokio::test]
async fn restricted_policy_lends_one_direct_container_and_withholds_other_authority(
) -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (epoch, receiver) = watch::channel(Epoch::zero());
            let guard = EpochGuard {
                issued_seq: receiver.borrow().seq,
                receiver: receiver.clone(),
            };
            let factory = factory(
                guard.clone(),
                ExecutionCeiling::general(FuelLimits::default()),
            )
            .with_native_direct(Trial::allocation());
            let policy: auth_policy::Client = capnp_rpc::new_client(Policy {
                route: Route::Direct,
                manifest: manifest(),
            });
            let registration = RegisteredPolicy {
                policy,
                issuer: Some(Rc::new(factory)),
            };

            let (status, session) = login(&terminal(&guard, &registration), UNKNOWN).await?;
            assert_eq!(status, auth_capnp::LoginStatus::Denied);
            assert!(session.is_none());
            let (status, alice) = login(&terminal(&guard, &registration), ALICE).await?;
            assert_eq!(status, auth_capnp::LoginStatus::Granted);
            let alice_session = alice.expect("Alice session");
            let (status, bob) = login(&terminal(&guard, &registration), BOB).await?;
            assert_eq!(status, auth_capnp::LoginStatus::Granted);
            let bob_session = bob.expect("Bob session");

            let graft = alice_session.graft_request().send().promise.await?;
            let grant = graft.get()?;
            assert!(!grant.has_runtime() && grant.get_extras()?.len() == 1);
            let executor: executor::Client =
                authority::get_extra(&grant.get_extras()?, "command.executor")?;
            assert_eq!(
                executor
                    .executable_cid_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cid()?,
                manifest()
            );
            let mut narrowed = executor.with_limits_request();
            narrowed
                .get()
                .init_limits()
                .init_native()
                .init_nofile()
                .set_restrict_to(64);
            assert!(narrowed.send().promise.await.is_ok());

            let graft = bob_session.graft_request().send().promise.await?;
            let grant = graft.get()?;
            assert!(!grant.has_runtime() && grant.get_extras()?.is_empty());

            epoch.send_modify(|epoch| epoch.seq += 1);
            let error = executor
                .executable_cid_request()
                .send()
                .promise
                .await
                .err()
                .expect("stale container Executor succeeded");
            assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            let error = bob_session
                .graft_request()
                .send()
                .promise
                .await
                .err()
                .expect("stale session succeeded");
            assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            Ok(())
        })
        .await
}

/// Runtime route: Alice receives only the prepared container and cannot load
/// Wasm; Bob receives only Wasm and cannot load the container. Both grants
/// retire with the epoch.
#[tokio::test]
async fn restricted_policy_separates_container_and_wasm_runtimes() -> capnp::Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (epoch, receiver) = watch::channel(Epoch::zero());
            let guard = EpochGuard {
                issued_seq: receiver.borrow().seq,
                receiver: receiver.clone(),
            };
            let factory = factory(
                guard.clone(),
                ExecutionCeiling::general(FuelLimits::default()),
            )
            .with_native_runtime(Trial::allocation());
            let policy: auth_policy::Client = capnp_rpc::new_client(Policy {
                route: Route::Runtime,
                manifest: manifest(),
            });
            let registration = RegisteredPolicy {
                policy,
                issuer: Some(Rc::new(factory)),
            };

            let (status, session) = login(&terminal(&guard, &registration), UNKNOWN).await?;
            assert_eq!(status, auth_capnp::LoginStatus::Denied);
            assert!(session.is_none());
            let (status, alice) = login(&terminal(&guard, &registration), ALICE).await?;
            assert_eq!(status, auth_capnp::LoginStatus::Granted);
            let alice_session = alice.expect("Alice session");
            let (status, bob) = login(&terminal(&guard, &registration), BOB).await?;
            assert_eq!(status, auth_capnp::LoginStatus::Granted);
            let bob_session = bob.expect("Bob session");

            let wasm = wat::parse_str(include_str!(
                "../../tests/fixtures/counted-start-component.wat"
            ))
            .map_err(|error| capnp::Error::failed(error.to_string()))?;

            let graft = alice_session.graft_request().send().promise.await?;
            let alice_runtime = graft.get()?.get_runtime()?;
            let denied = load_bytecode(&alice_runtime, &wasm)
                .await
                .err()
                .expect("container-only Runtime loaded Wasm");
            assert!(
                denied.to_string().contains("execution outside grant"),
                "{denied}"
            );
            assert!(load_container(&alice_runtime, &wrong_manifest())
                .await
                .is_err());
            let container = load_container(&alice_runtime, &manifest()).await?;
            assert_eq!(
                container
                    .executable_cid_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cid()?,
                manifest()
            );
            let mut scope = alice_runtime.with_limits_request();
            scope.get().init_scope().init_wasm().set_any(());
            assert!(scope.send().promise.await.is_err());

            let graft = bob_session.graft_request().send().promise.await?;
            let bob_runtime = graft.get()?.get_runtime()?;
            let denied = load_container(&bob_runtime, &manifest())
                .await
                .err()
                .expect("Wasm-only Runtime loaded a container");
            assert!(
                denied.to_string().contains("execution outside grant"),
                "{denied}"
            );
            let wasm_executor = load_bytecode(&bob_runtime, &wasm).await?;
            assert_eq!(
                wasm_executor
                    .executable_cid_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_cid()?,
                cell::routing_key::derive(&wasm).to_bytes()
            );

            epoch.send_modify(|epoch| epoch.seq += 1);
            for failed in [
                load_container(&alice_runtime, &manifest()).await.is_err(),
                load_bytecode(&bob_runtime, &wasm).await.is_err(),
                container
                    .executable_cid_request()
                    .send()
                    .promise
                    .await
                    .is_err(),
                wasm_executor
                    .executable_cid_request()
                    .send()
                    .promise
                    .await
                    .is_err(),
            ] {
                assert!(failed, "grant survived epoch retirement");
            }
            let error = alice_session
                .graft_request()
                .send()
                .promise
                .await
                .err()
                .expect("stale session succeeded");
            assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            Ok(())
        })
        .await
}
