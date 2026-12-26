use core::fmt;
use std::{
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use futures::{
    FutureExt, StreamExt,
    channel::mpsc,
    task::{AtomicWaker, noop_waker_ref},
};
use futures_timer::Delay;
use libp2p_core::{Endpoint, Multiaddr, transport::PortUse};
use libp2p_identity::PeerId;
use libp2p_swarm::{
    self as swarm, ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler,
    THandlerInEvent, THandlerOutEvent, ToSwarm, dial_opts::DialOpts,
};
use swarm::{
    ConnectionClosed, DialError, DialFailure, behaviour::ConnectionEstablished,
    dial_opts::PeerCondition,
};

use crate::{Control, handler::Handler, inbound::Inbound, shared::Shared};

/// A generic behaviour for stream-oriented protocols.
pub struct Behaviour {
    shared: Arc<Mutex<Shared>>,
    // Delivery can synchronously wake a receiver that withdraws outbound work.
    // Inbound delivery and registration never acquire the outbound routing lock.
    inbound: Arc<Inbound>,
    expiry: Option<(Instant, Delay)>,
    dial_waker: Arc<AtomicWaker>,
    dial_receiver: mpsc::Receiver<PeerId>,
}

impl Default for Behaviour {
    fn default() -> Self {
        Self::new()
    }
}

impl Behaviour {
    pub fn new() -> Self {
        // Preserve the upstream one-slot default for ordinary callers.
        Self::with_inbound(Inbound::default())
    }

    /// Configure pending negotiated streams independently of live sessions.
    /// At aggregate capacity a queue at least two entries shorter than the
    /// longest can take its newest slot. No active stream can be displaced.
    /// Panics if any limit is zero.
    pub fn with_inbound_limits(
        per_registration: usize,
        aggregate: usize,
        max_age: Duration,
    ) -> Self {
        Self::with_inbound(Inbound::new(per_registration, aggregate, max_age, false))
    }

    /// Like [`Self::with_inbound_limits`], but reserve one aggregate slot for
    /// [`Control::accept_reserved`], even while no such registration exists.
    /// The reserved registration can also use available shared capacity.
    pub fn with_reserved_inbound_slot(
        per_registration: usize,
        aggregate: usize,
        max_age: Duration,
    ) -> Self {
        Self::with_inbound(Inbound::new(per_registration, aggregate, max_age, true))
    }

    fn with_inbound(inbound: Inbound) -> Self {
        let (dial_sender, dial_receiver) = mpsc::channel(0);
        let dial_waker = Arc::<AtomicWaker>::default();

        Self {
            shared: Arc::new(Mutex::new(Shared::new(dial_sender, dial_waker.clone()))),
            dial_waker,
            dial_receiver,
            inbound: Arc::new(inbound),
            expiry: None,
        }
    }

    /// Obtain a new [`Control`].
    pub fn new_control(&self) -> Control {
        Control::new(self.shared.clone(), self.inbound.clone())
    }
}

/// The protocol or requested reservation is already registered, or the behaviour is closed.
#[derive(Debug)]
pub struct AlreadyRegistered;

impl fmt::Display for AlreadyRegistered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "The protocol is already registered or the behaviour is closed"
        )
    }
}

impl std::error::Error for AlreadyRegistered {}

impl NetworkBehaviour for Behaviour {
    type ConnectionHandler = Handler;
    type ToSwarm = ();

    fn handle_established_inbound_connection(
        &mut self,
        connection_id: ConnectionId,
        peer: PeerId,
        _: &Multiaddr,
        _: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        Ok(Handler::new(
            peer,
            connection_id,
            self.shared.clone(),
            self.inbound.clone(),
            Shared::lock(&self.shared).receiver(peer, connection_id),
        ))
    }

    fn handle_established_outbound_connection(
        &mut self,
        connection_id: ConnectionId,
        peer: PeerId,
        _: &Multiaddr,
        _: Endpoint,
        _: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        Ok(Handler::new(
            peer,
            connection_id,
            self.shared.clone(),
            self.inbound.clone(),
            Shared::lock(&self.shared).receiver(peer, connection_id),
        ))
    }

