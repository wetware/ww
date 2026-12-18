//! PID0's private one-shot policy installation capability.
use std::{cell::OnceCell, rc::Rc, sync::Arc};

use authority::{system_capnp::auth_policy, KernelReadyError, KernelReadyGate};

use crate::registration_capnp::registrar;

struct Registrar {
    gate: Arc<KernelReadyGate>,
    policy: Rc<OnceCell<auth_policy::Client>>,
}

pub(super) fn root_export(
    gate: Arc<KernelReadyGate>,
    policy: Rc<OnceCell<auth_policy::Client>>,
) -> capnp::Result<rpc::NamedCapabilities> {
    let client: registrar::Client = capnp_rpc::new_client(Registrar { gate, policy });
    rpc::NamedCapabilities::try_from_pairs([("auth.register", client.client)])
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
        let params = params.get()?;
        if !params.has_policy() {
            return Err(capnp::Error::failed("missing policy".into()));
        }
        let policy = params.get_policy()?;
        self.gate.begin_registration().map_err(rejected)?;
        // PID0's initialize deadline bounds this round trip. No watch borrow
        // or gate lock crosses the await. A racing commit or retirement wins.
        policy.ready_request().send().promise.await?;
        self.gate
            .register_policy(
                &self.policy,
                auth_policy::Client {
                    client: policy.client,
                },
            )
            .map_err(rejected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registration_capnp::policy_service;
    use authority::Epoch;
    use tokio::sync::{watch, Notify};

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

    #[tokio::test]
    async fn handshake_cannot_publish_after_initialize_or_replacement() {
        for replace in [false, true] {
            let (tx, rx) = watch::channel(Epoch::zero());
            let gate = Arc::new(KernelReadyGate::new(rx).for_generation(0, true));
            gate.bind_generation(0);
            let slot = Rc::new(OnceCell::new());
            let client: registrar::Client = capnp_rpc::new_client(Registrar {
                gate: gate.clone(),
                policy: slot.clone(),
            });
            let missing = client.install_request().send().promise.await.err().unwrap();
            assert!(missing.to_string().contains("missing policy"));

            let policy = Rc::new(Policy::default());
            let mut request = client.install_request();
            request
                .get()
                .set_policy(capnp_rpc::new_client_from_rc(policy.clone()));
            let mut pending = request.send().promise;
            tokio::select! {
                _ = policy.entered.notified() => {}
                _ = &mut pending => panic!("registration skipped the readiness call"),
            }
            assert!(slot.get().is_none());
            let expected = if replace {
                tx.send_modify(|epoch| epoch.seq += 1);
                "stale registration"
            } else {
                assert_eq!(gate.kernel_ready(), Err(KernelReadyError::MissingPolicy));
                "registration closed"
            };
            policy.proceed.notify_one();
            let error = pending.await.err().unwrap();
            assert!(error.to_string().contains(expected), "{error}");
            assert!(slot.get().is_none());
            assert!(!gate.is_ready());
        }
    }
}
