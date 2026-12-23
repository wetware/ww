use core::fmt;
use futures::channel::oneshot;
use libp2p_identity::PeerId;
use libp2p_swarm::{Stream, StreamProtocol};
use std::{
    io,
    sync::{Arc, Mutex},
};

use crate::{
    AlreadyRegistered, InboundStats, IncomingStreams, WithdrawalGroup, WithdrawalHandle,
    handler::NewStream, inbound::Inbound, shared::Shared,
};

/// A (remote) control for opening new streams and registration of inbound protocols.
///
/// A [`Control`] can be cloned and thus allows for concurrent access.
#[derive(Clone)]
pub struct Control {
    shared: Arc<Mutex<Shared>>,
    inbound: Arc<Inbound>,
}

impl Control {
    pub(crate) fn new(shared: Arc<Mutex<Shared>>, inbound: Arc<Inbound>) -> Self {
        Self { shared, inbound }
    }

    /// Attempt to open a new stream for the given protocol and peer.
    ///
    /// In case we are currently not connected to the peer,
    /// we will attempt to make a new connection.
    ///
    /// ## Backpressure
    ///
    /// [`Control`]s support backpressure similarly to bounded channels:
    /// Each [`Control`] has a guaranteed slot for internal messages.
    /// A single control will always open one stream at a
    /// time which is enforced by requiring `&mut self`.
    ///
    /// This backpressure mechanism breaks if you clone [`Control`]s excessively.
    pub async fn open_stream(
        &mut self,
        peer: PeerId,
        protocol: StreamProtocol,
    ) -> Result<Stream, OpenStreamError> {
        tracing::debug!(%peer, "Requesting new stream");

        let (sender, receiver) = oneshot::channel();
        let route = {
            let mut routing = Shared::lock(&self.shared);
            routing.queue(peer).map(|(queue, dial)| {
                queue.push_ordinary(NewStream { protocol, sender });
                (queue, dial)
            })
        };
        if let Some((queue, dial)) = route {
            queue.waker.wake();
            if let Some(dial) = dial {
                dial.wake();
            }
        }
        // A closed route dropped the response sender before queue insertion.

        let stream = receiver
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionReset, e))??;

        Ok(stream)
    }

    /// Prepare one owned request without submitting transport work. Consuming
    /// the control preserves one outstanding open per control. Withdrawal and
    /// group sealing compete with handler claim. A claimed request retains its
    /// original native result, even after withdrawal.
    pub fn prepare_open(
        self,
        peer: PeerId,
        protocol: StreamProtocol,
        group: &WithdrawalGroup,
    ) -> (
        WithdrawalHandle,
        impl Future<Output = Result<Stream, OpenStreamError>> + Send + 'static + use<>,
    ) {
        let handle = WithdrawalHandle::new(group);
        let worker = handle.clone();
        (handle, async move {
            tracing::debug!(%peer, "Requesting new stream");
            let (sender, receiver) = oneshot::channel();
            worker.enqueue(&self.shared, peer, NewStream { protocol, sender })?;
            receiver
                .await
                .map_err(|e| io::Error::new(io::ErrorKind::ConnectionReset, e))?
        })
    }

    /// Snapshot of the inbound handoff across all registrations.
    pub fn inbound_stats(&self) -> InboundStats {
        self.inbound.stats()
    }

    /// Accept inbound streams for the provided protocol.
    ///
    /// To stop accepting streams, simply drop the returned [`IncomingStreams`] handle.
    /// After shutdown this returns the same error as a duplicate registration.
    pub fn accept(
        &mut self,
        protocol: StreamProtocol,
    ) -> Result<IncomingStreams, AlreadyRegistered> {
        self.inbound.accept(protocol, false)
    }

    /// Bind the sole reserved registration until the returned handle drops.
    /// Only [`crate::Behaviour::with_reserved_inbound_slot`] sets capacity aside.
    pub fn accept_reserved(
        &mut self,
        protocol: StreamProtocol,
    ) -> Result<IncomingStreams, AlreadyRegistered> {
        self.inbound.accept(protocol, true)
    }
}

/// Errors while opening a new stream.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenStreamError {
    /// The native owner excluded handler claim and disposed this request.
    Withdrawn,
    /// The native queue shut down before the handler claimed this request.
    QueueClosed,
    /// The remote does not support the requested protocol.
    UnsupportedProtocol(StreamProtocol),
    /// IO Error that occurred during the protocol handshake.
    Io(std::io::Error),
}

impl From<std::io::Error> for OpenStreamError {
    fn from(v: std::io::Error) -> Self {
        Self::Io(v)
    }
}

impl fmt::Display for OpenStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenStreamError::Withdrawn => f.write_str("queued stream request withdrawn"),
            OpenStreamError::QueueClosed => f.write_str("native stream queue closed before claim"),
            OpenStreamError::UnsupportedProtocol(p) => {
                write!(f, "failed to open stream: remote peer does not support {p}")
            }
            OpenStreamError::Io(e) => {
                write!(f, "failed to open stream: io error: {e}")
            }
        }
    }
}

impl std::error::Error for OpenStreamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}
