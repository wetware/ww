use super::*;
use capnp::traits::HasTypeId;
use futures::executor::block_on;
use membrane::{MethodKey, MethodProfile};
use std::cell::Cell;
use topic_capnp::subscription;

#[derive(Default)]
struct CancellationCounts {
    calls: Cell<usize>,
    releases: Cell<usize>,
}

struct Handle {
    active: Cell<bool>,
    counts: Rc<CancellationCounts>,
}

impl subscription::Server for Handle {
    async fn cancel(
        self: Rc<Self>,
        _: subscription::CancelParams,
        _: subscription::CancelResults,
    ) -> capnp::Result<()> {
        self.counts.calls.update(|n| n + 1);
        if self.active.replace(false) {
            self.counts.releases.update(|n| n + 1);
        }
        Ok(())
    }
}

// The dispatch probe has no broker or queue. Each subscribe call invokes
// the supplied callback with one type-specific constant.
struct Endpoint<T: Owned> {
    sample: fn(T::Builder<'_>),
    publications: Cell<usize>,
    callbacks: Cell<usize>,
    counts: Rc<CancellationCounts>,
}

impl<T: Owned + 'static> publisher::Server for Endpoint<T> {
    async fn publish(self: Rc<Self>, params: publisher::PublishParams) -> capnp::Result<()> {
        assert_eq!(params.get()?.get_msg()?, b"probe");
        self.publications.update(|n| n + 1);
        Ok(())
    }
}

impl<T: Owned + 'static> subscriber::Server<T> for Endpoint<T> {
    async fn subscribe(
        self: Rc<Self>,
        params: subscriber::SubscribeParams<T>,
        mut results: subscriber::SubscribeResults<T>,
    ) -> capnp::Result<()> {
        let mut request = params.get()?.get_consumer()?.consume_request();
        (self.sample)(request.get().init_msg());
        request.send().await?;
        self.callbacks.update(|n| n + 1);
        results
            .get()
            .set_subscription(capnp_rpc::new_client(Handle {
                active: Cell::new(true),
                counts: self.counts.clone(),
            }));
        Ok(())
    }
}

impl<T: Owned + 'static> topic::Server<T> for Endpoint<T> {
    async fn name(
        self: Rc<Self>,
        _: topic::NameParams<T>,
        mut results: topic::NameResults<T>,
    ) -> capnp::Result<()> {
        results.get().set_name("example");
        Ok(())
    }
}

fn exercise<T>(sample: fn(T::Builder<'_>))
where
    T: Owned + Unpin + Pipelined + 'static,
    T::Pipeline: FromTypelessPipeline,
    Probe: consumer::Server<T>,
{
    let server = Rc::new(Endpoint::<T> {
        sample,
        publications: Cell::new(0),
        callbacks: Cell::new(0),
        counts: Rc::default(),
    });
    let client: topic::Client<T> = capnp_rpc::new_client_from_rc(server.clone());
    // Recursive wrapping also checks cancel on the returned Subscription.
    // Consumer is a parameter supplied by the caller.
    let profile = [
        capture(publisher::Client::publish_request),
        capture(subscriber::Client::<T>::subscribe_request),
        capture(topic::Client::<T>::name_request),
        capture(subscription::Client::cancel_request),
    ];
    let policy = profile
        .into_iter()
        .fold(membrane::Allowlist::new(), |policy, key| {
            policy.allow(key.interface_id, key.method_id)
        });
    let grant = membrane::membrane_with_guarded_handoff(client, Rc::new(policy));
    block_on(inspect(grant)).unwrap();
    assert_eq!(server.publications.get(), 1);
    assert_eq!(server.callbacks.get(), 1);
    assert_eq!(server.counts.calls.get(), 2);
    assert_eq!(server.counts.releases.get(), 1);
}

#[test]
fn inherited_dispatch_and_streaming_callbacks() {
    exercise::<payload::Owned>(|mut msg| msg.set_data(b"payload"));
    exercise::<frame::Owned>(|mut msg| {
        msg.set_sequence(7);
        msg.set_data(b"frame");
    });
}

fn capture<C: FromClientHook + HasTypeId, R>(method: fn(&C) -> R) -> MethodKey {
    let keys = MethodProfile::new()
        .allow_method(method)
        .unwrap()
        .method_keys();
    assert_eq!(keys, [MethodKey::new(C::TYPE_ID, 0)]);
    keys[0]
}

#[test]
fn method_capture_uses_declaring_interface() {
    let publish = capture(publisher::Client::publish_request);
    let subscribe = capture(subscriber::Client::<payload::Owned>::subscribe_request);
    let consume = capture(consumer::Client::<payload::Owned>::consume_request);
    let name = capture(topic::Client::<payload::Owned>::name_request);
    assert_eq!(
        subscribe,
        capture(subscriber::Client::<frame::Owned>::subscribe_request)
    );
    assert_eq!(
        consume,
        capture(consumer::Client::<frame::Owned>::consume_request)
    );
    assert_eq!(name, capture(topic::Client::<frame::Owned>::name_request));
    let cancel = capture(subscription::Client::cancel_request);
    let keys = std::collections::HashSet::from([publish, subscribe, consume, name, cancel]);
    assert_eq!(keys.len(), 5);
}