    fn on_swarm_event(&mut self, event: FromSwarm) {
        match event {
            FromSwarm::ConnectionEstablished(ConnectionEstablished {
                peer_id,
                connection_id,
                ..
            }) => Shared::lock(&self.shared).on_connection_established(connection_id, peer_id),
            FromSwarm::ConnectionClosed(ConnectionClosed { connection_id, .. }) => {
                Shared::lock(&self.shared).on_connection_closed(connection_id)
            }
            FromSwarm::DialFailure(DialFailure {
                peer_id: Some(peer_id),
                error:
                    error @ (DialError::Transport(_)
                    | DialError::Denied { .. }
                    | DialError::NoAddresses
                    | DialError::WrongPeerId { .. }),
                ..
            }) => {
                let reason = error.to_string(); // We can only forward the string repr but it is better than nothing.

                let queue = Shared::lock(&self.shared).take_pending(peer_id);
                if let Some(queue) = queue {
                    queue.drain(Some(&reason));
                }
            }
            _ => {}
        }
    }

    fn on_connection_handler_event(
        &mut self,
        _peer_id: PeerId,
        _connection_id: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        libp2p_core::util::unreachable(event);
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        // A single deadline per swarm. An earlier timer may wake needlessly
        // after dequeue but never extends the oldest remaining stream's age.
        while let Some(at) = self.inbound.next_expiry(cx) {
            if self.expiry.as_ref().is_none_or(|(armed, _)| *armed > at) {
                self.expiry = Some((at, Delay::new(at.saturating_duration_since(Instant::now()))));
            }
            if self.expiry.as_mut().unwrap().1.poll_unpin(cx).is_pending() {
                break;
            }
            self.expiry = None;
        }
        self.dial_waker.register(cx.waker());
        // The channel's sender runs inside the routing lock. Only the deferred
        // wake may invoke the real Swarm waker.
        let mut channel_cx = Context::from_waker(noop_waker_ref());
        if let Poll::Ready(Some(peer)) = self.dial_receiver.poll_next_unpin(&mut channel_cx) {
            return Poll::Ready(ToSwarm::Dial {
                opts: DialOpts::peer_id(peer)
                    .condition(PeerCondition::DisconnectedAndNotDialing)
                    .build(),
            });
        }

        Poll::Pending
    }
}

