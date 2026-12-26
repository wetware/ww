use super::*;
use authority::Epoch;
use membrane::{call_failure_code, CallFailureCode};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::LocalSet,
};

const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 1, 2, 3), 44000);
const SOURCE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 22), 49001);
const LIMITS: DatagramLimits = DatagramLimits {
    ingress: TopicLimits {
        payload_bytes: 4,
        publications_per_second: 3,
        registrations: 2,
        queue_messages: 2,
        queue_bytes: 16,
    },
    egress_per_second: 2,
    egress_messages: 2,
    egress_bytes: 5,
};

pub(super) async fn run(test: impl std::future::Future<Output = capnp::Result<()>>) {
    LocalSet::new()
        .run_until(tokio::time::timeout(Duration::from_secs(5), test))
        .await
        .expect("Datagram test stalled")
        .unwrap();
}

pub(super) fn owner() -> capnp::Result<DatagramTopic> {
    DatagramTopic::new("same", GROUP, EpochGuard::fixed(Epoch::zero()), LIMITS)
}

async fn publish(client: &publisher::Client, data: &[u8]) -> capnp::Result<()> {
    let mut call = client.publish_request();
    call.get().set_msg(data);
    call.send().promise.await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn independent_windows_and_bounded_egress_across_grants() {
    run(async {
        let topic = owner()?;
        let port = topic.port();
        let (a, _) = topic.publisher();
        let (b, _) = topic.combined();
        let b = b.cast_to::<publisher::Client>();
        assert!(publish(&a, b"large").await.is_err());
        assert!(port.observe(SOURCE, b"large").await.is_err());
        assert!(port.observe(GROUP, b"bad").await.is_err());
        for _ in 0..3 {
            port.observe(SOURCE, b"recv").await?;
        }
        assert_eq!(
            port.observe(SOURCE, b"x").await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );
        // Draining does not replenish the rate. Rejected calls spend no slots.
        tokio::time::advance(Duration::from_millis(999)).await;
        let mut cancelled = Box::pin(port.recv());
        assert!(futures::poll!(&mut cancelled).is_pending());
        publish(&a, b"abcd").await?;
        drop(cancelled);
        assert_eq!(
            publish(&b, b"xy").await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );
        publish(&b, b"e").await?;
        for expected in [b"abcd".as_slice(), b"e"] {
            let (destination, data) = port.recv().await?;
            assert_eq!(destination, GROUP);
            assert_eq!(&*data, expected);
        }
        assert_eq!(
            publish(&a, b"x").await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        publish(&b, b"").await?;
        publish(&a, b"").await?;
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            publish(&b, b"").await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );
        port.observe(SOURCE, b"recv").await?;
        assert_eq!(topic.endpoint.outbox.borrow().messages.len(), 2);
        topic.shutdown().await;
        Ok(())
    })
    .await;
}

type Reply = oneshot::Sender<capnp::Result<()>>;
struct Consumer(mpsc::Sender<(Vec<u8>, Reply)>);

impl consumer::Server<datagram::Owned> for Consumer {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<datagram::Owned>,
        _: consumer::ConsumeResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        let msg = params.get()?.get_msg()?;
        let source = msg.get_source()?;
        assert_eq!(u32::from(source.require_ipv4()?), 0xc000_0216);
        assert_eq!(source.get_port(), SOURCE.port());
        let (tx, rx) = oneshot::channel();
        self.0
            .try_send((msg.get_data()?.to_vec(), tx))
            .expect("unexpected concurrent callback");
        rx.await.expect("reply dropped")
    }
}

struct Listener {
    handle: subscription::Client,
    events: mpsc::Receiver<(Vec<u8>, Reply)>,
}

impl Listener {
    async fn subscribe(client: &subscriber::Client<datagram::Owned>) -> capnp::Result<Self> {
        let (tx, events) = mpsc::channel(1);
        let mut call = client.subscribe_request();
        call.get().set_consumer(capnp_rpc::new_client(Consumer(tx)));
        let handle = call.send().promise.await?.get()?.get_subscription()?;
        Ok(Self { handle, events })
    }

    async fn next(&mut self, data: &[u8]) -> Reply {
        let (actual, reply) = self.events.recv().await.unwrap();
        assert_eq!(actual, data);
        reply
    }

    async fn closed(&mut self) {
        assert!(self.events.recv().await.is_none(), "late callback");
    }
}

