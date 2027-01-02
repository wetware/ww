//! PID0's private one-shot policy installation capability.
use std::{cell::OnceCell, rc::Rc, sync::Arc};

use authority::{
    system_capnp::auth_policy, EpochGuard, ExecutionIssuer, KernelReadyError, KernelReadyGate,
    RegisteredPolicy,
};

use crate::launcher::issuance::{ExecutionCeiling, ExecutionFactory};
use crate::registration_capnp::registrar;
use capnp::private::capability::InvocationOrigin;
use rpc::outbound::OutboundRegistry;

use super::RuntimeInputs;

struct Registrar {
    gate: Arc<KernelReadyGate>,
    policy: Rc<OnceCell<RegisteredPolicy>>,
    pid0: InvocationOrigin,
    guard: EpochGuard,
    runtime: RuntimeInputs,
    registry: OutboundRegistry,
    ceiling: ExecutionCeiling,
}

pub(super) fn root_export(
    gate: Arc<KernelReadyGate>,
    policy: Rc<OnceCell<RegisteredPolicy>>,
    pid0: InvocationOrigin,
    guard: EpochGuard,
    runtime: RuntimeInputs,
    registry: OutboundRegistry,
) -> capnp::Result<rpc::NamedCapabilities> {
    let client: registrar::Client = capnp_rpc::new_client(Registrar {
        gate,
        policy,
        pid0,
        guard,
        runtime,
        registry,
        // PID0's root Runtime currently permits any image with default fuel limits.
        ceiling: ExecutionCeiling::general(cell::proc::FuelLimits::default()),
    });
    rpc::NamedCapabilities::try_from_pairs([("auth.register", client.client)])
}

impl Registrar {
    fn issuer(
        &self,
        ceiling: ExecutionCeiling,
        #[cfg(native_cells)] native: Option<(bool, crate::native::Allocation)>,
        #[cfg(native_pull)] container_pull: Option<crate::container_pull::Settings>,
    ) -> Rc<dyn ExecutionIssuer> {
        let factory = ExecutionFactory::new(
            self.runtime.wasm_debug,
            self.guard.clone(),
            self.runtime.runtime_engine.clone(),
            Some(self.runtime.compile_tx.clone()),
            self.runtime.cache_policy,
            self.runtime.filesystem_resources.clone(),
            Some(self.runtime.pinset_cache.clone()),
            self.registry.clone(),
            ceiling,
        )
        .with_applications(self.runtime.applications.clone());
        #[cfg(native_cells)]
        let factory = match native {
            Some((true, profile)) => factory.with_native_runtime(profile),
            Some((false, profile)) => factory.with_native_direct(profile),
            None => factory,
        };
        #[cfg(native_pull)]
        let factory = match container_pull {
            Some(settings) => factory.with_container_pull(settings),
            None => factory,
        };
        Rc::new(match &self.runtime.content_client {
            Some(client) => factory.with_content_client(client.clone()),
            None => factory,
        })
    }
}

fn rejected(error: KernelReadyError) -> capnp::Error {
    let reason = match error {
        KernelReadyError::DuplicatePolicy => "duplicate registration",
        KernelReadyError::StaleGeneration => "stale registration",
        _ => "registration closed",
    };
    capnp::Error::failed(reason.into())
}

