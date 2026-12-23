//! VatListener capability: publish capability services over Cap'n Proto RPC.
//!
//! Authenticated publication shares the caller's application capability and
//! compiled auth policy across the service, but creates a fresh single-use
//! Terminal for every inbound libp2p stream. Each stream gets an independent
//! challenge, login deadline, authenticated principal, and issued session.
//!
//! `serveRaw` is the explicit unauthenticated escape hatch. In both modes the
//! protocol name is a locator only; it never authorizes a recipient.

use std::{sync::Arc, time::Duration};

use crate::managed_rpc::ManagedRpcSystem as RpcSystem;
use auth::SigningDomain;
use authority::{auth_capnp, EpochGuard, KeyMethodAuthorization, TerminalServer};
use capnp::capability::Promise;
use capnp_rpc::pry;
use capnp_rpc::rpc_twoparty_capnp::Side;
use capnp_rpc::twoparty::VatNetwork;
use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use futures::StreamExt;
use tracing::Instrument;

use crate::connection_budget::{VatBudget, VatPermit};
use crate::observability::EventCode;

use crate::{inbound_connection_budget, terminal_login_timeout, ConnectionBudget};
use authority::system_capnp;

/// The guard and capability selected by the listener at publication.
struct VatRegistration<T> {
    guard: EpochGuard,
    bootstrap: T,
}

impl<T: Clone> VatRegistration<T> {
    fn admit(&self) -> Result<T, capnp::Error> {
        self.guard.check()?;
        Ok(self.bootstrap.clone())
    }
}

impl VatRegistration<auth_capnp::opaque_session::Client> {
    fn admit_terminal(
        &self,
        authorization: &KeyMethodAuthorization,
        granted: tokio::sync::oneshot::Sender<()>,
    ) -> Result<auth_capnp::terminal::Client<auth_capnp::opaque_session::Owned>, capnp::Error> {
        let session = self.admit()?;
        let terminal = TerminalServer::with_policy(
            Box::new(authorization.clone()),
            session,
            SigningDomain::terminal_membrane(),
            self.guard.receiver.clone(),
        )
        .bound_to_epoch(self.guard.issued_seq)
        .single_use()
        .with_grant_notifier(granted);
        Ok(capnp_rpc::new_client(terminal))
    }
}

pub struct VatListenerImpl {
    stream_control: libp2p_stream::Control,
    guard: EpochGuard,
    budget: VatBudget,
    login_timeout: Duration,
    command_gate: Option<Arc<authority::KernelReadyGate>>,
}

impl crate::NetworkState {
    pub(crate) fn vat_listener(
        &self,
        stream_control: libp2p_stream::Control,
        guard: EpochGuard,
    ) -> VatListenerImpl {
        VatListenerImpl::new_with_budget(stream_control, guard, self.vat_budget.clone())
    }
}

impl VatListenerImpl {
    pub fn new(stream_control: libp2p_stream::Control, guard: EpochGuard) -> Self {
        Self::new_with_budget(
            stream_control,
            guard,
            VatBudget::new(inbound_connection_budget(), 0),
        )
    }

    fn new_with_budget(
        stream_control: libp2p_stream::Control,
        guard: EpochGuard,
        budget: VatBudget,
    ) -> Self {
        Self {
            stream_control,
            guard,
            budget,
            login_timeout: terminal_login_timeout(),
            command_gate: None,
        }
    }

    pub(crate) fn with_command_gate(
        mut self,
        gate: Option<Arc<authority::KernelReadyGate>>,
    ) -> Self {
        self.command_gate = gate;
        self
    }

    pub fn with_budget(mut self, budget: ConnectionBudget) -> Self {
        self.budget = VatBudget::new(budget, 0);
        self
    }

    pub fn with_login_timeout(mut self, timeout: Duration) -> Self {
        self.login_timeout = timeout;
        self
    }
}

