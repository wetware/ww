//! Internal transport selection for interface-scoped discovery dials.
//!
//! Production discovery schema, listener metadata and CandidateSink are owned
//! by another workstream. Keep this discriminator internal until that
//! transport representation is agreed. A candidate can carry one destination
//! for each eligible transport; QUIC v1 is attempted first and a failed
//! probation starts one TCP fallback on the same interface and generation.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddrV4},
    num::NonZeroU32,
    time::Duration,
};

use anyhow::{bail, Result};
use libp2p::{
    swarm::{ConnectionId, DialError},
    PeerId,
};
use tokio_util::sync::CancellationToken;

use super::{
    scoped_quic::{FailureCell, ScopedQuicFailure},
    Net,
};

/// Provisional QUIC window before selecting the single TCP fallback attempt.
/// This is independent of the stock 50 ms TCP simultaneous-dial policy.
pub(super) const QUIC_PROBATION: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScopedTransport {
    Tcp,
    QuicV1,
}

#[derive(Clone)]
pub(super) struct DiscoveryCandidate {
    peer: PeerId,
    index: NonZeroU32,
    source: Ipv4Addr,
    generation: CancellationToken,
    quic: Option<SocketAddrV4>,
    tcp: Option<SocketAddrV4>,
}

impl DiscoveryCandidate {
    pub(super) fn new(
        peer: PeerId,
        index: NonZeroU32,
        source: Ipv4Addr,
        generation: CancellationToken,
    ) -> Self {
        Self {
            peer,
            index,
            source,
            generation,
            quic: None,
            tcp: None,
        }
    }

    pub(super) fn transport(mut self, transport: ScopedTransport, target: SocketAddrV4) -> Self {
        match transport {
            ScopedTransport::QuicV1 => self.quic = Some(target),
            ScopedTransport::Tcp => self.tcp = Some(target),
        }
        self
    }
}

struct Attempt {
    candidate: DiscoveryCandidate,
    phase: ScopedTransport,
    fallbacks: u8,
    failure: Option<FailureCell>,
}

pub(super) struct DiscoveryDials {
    attempts: HashMap<ConnectionId, Attempt>,
    quic_probation: Duration,
}

impl Default for DiscoveryDials {
    fn default() -> Self {
        Self {
            attempts: HashMap::new(),
            quic_probation: QUIC_PROBATION,
        }
    }
}

impl DiscoveryDials {
    pub(super) fn with_probation(mut self, quic_probation: Duration) -> Self {
        self.quic_probation = quic_probation;
        self
    }

    pub(super) fn len(&self) -> usize {
        self.attempts.len()
    }

    pub(super) fn start(
        &mut self,
        net: &mut Net,
        candidate: DiscoveryCandidate,
    ) -> Result<ConnectionId> {
        let (id, phase, failure) = if let Some(target) = candidate.quic {
            let (id, failure) = net.dial_scoped_quic_observed(
                candidate.peer,
                target,
                candidate.index,
                candidate.source,
                &candidate.generation,
                self.quic_probation,
            )?;
            (id, ScopedTransport::QuicV1, Some(failure))
        } else if let Some(target) = candidate.tcp {
            let id = net.dial_scoped_tcp(
                candidate.peer,
                target,
                candidate.index,
                candidate.source,
                &candidate.generation,
            )?;
            (id, ScopedTransport::Tcp, None)
        } else {
            bail!("candidate has no eligible transport");
        };
        self.attempts.insert(
            id,
            Attempt {
                candidate,
                phase,
                fallbacks: 0,
                failure,
            },
        );
        Ok(id)
    }

    pub(super) fn succeeded(&mut self, id: ConnectionId) {
        self.attempts.remove(&id);
    }

    /// Process one terminal Swarm failure. Only an expired QUIC probation
    /// starts the one bounded TCP fallback, on the same interface, source and
    /// generation. Identity, policy, cancellation and interface failures do
    /// not fall back.
    pub(super) fn failed(
        &mut self,
        net: &mut Net,
        id: ConnectionId,
        error: &DialError,
    ) -> Result<Option<ConnectionId>> {
        let Some(attempt) = self.attempts.remove(&id) else {
            return Ok(None);
        };
        let timed_out = attempt
            .failure
            .as_ref()
            .is_some_and(|failure| *failure.lock().unwrap() == Some(ScopedQuicFailure::TimedOut));
        if attempt.phase != ScopedTransport::QuicV1
            || attempt.fallbacks != 0
            || attempt.candidate.generation.is_cancelled()
            || !timed_out
            || !matches!(error, DialError::Transport(_))
        {
            return Ok(None);
        }
        let Some(target) = attempt.candidate.tcp else {
            return Ok(None);
        };
        let tcp = net.dial_scoped_tcp(
            attempt.candidate.peer,
            target,
            attempt.candidate.index,
            attempt.candidate.source,
            &attempt.candidate.generation,
        )?;
        self.attempts.insert(
            tcp,
            Attempt {
                candidate: attempt.candidate,
                phase: ScopedTransport::Tcp,
                fallbacks: 1,
                failure: None,
            },
        );
        Ok(Some(tcp))
    }
}