impl registrar::Server for Registrar {
    async fn install(
        self: Rc<Self>,
        params: registrar::InstallParams,
        _: registrar::InstallResults,
    ) -> capnp::Result<()> {
        // A forwarded reference must not let a child claim PID0's slot.
        if params.hook.invocation_origin().as_ref() != Some(&self.pid0) {
            return Err(capnp::Error::failed("registration requires PID0".into()));
        }
        let params = params.get()?;
        if !params.has_policy() {
            return Err(capnp::Error::failed("missing policy".into()));
        }
        let policy = params.get_policy()?;
        // Omitted scopes confer no execution rights.
        let execution = params.get_execution()?;
        #[cfg(native_cells)]
        let (requested, mut native) =
            ExecutionCeiling::registration(execution, self.runtime.operator.as_ref())?;
        #[cfg(not(native_cells))]
        let requested = ExecutionCeiling::decode(execution)?;
        let ceiling = self.ceiling.intersect(&requested);
        #[cfg(native_pull)]
        let mut container_pull = if execution.get_runtime()?.get_acquire_containers() {
            Some(
                self.runtime
                    .container_pull
                    .clone()
                    .ok_or_else(|| capnp::Error::failed("container acquisition withheld".into()))?,
            )
        } else {
            None
        };
        self.gate.begin_registration().map_err(rejected)?;
        // PID0's initialize deadline bounds this round trip. No watch borrow
        // or gate lock crosses the await. A racing commit or retirement wins.
        policy.ready_request().send().promise.await?;
        let mut policy = auth_policy::Client {
            client: policy.client,
        };
        let mut ceiling = ceiling;
        if let Some(binding) = &self.runtime.binding {
            if binding.guard.issued_seq == self.guard.issued_seq
                && binding.guard.receiver.same_channel(&self.guard.receiver)
            {
                binding.guard.check()?;
                ceiling = ceiling.intersect(&binding.ceiling);
                // Generation-specific application bindings have Wasm-only ceilings.
                #[cfg(native_cells)]
                {
                    native = None;
                }
                #[cfg(native_pull)]
                {
                    container_pull = None;
                }
                policy = (binding.bind)(self.guard.clone(), policy);
            }
        }
        let enabled = !ceiling.is_disabled();
        #[cfg(native_cells)]
        let enabled = enabled || native.is_some();
        #[cfg(native_pull)]
        let enabled = enabled || container_pull.is_some();
        let issuer = enabled.then(|| {
            self.issuer(
                ceiling,
                #[cfg(native_cells)]
                native,
                #[cfg(native_pull)]
                container_pull,
            )
        });
        self.gate
            .register_policy(&self.policy, RegisteredPolicy { policy, issuer })
            .map_err(rejected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registration_capnp::policy_service;
    use authority::Epoch;
    use tokio::sync::{watch, Notify};

    fn general(mut wire: crate::registration_capnp::execution_ceiling::Builder<'_>) {
        wire.reborrow().init_runtime().init_wasm().set_any(());
        wire.init_direct().init_wasm().set_any(());
    }

    #[derive(Default)]
    struct Policy {
        entered: Notify,
        proceed: Notify,
    }

    impl auth_policy::Server for Policy {}
    impl policy_service::Server for Policy {
        async fn ready(
            self: Rc<Self>,
            _: policy_service::ReadyParams,
            _: policy_service::ReadyResults,
        ) -> capnp::Result<()> {
            self.entered.notify_one();
            self.proceed.notified().await;
            Ok(())
        }
    }

    async fn registrar(rx: watch::Receiver<Epoch>, ceiling: ExecutionCeiling) -> Rc<Registrar> {
        let gate = Arc::new(KernelReadyGate::new(rx.clone()).for_generation(0, true));
        gate.bind_generation(0);
        Rc::new(Registrar {
            gate,
            policy: Rc::new(OnceCell::new()),
            pid0: InvocationOrigin::new(),
            guard: EpochGuard {
                issued_seq: 0,
                receiver: rx,
            },
            runtime: super::super::tests::test_runtime_inputs(crate::ipfs::HttpClient::new(
                "http://127.0.0.1:1".into(),
            ))
            .await,
            registry: OutboundRegistry::default(),
            ceiling,
        })
    }

    #[tokio::test]
    async fn policy_binding_applies_only_to_the_selected_watch_and_epoch() {
        for mode in [
            "selected",
            "different watch",
            "replacement",
            "disjoint ceiling",
        ] {
            let (_tx, rx) = watch::channel(Epoch::zero());
            let (_other_tx, other) = watch::channel(Epoch::zero());
            let mut server =
                registrar(rx.clone(), ExecutionCeiling::general(Default::default())).await;
            let issued = EpochGuard {
                receiver: if mode == "different watch" { other } else { rx },
                issued_seq: u64::from(mode == "replacement"),
            };
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let observed = calls.clone();
            let runtime = &mut Rc::get_mut(&mut server).unwrap().runtime;
            *runtime = runtime.clone().with_policy_binding(
                issued,
                ExecutionCeiling::images(
                    [cell::routing_key::derive(b"allowed")],
                    Default::default(),
                ),
                move |_, policy| {
                    observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    policy
                },
            );
            let client: registrar::Client = capnp_rpc::new_client_from_rc(server.clone());
            let mut request = client.install_request();
            request
                .hook
                .set_invocation_origin(server.pid0.clone())
                .unwrap();
            let policy = Rc::new(Policy::default());
            policy.proceed.notify_one();
            request
                .get()
                .set_policy(capnp_rpc::new_client_from_rc(policy));
            if mode == "disjoint ceiling" {
                request
                    .get()
                    .init_execution()
                    .init_direct()
                    .init_wasm()
                    .init_only(1)
                    .set(0, &cell::routing_key::derive(b"other").to_bytes());
            } else {
                general(request.get().init_execution());
            }
            request.send().promise.await.unwrap();
            let registration = server.policy.get().unwrap();
            let paired = matches!(mode, "selected" | "disjoint ceiling");
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::Relaxed),
                usize::from(paired)
            );
            if mode == "disjoint ceiling" {
                assert!(registration.issuer.is_none());
                continue;
            }
            let attempt = registration.issuer.as_ref().unwrap().begin().unwrap();
            assert_eq!(
                {
                    let mut req = attempt.issuer.runtime_request();
                    req.get().init_scope().init_wasm().set_any(());
                    req
                }
                .send()
                .promise
                .await
                .is_err(),
                paired
            );
            let mut exec = attempt.issuer.executor_request();
            exec.get().init_executable().set_bytecode(b"other");
            assert_eq!(exec.send().promise.await.is_err(), paired);
        }
    }