#[allow(refining_impl_trait)]
impl system_capnp::vat_listener::Server for VatListenerImpl {
    fn serve_raw(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::vat_listener::ServeRawParams,
        _results: system_capnp::vat_listener::ServeRawResults,
    ) -> Promise<(), capnp::Error> {
        pry!(self.guard.check());

        let params = pry!(params.get());
        let bootstrap_cap = pry!(params
            .get_cap()
            .get_as_capability::<capnp::capability::Client>());
        let protocol = pry!(pry!(params.get_protocol())
            .to_str()
            .map_err(|e| capnp::Error::failed(e.to_string())));
        let protocol_name = protocol.to_string();
        let command_gate = self.command_gate.clone().filter(|_| protocol == "command");
        let stream_protocol = pry!(super::vat_protocol(&protocol_name));

        let mut control = self.stream_control.clone();
        let mut incoming =
            pry!(control
                .accept(stream_protocol.clone())
                .map_err(|e| capnp::Error::failed(format!(
                    "failed to register vat service '{protocol_name}': {e}"
                ))));

        tracing::trace!(
            protocol = %stream_protocol,
            service = %protocol_name,
            "published vat service"
        );

        let mut epoch_rx = self.guard.receiver.clone();
        let registration = VatRegistration {
            guard: self.guard.clone(),
            bootstrap: bootstrap_cap,
        };
        let budget = self.budget.clone();
        tokio::task::spawn_local(async move {
            loop {
                tokio::select! {
                    biased;
                    // Retire the entire backlog before handling a ready stream.
                    // A fixed epoch can have a closed sender.
                    Ok(_) = epoch_rx.wait_for(|epoch| epoch.seq != registration.guard.issued_seq) => break,
                    conn = tokio::task::coop::cooperative(incoming.next()) => {
                        let Some((peer_id, stream)) = conn else {
                            tracing::warn!(event_code = EventCode::RpcListenerStopped as u16, "vat accept loop ended unexpectedly");
                            break;
                        };
                        // PID0 publishes during initialize. A selected policy must
                        // be ready before a command recipient can connect.
                        if command_gate.as_ref().is_some_and(|gate| !gate.is_ready()) {
                            continue;
                        }
                        let connection_id = crate::observability::next_connection_id();
                        let _accept_span = tracing::info_span!(
                            "vat.accept",
                            connection_id,
                            peer = %peer_id,
                            protocol = %stream_protocol,
                            service = %protocol_name,
                        ).entered();
                        tracing::debug!("incoming vat connection");
                        let Some(permit) = budget.try_application() else {
                            continue;
                        };
                        let Ok(cap) = registration.admit() else { break };
                        let protocol = protocol_name.clone();
                        let handle_span = tracing::info_span!(
                            "vat.handle",
                            connection_id,
                            service = protocol.as_str(),
                        );
                        tokio::task::spawn_local(async move {
                            if let Err(e) = serve_raw_connection(cap, stream, &protocol, Some(permit)).await {
                                tracing::error!(
                                    event_code = EventCode::RpcFailed as u16,
                                    error = &e as &dyn std::error::Error,
                                    "vat service connection error"
                                );
                            }
                        }.instrument(handle_span.or_current()));
                    }
                }
            }
        });

        Promise::ok(())
    }

