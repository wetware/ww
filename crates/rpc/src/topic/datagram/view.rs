//! Host-owned, read-only snapshot capability. The observer retains the
//! owner and explicitly withdraws grants before asynchronous teardown.
use super::{datagram, topic, DatagramTopic, EpochGuard, Error, Revoker};
use authority::discovery_capnp::{candidate_sink, interfaces};
use membrane::{membrane_with_guarded_handoff, CallGuard, GuardedPolicy, MethodProfile};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    num::NonZeroU16,
    rc::{Rc, Weak},
};
use tokio::sync::watch;

struct Entry {
    topic: topic::Client<datagram::Owned>,
    revoke_topic: Rc<Revoker>,
    sink: candidate_sink::Client,
    revoke_sink: Rc<Revoker>,
    // Only the entry owns the native target. Retained replies hold a weak proxy.
    _sink_owner: Rc<dyn std::any::Any>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.revoke_sink.revoke();
        self.revoke_topic.revoke();
    }
}

// The membrane checks at send time. Retirement can still precede dispatch
// or interrupt a suspended submission. Poll the native server directly so
// cancellation drops its future without another queued RPC.
struct ScopedSink<S> {
    target: Weak<S>,
    epoch: EpochGuard,
    revoke: Rc<Revoker>,
}

impl<S: candidate_sink::Server> candidate_sink::Server for ScopedSink<S> {
    async fn submit(
        self: Rc<Self>,
        params: candidate_sink::SubmitParams,
        results: candidate_sink::SubmitResults,
    ) -> capnp::Result<()> {
        self.epoch.check()?;
        self.revoke.check()?;
        let target = self.target.upgrade().ok_or_else(closed)?;
        let mut epochs = self.epoch.receiver.clone();
        tokio::select! {
            biased;
            _ = self.revoke.0.cancelled() => Err(membrane::revoked_error("interface retired")),
            Ok(_) = epochs.wait_for(|epoch| epoch.seq != self.epoch.issued_seq) =>
                Err(membrane::stale_epoch_error("interface epoch retired")),
            result = target.submit(params, results) => result,
        }
    }
}

fn closed() -> Error {
    Error::disconnected("interface view closed".into())
}

/// One bounded inventory per delegation scope on the Host LocalSet.
/// Clients and pending calls hold only weak references to this owner.
/// A view grants access to future generations as well as current ones.
pub struct InterfaceView {
    epoch: EpochGuard,
    limit: NonZeroU16,
    entries: RefCell<BTreeMap<u64, Entry>>,
    revision: watch::Sender<u64>,
}

impl InterfaceView {
    pub fn new(epoch: EpochGuard, limit: NonZeroU16) -> Rc<Self> {
        Rc::new(Self {
            epoch,
            limit,
            entries: RefCell::default(),
            revision: watch::channel(1).0,
        })
    }

    pub fn client(self: &Rc<Self>) -> interfaces::Client {
        capnp_rpc::new_client(Server(Rc::downgrade(self)))
    }

    /// The single outstanding watch slot is shared across all aliases.
    pub fn has_waiter(&self) -> bool {
        self.revision.receiver_count() != 0
    }

    fn check(&self) -> capnp::Result<()> {
        self.epoch.check()?;
        if *self.revision.borrow() == 0 {
            return Err(closed());
        }
        Ok(())
    }

    /// Require the same live epoch channel, even if sequence numbers match.
    pub fn check_epoch(&self, epoch: &EpochGuard) -> capnp::Result<()> {
        self.check()?;
        epoch.check()?;
        if !self.epoch.receiver.same_channel(&epoch.receiver) {
            return Err(Error::failed("different interface epoch".into()));
        }
        Ok(())
    }

    fn next(&self) -> capnp::Result<u64> {
        self.check()?;
        let current = *self.revision.borrow();
        current.checked_add(1).ok_or_else(|| {
            // Never reuse a generation key, even on counter exhaustion.
            self.entries.borrow_mut().clear();
            self.revision.send_replace(0);
            closed()
        })
    }

    /// Issue a fresh pair, optionally replacing a specific generation in
    /// one revision. The Host must supply a sink scoped to this interface.
    /// The returned number correlates snapshots only within this view.
    /// The native sink must commit synchronously and tolerate cancellation
    /// before admission. Revocation cannot undo a completed admission.
    pub fn publish<S: candidate_sink::Server>(
        &self,
        replace: Option<u64>,
        topic: &DatagramTopic,
        target: Rc<S>,
    ) -> capnp::Result<u64> {
        let next = self.next()?;
        topic.port().check()?;
        self.check_epoch(&topic.endpoint.epoch)?;
        let mut entries = self.entries.borrow_mut();
        if let Some(id) = replace {
            if !entries.contains_key(&id) {
                return Err(membrane::revoked_error("interface retired"));
            }
        } else if entries.len() >= usize::from(self.limit.get()) {
            return Err(Error::overloaded("interface limit".into()));
        }
        let revoke_sink = Rc::new(Revoker(tokio_util::sync::CancellationToken::new()));
        let methods = MethodProfile::new()
            .allow_method(candidate_sink::Client::submit_request)
            .expect("generated CandidateSink.submit")
            .build();
        let policy = GuardedPolicy::new(Box::new(methods))
            .with_guard(Rc::new(self.epoch.clone()))
            .with_guard(revoke_sink.clone());
        let sink = capnp_rpc::new_client(ScopedSink {
            target: Rc::downgrade(&target),
            epoch: self.epoch.clone(),
            revoke: revoke_sink.clone(),
        });
        let sink = membrane_with_guarded_handoff(sink, Rc::new(policy));
        let (topic, revoke_topic) = topic.combined();
        if let Some(id) = replace {
            entries.remove(&id);
        }
        entries.insert(
            next,
            Entry {
                topic,
                revoke_topic,
                sink,
                revoke_sink,
                _sink_owner: target,
            },
        );
        self.revision.send_replace(next);
        Ok(next)
    }

