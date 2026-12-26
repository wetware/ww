//! Production `CandidateSink` admission and stock-QUIC discovery dialing.
//!
//! Interface-scoped discovery remains authoritative for candidate eligibility
//! and generation retirement. Scoped TCP retains interface binding; QUIC v1
//! uses the stock libp2p transport and OS routing (see #1043/#1338).

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    num::NonZeroU32,
    rc::Rc,
    sync::Arc,
};

use anyhow::{ensure, Result};
use authority::discovery_capnp::{candidate_sink, Transport};
use libp2p::{
    multiaddr::Protocol,
    swarm::{dial_opts::DialOpts, ConnectionId, DialError},
    Multiaddr, PeerId,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    interfaces::{Generation, Interface},
    streams, Net,
};

/// One shared pending budget covers scoped TCP and stock QUIC attempts.
pub(super) const DISCOVERY_DIAL_QUEUE: usize = super::scoped_tcp::MAX_PENDING;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DiscoveryTransport {
    Tcp,
    QuicV1,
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
        target: SocketAddrV4,
        index: NonZeroU32,
        source: Ipv4Addr,
        transport: DiscoveryTransport,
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
        target: SocketAddrV4,
        index: NonZeroU32,
        source: Ipv4Addr,
        transport: DiscoveryTransport,
        generation: CancellationToken,
    ) -> std::result::Result<(), DiscoveryDialError> {
        let (reply, result) = oneshot::channel();
        let request = DiscoveryDial::Dial {
            peer,
            target,
            index,
            source,
            transport,
            generation,
            reply,
        };
        match self.tx.try_send(request) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                return Err(DiscoveryDialError::Overloaded(
                    "discovery dial queue full".into(),
                ));
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err(DiscoveryDialError::Failed("host unavailable".into()));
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
    target: SocketAddrV4,
    index: NonZeroU32,
    source: Ipv4Addr,
    transport: DiscoveryTransport,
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
        let transport = proposal.require_transport()?;
        let peer =
            PeerId::from_bytes(proposal.get_peer_id()?).map_err(|_| invalid("invalid peer id"))?;
        if peer == self.local_peer_id {
            return Err(invalid("self candidate"));
        }
        let destination = proposal.get_destination()?;
        let ip = destination.require_ipv4()?;
        let port = destination.get_port();
        let interface = self.generation.interface();
        if port == 0 || !on_link(interface, ip) {
            return Err(invalid("ineligible destination"));
        }
        let transport = match transport {
            Transport::Tcp => DiscoveryTransport::Tcp,
            Transport::QuicV1 => DiscoveryTransport::QuicV1,
        };
        let generation = self.generation.child_token();
        if !self.generation.is_live() || generation.is_cancelled() {
            return Err(revoked());
        }
        Ok(Admission {
            peer,
            target: SocketAddrV4::new(ip, port),
            index: interface.index,
            source: interface.local,
            transport,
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

// Mirrors Interface::on_link so discovery admission keeps the same eligibility
// rules as the interface observer without widening internal interfaces API.
fn on_link(interface: Interface, ip: Ipv4Addr) -> bool {
    if interface.prefix_len > 32
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_loopback() != interface.local.is_loopback()
    {
        return false;
    }
    let mask = u32::MAX
        .checked_shl(32 - u32::from(interface.prefix_len))
        .unwrap_or(0);
    let host = u32::from(ip) & !mask;
    u32::from(ip) & mask == u32::from(interface.local) & mask
        && (interface.prefix_len >= 31 || (host != 0 && host != !mask))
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
            .submit(
                admission.peer,
                admission.target,
                admission.index,
                admission.source,
                admission.transport,
                admission.generation,
            )
            .await
            .map_err(DiscoveryDialError::into_capnp)
    }
}

impl Net {
    pub fn discovery_dialer(&self) -> DiscoveryDialer {
        DiscoveryDialer::new(self.discovery_tx.clone())
    }

    /// Start one stock libp2p QUIC v1 discovery attempt. The stock transport
    /// owns endpoint selection (including listener/cached endpoint reuse) and
    /// OS routing selects the outbound interface. Interface/generation
    /// isolation is not pinned here; see #1043 and #1338.
    pub(super) fn dial_discovered_quic(
        &mut self,
        peer: PeerId,
        target: SocketAddrV4,
        generation: &CancellationToken,
    ) -> Result<ConnectionId> {
        ensure!(!generation.is_cancelled(), "interface generation retired");
        ensure!(
            target.port() != 0
                && !target.ip().is_unspecified()
                && !target.ip().is_multicast()
                && !target.ip().is_broadcast(),
            "invalid QUIC destination"
        );
        let address = Multiaddr::from(*target.ip())
            .with(Protocol::Udp(target.port()))
            .with(Protocol::QuicV1);
        // Default PortUse::Reuse preserves stock endpoint behavior. Do not
        // force a new port or add a custom QUIC transport adapter in R3.
        let opts = DialOpts::peer_id(peer).addresses(vec![address]).build();
        let id = opts.connection_id();
        let stream = &mut self.swarm.behaviour_mut().stream;
        stream.begin_scoped(id, peer, generation.clone())?;
        self.swarm.dial(opts)?;
        Ok(id)
    }
}

fn classify(error: anyhow::Error, generation: &CancellationToken) -> DiscoveryDialError {
    if generation.is_cancelled() {
        return DiscoveryDialError::Retired;
    }
    if error.downcast_ref::<streams::ScopedDialLimit>().is_some() {
        return DiscoveryDialError::Overloaded("scoped dial limit reached".into());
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
        target,
        index,
        source,
        transport,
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
        match transport {
            DiscoveryTransport::Tcp => net
                .dial_scoped_tcp(peer, target, index, source, &generation)
                .map(|_| ())
                .map_err(|error| classify(error, &generation)),
            DiscoveryTransport::QuicV1 => net
                .dial_discovered_quic(peer, target, &generation)
                .map(|_| ())
                .map_err(|error| classify(error, &generation)),
        }
    };
    let _ = reply.send(result);
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