    fn serve_authenticated(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::vat_listener::ServeAuthenticatedParams,
        _results: system_capnp::vat_listener::ServeAuthenticatedResults,
    ) -> Promise<(), capnp::Error> {
        pry!(self.guard.check());

        let params = pry!(params.get());
        let session_cap = pry!(params
            .get_cap()
            .get_as_capability::<capnp::capability::Client>());
        let session = auth_capnp::opaque_session::Client {
            client: session_cap,
        };
        let protocol = pry!(pry!(params.get_protocol())
            .to_str()
            .map_err(|e| capnp::Error::failed(e.to_string())));
        let protocol_name = protocol.to_string();
        let command_gate = self.command_gate.clone().filter(|_| protocol == "command");
        let stream_protocol = pry!(super::vat_protocol(&protocol_name));
        let policy = pry!(params.get_policy());
        let authorization = pry!(KeyMethodAuthorization::from_policy(
            self.guard.receiver.clone(),
            policy
        )
        .map_err(|error| capnp::Error::failed(format!(
            "invalid authenticated VAT policy: {error}"
        ))));

        let mut control = self.stream_control.clone();
        let mut incoming =
            pry!(control
                .accept(stream_protocol.clone())
                .map_err(|e| capnp::Error::failed(format!(
                    "failed to register authenticated vat service '{protocol_name}': {e}"
                ))));

        tracing::trace!(
            protocol = %stream_protocol,
            service = %protocol_name,
            "published authenticated vat service"
        );

        let mut epoch_rx = self.guard.receiver.clone();
        let registration = VatRegistration {
            guard: self.guard.clone(),
            bootstrap: session,
        };
        let budget = self.budget.clone();
        let login_timeout = self.login_timeout;
        tokio::task::spawn_local(async move {
            loop {
                tokio::select! {
                    biased;
                    // Retire the entire backlog before handling a ready stream.
                    // A fixed epoch can have a closed sender.
                    Ok(_) = epoch_rx.wait_for(|epoch| epoch.seq != registration.guard.issued_seq) => break,
                    conn = tokio::task::coop::cooperative(incoming.next_with_arrival()) => {
                        let Some((peer_id, stream, arrived)) = conn else {
                            tracing::warn!(event_code = EventCode::RpcListenerStopped as u16, "authenticated vat accept loop ended unexpectedly");
                            break;
                        };
                        // PID0 publishes during initialize. A selected policy must
                        // be ready before a command recipient can connect.
                        if command_gate.as_ref().is_some_and(|gate| !gate.is_ready()) {
                            continue;
                        }
                        let connection_id = crate::observability::next_connection_id();
                        let _accept_span = tracing::info_span!(
                            "vat.authenticated.accept",
                            connection_id,
                            peer = %peer_id,
                            protocol = %stream_protocol,
                            service = %protocol_name,
                        ).entered();
                        let Some(deadline) = login_deadline(arrived, login_timeout) else {
                            continue;
                        };
                        let Some(permit) = budget.try_application() else {
                            continue;
                        };

                        let (granted_tx, granted_rx) = tokio::sync::oneshot::channel();
                        let Ok(terminal) = registration.admit_terminal(&authorization, granted_tx) else {
                            break;
                        };
                        let protocol = protocol_name.clone();
                        let handle_span = tracing::info_span!(
                            "vat.authenticated.handle",
                            connection_id,
                            service = protocol.as_str(),
                        );
                        tokio::task::spawn_local(async move {
                            match handle_authenticated_vat_connection(
                                terminal.client,
                                server_network(stream),
                                &protocol,
                                granted_rx,
                                deadline,
                                permit,
                                std::future::pending(),
                            )
                            .await
                            {
                                AuthenticatedConnectionOutcome::Authenticated => {}
                                AuthenticatedConnectionOutcome::ConnectionClosed => {
                                    tracing::debug!("authenticated vat peer disconnected");
                                }
                                AuthenticatedConnectionOutcome::LoginTimedOut => {
                                    tracing::warn!(
                                        event_code = EventCode::RpcLoginTimedOut as u16,
                                        "closing authenticated vat connection: login deadline expired"
                                    );
                                }
                            }
                        }.instrument(handle_span.or_current()));
                    }
                }
            }
        });

        Promise::ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthenticatedConnectionOutcome {
    Authenticated,
    ConnectionClosed,
    LoginTimedOut,
}

/// Queue residence counts against the configured login deadline. Start the
/// remaining timer before spawning any work or acquiring a live permit.
pub(crate) fn login_deadline(
    arrived: std::time::Instant,
    timeout: Duration,
) -> Option<tokio::time::Sleep> {
    let remaining = timeout.saturating_sub(arrived.elapsed());
    if remaining.is_zero() {
        tracing::warn!(
            event_code = EventCode::RpcLoginTimedOut as u16,
            "closing pending connection after login deadline"
        );
        return None;
    }
    Some(tokio::time::sleep(remaining))
}

pub(crate) fn server_network(
    stream: impl AsyncRead + AsyncWrite + 'static,
) -> Box<dyn capnp_rpc::VatNetwork<Side>> {
    let (reader, writer) = Box::pin(stream).split();
    Box::new(VatNetwork::new(
        reader,
        writer,
        Side::Server,
        Default::default(),
    ))
}

pub(crate) async fn handle_authenticated_vat_connection(
    bootstrap_cap: capnp::capability::Client,
    network: Box<dyn capnp_rpc::VatNetwork<Side>>,
    protocol: &str,
    mut granted_rx: tokio::sync::oneshot::Receiver<()>,
    deadline: tokio::time::Sleep,
    permit: VatPermit,
    shutdown: impl std::future::Future<Output = ()>,
) -> AuthenticatedConnectionOutcome {
    let rpc_system = RpcSystem::new(network, Some(bootstrap_cap));
    let mut rpc_system =
        crate::managed_rpc::ManagedRpc::spawn_with_permit(rpc_system, Some(permit));
    tokio::pin!(deadline, shutdown);

    let mut granted = false;
    let outcome = loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break AuthenticatedConnectionOutcome::ConnectionClosed,
            result = &mut granted_rx, if !granted => {
                if result.is_err() {
                    break AuthenticatedConnectionOutcome::ConnectionClosed;
                }
                granted = true;
            }
            _ = &mut deadline, if !granted => break AuthenticatedConnectionOutcome::LoginTimedOut,
            _ = &mut rpc_system => {
                if granted {
                    return AuthenticatedConnectionOutcome::Authenticated;
                }
                tracing::debug!(protocol, "authenticated vat peer disconnected before login");
                return AuthenticatedConnectionOutcome::ConnectionClosed;
            }
        }
    };
    granted_rx.close();
    let _ = rpc_system.shutdown_and_join().await;
    outcome
}