    /// Late cleanup for an older generation cannot withdraw its successor.
    pub fn withdraw(&self, generation: u64) -> capnp::Result<()> {
        // Release the native target even when epoch retirement prevents
        // another revision. Retained replies own only a weak sink proxy.
        if self.entries.borrow_mut().remove(&generation).is_none() {
            return self.check();
        }
        let next = self.next()?;
        self.revision.send_replace(next);
        Ok(())
    }

    /// Withdraw every grant on observer failure. A fresh observation can
    /// repopulate the same view. An empty inventory is a valid snapshot.
    pub fn clear(&self) -> capnp::Result<()> {
        let next = self.next()?;
        self.entries.borrow_mut().clear();
        self.revision.send_replace(next);
        Ok(())
    }
}

struct Server(Weak<InterfaceView>);

impl interfaces::Server for Server {
    async fn watch(
        self: Rc<Self>,
        params: interfaces::WatchParams,
        mut results: interfaces::WatchResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after();
        let view = self.0.upgrade().ok_or_else(closed)?;
        view.check()?;
        // No await between capacity check, registration and comparison.
        // Dropping the RPC future drops the sole waiter, including on cancellation.
        if view.has_waiter() {
            return Err(Error::overloaded("watch already pending".into()));
        }
        let mut changes = view.revision.subscribe();
        let current = *changes.borrow_and_update();
        if after > current {
            return Err(Error::failed("future revision".into()));
        }
        if after == current {
            let mut epochs = view.epoch.receiver.clone();
            let issued = view.epoch.issued_seq;
            drop(view);
            tokio::select! {
                result = changes.changed() => result.map_err(|_| closed())?,
                Ok(_) = epochs.wait_for(|epoch| epoch.seq != issued) => {}
            }
        }
        let view = self.0.upgrade().ok_or_else(closed)?;
        view.check()?;
        let mut out = results.get();
        out.set_revision(*view.revision.borrow());
        let entries = view.entries.borrow();
        let mut list = out.init_interfaces(entries.len() as u32);
        for (i, (&generation, entry)) in entries.iter().enumerate() {
            let mut row = list.reborrow().get(i as u32);
            row.set_generation(generation);
            row.set_topic(entry.topic.clone());
            row.set_sink(entry.sink.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{owner, run};
    use super::*;

    struct Sink;
    impl candidate_sink::Server for Sink {
        async fn submit(
            self: Rc<Self>,
            _: candidate_sink::SubmitParams,
            _: candidate_sink::SubmitResults,
        ) -> capnp::Result<()> {
            Ok(())
        }
    }

    struct Blocked(Rc<tokio::sync::Notify>);

    impl candidate_sink::Server for Blocked {
        async fn submit(
            self: Rc<Self>,
            _: candidate_sink::SubmitParams,
            _: candidate_sink::SubmitResults,
        ) -> capnp::Result<()> {
            self.0.notify_one();
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn retirement_drops_pending_submission_despite_retained_snapshot() {
        use membrane::{call_failure_code, CallFailureCode};
        run(async {
            let topic = owner()?;
            let view = InterfaceView::new(topic.endpoint.epoch.clone(), NonZeroU16::MIN);
            let started = Rc::new(tokio::sync::Notify::new());
            let target = Rc::new(Blocked(started.clone()));
            let weak = Rc::downgrade(&target);
            let id = view.publish(None, &topic, target)?;
            let response = view.client().watch_request().send().promise.await?;
            let retained = response.get()?.get_interfaces()?.get(0).get_sink()?;
            let (result, ()) = tokio::join!(retained.submit_request().send().promise, async {
                started.notified().await;
                view.withdraw(id).unwrap();
            });
            assert_eq!(
                call_failure_code(&result.err().unwrap()),
                Some(CallFailureCode::TargetRevoked)
            );
            assert!(weak.upgrade().is_none());
            assert!(retained.submit_request().send().promise.await.is_err());
            topic.shutdown().await;
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn replacement_is_atomic_and_exhaustion_fails_closed() {
        run(async {
            let topic = owner()?;
            let unrelated = owner()?;
            let view = InterfaceView::new(topic.endpoint.epoch.clone(), NonZeroU16::MIN);
            let sink = Rc::new(Sink);
            let mut id = view.publish(None, &topic, sink.clone())?;
            // Equal epoch numbers from independent channels do not share retirement.
            assert!(view.publish(Some(id), &unrelated, sink.clone()).is_err());
            let retained = view.entries.borrow()[&id].sink.clone();
            retained.submit_request().send().promise.await?;
            let queued = retained.submit_request().send();
            for _ in 0..128 {
                let old = Rc::downgrade(&view.entries.borrow()[&id].revoke_topic);
                id = view.publish(Some(id), &topic, sink.clone())?;
                assert!(old.upgrade().is_none());
            }
            assert!(
                queued.promise.await.is_err(),
                "retired sink dispatched a queued call"
            );
            assert!(retained.submit_request().send().promise.await.is_err());
            let independent: candidate_sink::Client = capnp_rpc::new_client_from_rc(sink.clone());
            independent.submit_request().send().promise.await?;
            view.revision.send_replace(u64::MAX);
            view.withdraw(id - 1)?;
            assert!(view.withdraw(id).is_err());
            assert!(view.entries.borrow().is_empty());
            assert!(view.client().watch_request().send().promise.await.is_err());
            assert!(view.publish(None, &topic, sink).is_err());
            topic.shutdown().await;
            unrelated.shutdown().await;
            Ok(())
        })
        .await;
    }
}