impl Drop for Behaviour {
    fn drop(&mut self) {
        self.inbound.shutdown();
        // Connection handlers drain their own queues. Controls can keep Shared
        // alive after the Swarm has dropped its preconnection queue consumer.
        let pending = Shared::lock(&self.shared).close();
        for (peer, queue) in pending {
            queue.close_withdrawable();
            let mut routing = Shared::lock(&self.shared);
            if queue.is_empty() {
                routing.forget_empty_pending(peer, &queue);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OpenStreamError, WithdrawalGroup};
    use futures::Stream as _;
    use futures::{
        FutureExt, StreamExt,
        task::{ArcWake, waker},
    };
    use libp2p_swarm::{StreamProtocol, Swarm};
    use libp2p_swarm_test::SwarmExt;
    use std::pin::Pin;
    use tokio::sync::Notify;

    const PROTOCOL: StreamProtocol = StreamProtocol::new("/reentrant-withdraw");

    struct WithdrawOnWake {
        control: Control,
        routing: Arc<Mutex<Shared>>,
        finished: Notify,
    }

    impl ArcWake for WithdrawOnWake {
        fn wake_by_ref(this: &Arc<Self>) {
            // Fail directly if delivery holds the outbound lock. This avoids
            // hanging the test on a regression before exercising withdrawal.
            assert!(this.routing.try_lock().is_ok());
            let group = WithdrawalGroup::default();
            let (withdraw, open) =
                this.control
                    .clone()
                    .prepare_open(PeerId::random(), PROTOCOL, &group);
            let mut open = Box::pin(open);
            assert!(open.as_mut().now_or_never().is_none());
            withdraw.withdraw();
            assert!(matches!(
                open.now_or_never(),
                Some(Err(OpenStreamError::Withdrawn))
            ));
            this.finished.notify_one();
        }
    }

    #[tokio::test]
    async fn inbound_receiver_can_withdraw_outbound_work_in_its_waker() {
        let mut client = Swarm::new_ephemeral_tokio(|_| Behaviour::new());
        let mut server = Swarm::new_ephemeral_tokio(|_| Behaviour::new());
        let mut control = client.behaviour().new_control();
        let server_control = server.behaviour().new_control();
        let mut incoming = server_control.clone().accept(PROTOCOL).unwrap();
        let server_peer = *server.local_peer_id();
        server.listen().with_memory_addr_external().await;
        client.connect(&mut server).await;

        let observer = Arc::new(WithdrawOnWake {
            control: server_control,
            routing: server.behaviour().shared.clone(),
            finished: Notify::new(),
        });
        let wake = waker(observer.clone());
        assert!(
            Pin::new(&mut incoming)
                .poll_next(&mut Context::from_waker(&wake))
                .is_pending()
        );
        let client_driver = tokio::spawn(client.loop_on_next());
        let server_driver = tokio::spawn(server.loop_on_next());
        let stream = control.open_stream(server_peer, PROTOCOL).await.unwrap();
        // Wait for the original installed waker without replacing it by
        // polling IncomingStreams again.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            observer.finished.notified(),
        )
        .await
        .unwrap();
        assert!(incoming.next().now_or_never().unwrap().is_some());
        drop(stream);
        client_driver.abort();
        server_driver.abort();
    }

    #[tokio::test]
    async fn cancellation_during_delivery_and_late_negotiation_cannot_cross_registrations() {
        cancellation_and_replacement(Behaviour::new(), Control::accept).await;
        cancellation_and_replacement(
            Behaviour::with_reserved_inbound_slot(1, 2, Duration::from_secs(30)),
            Control::accept_reserved,
        )
        .await;
    }

    async fn cancellation_and_replacement(
        mut behaviour: Behaviour,
        accept: fn(
            &mut Control,
            StreamProtocol,
        ) -> Result<crate::IncomingStreams, AlreadyRegistered>,
    ) {
        use libp2p_swarm::{
            ConnectionHandler,
            handler::{ConnectionEvent, FullyNegotiatedInbound},
        };

        // Use real streams, but control the point at which the handler learns
        // each negotiation result. No scheduler timing determines the race.
        let mut client = Swarm::new_ephemeral_tokio(|_| Behaviour::new());
        let mut server = Swarm::new_ephemeral_tokio(|_| {
            Behaviour::with_inbound_limits(3, 3, Duration::from_secs(30))
        });
        let mut dial = client.behaviour().new_control();
        let peer = *server.local_peer_id();
        let _source = server.behaviour().new_control().accept(PROTOCOL).unwrap();
        server.listen().with_memory_addr_external().await;
        client.connect(&mut server).await;
        let client_driver = tokio::spawn(client.loop_on_next());
        let server_driver = tokio::spawn(server.loop_on_next());

        let mut control = behaviour.new_control();
        let mut handler = behaviour
            .handle_established_inbound_connection(
                ConnectionId::new_unchecked(1),
                peer,
                &Multiaddr::empty(),
                &Multiaddr::empty(),
            )
            .unwrap();
        let mut incoming = accept(&mut control, PROTOCOL).unwrap();
        let old = *handler.listen_protocol().info();
        let negotiated = |info, stream| {
            ConnectionEvent::FullyNegotiatedInbound(FullyNegotiatedInbound {
                protocol: (stream, PROTOCOL),
                info,
            })
        };

        struct Cancel(Mutex<Option<crate::IncomingStreams>>);
        impl ArcWake for Cancel {
            fn wake_by_ref(this: &Arc<Self>) {
                drop(this.0.lock().unwrap().take());
            }
        }
        let cancel = Arc::new(Cancel(Mutex::new(None)));
        let wake = waker(cancel.clone());
        assert!(
            Pin::new(&mut incoming)
                .poll_next(&mut Context::from_waker(&wake))
                .is_pending()
        );
        *cancel.0.lock().unwrap() = Some(incoming);
        handler.on_connection_event(negotiated(
            old,
            dial.open_stream(peer, PROTOCOL).await.unwrap(),
        ));
        assert_eq!(control.inbound_stats().closed, 1);

        let mut successor = accept(&mut control, PROTOCOL).unwrap();
        handler.on_connection_event(negotiated(
            old,
            dial.open_stream(peer, PROTOCOL).await.unwrap(),
        ));
        assert_eq!(control.inbound_stats().stale, 1);
        assert!(successor.next().now_or_never().is_none());

        let current = *handler.listen_protocol().info();
        handler.on_connection_event(negotiated(
            current,
            dial.open_stream(peer, PROTOCOL).await.unwrap(),
        ));
        assert_eq!(control.inbound_stats().pending, 1);
        drop(handler);
        let stats = control.inbound_stats();
        assert_eq!((stats.pending, stats.closed, stats.accepted), (0, 2, 2));
        assert_eq!(stats.reserved_pending, 0);
        assert!(successor.next().now_or_never().is_none());
        client_driver.abort();
        server_driver.abort();
    }
}