/// Bootstrap one remote peer with a persistent capability.
///
/// Generic over stream type for testability.
pub async fn handle_vat_connection_serve(
    bootstrap_cap: capnp::capability::Client,
    stream: impl AsyncRead + AsyncWrite + 'static,
    protocol: &str,
) -> Result<(), capnp::Error> {
    serve_raw_connection(bootstrap_cap, stream, protocol, None).await
}

async fn serve_raw_connection(
    bootstrap_cap: capnp::capability::Client,
    stream: impl AsyncRead + AsyncWrite + 'static,
    protocol: &str,
    permit: Option<VatPermit>,
) -> Result<(), capnp::Error> {
    let peer_rpc = RpcSystem::new(server_network(stream), Some(bootstrap_cap));
    let _ = crate::managed_rpc::ManagedRpc::spawn_with_permit(peer_rpc, permit).await;
    tracing::debug!(protocol, "vat peer disconnected");

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use authority::Epoch;
    use tokio::sync::{oneshot, watch};
    use tokio_util::compat::TokioAsyncReadCompatExt;

    #[tokio::test]
    async fn cancelling_raw_supervisor_keeps_both_charges_until_driver_exit() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let scope = crate::local_tasks::LocalTaskScope::enter();
                let budget = VatBudget::new(ConnectionBudget::new(3).unwrap(), 2);
                let guard = EpochGuard::fixed(Epoch::zero());
                let bootstrap = authority::membrane_client(guard.receiver, b"test-peer");
                let (server, peer) = tokio::io::duplex(64);
                let mut supervisor = Box::pin(serve_raw_connection(
                    bootstrap.client,
                    server.compat(),
                    "raw",
                    Some(budget.try_application().unwrap()),
                ));
                // Drop the supervisor before the local worker gets its first poll.
                assert!(futures::poll!(&mut supervisor).is_pending());
                drop(supervisor);
                assert_eq!(budget.usage(), (1, 1));
                assert!(budget.try_application().is_none());
                drop(peer);
                scope.shutdown();
                tokio::time::timeout(Duration::from_secs(5), scope.wait())
                    .await
                    .unwrap();
                assert_eq!(budget.usage(), (0, 0));
            })
            .await;
    }

    #[tokio::test]
    async fn queue_residence_consumes_login_time_before_live_admission() {
        let start = std::time::Instant::now();
        let elapsed = Duration::from_secs(2);
        let arrived = start - elapsed;
        assert!(login_deadline(arrived, elapsed).is_none());
        let timeout = Duration::from_secs(10);
        let deadline = login_deadline(arrived, timeout).unwrap().deadline();
        assert!(deadline <= tokio::time::Instant::now() + (timeout - elapsed));
    }

    #[tokio::test]
    async fn admission_uses_the_registration_epoch() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (tx, rx) = watch::channel(Epoch::zero());
                let guard = EpochGuard {
                    issued_seq: 0,
                    receiver: rx.clone(),
                };
                // The application's own capability remains valid across registration retirement.
                let fixed = EpochGuard::fixed(Epoch::zero());
                let bootstrap = authority::membrane_client(fixed.receiver.clone(), b"test-peer");
                let raw = VatRegistration {
                    guard: guard.clone(),
                    bootstrap: bootstrap.clone(),
                };
                let admitted = raw.admit().unwrap();
                let authenticated = VatRegistration {
                    guard,
                    bootstrap: auth_capnp::opaque_session::Client {
                        client: bootstrap.client,
                    },
                };
                let (key, signer) = crate::graft::terminal_test_signer(fixed);
                let policy =
                    KeyMethodAuthorization::new(rx, [(key, "fixture".into(), Default::default())]);
                let (granted, confirmed) = oneshot::channel();
                let terminal = authenticated.admit_terminal(&policy, granted).unwrap();
                let mut login = terminal.login_request();
                login.get().set_signer(signer.clone());
                let reply = login.send().promise.await.unwrap();
                assert_eq!(
                    reply.get().unwrap().get_status().unwrap(),
                    auth_capnp::LoginStatus::Granted
                );
                reply.get().unwrap().get_session().unwrap();
                confirmed.await.unwrap();

                let (granted, mut pending) = oneshot::channel();
                let delayed = authenticated.admit_terminal(&policy, granted).unwrap();
                tx.send_modify(|epoch| epoch.seq += 1);

                assert!(raw.admit().is_err());
                assert!(authenticated
                    .admit_terminal(&policy, oneshot::channel().0)
                    .is_err());
                let mut login = delayed.login_request();
                login.get().set_signer(signer);
                let reply = login.send().promise.await.unwrap();
                assert_eq!(
                    reply.get().unwrap().get_status().unwrap(),
                    auth_capnp::LoginStatus::StaleEpoch
                );
                assert!(!reply.get().unwrap().has_session());
                assert_eq!(pending.try_recv(), Err(oneshot::error::TryRecvError::Empty));
                admitted.graft_request().send().promise.await.unwrap();
            })
            .await;
    }

    #[tokio::test]
    async fn committed_login_wins_a_deadline_tie() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_epoch_tx, epoch_rx) = watch::channel(Epoch {
                    seq: 1,
                    head: vec![1],
                    root: None,
                });
                let bootstrap = authority::membrane_client(epoch_rx, b"test-peer");
                let (server_stream, peer_stream) = tokio::io::duplex(64);
                let (granted_tx, granted_rx) = oneshot::channel();
                granted_tx.send(()).expect("pre-commit grant signal");
                drop(peer_stream);

                let outcome = handle_authenticated_vat_connection(
                    bootstrap.client,
                    server_network(server_stream.compat()),
                    "deadline-tie",
                    granted_rx,
                    tokio::time::sleep(Duration::ZERO),
                    VatBudget::new(ConnectionBudget::new(1).unwrap(), 0)
                        .try_application()
                        .unwrap(),
                    std::future::pending(),
                )
                .await;

                assert_eq!(
                    outcome,
                    AuthenticatedConnectionOutcome::Authenticated,
                    "a synchronously observable grant must win over an expiring deadline"
                );
            })
            .await;
    }
}

#[cfg(test)]
mod replacement_tests;
