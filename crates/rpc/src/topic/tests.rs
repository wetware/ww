use super::*;
use authority::Epoch;
use futures::{
    future::{LocalBoxFuture, Shared},
    FutureExt,
};
use membrane::{call_failure_code, CallFailureCode};
use std::time::Duration;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::LocalSet,
};

const LIMITS: TopicLimits = TopicLimits {
    payload_bytes: 4,
    publications_per_second: 64,
    registrations: 2,
    queue_messages: 3,
    queue_bytes: 6,
};

fn topic() -> InMemoryTopic {
    InMemoryTopic::new("same", EpochGuard::fixed(Epoch::zero()), LIMITS).unwrap()
}

async fn run(test: impl std::future::Future<Output = capnp::Result<()>>) {
    LocalSet::new()
        .run_until(tokio::time::timeout(Duration::from_secs(5), test))
        .await
        .expect("delivery or cleanup stalled")
        .unwrap();
}

async fn publish(client: &publisher::Client, data: &[u8]) -> capnp::Result<()> {
    let mut call = client.publish_request();
    call.get().set_msg(data);
    call.send().promise.await?;
    Ok(())
}

async fn cancel(handle: &subscription::Client) -> capnp::Result<()> {
    handle.cancel_request().send().promise.await?;
    Ok(())
}

fn wait(handle: &subscription::Client) -> LocalBoxFuture<'static, capnp::Result<()>> {
    handle
        .wait_request()
        .send()
        .promise
        .map(|result| result.map(drop))
        .boxed_local()
}

// Drive local dispatch before triggering the event. An unpolled request
// could still own its target and observe only a later membrane rejection.
async fn pending_wait(handle: &subscription::Client) -> LocalBoxFuture<'static, capnp::Result<()>> {
    let mut observation = wait(handle);
    assert!(futures::poll!(&mut observation).is_pending());
    observation
}

type Subscriber = subscriber::Client<payload::Owned>;
type Completion = Shared<LocalBoxFuture<'static, capnp::Result<()>>>;
type Reply = oneshot::Sender<capnp::Result<()>>;

struct Sink {
    events: mpsc::Sender<(Vec<u8>, Reply)>,
    // Optional independent observer of the callee's work after the caller
    // drops its response. The production worker has no access to this copy.
    observe: Cell<Option<oneshot::Sender<Completion>>>,
}

impl consumer::Server<payload::Owned> for Sink {
    fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<payload::Owned>,
        _: consumer::ConsumeResults<payload::Owned>,
    ) -> impl std::future::Future<Output = capnp::Result<()>> + 'static {
        let events = self.events.clone();
        let work = async move {
            let (tx, rx) = oneshot::channel();
            let bytes = params.get()?.get_msg()?.get_data()?.to_vec();
            events.try_send((bytes, tx)).expect("overlapping callbacks");
            drop(events);
            rx.await.expect("test dropped the reply")
        }
        .boxed_local()
        .shared();
        if let Some(observer) = self.observe.take() {
            assert!(observer.send(work.clone()).is_ok());
        }
        work
    }
}

struct Listener {
    handle: subscription::Client,
    events: mpsc::Receiver<(Vec<u8>, Reply)>,
}

impl Listener {
    async fn new(client: &Subscriber) -> capnp::Result<Self> {
        Self::register(client, None).await
    }

    async fn register(
        client: &Subscriber,
        observer: Option<oneshot::Sender<Completion>>,
    ) -> capnp::Result<Self> {
        let (events, rx) = mpsc::channel(1);
        let mut call = client.subscribe_request();
        call.get().set_consumer(capnp_rpc::new_client(Sink {
            events,
            observe: Cell::new(observer),
        }));
        let handle = call.send().promise.await?.get()?.get_subscription()?;
        Ok(Self { handle, events: rx })
    }

    async fn next(&mut self, bytes: &[u8]) -> Reply {
        let (data, reply) = self.events.recv().await.expect("callback closed");
        assert_eq!(data, bytes);
        reply
    }

    async fn ack(&mut self, bytes: &[u8]) {
        self.next(bytes).await.send(Ok(())).unwrap();
    }

    async fn closed(&mut self) {
        assert!(self.events.recv().await.is_none(), "unexpected delivery");
    }
}

