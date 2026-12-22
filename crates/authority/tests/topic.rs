//! Exercise the separately generated guest and native bindings on local RPC hooks.
use authority::topic_capnp::{self as native, publisher, subscriber, subscription, topic};
use call_guard::{
    call_failure_code, membrane_with_guarded_handoff, Allowlist, CallFailureCode, GuardedPolicy,
    MethodKey, MethodProfile, RevocationGuard,
};
use capnp::capability::{FromClientHook, FromTypelessPipeline};
use capnp::traits::{HasTypeId, Owned, Pipelined};
use std::cell::Cell;
use std::rc::Rc;
use system::topic_capnp as guest;

fn capture<C: FromClientHook + HasTypeId, R>(method: fn(&C) -> R) -> MethodKey {
    let keys = MethodProfile::new()
        .allow_method(method)
        .unwrap()
        .method_keys();
    assert_eq!(keys, [MethodKey::new(C::TYPE_ID, 0)]);
    keys[0]
}

fn methods<T: Owned + 'static>() -> [MethodKey; 5] {
    [
        capture(publisher::Client::publish_request),
        capture(subscriber::Client::<T>::subscribe_request),
        capture(topic::Client::<T>::name_request),
        capture(subscription::Client::cancel_request),
        capture(native::consumer::Client::<T>::consume_request),
    ]
}

#[test]
fn method_keys_identify_declaring_interfaces_across_instantiations() {
    let wait = MethodProfile::new()
        .allow_method(subscription::Client::wait_request)
        .unwrap();
    let guest_wait = MethodProfile::new()
        .allow_method(guest::subscription::Client::wait_request)
        .unwrap();
    assert_eq!(
        wait.method_keys(),
        [MethodKey::new(subscription::Client::TYPE_ID, 1)]
    );
    assert_eq!(guest_wait.method_keys(), wait.method_keys());
    let keys = methods::<native::payload::Owned>();
    assert_eq!(keys, methods::<authority::system_capnp::node_stat::Owned>());
    assert_eq!(
        keys.map(|key| key.interface_id),
        [
            0xc91c_66f7_f707_1d03,
            0x8098_7224_5ce1_1247,
            0xc9e0_6d94_cc11_ba5e,
            0x8ac8_e17b_195f_7ada,
            0xe584_4f47_eb7c_11d3,
        ]
    );
    assert_eq!(native::payload::Reader::TYPE_ID, 0x9111_32c7_6a27_cfcd);
    assert_eq!(
        guest::payload::Reader::TYPE_ID,
        native::payload::Reader::TYPE_ID
    );
}

#[derive(Default)]
struct Cancellations {
    calls: Cell<usize>,
    releases: Cell<usize>,
}