#[tokio::test(start_paused = true)]
async fn restricted_grants_and_failed_consumer_leave_sibling_live() {
    run(async {
        let topic = owner()?;
        let port = topic.port();
        let (tx, _) = topic.publisher();
        let (rx, _) = topic.subscriber();
        let denied = publish(&rx.clone().cast_to(), b"x").await.unwrap_err();
        assert_eq!(
            call_failure_code(&denied),
            Some(CallFailureCode::PermissionDenied)
        );
        let denied = Listener::subscribe(&tx.clone().cast_to())
            .await
            .err()
            .unwrap();
        assert_eq!(
            call_failure_code(&denied),
            Some(CallFailureCode::PermissionDenied)
        );
        let mut slow = Listener::subscribe(&rx).await?;
        let mut fast = Listener::subscribe(&rx).await?;
        publish(&tx, b"send").await?;
        // The public publisher cannot inject bytes into either callback.
        port.observe(SOURCE, b"one").await?;
        let held = slow.next(b"one").await;
        fast.next(b"one").await.send(Ok(())).unwrap();
        for msg in [b"two", b"end"] {
            port.observe(SOURCE, msg).await?;
            fast.next(msg).await.send(Ok(())).unwrap();
        }
        // Two three-byte payloads fit, but their framed size exceeds 16.
        held.send(Ok(())).unwrap();
        slow.next(b"end")
            .await
            .send(Err(Error::failed("failure".into())))
            .unwrap();
        let error = slow
            .handle
            .wait_request()
            .send()
            .promise
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, capnp::ErrorKind::Failed);
        slow.closed().await;
        let mut replacement = Listener::subscribe(&rx).await?;
        tokio::time::advance(Duration::from_secs(1)).await;
        port.observe(SOURCE, b"busy").await?;
        let mut blocked = replacement.next(b"busy").await;
        fast.next(b"busy").await.send(Ok(())).unwrap();
        port.observe(SOURCE, b"next").await?;
        for _ in 0..2 {
            replacement.handle.cancel_request().send().promise.await?;
        }
        blocked.closed().await;
        replacement.closed().await;
        fast.next(b"next").await.send(Ok(())).unwrap();
        port.observe(SOURCE, b"live").await?;
        fast.next(b"live").await.send(Ok(())).unwrap();
        fast.handle.cancel_request().send().promise.await?;
        fast.closed().await;
        topic.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn retirement_reclaims_outbox_and_blocked_delivery_without_another_request() {
    run(async {
        for retire_epoch in [true, false] {
            let tasks = local_tasks::LocalTaskScope::enter();
            let (epochs, receiver) = watch::channel(Epoch::zero());
            let epoch = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let topic = DatagramTopic::new("same", GROUP, epoch, LIMITS)?;
            let port = topic.port();
            let (tx, _) = topic.publisher();
            let (rx, _) = topic.subscriber();
            let mut listener = Listener::subscribe(&rx).await?;
            publish(&tx, b"send").await?;
            port.observe(SOURCE, b"x").await?;
            let mut reply = listener.next(b"x").await;
            port.observe(SOURCE, b"y").await?;
            let code = if retire_epoch {
                epochs.send_modify(|e| e.seq += 1);
                CallFailureCode::StaleEpoch
            } else {
                tasks.shutdown();
                CallFailureCode::TargetRevoked
            };
            reply.closed().await;
            listener.closed().await;
            // Join the watcher before closing the executor in the epoch case.
            // No subsequent publish or drain should be needed to release bytes.
            topic.cleanup.await.unwrap();
            assert_eq!(topic.endpoint.outbox.borrow().bytes, 0);
            assert!(topic.endpoint.outbox.borrow().messages.is_empty());
            assert!(topic.delivery.state.registrations.borrow().is_empty());
            assert_eq!(topic.delivery.state.workers.len(), 0);
            assert_eq!(call_failure_code(&port.try_recv().unwrap_err()), Some(code));
            assert_eq!(
                call_failure_code(&publish(&tx, b"x").await.unwrap_err()),
                Some(code)
            );
            assert!(port.observe(SOURCE, b"z").await.is_err());
            topic.delivery.shutdown().await;
            tasks.shutdown();
            tasks.wait().await;
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn retained_grants_and_idle_port_do_not_keep_owner_alive() {
    run(async {
        for explicit in [false, true] {
            let tasks = local_tasks::LocalTaskScope::enter();
            let topic = owner()?;
            let port = topic.port();
            let (tx, _) = topic.publisher();
            let (rx, _) = topic.subscriber();
            let mut listener = Listener::subscribe(&rx).await?;
            let mut waiting = Box::pin(port.recv());
            assert!(futures::poll!(&mut waiting).is_pending());
            port.observe(SOURCE, b"x").await?;
            let mut held = listener.next(b"x").await;
            port.observe(SOURCE, b"y").await?;
            let state = Rc::downgrade(&topic.delivery.state);
            if explicit {
                topic.shutdown().await;
            } else {
                drop(topic);
            }
            assert!(port.check().is_err());
            assert!(publish(&tx, b"x").await.is_err());
            assert!(waiting.await.is_err());
            held.closed().await;
            listener.closed().await;
            assert!(state.upgrade().is_none());
            tasks.shutdown();
            tasks.wait().await;
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn revoking_a_combined_grant_stops_its_blocked_callback_only() {
    run(async {
        let topic = owner()?;
        let port = topic.port();
        let (a, revoke) = topic.combined();
        let (b, _) = topic.combined();
        let mut blocked = Listener::subscribe(&a.clone().cast_to()).await?;
        let mut sibling = Listener::subscribe(&b.clone().cast_to()).await?;
        port.observe(SOURCE, b"x").await?;
        let mut held = blocked.next(b"x").await;
        sibling.next(b"x").await.send(Ok(())).unwrap();
        port.observe(SOURCE, b"y").await?;
        revoke.revoke();
        held.closed().await;
        blocked.closed().await;
        assert!(blocked.handle.wait_request().send().promise.await.is_err());
        let error = publish(&a.cast_to(), b"x").await.unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        sibling.next(b"y").await.send(Ok(())).unwrap();
        let mut waiting = Box::pin(port.recv());
        assert!(futures::poll!(&mut waiting).is_pending());
        publish(&b.cast_to(), b"out").await?;
        let (destination, data) = waiting.await?;
        assert_eq!(destination, GROUP);
        assert_eq!(&*data, b"out");
        topic.shutdown().await;
        sibling.closed().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn invalid_destinations_and_unusable_budgets_are_rejected() {
    run(async {
        let create = |group, limits| {
            DatagramTopic::new("same", group, EpochGuard::fixed(Epoch::zero()), limits)
        };
        assert!(create(SOURCE, LIMITS).is_err());
        assert!(create(SocketAddrV4::new(*GROUP.ip(), 0), LIMITS).is_err());
        for ingress in [
            TopicLimits {
                payload_bytes: 0,
                ..LIMITS.ingress
            },
            TopicLimits {
                payload_bytes: usize::MAX,
                ..LIMITS.ingress
            },
            TopicLimits {
                queue_bytes: HEADER + LIMITS.ingress.payload_bytes - 1,
                ..LIMITS.ingress
            },
        ] {
            assert!(create(GROUP, DatagramLimits { ingress, ..LIMITS }).is_err());
        }
        for limits in [
            DatagramLimits {
                egress_messages: 0,
                ..LIMITS
            },
            DatagramLimits {
                egress_bytes: 3,
                ..LIMITS
            },
            DatagramLimits {
                egress_per_second: 0,
                ..LIMITS
            },
        ] {
            assert!(create(GROUP, limits).is_err());
        }
        Ok(())
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn ingress_charges_six_bytes_even_for_empty_payloads() {
    run(async {
        // A four-byte payload and an empty datagram require 10 + 6 bytes.
        // Hold one callback so only the FIFO byte limit can evict a frame.
        for queue_bytes in [15, 16] {
            let limits = DatagramLimits {
                ingress: TopicLimits {
                    queue_bytes,
                    ..LIMITS.ingress
                },
                egress_bytes: 4,
                ..LIMITS
            };
            let topic =
                DatagramTopic::new("same", GROUP, EpochGuard::fixed(Epoch::zero()), limits)?;
            let port = topic.port();
            let mut listener = Listener::subscribe(&topic.subscriber().0).await?;
            port.observe(SOURCE, b"hold").await?;
            let held = listener.next(b"hold").await;
            port.observe(SOURCE, b"").await?;
            port.observe(SOURCE, b"full").await?;

            // The same raw payload fits the outbox without a source header.
            publish(&topic.publisher().0, b"full").await?;
            assert_eq!(&*port.try_recv()?.unwrap().1, b"full");

            held.send(Ok(())).unwrap();
            if queue_bytes == 16 {
                listener.next(b"").await.send(Ok(())).unwrap();
            }
            listener.next(b"full").await.send(Ok(())).unwrap();
            topic.shutdown().await;
            listener.closed().await;
        }
        Ok(())
    })
    .await;
}
