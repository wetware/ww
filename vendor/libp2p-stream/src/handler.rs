use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

use futures::channel::oneshot;
use libp2p_identity::PeerId;
use libp2p_swarm::{
    self as swarm, ConnectionHandler, Stream, StreamProtocol,
    handler::{ConnectionEvent, DialUpgradeError, FullyNegotiatedInbound, FullyNegotiatedOutbound},
};

use crate::{
    OpenStreamError, inbound::Inbound, queue::RequestQueue, shared::Shared, upgrade::Upgrade,
};

pub struct Handler {
    remote: PeerId,
    connection_id: swarm::ConnectionId,
    shared: Arc<Mutex<Shared>>,
    inbound: Arc<Inbound>,

    receiver: Arc<RequestQueue>,
    pending_upgrade: Option<(
        StreamProtocol,
        oneshot::Sender<Result<Stream, OpenStreamError>>,
    )>,
}

impl Handler {
    pub(crate) fn new(
        remote: PeerId,
        connection_id: swarm::ConnectionId,
        shared: Arc<Mutex<Shared>>,
        inbound: Arc<Inbound>,
        receiver: Arc<RequestQueue>,
    ) -> Self {
        Self {
            shared,
            inbound,
            receiver,
            pending_upgrade: None,
            remote,
            connection_id,
        }
    }
}

impl ConnectionHandler for Handler {
    type FromBehaviour = Infallible;
    type ToBehaviour = Infallible;
    type InboundProtocol = Upgrade;
    type OutboundProtocol = Upgrade;
    type InboundOpenInfo = u64;
    type OutboundOpenInfo = ();

    fn listen_protocol(
        &self,
    ) -> swarm::SubstreamProtocol<Self::InboundProtocol, Self::InboundOpenInfo> {
        let (supported_protocols, snapshot) = self.inbound.snapshot();
        swarm::SubstreamProtocol::new(
            Upgrade {
                supported_protocols,
            },
            snapshot,
        )
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<swarm::ConnectionHandlerEvent<Self::OutboundProtocol, (), Self::ToBehaviour>> {
        if self.pending_upgrade.is_some() {
            return Poll::Pending;
        }

        let new_stream = std::task::ready!(self.receiver.poll_claim(cx));
        self.pending_upgrade = Some((new_stream.protocol.clone(), new_stream.sender));
        Poll::Ready(swarm::ConnectionHandlerEvent::OutboundSubstreamRequest {
            protocol: swarm::SubstreamProtocol::new(
                Upgrade {
                    supported_protocols: vec![new_stream.protocol],
                },
                (),
            ),
        })
    }

    fn on_behaviour_event(&mut self, event: Self::FromBehaviour) {
        libp2p_core::util::unreachable(event)
    }

    fn on_connection_event(
        &mut self,
        event: ConnectionEvent<
            Self::InboundProtocol,
            Self::OutboundProtocol,
            Self::InboundOpenInfo,
        >,
    ) {
        match event {
            ConnectionEvent::FullyNegotiatedInbound(FullyNegotiatedInbound {
                protocol: (stream, protocol),
                info,
            }) => {
                self.inbound
                    .submit(info, protocol, self.connection_id, self.remote, stream);
            }
            ConnectionEvent::FullyNegotiatedOutbound(FullyNegotiatedOutbound {
                protocol: (stream, actual_protocol),
                info: (),
            }) => {
                let Some((expected_protocol, sender)) = self.pending_upgrade.take() else {
                    debug_assert!(
                        false,
                        "Negotiated an outbound stream without a back channel"
                    );
                    return;
                };
                debug_assert_eq!(expected_protocol, actual_protocol);

                let _ = sender.send(Ok(stream));
            }
            ConnectionEvent::DialUpgradeError(DialUpgradeError { error, info: () }) => {
                let Some((p, sender)) = self.pending_upgrade.take() else {
                    debug_assert!(
                        false,
                        "Received a `DialUpgradeError` without a back channel"
                    );
                    return;
                };

                let error = match error {
                    swarm::StreamUpgradeError::Timeout => {
                        OpenStreamError::Io(io::Error::from(io::ErrorKind::TimedOut))
                    }
                    swarm::StreamUpgradeError::Apply(v) => libp2p_core::util::unreachable(v),
                    swarm::StreamUpgradeError::NegotiationFailed => {
                        OpenStreamError::UnsupportedProtocol(p)
                    }
                    swarm::StreamUpgradeError::Io(io) => OpenStreamError::Io(io),
                };

                let _ = sender.send(Err(error));
            }
            _ => {}
        }
    }
}

/// Message from a [`Control`](crate::Control) to
/// a [`ConnectionHandler`] to negotiate a new outbound stream.
#[derive(Debug)]
pub(crate) struct NewStream {
    pub(crate) protocol: StreamProtocol,
    pub(crate) sender: oneshot::Sender<Result<Stream, OpenStreamError>>,
}

impl Drop for Handler {
    fn drop(&mut self) {
        Shared::lock(&self.shared).remove_handler(self.connection_id);
        self.inbound.disconnect(self.connection_id);
        self.receiver.drain(None);
        // pending_upgrade belongs to the Swarm. Losing its response sender
        // supplies no completion evidence for a claimed request.
    }
}