    #[tokio::test]
    async fn registration_enforces_execution_ceiling() {
        let allowed = cell::routing_key::derive(b"allowed");
        for mode in [
            "omitted",
            "disabled",
            "invalid-empty",
            "disjoint",
            "general",
            "invalid-cid",
            "invalid-fuel",
        ] {
            let (tx, rx) = watch::channel(Epoch::zero());
            let host = ExecutionCeiling::images([allowed], Default::default());
            let server = registrar(rx, host).await;
            let client: registrar::Client = capnp_rpc::new_client_from_rc(server.clone());
            let mut request = client.install_request();
            request
                .hook
                .set_invocation_origin(server.pid0.clone())
                .unwrap();
            let policy = Rc::new(Policy::default());
            request
                .get()
                .set_policy(capnp_rpc::new_client_from_rc(policy.clone()));
            match mode {
                "omitted" => {}
                "disabled" => {
                    request.get().init_execution();
                }
                "invalid-empty" => {
                    request
                        .get()
                        .init_execution()
                        .init_direct()
                        .init_wasm()
                        .init_only(0);
                }
                "disjoint" => request
                    .get()
                    .init_execution()
                    .init_direct()
                    .init_wasm()
                    .init_only(1)
                    .set(0, &cell::routing_key::derive(b"other").to_bytes()),
                "general" => general(request.get().init_execution()),
                "invalid-cid" => request
                    .get()
                    .init_execution()
                    .init_direct()
                    .init_wasm()
                    .init_only(1)
                    .set(0, b"bad"),
                "invalid-fuel" => request
                    .get()
                    .init_execution()
                    .get_limits()
                    .unwrap()
                    .get_wasm()
                    .unwrap()
                    .init_per_interval()
                    .set_restrict_to(0),
                _ => unreachable!(),
            }
            let mut pending = request.send().promise;
            tokio::select! {
                _ = policy.entered.notified() => assert!(!mode.starts_with("invalid")),
                result = &mut pending => {
                    let error = result.err().unwrap().to_string();
                    match mode {
                        "invalid-empty" => assert!(error.contains("execution outside grant")),
                        "invalid-cid" => assert!(error.contains("invalid executable CID")),
                        "invalid-fuel" => assert!(error.contains("perInterval must be positive")),
                        _ => panic!("unexpected error: {error}"),
                    }
                    assert!(server.policy.get().is_none());
                    assert_eq!(server.gate.kernel_ready(), Err(KernelReadyError::MissingPolicy));
                    continue;
                }
            }
            assert!(server.policy.get().is_none());
            policy.proceed.notify_one();
            pending.await.unwrap();
            let installed = server.policy.get().unwrap();
            assert!(!server.gate.is_ready());
            server.gate.kernel_ready().unwrap();
            assert_eq!(installed.issuer.is_some(), mode == "general");
            if let Some(issuer) = &installed.issuer {
                let attempt = issuer.begin().unwrap();
                assert!({
                    let mut req = attempt.issuer.runtime_request();
                    req.get().init_scope().init_wasm().set_any(());
                    req
                }
                .send()
                .promise
                .await
                .is_err());
                let mut image = attempt.issuer.executor_request();
                image.get().init_executable().set_bytecode(b"allowed");
                image.send().promise.await.unwrap();
                tx.send_modify(|epoch| epoch.seq += 1);
                assert!(issuer.begin().is_err());
            }
        }
    }

