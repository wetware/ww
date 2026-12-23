//! Host-owned user Terminal for one PID0 generation.

mod connection;

use std::{cell::OnceCell, rc::Rc, sync::Arc};

use authority::{
    auth_capnp::terminal, system_capnp::membrane, EpochGuard, KernelReadyGate, RegisteredPolicy,
    TerminalServer,
};
use futures::{stream::FuturesUnordered, StreamExt};
use libp2p::{PeerId, StreamProtocol};
use tokio::task::{JoinError, JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{
    observability::EventCode,
    vat_listener::{
        handle_authenticated_vat_connection, login_deadline, AuthenticatedConnectionOutcome,
    },
};

/// Outside both service namespaces so a Cell cannot publish this endpoint.
pub use authority::USER_TERMINAL_PROTOCOL as PROTOCOL;

/// Negotiate only the reserved user service on the pinned Host. A failed
/// negotiation must stop login before the client presents a signer.
pub async fn open(
    control: &mut libp2p_stream::Control,
    peer: PeerId,
) -> Result<libp2p::Stream, libp2p_stream::OpenStreamError> {
    control
        .open_stream(peer, StreamProtocol::new(PROTOCOL))
        .await
}

/// Dropping this owner stops admission and requests disconnect of all sessions.
#[must_use]
pub struct UserTerminal {
    stop: CancellationToken,
    worker: JoinHandle<()>,
}

impl UserTerminal {
    /// Wait for protocol release and teardown of admitted connections.
    pub async fn shutdown(mut self) -> Result<(), JoinError> {
        self.stop.cancel();
        (&mut self.worker).await
    }
}

impl Drop for UserTerminal {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl crate::NetworkState {
    /// Reserve the protocol before PID0 can commit readiness. Each stream
    /// requires both the committed generation and its registered policy.
    pub fn bind_user_terminal(
        &self,
        mut control: libp2p_stream::Control,
        guard: EpochGuard,
        ready: Arc<KernelReadyGate>,
        policy: Rc<OnceCell<RegisteredPolicy>>,
    ) -> capnp::Result<UserTerminal> {
        guard.check()?;
        if !self.vat_budget.has_reserve() {
            return Err(capnp::Error::failed(
                "user Terminal requires WW_MAX_INBOUND_RPC_CONNECTIONS >= 2 to retain an application VAT permit".into()
            ));
        }
        // Never derive the verifier from the remote stream peer, the policy
        // or a credential. Fail before publishing an unusable listener.
        let host = PeerId::from_bytes(self.local_peer_id())
            .map_err(|_| capnp::Error::failed("invalid local user Terminal PeerID".into()))?;
        let mut incoming = control
            .accept_reserved(StreamProtocol::new(PROTOCOL))
            .map_err(|e| capnp::Error::failed(format!("failed to bind user Terminal: {e}")))?;
        let budget = self.vat_budget.clone();
        let login_timeout = crate::terminal_login_timeout();
        let stop = crate::local_tasks::shutdown_token();
        let shutdown = stop.clone();
        let listener = async move {
            let mut epochs = guard.receiver.clone();
            let mut connections = FuturesUnordered::new();
            loop {
                let stream = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    // A fixed epoch has no sender. Closure alone does not revoke it.
                    Ok(_) = epochs.wait_for(|epoch| epoch.seq != guard.issued_seq) => break,
                    Some(outcome) = connections.next(), if !connections.is_empty() => {
                        if outcome == AuthenticatedConnectionOutcome::LoginTimedOut {
                            tracing::warn!(event_code = EventCode::RpcLoginTimedOut as u16,
                                "closing user Terminal connection: login deadline expired");
                        }
                        continue;
                    }
                    stream = tokio::task::coop::cooperative(incoming.next_with_arrival()) => stream,
                };
                let Some((_, stream, arrived)) = stream else {
                    break;
                };
                let Some(policy) = policy.get() else { continue };
                if !ready.is_ready() || guard.check().is_err() {
                    continue;
                }
                let Some(deadline) = login_deadline(arrived, login_timeout) else {
                    continue;
                };
                let Some(permit) = budget.try_terminal() else {
                    continue;
                };
                let (granted, login) = tokio::sync::oneshot::channel();
                let closed = shutdown.child_token();
                let stop_connection = closed.clone().cancelled_owned();
                let network = connection::LoginNetwork::wrap(stream, closed.clone());
                let terminal: terminal::Client<membrane::Owned> = capnp_rpc::new_client(
                    TerminalServer::with_registered_policy(host, guard.clone(), policy.clone())
                        .with_user_admission(
                            ready.clone(),
                            deadline.deadline(),
                            move || closed.is_cancelled(),
                            granted,
                        ),
                );
                connections.push(handle_authenticated_vat_connection(
                    terminal.client,
                    network,
                    PROTOCOL,
                    login,
                    deadline,
                    permit,
                    stop_connection,
                ));
            }
            drop(incoming);
            shutdown.cancel();
            while connections.next().await.is_some() {}
        };
        let worker = tokio::task::spawn_local(crate::local_tasks::track(listener));
        Ok(UserTerminal { stop, worker })
    }
}
