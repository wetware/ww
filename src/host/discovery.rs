//! Production `CandidateSink` admission and stock libp2p discovery dialing.
//!
//! Discovery remains interface-scoped for candidate provenance and generation
//! retirement. The selected peer's transport addresses are handed to one
//! stock libp2p dial, where SmartDial ranks QUIC first with staggered TCP
//! fallback and OS routing selects the outbound interface.

use std::{net::SocketAddrV4, rc::Rc, sync::Arc};

use anyhow::{ensure, Result};
use authority::{
    discovery_capnp::{candidate_sink, Transport},
    discovery_types::MAX_CANDIDATES,
};
use libp2p::{
    multiaddr::Protocol,
    swarm::{dial_opts::DialOpts, ConnectionId, DialError},
    Multiaddr, PeerId,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{interfaces::Generation, streams, Net};

mod runtime;
pub use runtime::{
    discovery_component_present, parse_endpoint, HostDiscovery, HostDiscoveryActivation,
    HostDiscoveryConfig, DEFAULT_DISCOVERY_ENDPOINT, DISCOVERY_DATAGRAM_LIMITS,
    MAX_INTERFACE_ASSIGNMENTS, MAX_INTERFACE_OWNERS, MAX_PUBLISHED_INTERFACES,
};

/// One bounded queue and pending budget cover discovery attempt submissions.
pub(super) const DISCOVERY_DIAL_QUEUE: usize = streams::MAX_PENDING;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DiscoveryTransport {
    Tcp,
    QuicV1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DiscoveryTarget {
    pub(super) target: SocketAddrV4,
    pub(super) transport: DiscoveryTransport,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum DiscoveryDialError {
    Retired,
    Invalid(String),
    Overloaded(String),
    Failed(String),
}

impl DiscoveryDialError {
    fn into_capnp(self) -> capnp::Error {
        match self {
            Self::Retired => rpc::revoked_error("interface generation retired"),
            Self::Invalid(message) => capnp::Error::failed(message),
            Self::Overloaded(message) => capnp::Error::overloaded(message),
            Self::Failed(message) => capnp::Error::failed(message),
        }
    }
}

pub(super) enum DiscoveryDial {
    Dial {
        peer: PeerId,
        targets: Vec<DiscoveryTarget>,
        generation: CancellationToken,
        reply: oneshot::Sender<std::result::Result<(), DiscoveryDialError>>,
    },
}

/// Cloneable admission handle for one Host's Swarm event loop.
#[derive(Clone)]
pub struct DiscoveryDialer {
    tx: mpsc::Sender<DiscoveryDial>,
}

impl DiscoveryDialer {
    pub(super) fn new(tx: mpsc::Sender<DiscoveryDial>) -> Self {
        Self { tx }
    }

    pub(super) async fn submit(
        &self,
        peer: PeerId,
        targets: Vec<DiscoveryTarget>,
        generation: CancellationToken,
    ) -> std::result::Result<(), DiscoveryDialError> {
        if generation.is_cancelled() {
            return Err(DiscoveryDialError::Retired);
        }
        let canceled = generation.clone();
        let (reply, result) = oneshot::channel();
        let request = DiscoveryDial::Dial {
            peer,
            targets,
            generation,
            reply,
        };
        match self.tx.try_send(request) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                return Err(if canceled.is_cancelled() {
                    DiscoveryDialError::Retired
                } else {
                    DiscoveryDialError::Overloaded("discovery dial queue full".into())
                });
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err(if canceled.is_cancelled() {
                    DiscoveryDialError::Retired
                } else {
                    DiscoveryDialError::Failed("host unavailable".into())
                });
            }
        }
        result
            .await
            .map_err(|_| DiscoveryDialError::Failed("host unavailable".into()))?
    }
}

/// Native `CandidateSink` server for one published interface generation.
pub struct DiscoverySink {
    generation: Arc<Generation>,
    local_peer_id: PeerId,
    dialer: DiscoveryDialer,
}

#[derive(Debug)]
struct Admission {
    peer: PeerId,
    targets: Vec<DiscoveryTarget>,
    generation: CancellationToken,
}

impl DiscoverySink {
    pub fn new(
        generation: Arc<Generation>,
        local_peer_id: PeerId,
        dialer: DiscoveryDialer,
    ) -> Self {
        Self {
            generation,
            local_peer_id,
            dialer,
        }
    }

    fn admission(
        &self,
        proposal: candidate_sink::submit_params::Reader<'_>,
    ) -> capnp::Result<Admission> {
        if !self.generation.is_live() {
            return Err(revoked());
        }
        let peer =
            PeerId::from_bytes(proposal.get_peer_id()?).map_err(|_| invalid("invalid peer id"))?;
        if peer == self.local_peer_id {
            return Err(invalid("self candidate"));
        }
        let candidates = proposal.get_candidates()?;
        let count = candidates.len() as usize;
        if count == 0 || count > MAX_CANDIDATES {
            return Err(invalid("invalid candidate count"));
        }
        let interface = self.generation.interface();
        let mut targets = Vec::with_capacity(count);
        for candidate in candidates.iter() {
            let transport = match candidate.require_transport()? {
                Transport::Tcp => DiscoveryTransport::Tcp,
                Transport::QuicV1 => DiscoveryTransport::QuicV1,
            };
            let destination = candidate.get_destination()?;
            let ip = destination.require_ipv4()?;
            let port = destination.get_port();
            if port == 0 || !interface.on_link(ip) {
                return Err(invalid("ineligible destination"));
            }
            targets.push(DiscoveryTarget {
                target: SocketAddrV4::new(ip, port),
                transport,
            });
        }
        let generation = self.generation.child_token();
        if !self.generation.is_live() || generation.is_cancelled() {
            return Err(revoked());
        }
        Ok(Admission {
            peer,
            targets,
            generation,
        })
    }
}

fn revoked() -> capnp::Error {
    rpc::revoked_error("interface generation retired")
}

fn invalid(message: &str) -> capnp::Error {
    capnp::Error::failed(message.into())
}

impl candidate_sink::Server for DiscoverySink {
    async fn submit(
        self: Rc<Self>,
        params: candidate_sink::SubmitParams,
        _: candidate_sink::SubmitResults,
    ) -> capnp::Result<()> {
        if !self.generation.is_live() {
            return Err(revoked());
        }
        let admission = {
            let proposal = params.get()?;
            self.admission(proposal)?
        };
        self.dialer
            .submit(admission.peer, admission.targets, admission.generation)
            .await
            .map_err(DiscoveryDialError::into_capnp)
    }
}

fn discovery_addresses(targets: &[DiscoveryTarget]) -> Result<Vec<Multiaddr>> {
    ensure!(
        !targets.is_empty() && targets.len() <= MAX_CANDIDATES,
        "invalid discovery target count"
    );
    let mut addresses = Vec::with_capacity(targets.len());
    for target in targets {
        let ip = *target.target.ip();
        let port = target.target.port();
        ensure!(
            port != 0 && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast(),
            "invalid discovery destination"
        );
        let address = match target.transport {
            DiscoveryTransport::Tcp => Multiaddr::from(ip).with(Protocol::Tcp(port)),
            DiscoveryTransport::QuicV1 => Multiaddr::from(ip)
                .with(Protocol::Udp(port))
                .with(Protocol::QuicV1),
        };
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    ensure!(!addresses.is_empty(), "no eligible destination");
    Ok(addresses)
}

impl Net {
    pub fn discovery_dialer(&self) -> DiscoveryDialer {
        DiscoveryDialer::new(self.discovery_tx.clone())
    }

    /// Start one stock libp2p dial containing every eligible transport
    /// address for one peer. SmartDial ranks QUIC first and staggers native
    /// TCP fallback; OS routing selects the outbound interface.
    pub(super) fn dial_discovered(
        &mut self,
        peer: PeerId,
        targets: &[DiscoveryTarget],
        generation: &CancellationToken,
    ) -> Result<ConnectionId> {
        ensure!(!generation.is_cancelled(), "interface generation retired");
        let addresses = discovery_addresses(targets)?;
        // Stock DialOpts defaults: DisconnectedAndNotDialing and PortUse::Reuse.
        let opts = DialOpts::peer_id(peer).addresses(addresses).build();
        let id = opts.connection_id();
        let stream = &mut self.swarm.behaviour_mut().stream;
        stream.begin_discovery(id, peer, generation.clone())?;
        self.swarm.dial(opts)?;
        Ok(id)
    }
}

fn classify(error: anyhow::Error, generation: &CancellationToken) -> DiscoveryDialError {
    if generation.is_cancelled() {
        return DiscoveryDialError::Retired;
    }
    if error
        .downcast_ref::<streams::DiscoveryDialLimit>()
        .is_some()
    {
        return DiscoveryDialError::Overloaded("discovery dial limit reached".into());
    }
    if let Some(error) = error.downcast_ref::<DialError>() {
        return match error {
            DialError::DialPeerConditionFalse(_) => {
                DiscoveryDialError::Failed("dial condition not met".into())
            }
            DialError::LocalPeerId { .. } => DiscoveryDialError::Invalid("self candidate".into()),
            DialError::NoAddresses => DiscoveryDialError::Invalid("no eligible destination".into()),
            DialError::Denied { .. } => DiscoveryDialError::Failed("connection denied".into()),
            DialError::Aborted => DiscoveryDialError::Failed("dial aborted".into()),
            DialError::WrongPeerId { .. } => DiscoveryDialError::Failed("wrong peer".into()),
            DialError::Transport(_) => DiscoveryDialError::Failed("transport rejected dial".into()),
        };
    }
    let message = error.to_string();
    if message.contains("interface generation retired") {
        DiscoveryDialError::Retired
    } else if message.starts_with("invalid ") {
        DiscoveryDialError::Invalid(message)
    } else if message.contains("dial limit reached") {
        DiscoveryDialError::Overloaded(message)
    } else {
        DiscoveryDialError::Failed(message)
    }
}

pub(super) fn handle_dial(net: &mut Net, request: DiscoveryDial) {
    let DiscoveryDial::Dial {
        peer,
        targets,
        generation,
        reply,
    } = request;
    if reply.is_closed() {
        return;
    }
    let result = if generation.is_cancelled() {
        Err(DiscoveryDialError::Retired)
    } else if peer == net.local_peer_id() {
        Err(DiscoveryDialError::Invalid("self candidate".into()))
    } else {
        net.dial_discovered(peer, &targets, &generation)
            .map(|_| ())
            .map_err(|error| classify(error, &generation))
    };
    let _ = reply.send(result);
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