fn empty(state: &State) {
    assert!(state.registrations.borrow().is_empty());
    assert_eq!(state.workers.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn admission_is_shared_across_grants_and_independent_of_delivery() {
    run(async {
        let limits = TopicLimits {
            publications_per_second: 2,
            ..LIMITS
        };
        let owner = InMemoryTopic::new("same", EpochGuard::fixed(Epoch::zero()), limits)?;
        let (publisher, revoke) = owner.publisher();
        let error = Listener::new(&publisher.clone().cast_to())
            .await
            .err()
            .expect("publish only");
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        let (combined, _) = owner.combined();
        assert_eq!(
            combined
                .name_request()
                .send()
                .promise
                .await?
                .get()?
                .get_name()?,
            "same"
        );
        let other = combined.cast_to();
        assert!(publish(&publisher, b"large")
            .await
            .unwrap_err()
            .extra
            .contains("too large"));
        publish(&publisher, b"1234").await?;
        publish(&other, b"").await?;
        assert_eq!(
            publish(&publisher, b"x").await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );
        // Equal names neither share the rate counter nor route publications.
        let isolated = InMemoryTopic::new("same", EpochGuard::fixed(Epoch::zero()), limits)?;
        let mut listener = Listener::new(&isolated.subscriber().0).await?;
        let isolated_publisher = isolated.publisher().0;
        publish(&isolated_publisher, b"a").await?;
        listener.ack(b"a").await;
        tokio::time::advance(Duration::from_secs(1)).await;
        let pending = publisher.publish_request().send();
        revoke.revoke();
        let error = pending
            .promise
            .await
            .err()
            .expect("revoked before dispatch");
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        let error = publish(&publisher, b"x").await.unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        publish(&other, b"x").await?;
        publish(&isolated_publisher, b"b").await?;
        listener.ack(b"b").await;
        isolated.shutdown().await;
        let (subscribe, _) = owner.subscriber();
        let error = publish(&subscribe.clone().cast_to(), b"x")
            .await
            .unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn teardown_still_counts_against_the_shared_registration_budget() {
    run(async {
        let owner = topic();
        let (first, _) = owner.subscriber();
        let (second, revoke) = owner.subscriber();
        let (third, _) = owner.subscriber();
        let (publisher, _) = owner.publisher();
        // Drive only the two delivery workers on this LocalSet. Stop polling
        // them after dispatch so neither can return its slot during admission.
        let workers = LocalSet::new();
        let (mut a, mut b) = workers
            .run_until(async { tokio::try_join!(Listener::new(&first), Listener::new(&second)) })
            .await?;
        publish(&publisher, b"hold").await?;
        let (mut held_a, mut held_b) = workers
            .run_until(async { (a.next(b"hold").await, b.next(b"hold").await) })
            .await;
        // Admission succeeds even while both worker tasks are suspended.
        for data in [b"aa", b"bb", b"cc", b"dd"] {
            publish(&publisher, data).await?;
        }
        let entries = owner.state.registrations.borrow().clone();
        assert_eq!(entries.len(), LIMITS.registrations);
        for weak in &entries {
            let entry = weak.upgrade().unwrap();
            let queue = entry.queue.borrow();
            assert_eq!(queue.messages.len(), LIMITS.queue_messages);
            assert_eq!(queue.bytes, LIMITS.queue_bytes);
        }
        cancel(&a.handle).await?;
        revoke.revoke();
        assert_eq!(owner.state.registrations.borrow().len(), 1);
        let queued: usize = entries
            .iter()
            .map(|weak| weak.upgrade().unwrap().queue.borrow().bytes)
            .sum();
        assert!(queued <= LIMITS.queue_bytes);
        assert_eq!(owner.state.workers.len(), LIMITS.registrations);
        assert!(!held_a.is_closed() && !held_b.is_closed());
        let error = Listener::new(&third)
            .await
            .err()
            .expect("workers still exiting");
        assert_eq!(error.kind, capnp::ErrorKind::Overloaded);
        workers
            .run_until(async {
                held_a.closed().await;
                held_b.closed().await;
                a.closed().await;
                b.closed().await;
            })
            .await;
        empty(&owner.state);
        assert!(entries.iter().all(|weak| weak.upgrade().is_none()));
        let mut replacement = Listener::new(&third).await?;
        cancel(&a.handle).await?;
        drop((a, b));
        publish(&publisher, b"new").await?;
        replacement.ack(b"new").await;
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn adjacent_fixed_windows_allow_two_full_bursts_across_grants() {
    run(async {
        let limits = TopicLimits {
            publications_per_second: 2,
            ..LIMITS
        };
        let owner = InMemoryTopic::new("boundary", EpochGuard::fixed(Epoch::zero()), limits)?;
        let (a, _) = owner.publisher();
        let (b, _) = owner.publisher();
        tokio::time::advance(Duration::from_millis(999)).await;
        let start = Instant::now();
        for window in 0..2 {
            if window == 1 {
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            let (left, right) = tokio::join!(publish(&a, b"a"), publish(&b, b"b"));
            left?;
            right?;
            assert_eq!(
                publish(&b, b"c").await.unwrap_err().kind,
                capnp::ErrorKind::Overloaded
            );
        }
        assert_eq!(start.elapsed(), Duration::from_millis(1));
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn stalled_callback_only_evicts_its_own_oldest_queued_payloads() {
    run(async {
        let owner = topic();
        let (publisher, _) = owner.publisher();
        let (subscriber, _) = owner.subscriber();
        let mut slow = Listener::new(&subscriber).await?;
        let mut healthy = Listener::new(&subscriber).await?;
        let full = Listener::new(&subscriber)
            .await
            .err()
            .expect("registration limit");
        assert_eq!(full.kind, capnp::ErrorKind::Overloaded);
        publish(&publisher, b"hold").await?;
        let held = slow.next(b"hold").await;
        healthy.ack(b"hold").await;
        let registration = owner.state.registrations.borrow()[0].clone();
        for msg in [b"".as_slice(), b"a", b"b", b"c", b"dddd", b"ee"] {
            publish(&publisher, msg).await?;
            healthy.ack(msg).await;
            let lane = registration.upgrade().unwrap();
            let q = lane.queue.borrow();
            assert!(q.messages.len() <= LIMITS.queue_messages);
            assert!(q.bytes <= LIMITS.queue_bytes);
            if msg == b"c" {
                assert_eq!(q.messages.len(), 3);
                assert_eq!(q.messages.front().unwrap().as_ref(), b"a");
            }
        }
        assert_eq!(registration.upgrade().unwrap().queue.borrow().bytes, 6);
        assert!(slow.events.try_recv().is_err());
        held.send(Ok(())).unwrap();
        slow.ack(b"dddd").await;
        slow.next(b"ee")
            .await
            .send(Err(Error::failed("consumer failed".into())))
            .unwrap();
        slow.closed().await;
        assert!(registration.upgrade().is_none());
        publish(&publisher, b"live").await?;
        healthy.ack(b"live").await;
        let mut replacement = Listener::new(&subscriber).await?;
        cancel(&slow.handle).await?;
        cancel(&healthy.handle).await?;
        healthy.closed().await;
        publish(&publisher, b"next").await?;
        replacement.ack(b"next").await;
        cancel(&replacement.handle).await?;
        replacement.closed().await;
        empty(&owner.state);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn waits_are_bounded_and_observe_only_their_registration() {
    run(async {
        let owner = topic();
        let (subscriber, _) = owner.subscriber();
        let mut listener = Listener::new(&subscriber).await?;
        let sibling = Listener::new(&subscriber).await?;
        let policy = MethodProfile::new()
            .allow_method(subscription::Client::wait_request)
            .unwrap()
            .build();
        let observer = membrane_with_guarded_handoff(sibling.handle.clone(), Rc::new(policy));
        let mut sibling_wait = pending_wait(&observer).await;
        let error = cancel(&observer).await.unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        drop(observer);
        let mut waits = Vec::new();
        for _ in 0..MAX_PENDING_WAITS {
            waits.push(pending_wait(&listener.handle).await);
        }
        let error = wait(&listener.handle).await.unwrap_err();
        assert_eq!(error.kind, capnp::ErrorKind::Overloaded);
        drop(waits.pop().unwrap());
        waits.push(pending_wait(&listener.handle).await);
        publish(&owner.publisher().0, b"live").await?;
        listener.ack(b"live").await;
        for observation in &mut waits {
            assert!(futures::poll!(observation).is_pending());
        }
        cancel(&listener.handle).await?;
        // Repeated reads bypass the pending limit even before earlier
        // observers poll their completed results.
        wait(&listener.handle).await?;
        cancel(&listener.handle).await?;
        for observation in waits {
            observation.await?;
        }
        assert!(futures::poll!(&mut sibling_wait).is_pending());
        drop(sibling.handle);
        sibling_wait.await?;
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn callback_failure_is_stable_across_waits_and_later_cancellation() {
    run(async {
        let owner = topic();
        let (subscriber, _) = owner.subscriber();
        for kind in [capnp::ErrorKind::Failed, capnp::ErrorKind::Disconnected] {
            let mut listener = Listener::new(&subscriber).await?;
            let first = pending_wait(&listener.handle).await;
            let second = pending_wait(&listener.handle).await;
            publish(&owner.publisher().0, b"fail").await?;
            let mut error = membrane::revoked_error("private callback diagnostic");
            error.kind = kind;
            listener.next(b"fail").await.send(Err(error)).unwrap();
            let failure = first.await.unwrap_err();
            assert_eq!(failure.kind, kind);
            assert_eq!(call_failure_code(&failure), None);
            assert!(!failure.to_string().contains("private"));
            cancel(&listener.handle).await?;
            for observation in [second, wait(&listener.handle)] {
                let repeated = observation.await.unwrap_err();
                assert_eq!(repeated.kind, kind);
                assert_eq!(failure.to_string(), repeated.to_string());
            }
            listener.closed().await;
            empty(&owner.state);
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn cancellation_discards_the_queue_before_late_completion() {
    run(async {
        let owner = topic();
        let (publisher, _) = owner.publisher();
        let (subscriber, _) = owner.subscriber();
        let (tx, rx) = oneshot::channel();
        let mut blocked = Listener::register(&subscriber, Some(tx)).await?;
        let old = owner.state.registrations.borrow()[0].clone();
        let mut healthy = Listener::new(&subscriber).await?;
        publish(&publisher, b"one").await?;
        let release = blocked.next(b"one").await;
        let completion = rx.await.unwrap();
        healthy.ack(b"one").await;
        publish(&publisher, b"two").await?;
        healthy.ack(b"two").await;
        assert_eq!(old.upgrade().unwrap().queue.borrow().bytes, 3);
        cancel(&blocked.handle).await?;
        assert_eq!(owner.state.registrations.borrow().len(), 1);
        cancel(&blocked.handle).await?;
        blocked.closed().await;
        assert!(old.upgrade().is_none());
        let mut replacement = Listener::new(&subscriber).await?;
        release.send(Ok(())).unwrap();
        completion.await?;
        cancel(&blocked.handle).await?;
        publish(&publisher, b"new").await?;
        replacement.ack(b"new").await;
        healthy.ack(b"new").await;
        assert_eq!(owner.state.registrations.borrow().len(), 2);
        let state = owner.state.clone();
        owner.shutdown().await;
        empty(&state);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn revocation_wakes_idle_and_blocked_workers_without_another_call() {
    run(async {
        let owner = topic();
        let (publisher, _) = owner.publisher();
        let (subscriber, revoke) = owner.subscriber();
        let (sibling, _) = owner.subscriber();
        let mut blocked = Listener::new(&subscriber).await?;
        publish(&publisher, b"one").await?;
        let mut pending = blocked.next(b"one").await;
        publish(&publisher, b"two").await?;
        let mut idle = Listener::new(&subscriber).await?;
        let entry = owner.state.registrations.borrow()[1].upgrade().unwrap();
        entry.idle.notified().await;
        drop(entry);
        let waits = [
            pending_wait(&idle.handle).await,
            pending_wait(&blocked.handle).await,
        ];
        revoke.revoke();
        for observation in waits {
            assert_eq!(
                call_failure_code(&observation.await.unwrap_err()),
                Some(CallFailureCode::TargetRevoked)
            );
        }
        pending.closed().await;
        idle.closed().await;
        blocked.closed().await;
        empty(&owner.state);
        let error = cancel(&blocked.handle).await.unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        let error = Listener::new(&subscriber).await.err().expect("revoked");
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        let mut live = Listener::new(&sibling).await?;
        publish(&publisher, b"next").await?;
        live.ack(b"next").await;
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn final_handle_release_and_epoch_retirement_interrupt_delivery() {
    run(async {
        let (tx, receiver) = watch::channel(Epoch::zero());
        let owner = InMemoryTopic::new(
            "test",
            EpochGuard {
                issued_seq: 0,
                receiver,
            },
            LIMITS,
        )?;
        let (publisher, _) = owner.publisher();
        let (subscriber, _) = owner.subscriber();
        let mut first = Listener::new(&subscriber).await?;
        let retained = first.handle.clone();
        drop(first.handle);
        tx.send_modify(|current| current.head.push(1));
        publish(&publisher, b"one").await?;
        let (_, mut pending) = first.events.recv().await.unwrap();
        let first_wait = pending_wait(&retained).await;
        let second_wait = pending_wait(&retained).await;
        drop(retained);
        first_wait.await?;
        second_wait.await?;
        pending.closed().await;
        assert!(first.events.recv().await.is_none());
        empty(&owner.state);
        let mut blocked = Listener::new(&subscriber).await?;
        let mut idle = Listener::new(&subscriber).await?;
        publish(&publisher, b"one").await?;
        let mut pending = blocked.next(b"one").await;
        idle.ack(b"one").await;
        publish(&publisher, b"two").await?;
        idle.ack(b"two").await;
        let observation = pending_wait(&blocked.handle).await;
        tx.send_modify(|current| current.seq += 1);
        assert_eq!(
            call_failure_code(&observation.await.unwrap_err()),
            Some(CallFailureCode::StaleEpoch)
        );
        pending.closed().await;
        blocked.closed().await;
        idle.closed().await;
        empty(&owner.state);
        let error = publish(&publisher, b"new").await.unwrap_err();
        assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
        let error = cancel(&blocked.handle).await.unwrap_err();
        assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
        Ok(())
    })
    .await;
}

#[test]
fn rejects_limits_that_cannot_hold_an_admitted_message() {
    for limits in [
        TopicLimits {
            payload_bytes: 0,
            ..LIMITS
        },
        TopicLimits {
            queue_bytes: LIMITS.payload_bytes - 1,
            ..LIMITS
        },
        TopicLimits {
            queue_messages: 0,
            ..LIMITS
        },
        TopicLimits {
            registrations: 0,
            ..LIMITS
        },
        TopicLimits {
            publications_per_second: 0,
            ..LIMITS
        },
    ] {
        assert!(InMemoryTopic::new("test", EpochGuard::fixed(Epoch::zero()), limits).is_err());
    }
}

#[tokio::test]
async fn revocation_racing_acknowledgement_preserves_sibling_progress() {
    run(async {
        let owner = topic();
        let (publisher, _) = owner.publisher();
        let (subscriber, revoke) = owner.subscriber();
        let (sibling, _) = owner.subscriber();
        let mut blocked = Listener::new(&subscriber).await?;
        let mut healthy = Listener::new(&sibling).await?;
        publish(&publisher, b"one").await?;
        let pending = blocked.next(b"one").await;
        healthy.ack(b"one").await;
        publish(&publisher, b"two").await?;
        healthy.ack(b"two").await;
        // Both the response and cancellation are ready before the next poll.
        pending.send(Ok(())).unwrap();
        revoke.revoke();
        blocked.closed().await;
        publish(&publisher, b"new").await?;
        healthy.ack(b"new").await;
        assert_eq!(owner.state.workers.len(), 1);
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn pipelined_cancel_only_stops_its_own_registration() {
    run(async {
        let owner = topic();
        let (combined, _) = owner.combined();
        let publisher = combined.clone().cast_to();
        let subscriber: Subscriber = combined.cast_to();
        let mut sibling = Listener::new(&subscriber).await?;
        let (events, mut rx) = mpsc::channel(1);
        let mut call = subscriber.subscribe_request();
        call.get().set_consumer(capnp_rpc::new_client(Sink {
            events,
            observe: Cell::new(None),
        }));
        let pending = call.send();
        let observation = pending.pipeline.get_subscription().wait_request().send();
        let first = pending.pipeline.get_subscription().cancel_request().send();
        let response = pending.promise.await?;
        first.promise.await?;
        observation.promise.await?;
        let handle = response.get()?.get_subscription()?;
        cancel(&handle).await?;
        assert!(rx.recv().await.is_none());
        let error = publish(&handle.cast_to(), b"no").await.unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::PermissionDenied)
        );
        publish(&publisher, b"yes").await?;
        sibling.ack(b"yes").await;
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn owner_and_executor_shutdown_release_blocked_work_with_live_clients() {
    enum Stop {
        Drop,
        Shutdown,
        Scope,
    }
    run(async {
        for stop in [Stop::Drop, Stop::Shutdown, Stop::Scope] {
            let scope = local_tasks::LocalTaskScope::enter();
            let owner = topic();
            let state = owner.state.clone();
            let (publisher, _) = owner.publisher();
            let (subscriber, _) = owner.subscriber();
            let mut blocked = Listener::new(&subscriber).await?;
            publish(&publisher, b"hold").await?;
            let mut pending = blocked.next(b"hold").await;
            publish(&publisher, b"wait").await?;
            let lane = state.registrations.borrow()[0].clone();
            let queued = {
                let entry = lane.upgrade().unwrap();
                let q = entry.queue.borrow();
                Rc::downgrade(&q.messages[0])
            };
            let observation = pending_wait(&blocked.handle).await;
            match stop {
                Stop::Drop => drop(owner),
                Stop::Shutdown => {
                    owner.shutdown().await;
                    empty(&state);
                }
                Stop::Scope => {
                    scope.shutdown();
                    scope.wait().await;
                    empty(&state);
                    drop(owner);
                }
            }
            assert_eq!(
                call_failure_code(&observation.await.unwrap_err()),
                Some(CallFailureCode::TargetRevoked)
            );
            pending.closed().await;
            blocked.closed().await;
            assert!(lane.upgrade().is_none());
            assert!(queued.upgrade().is_none());
            empty(&state);
            let released = Rc::downgrade(&state);
            drop(state);
            assert!(released.upgrade().is_none(), "clients retained Topic state");
            let error = publish(&publisher, b"no").await.unwrap_err();
            assert_eq!(
                call_failure_code(&error),
                Some(CallFailureCode::TargetRevoked)
            );
            scope.shutdown();
            scope.wait().await;
        }
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn managed_disconnect_releases_remote_subscription_with_callback_pending() {
    use crate::managed_rpc::{ManagedRpc, ManagedRpcSystem};
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
    use tokio::io;
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    run(async {
        let owner = topic();
        let (publisher, _) = owner.publisher();
        let (subscriber, _) = owner.subscriber();
        let (a, b) = io::duplex(8192);
        let network = |stream, side| {
            let (read, write) = io::split(stream);
            Box::new(VatNetwork::new(
                read.compat(),
                write.compat_write(),
                side,
                Default::default(),
            ))
        };
        let server = ManagedRpcSystem::new(network(a, Side::Server), Some(subscriber.client));
        let mut client = ManagedRpcSystem::new(network(b, Side::Client), None);
        let remote: Subscriber = client.bootstrap(Side::Server);
        let server = ManagedRpc::spawn(server);
        let mut client = ManagedRpc::spawn(client);

        let mut listener = Listener::new(&remote).await?;
        publish(&publisher, b"hold").await?;
        let mut pending = listener.next(b"hold").await;
        publish(&publisher, b"wait").await?;
        // Keep the imported handle alive. Disconnect itself must break the
        // outstanding callback wait and release the exported subscription.
        client.shutdown_and_join().await.unwrap()?;
        server.await.unwrap()?;
        pending.closed().await;
        listener.closed().await;
        empty(&owner.state);
        assert!(cancel(&listener.handle).await.is_err());
        owner.shutdown().await;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn executor_scope_joins_workers_of_a_preexisting_topic() {
    run(async {
        let owner = topic();
        let (subscriber, _) = owner.subscriber();
        let scope = local_tasks::LocalTaskScope::enter();
        let mut idle = Listener::new(&subscriber).await?;
        scope.shutdown();
        scope.wait().await;
        idle.closed().await;
        empty(&owner.state);
        let error = Listener::new(&subscriber)
            .await
            .err()
            .expect("scope stopped");
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        owner.shutdown().await;
        Ok(())
    })
    .await;
}
