//! Local, best-effort `Topic(Payload)`. The trusted owner chooses all limits
//! and issues separate grants. Run on the executor's Tokio LocalSet.
//!
//! Publication never waits for a consumer. Each registration retains at most
//! one outstanding callback in addition to its bounded FIFO. The bounds cover
//! application payloads and workers, not Cap'n Proto or transport allocations.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::{Rc, Weak},
};

use authority::{
    topic_capnp::{consumer, payload, publisher, subscriber, subscription, topic},
    EpochGuard,
};
use capnp::{
    capability::{FromClientHook, Promise},
    Error,
};
use membrane::{
    membrane_with_guarded_handoff, Allowlist, CallGuard, GuardedPolicy, MethodKey, MethodProfile,
};
use tokio::{
    sync::{watch, Notify},
    time::Instant,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::local_tasks;

pub mod datagram;

#[cfg(test)]
mod tests;

// Provisional cap on pending observations, independent of FIFO capacity.
const MAX_PENDING_WAITS: usize = 16;

/// Per-topic budgets. All limits must be positive. The FIFO must fit one
/// maximum-size message. Overload evicts the oldest queued messages first.
#[derive(Clone, Copy, Debug)]
pub struct TopicLimits {
    pub payload_bytes: usize,
    /// Accepted publications per fixed one-second window across all grants.
    /// An interval crossing a boundary can admit twice this many in one second.
    pub publications_per_second: usize,
    /// Includes workers still releasing a cancelled or failed callback.
    pub registrations: usize,
    /// Maximum queued messages per registration, including empty messages.
    pub queue_messages: usize,
    /// Maximum queued payload bytes per registration.
    pub queue_bytes: usize,
}

/// Keep this owner alive while its grants are in use. Drop requests shutdown.
/// Use [Self::shutdown] to also wait for all delivery workers to exit.
pub struct InMemoryTopic {
    state: Rc<State>,
}

struct State {
    name: String,
    limits: TopicLimits,
    epoch: EpochGuard,
    stop: CancellationToken,
    workers: TaskTracker,
    registrations: RefCell<Vec<Weak<Registration>>>,
    rate: PublicationRate,
}

// Separate instances for inbound and outbound admission. Charge only
// after payload and capacity checks, before committing the publication.
struct PublicationRate {
    start: Instant,
    window: Cell<(u64, usize)>,
    limit: usize,
}

impl PublicationRate {
    fn new(limit: usize) -> Self {
        Self {
            start: Instant::now(),
            window: Cell::new((0, 0)),
            limit,
        }
    }

    fn admit(&self) -> capnp::Result<()> {
        let now = self.start.elapsed().as_secs();
        let (second, count) = self.window.get();
        let used = if second == now { count } else { 0 };
        if used >= self.limit {
            return Err(Error::overloaded("Topic publication rate exceeded".into()));
        }
        self.window.set((now, used + 1));
        Ok(())
    }
}

/// Owner-side authority over one grant and all subscriptions made through it.
/// Dropping the revoker alone leaves the grant valid.
pub struct Revoker(CancellationToken);

impl Revoker {
    /// Reject new calls and wake idle and blocked workers, including workers
    /// that have not yet polled their first callback.
    pub fn revoke(&self) {
        self.0.cancel();
    }
}

// One cancellation tree drives both membrane checks and worker wakeups.
// The topic owns the root, each grant a child, and each registration a leaf.
impl CallGuard for Revoker {
    fn check(&self) -> capnp::Result<()> {
        if self.0.is_cancelled() {
            Err(membrane::revoked_error("Topic grant revoked"))
        } else {
            Ok(())
        }
    }
}

fn key<C: FromClientHook, R>(method: fn(&C) -> R) -> MethodKey {
    MethodProfile::new()
        .allow_method(method)
        .expect("generated request captures one method")
        .method_keys()[0]
}

impl InMemoryTopic {
    pub fn new(
        name: impl Into<String>,
        epoch: EpochGuard,
        limits: TopicLimits,
    ) -> capnp::Result<Self> {
        if limits.payload_bytes == 0
            || limits.publications_per_second == 0
            || limits.registrations == 0
            || limits.queue_messages == 0
            || limits.queue_bytes < limits.payload_bytes
        {
            return Err(Error::failed("invalid Topic limits".into()));
        }
        epoch.check()?;
        Ok(Self {
            state: Rc::new(State {
                name: name.into(),
                limits,
                epoch,
                stop: local_tasks::shutdown_token(),
                workers: TaskTracker::new(),
                registrations: RefCell::default(),
                rate: PublicationRate::new(limits.publications_per_second),
            }),
        })
    }

    /// Issue only publication authority. All publishers share the rate budget.
    pub fn publisher(&self) -> (publisher::Client, Rc<Revoker>) {
        self.grant(&[key(publisher::Client::publish_request)])
    }

    /// Issue subscription authority and permission to cancel and wait on returned handles.
    pub fn subscriber(&self) -> (subscriber::Client<payload::Owned>, Rc<Revoker>) {
        self.grant(&[
            key(subscriber::Client::<payload::Owned>::subscribe_request),
            key(subscription::Client::cancel_request),
            key(subscription::Client::wait_request),
        ])
    }

    /// Issue both rights and access to the descriptive name.
    pub fn combined(&self) -> (topic::Client<payload::Owned>, Rc<Revoker>) {
        self.grant(&[
            key(topic::Client::<payload::Owned>::name_request),
            key(publisher::Client::publish_request),
            key(subscriber::Client::<payload::Owned>::subscribe_request),
            key(subscription::Client::cancel_request),
            key(subscription::Client::wait_request),
        ])
    }

    fn grant<C: FromClientHook>(&self, keys: &[MethodKey]) -> (C, Rc<Revoker>) {
        let revoker = Rc::new(Revoker(self.state.stop.child_token()));
        let methods = keys.iter().fold(Allowlist::new(), |policy, key| {
            policy.allow(key.interface_id, key.method_id)
        });
        let policy = GuardedPolicy::new(Box::new(methods))
            .with_guard(Rc::new(self.state.epoch.clone()))
            .with_guard(revoker.clone());
        let client: topic::Client<payload::Owned> = capnp_rpc::new_client(Grant {
            state: Rc::downgrade(&self.state),
            revoker: revoker.clone(),
        });
        (
            membrane_with_guarded_handoff(client, Rc::new(policy)).cast_to(),
            revoker,
        )
    }

    /// Reject new calls and join the workers, including pending callback waits.
    pub async fn shutdown(self) {
        self.state.stop.cancel();
        self.state.workers.close();
        self.state.workers.wait().await;
    }
}

impl Drop for InMemoryTopic {
    fn drop(&mut self) {
        self.state.stop.cancel();
    }
}

struct Grant {
    // A caller can retain a revoked client indefinitely. Only the owner and
    // live workers need to keep the registry and its storage alive.
    state: Weak<State>,
    revoker: Rc<Revoker>,
}

impl Grant {
    // A request can pass hook checks before its server future is polled.
    fn state(&self) -> capnp::Result<Rc<State>> {
        let state = self
            .state
            .upgrade()
            .ok_or_else(|| membrane::revoked_error("Topic closed"))?;
        state.epoch.check()?;
        self.revoker.check()?;
        Ok(state)
    }
}

impl topic::Server<payload::Owned> for Grant {
    async fn name(
        self: Rc<Self>,
        _: topic::NameParams<payload::Owned>,
        mut results: topic::NameResults<payload::Owned>,
    ) -> capnp::Result<()> {
        results.get().set_name(self.state()?.name.as_str());
        Ok(())
    }
}

impl publisher::Server for Grant {
    async fn publish(
        self: Rc<Self>,
        params: publisher::PublishParams,
        _: publisher::PublishResults,
    ) -> capnp::Result<()> {
        let state = self.state()?;
        let data = params.get()?.get_msg()?;
        if data.len() > state.limits.payload_bytes {
            return Err(Error::failed("Topic payload too large".into()));
        }
        state.rate.admit()?;

        // Copy once, only if needed. Each FIFO charges the full payload size.
        let mut shared = None;
        for entry in state
            .registrations
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
        {
            if !entry.stop.is_cancelled() {
                let msg = shared.get_or_insert_with(|| Rc::<[u8]>::from(data));
                entry.queue.borrow_mut().offer(msg.clone(), state.limits);
                entry.ready.notify_one();
            }
        }
        Ok(())
    }
}

impl subscriber::Server<payload::Owned> for Grant {
    async fn subscribe(
        self: Rc<Self>,
        params: subscriber::SubscribeParams<payload::Owned>,
        mut results: subscriber::SubscribeResults<payload::Owned>,
    ) -> capnp::Result<()> {
        let state = self.state()?;
        if state.workers.len() >= state.limits.registrations {
            return Err(Error::overloaded("Topic registration limit reached".into()));
        }
        // The topic can predate the LocalTaskScope that tracks this worker.
        let shutdown = local_tasks::shutdown_token();
        if shutdown.is_cancelled() {
            return Err(membrane::revoked_error("executor shutting down"));
        }
        let callback = params.get()?.get_consumer()?;
        let termination = watch::Sender::new(None);
        let entry = Rc::new(Registration {
            termination: termination.clone(),
            state: state.clone(),
            stop: self.revoker.0.child_token(),
            queue: RefCell::default(),
            ready: Notify::new(),
            #[cfg(test)]
            idle: Notify::new(),
        });
        let weak = Rc::downgrade(&entry);
        state.registrations.borrow_mut().push(weak.clone());
        state
            .workers
            .spawn_local(local_tasks::track(entry.run(callback, shutdown)));

        // The parent policy also applies to returned and pipelined references.
        let handle: subscription::Client = capnp_rpc::new_client(Handle {
            entry: Cell::new(weak),
            termination,
        });
        let policy = MethodProfile::new()
            .allow_method(subscription::Client::cancel_request)
            .expect("generated cancel method")
            .allow_method(subscription::Client::wait_request)
            .expect("generated wait method")
            .build();
        results
            .get()
            .set_subscription(membrane_with_guarded_handoff(handle, Rc::new(policy)));
        Ok(())
    }
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<Rc<[u8]>>,
    bytes: usize,
}

impl Queue {
    fn pop(&mut self) -> Option<Rc<[u8]>> {
        let msg = self.messages.pop_front()?;
        self.bytes -= msg.len();
        Some(msg)
    }

    fn offer(&mut self, msg: Rc<[u8]>, limits: TopicLimits) {
        while self.messages.len() >= limits.queue_messages
            || self.bytes > limits.queue_bytes - msg.len()
        {
            self.pop();
        }
        self.push(msg);
    }

    fn push(&mut self, msg: Rc<[u8]>) {
        self.bytes += msg.len();
        self.messages.push_back(msg);
    }
}

// Keep a fixed-size outcome for repeated waits. Never store or relay
// arbitrary consumer error text through a subscription capability.
#[derive(Clone, Copy)]
enum Termination {
    Closed,
    CallbackFailed,
    Disconnected,
    Revoked,
    Stale,
}

impl Termination {
    fn result(self) -> capnp::Result<()> {
        match self {
            Self::Closed => Ok(()),
            Self::CallbackFailed => Err(Error::failed("Topic callback failed".into())),
            Self::Disconnected => Err(Error::disconnected("Topic callback disconnected".into())),
            Self::Revoked => Err(membrane::revoked_error("Topic grant revoked or shut down")),
            Self::Stale => Err(membrane::stale_epoch_error("Topic epoch retired")),
        }
    }
}

// Only the worker owns a strong reference across awaits. Neither a stale
// handle nor the publication index can retain a callback or its queue.
struct Registration {
    termination: watch::Sender<Option<Termination>>,
    state: Rc<State>,
    stop: CancellationToken,
    queue: RefCell<Queue>,
    ready: Notify,
    #[cfg(test)]
    idle: Notify,
}

impl Registration {
    fn close(&self, cause: Termination) {
        if self.termination.borrow().is_some() {
            return;
        }
        // A final release or callback can race the worker's guard wakeup.
        let cause = if self.state.epoch.check().is_err() {
            Termination::Stale
        } else if self.stop.is_cancelled() {
            Termination::Revoked
        } else {
            cause
        };
        self.stop.cancel();
        self.queue.take();
        self.state
            .registrations
            .borrow_mut()
            .retain(|weak| !std::ptr::eq(weak.as_ptr(), self));
        self.termination.send_replace(Some(cause));
    }

    async fn run(
        self: Rc<Self>,
        callback: consumer::Client<payload::Owned>,
        shutdown: CancellationToken,
    ) {
        let mut epochs = self.state.epoch.receiver.clone();
        let issued = self.state.epoch.issued_seq;
        let cause = tokio::select! {
            biased;
            _ = self.stop.cancelled() => Termination::Revoked,
            _ = shutdown.cancelled() => Termination::Revoked,
            // EpochGuard::fixed has no sender. Only a sequence change retires it.
            Ok(_) = epochs.wait_for(|epoch| epoch.seq != issued) => Termination::Stale,
            result = self.deliver(callback, &shutdown) => result,
        };
        self.close(cause);
    }

    async fn deliver(
        &self,
        callback: consumer::Client<payload::Owned>,
        shutdown: &CancellationToken,
    ) -> Termination {
        loop {
            let msg = self.queue.borrow_mut().pop();
            let Some(msg) = msg else {
                #[cfg(test)]
                self.idle.notify_one();
                self.ready.notified().await;
                continue;
            };
            // An acknowledgement can race retirement within the same poll.
            if self.stop.is_cancelled()
                || shutdown.is_cancelled()
                || self.state.epoch.check().is_err()
            {
                return Termination::Revoked;
            }
            let mut call = callback.consume_request();
            call.get().init_msg().set_data(&msg);
            drop(msg);
            if let Err(error) = call.send().promise.await {
                return match error.kind {
                    capnp::ErrorKind::Disconnected => Termination::Disconnected,
                    _ => Termination::CallbackFailed,
                };
            }
            // A local callback can acknowledge and publish again in one poll.
            tokio::task::consume_budget().await;
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.close(Termination::Revoked);
    }
}

struct Handle {
    entry: Cell<Weak<Registration>>,
    termination: watch::Sender<Option<Termination>>,
}

impl Handle {
    fn close(&self) {
        if let Some(entry) = self.entry.take().upgrade() {
            entry.close(Termination::Closed);
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.close();
    }
}

impl subscription::Server for Handle {
    async fn cancel(
        self: Rc<Self>,
        _: subscription::CancelParams,
        _: subscription::CancelResults,
    ) -> capnp::Result<()> {
        self.close();
        Ok(())
    }

    fn wait(
        self: Rc<Self>,
        _: subscription::WaitParams,
        _: subscription::WaitResults,
    ) -> impl std::future::Future<Output = capnp::Result<()>> + 'static {
        // Dispatch must release self before the first await. Only the watch
        // receiver belongs to the pending RPC. Dropping it frees its slot.
        if let Some(outcome) = *self.termination.borrow() {
            return Promise::from_future(std::future::ready(outcome.result()));
        }
        if self.termination.receiver_count() >= MAX_PENDING_WAITS {
            return Promise::err(Error::overloaded("Topic wait limit reached".into()));
        }
        let mut rx = self.termination.subscribe();
        Promise::from_future(async move {
            let outcome = rx
                .wait_for(Option::is_some)
                .await
                .map_err(|_| Error::disconnected("Topic subscription lost".into()))?;
            outcome.expect("terminal outcome").result()
        })
    }
}
