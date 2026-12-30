//! The authenticated designation for listener targets comes from Host
//! construction. A typed capability slot alone has no generation evidence.
use authority::system_capnp::executor;
use std::{cell::RefCell, rc::Rc};

// Include cold pipelined loads. A never-settled remote promise must not
// retain a pending registration until the next deployment epoch.
const TARGET_RESOLUTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

thread_local! {
    static WASM: RefCell<membrane::LocalServers<executor::Client>> = RefCell::default();
}

/// Register a trusted local Wasm server built against this execution schema.
/// Never use an opaque forwarding server to certify a foreign capability.
pub fn wasm_executor<S: executor::Server + 'static>(server: S) -> executor::Client {
    wasm_executor_from_rc(Rc::new(server))
}

pub fn wasm_executor_from_rc<S: executor::Server + 'static>(server: Rc<S>) -> executor::Client {
    WASM.with(|set| set.borrow_mut().new_client(server))
}

pub(crate) async fn listener_target(
    target: executor::Client,
    guard: &authority::EpochGuard,
) -> capnp::Result<executor::Client> {
    let mut epoch = guard.receiver.clone();
    let target = tokio::select! {
        biased;
        Ok(_) = epoch.wait_for(|e| e.seq != guard.issued_seq) => return Err(authority::stale_epoch_error("listener expired")),
        target = tokio::time::timeout(TARGET_RESOLUTION_TIMEOUT, capnp::capability::get_resolved_cap(target)) => {
            target.map_err(|_| capnp::Error::failed("listener Executor resolution timed out".into()))?
        },
    };
    guard.check()?;
    if !WASM.with(|set| set.borrow().contains(&target)) {
        return Err(capnp::Error::failed("unpaired listener Executor".into()));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use authority::{
        system_capnp::{http_listener, membrane as bootstrap, stream_listener},
        Epoch, EpochGuard,
    };
    use capnp::capability::FromClientHook;
    use capnp::traits::HasTypeId;
    use membrane::{membrane_with_guarded_handoff, Allowlist};
    use tokio::sync::watch;

    struct Target;
    impl executor::Server for Target {}
    struct Bootstrap;
    impl bootstrap::Server for Bootstrap {}

    #[tokio::test]
    async fn stale_or_unpaired_targets_do_not_reserve_stream_or_http_routes() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let guard = EpochGuard::fixed(Epoch::zero());
                let behaviour = libp2p_stream::Behaviour::new();
                let stream: stream_listener::Client =
                    capnp_rpc::new_client(crate::stream_listener::StreamListenerImpl::new(
                        behaviour.new_control(),
                        guard.clone(),
                    ));
                let registry = crate::dispatch::new_registry();
                let http: http_listener::Client = capnp_rpc::new_client(
                    crate::http_listener::HttpListenerImpl::new(guard.clone(), registry.clone()),
                );
                let child: bootstrap::Client = capnp_rpc::new_client(Bootstrap);
                let listen = |executor| {
                    let mut request = stream.listen_request();
                    request.get().set_executor(executor);
                    request.get().set_protocol("paired");
                    request.get().set_membrane(child.clone());
                    request.send().promise
                };
                for target in [
                    child.clone().cast_to::<executor::Client>(),
                    capnp_rpc::new_client(Target),
                    capnp_rpc::new_future_client(async {
                        Err(capnp::Error::failed("broken".into()))
                    }),
                ] {
                    let mut request = http.listen_request();
                    request.get().set_executor(target.clone());
                    request.get().set_prefix("/unpaired");
                    request.get().set_membrane(child.clone());
                    let err = request.send().promise.await.err().unwrap();
                    assert!(err.to_string().contains("unpaired listener"));
                    assert!(registry.read().unwrap().is_empty());
                    assert!(listen(target).await.is_err());
                }
                let target = membrane_with_guarded_handoff(
                    wasm_executor(Target),
                    Rc::new(Allowlist::new().allow(executor::Client::TYPE_ID, 0)),
                );
                let target = listener_target(
                    capnp_rpc::new_future_client(async move { Ok(target) }),
                    &guard,
                )
                .await
                .unwrap();
                let error = target
                    .executable_cid_request()
                    .send()
                    .promise
                    .await
                    .err()
                    .unwrap();
                assert_eq!(
                    membrane::denied_method_key(&error),
                    Some((executor::Client::TYPE_ID, 1))
                );
                listen(target).await.unwrap();
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn pending_target_cannot_hold_registration_indefinitely() {
        let guard = EpochGuard::fixed(Epoch::zero());
        let target = capnp_rpc::new_future_client(std::future::pending());
        let mut check = Box::pin(listener_target(target, &guard));
        assert!(futures::poll!(&mut check).is_pending());
        tokio::time::advance(TARGET_RESOLUTION_TIMEOUT).await;
        assert!(check.await.err().unwrap().to_string().contains("timed out"));
    }

    #[tokio::test]
    async fn retirement_cancels_pending_target_resolution() {
        let (tx, receiver) = watch::channel(Epoch::zero());
        let guard = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let unresolved = capnp_rpc::new_future_client(std::future::pending());
        let mut check = Box::pin(listener_target(unresolved, &guard));
        assert!(futures::poll!(&mut check).is_pending());
        tx.send_modify(|e| e.seq += 1);
        assert!(check.await.is_err());
    }
}