struct Handle {
    counts: Rc<Cancellations>,
    active: Cell<bool>,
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

// Dispatch probe only. Publish never calls the consumer. Subscribe exercises
// one reverse call with a fixed sample independent of publication.
struct Probe<T: Owned> {
    sample: fn(T::Builder<'_>),
    publications: Cell<usize>,
    rejection: Cell<Option<capnp::Error>>,
    subscriptions: Cell<usize>,
    cancellations: Rc<Cancellations>,
}

impl<T: Owned> Probe<T> {
    fn new(sample: fn(T::Builder<'_>)) -> Rc<Self> {
        Rc::new(Self {
            sample,
            publications: Cell::new(0),
            rejection: Cell::new(None),
            subscriptions: Cell::new(0),
            cancellations: Rc::default(),
        })
    }
}

impl<T: Owned + 'static> publisher::Server for Probe<T> {
    async fn publish(
        self: Rc<Self>,
        params: publisher::PublishParams,
        _: publisher::PublishResults,
    ) -> capnp::Result<()> {
        assert_eq!(params.get()?.get_msg()?, b"probe");
        self.publications.update(|n| n + 1);
        match self.rejection.take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl<T: Owned + Unpin + 'static> subscriber::Server<T> for Probe<T> {
    async fn subscribe(
        self: Rc<Self>,
        params: subscriber::SubscribeParams<T>,
        mut results: subscriber::SubscribeResults<T>,
    ) -> capnp::Result<()> {
        self.subscriptions.update(|n| n + 1);
        let mut call = params.get()?.get_consumer()?.consume_request();
        (self.sample)(call.get().init_msg());
        call.send().promise.await?;
        let handle: subscription::Client = capnp_rpc::new_client(Handle {
            counts: self.cancellations.clone(),
            active: Cell::new(true),
        });
        let policy = MethodProfile::new()
            .allow_method(subscription::Client::cancel_request)
            .unwrap()
            .build();
        results
            .get()
            .set_subscription(membrane_with_guarded_handoff(handle, Rc::new(policy)));
        Ok(())
    }
}

impl<T: Owned + Unpin + 'static> topic::Server<T> for Probe<T> {
    async fn name(
        self: Rc<Self>,
        _: topic::NameParams<T>,
        mut results: topic::NameResults<T>,
    ) -> capnp::Result<()> {
        results.get().set_name("probe");
        Ok(())
    }
}

struct Observer<T: Owned> {
    check: fn(T::Reader<'_>) -> capnp::Result<()>,
    calls: Cell<usize>,
}

impl<T: Owned + 'static> guest::consumer::Server<T> for Observer<T> {
    async fn consume(
        self: Rc<Self>,
        params: guest::consumer::ConsumeParams<T>,
        _: guest::consumer::ConsumeResults<T>,
    ) -> capnp::Result<()> {
        self.calls.update(|n| n + 1);
        (self.check)(params.get()?.get_msg()?)
    }
}

async fn publish(client: guest::publisher::Client) -> capnp::Result<()> {
    let mut call = client.publish_request();
    call.get().set_msg(b"probe");
    call.send().promise.await?;
    Ok(())
}

async fn exercise<N, G>(
    sample: fn(N::Builder<'_>),
    check: fn(G::Reader<'_>) -> capnp::Result<()>,
) -> capnp::Result<()>
where
    N: Owned + Unpin + 'static,
    G: Owned + Unpin + Pipelined + 'static,
    G::Pipeline: FromTypelessPipeline,
{
    let probe = Probe::<N>::new(sample);
    let native: topic::Client<N> = capnp_rpc::new_client_from_rc(probe.clone());
    let [publish_key, subscribe, name, cancel, consume] = methods::<N>();
    // The returned handle inherits the grant's method restrictions.
    let policy = [publish_key, subscribe, name, cancel]
        .into_iter()
        .fold(Allowlist::new(), |policy, key| {
            policy.allow(key.interface_id, key.method_id)
        });
    let client: guest::topic::Client<G> =
        membrane_with_guarded_handoff(native, Rc::new(policy)).cast_to();
    let response = client.name_request().send().promise.await?;
    assert_eq!(response.get()?.get_name()?, "probe");
    publish(client.clone().cast_to()).await?;
    assert_eq!(probe.publications.get(), 1);

    let observer = Rc::new(Observer::<G> {
        check,
        calls: Cell::new(0),
    });
    let callback: guest::consumer::Client<G> = capnp_rpc::new_client_from_rc(observer.clone());
    let policy = Allowlist::new().allow(consume.interface_id, consume.method_id);
    let subscriber: guest::subscriber::Client<G> = client.cast_to();
    let callback = membrane_with_guarded_handoff(callback, Rc::new(policy));
    let subscribe = || {
        let mut call = subscriber.subscribe_request();
        call.get().set_consumer(callback.clone());
        call.send()
    };
    let sibling = subscribe().promise.await?.get()?.get_subscription()?;
    let pending = subscribe();
    let first = pending.pipeline.get_subscription().cancel_request().send();
    let response = pending.promise.await?;
    first.promise.await?;
    assert_eq!(observer.calls.get(), 2);
    assert_eq!(probe.cancellations.releases.get(), 1);
    let handle = response.get()?.get_subscription()?;
    handle.cancel_request().send().promise.await?;
    assert_eq!(probe.cancellations.calls.get(), 2);
    assert_eq!(probe.cancellations.releases.get(), 1);
    let denied = publish(handle.cast_to()).await.unwrap_err();
    assert_eq!(
        call_failure_code(&denied),
        Some(CallFailureCode::PermissionDenied)
    );
    assert_eq!(probe.publications.get(), 1);
    sibling.cancel_request().send().promise.await?;
    assert_eq!(probe.cancellations.releases.get(), 2);

    Ok(())
}

#[tokio::test]
async fn recasting_a_revoked_subscriber_cannot_reach_a_sibling_grant() -> capnp::Result<()> {
    type GuestStat = system::system_capnp::node_stat::Owned;
    let a = Probe::<native::payload::Owned>::new(|_| unreachable!());
    let b = Probe::<authority::system_capnp::node_stat::Owned>::new(|mut msg| {
        msg.set_connected_peer_count(7);
    });
    let first: subscriber::Client<native::payload::Owned> =
        capnp_rpc::new_client_from_rc(a.clone());
    let second: subscriber::Client<authority::system_capnp::node_stat::Owned> =
        capnp_rpc::new_client_from_rc(b.clone());
    // Both references allow the same method keys. Only the first guard retires.
    let [_, subscribe, _, cancel, consume] = methods::<native::payload::Owned>();
    let grant = |guard| {
        let policy = Allowlist::new()
            .allow(subscribe.interface_id, subscribe.method_id)
            .allow(cancel.interface_id, cancel.method_id);
        Rc::new(GuardedPolicy::new(Box::new(policy)).with_guard(guard))
    };
    let guard = RevocationGuard::new();
    let first = membrane_with_guarded_handoff(first, grant(guard.clone()));
    let second = membrane_with_guarded_handoff(second, grant(RevocationGuard::new()));
    let observer = Rc::new(Observer::<GuestStat> {
        check: |msg| {
            assert_eq!(msg.get_connected_peer_count(), 7);
            Ok(())
        },
        calls: Cell::new(0),
    });
    let callback: guest::consumer::Client<GuestStat> =
        capnp_rpc::new_client_from_rc(observer.clone());
    let policy = Allowlist::new().allow(consume.interface_id, consume.method_id);
    let callback = membrane_with_guarded_handoff(callback, Rc::new(policy));
    let subscribe = |client: guest::subscriber::Client<GuestStat>| {
        let mut call = client.subscribe_request();
        call.get().set_consumer(callback.clone());
        call.send().promise
    };
    guard.revoke();
    let error = subscribe(first.cast_to())
        .await
        .err()
        .expect("revoked grant");
    assert_eq!(
        call_failure_code(&error),
        Some(CallFailureCode::TargetRevoked)
    );
    assert_eq!((a.subscriptions.get(), b.subscriptions.get()), (0, 0));
    let sibling = subscribe(second.cast_to())
        .await?
        .get()?
        .get_subscription()?;
    assert_eq!((a.subscriptions.get(), b.subscriptions.get()), (0, 1));
    assert_eq!(observer.calls.get(), 1);
    sibling.cancel_request().send().promise.await?;
    assert_eq!(b.cancellations.releases.get(), 1);
    Ok(())
}

#[tokio::test]
async fn publisher_observes_rejection_without_retry_or_unauthorized_dispatch() {
    let probe = Probe::<native::payload::Owned>::new(|_| unreachable!());
    let native: topic::Client<native::payload::Owned> =
        capnp_rpc::new_client_from_rc(probe.clone());
    let [publish_key, _, name, _, _] = methods::<native::payload::Owned>();
    let guard = RevocationGuard::new();
    let policy = Allowlist::new().allow(publish_key.interface_id, publish_key.method_id);
    let policy = GuardedPolicy::new(Box::new(policy)).with_guard(guard.clone());
    let publisher: guest::publisher::Client =
        membrane_with_guarded_handoff(native.clone(), Rc::new(policy)).cast_to();

    // Inject server failures without choosing production limits or error text.
    for error in [
        capnp::Error::failed("oversized".into()),
        capnp::Error::overloaded("rate limited".into()),
    ] {
        probe.rejection.set(Some(error.clone()));
        let received = publish(publisher.clone()).await.unwrap_err();
        assert_eq!(received.kind, error.kind);
        assert_eq!(received.extra, error.extra);
    }
    assert_eq!(probe.publications.get(), 2);

    let restricted = membrane_with_guarded_handoff(
        native,
        Rc::new(Allowlist::new().allow(name.interface_id, name.method_id)),
    );
    let denied = publish(restricted.cast_to()).await.unwrap_err();
    assert_eq!(
        call_failure_code(&denied),
        Some(CallFailureCode::PermissionDenied)
    );
    guard.revoke();
    let revoked = publish(publisher).await.unwrap_err();
    assert_eq!(
        call_failure_code(&revoked),
        Some(CallFailureCode::TargetRevoked)
    );
    assert_eq!(probe.publications.get(), 2);
}

#[tokio::test]
async fn inherited_dispatch_acknowledgements_and_pipelined_cancel() -> capnp::Result<()> {
    exercise::<native::payload::Owned, guest::payload::Owned>(
        |mut msg| msg.set_data(b"bytes"),
        |msg| {
            assert_eq!(msg.get_data()?, b"bytes");
            Ok(())
        },
    )
    .await?;
    // Reuse a different generated struct to check that T controls the wire layout.
    exercise::<authority::system_capnp::node_stat::Owned, system::system_capnp::node_stat::Owned>(
        |mut msg| msg.set_connected_peer_count(7),
        |msg| {
            assert_eq!(msg.get_connected_peer_count(), 7);
            Ok(())
        },
    )
    .await
}

#[tokio::test]
async fn discovery_bindings_share_method_keys_and_datagram_layout() -> capnp::Result<()> {
    use authority::discovery_capnp as host;
    use system::discovery_capnp as cell;

    let ids = [
        0xf1ca_5a62_13a1_824c,
        0xdaef_941c_acaf_24c9,
        0x9036_4404_6d2a_e01c,
    ];
    assert_eq!(
        [
            host::socket_address::Reader::TYPE_ID,
            host::datagram::Reader::TYPE_ID,
            host::candidate_sink::Client::TYPE_ID
        ],
        ids
    );
    assert_eq!(
        [
            cell::socket_address::Reader::TYPE_ID,
            cell::datagram::Reader::TYPE_ID,
            cell::candidate_sink::Client::TYPE_ID
        ],
        ids
    );
    let submit = capture(host::candidate_sink::Client::submit_request);
    assert_eq!(
        submit,
        capture(cell::candidate_sink::Client::submit_request)
    );
    let keys = methods::<host::datagram::Owned>();
    assert_eq!(keys, methods::<native::payload::Owned>());
    assert!(!keys.contains(&submit));

    exercise::<host::datagram::Owned, cell::datagram::Owned>(
        |mut msg| {
            msg.set_data(b"announcement");
            let mut source = msg.init_source();
            source.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
            source.set_port(49001);
        },
        |msg| {
            assert_eq!(msg.get_data()?, b"announcement");
            let source = msg.get_source()?;
            assert_eq!(source.get_ipv4(), 0xc000_0216);
            assert_eq!(source.get_port(), 49001);
            Ok(())
        },
    )
    .await
}