    #[tokio::test]
    async fn only_pid0_can_install_and_only_during_current_initialization() {
        for stop in ["replace", "cancel", "initialize"] {
            let (tx, rx) = watch::channel(Epoch::zero());
            let server = registrar(rx, ExecutionCeiling::general(Default::default())).await;
            let gate = &server.gate;
            let slot = &server.policy;
            let pid0 = server.pid0.clone();
            let client: registrar::Client = capnp_rpc::new_client_from_rc(server.clone());
            let install = |origin| {
                let mut request = client.install_request();
                request.hook.set_invocation_origin(origin).unwrap();
                request
            };
            let absent = client.install_request().send().promise.await.err().unwrap();
            assert!(absent.to_string().contains("requires PID0"));
            let denied = install(InvocationOrigin::new())
                .send()
                .promise
                .await
                .err()
                .unwrap();
            assert!(denied.to_string().contains("requires PID0"));
            let missing = install(pid0.clone()).send().promise.await.err().unwrap();
            assert!(missing.to_string().contains("missing policy"));

            let policy = Rc::new(Policy::default());
            let mut request = install(pid0);
            general(request.get().init_execution());
            request
                .get()
                .set_policy(capnp_rpc::new_client_from_rc(policy.clone()));
            let mut pending = request.send().promise;
            tokio::select! {
                _ = policy.entered.notified() => {}
                _ = &mut pending => panic!("registration skipped the readiness call"),
            }
            assert!(slot.get().is_none());
            let expected = match stop {
                "replace" => {
                    tx.send_modify(|epoch| epoch.seq += 1);
                    "stale registration"
                }
                "cancel" => {
                    gate.clear();
                    gate.bind_generation(0);
                    assert_eq!(
                        gate.begin_registration(),
                        Err(KernelReadyError::RegistrationClosed)
                    );
                    assert_eq!(gate.kernel_ready(), Err(KernelReadyError::NotBound));
                    "registration closed"
                }
                _ => {
                    assert_eq!(gate.kernel_ready(), Err(KernelReadyError::MissingPolicy));
                    "registration closed"
                }
            };
            policy.proceed.notify_one();
            let error = pending.await.err().unwrap();
            assert!(error.to_string().contains(expected), "{error}");
            assert!(slot.get().is_none());
            assert!(!gate.is_ready());
        }
    }
    #[cfg(native_pull)]
    #[tokio::test]
    async fn container_pull_requires_host_and_pid0_opt_in() {
        for (host, requested) in [(true, false), (false, true), (true, true)] {
            let (tx, rx) = watch::channel(Epoch::zero());
            let mut server = registrar(rx, ExecutionCeiling::general(Default::default())).await;
            if host {
                let runtime = &mut Rc::get_mut(&mut server).unwrap().runtime;
                *runtime =
                    runtime
                        .clone()
                        .with_container_pull(crate::container_pull::Settings::new(
                            None,
                            "docker.io".to_owned(),
                            None,
                        ));
            }
            let client: registrar::Client = capnp_rpc::new_client_from_rc(server.clone());
            let mut request = client.install_request();
            request
                .hook
                .set_invocation_origin(server.pid0.clone())
                .unwrap();
            let policy = Rc::new(Policy::default());
            policy.proceed.notify_one();
            request
                .get()
                .set_policy(capnp_rpc::new_client_from_rc(policy));
            if requested {
                let mut scope = request.get().init_execution().init_runtime();
                scope.set_acquire_containers(true);
                scope.init_containers().set_any(());
            }
            let result = request.send().promise.await;
            if requested && !host {
                assert!(result.is_err());
                assert!(server.policy.get().is_none());
                continue;
            }
            result.unwrap();
            let registration = server.policy.get().unwrap();
            assert_eq!(registration.issuer.is_some(), host && requested);
            if let Some(issuer) = &registration.issuer {
                let attempt = issuer.begin().unwrap();
                assert!(attempt.acquire_containers && attempt.container_runtime);
                assert_eq!(attempt.wasm_runtime, None);
                tx.send_modify(|epoch| epoch.seq += 1);
                assert!(issuer.begin().is_err());
            }
        }
    }
}
