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
        0xfefa_1b3e_2056_ea3b,
        0xf432_0f69_7ef5_b254,
        0xc8af_fed2_ac09_7d5a,
    ];
    assert_eq!(
        [
            host::socket_address::Reader::TYPE_ID,
            host::datagram::Reader::TYPE_ID,
            host::candidate_sink::Client::TYPE_ID,
            host::interface::Reader::TYPE_ID,
            host::interfaces::Client::TYPE_ID,
        ],
        ids
    );
    assert_eq!(
        [
            cell::socket_address::Reader::TYPE_ID,
            cell::datagram::Reader::TYPE_ID,
            cell::candidate_sink::Client::TYPE_ID,
            cell::interface::Reader::TYPE_ID,
            cell::interfaces::Client::TYPE_ID,
        ],
        ids
    );
    let watch = capture(host::interfaces::Client::watch_request);
    assert_eq!(watch, capture(cell::interfaces::Client::watch_request));
    assert_eq!(watch, MethodKey::new(host::interfaces::Client::TYPE_ID, 0));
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
            assert_eq!(u32::from(source.require_ipv4()?), 0xc000_0216);
            assert_eq!(source.get_port(), 49001);
            Ok(())
        },
    )
    .await
}

#[test]
fn discovery_ipv4_legacy_wire_layout_and_unknown_tag() -> capnp::Result<()> {
    use authority::discovery_capnp::socket_address as host;
    use capnp::{message, serialize};
    use system::discovery_capnp::socket_address as cell;

    // Frozen output of capnp encode with the pre-union SocketAddress.
    let mut legacy = [
        0, 0, 0, 0, 2, 0, 0, 0, // one segment, two words
        0, 0, 0, 0, 1, 0, 0, 0, // one data word, no pointers
        22, 2, 0, 192, 0x69, 0xbf, 0, 0, // IPv4, port, padding
    ];
    let read = |bytes: &[u8]| serialize::read_message(bytes, message::ReaderOptions::new());
    let old = read(&legacy)?;
    let source = old.get_root::<cell::Reader>()?;
    let ip = std::net::Ipv4Addr::new(192, 0, 2, 22);
    assert_eq!(source.require_ipv4()?, ip);
    assert_eq!(source.get_port(), 49001);

    let mut msg = message::Builder::new_default();
    let mut dest = msg.init_root::<host::Builder>();
    dest.set_ip(ip.into());
    dest.set_port(49001);
    let bytes = serialize::write_message_to_words(&msg);
    // The old reader ignores the additional pointer. Its data word is unchanged.
    assert_eq!(&bytes[16..24], &legacy[16..24]);
    legacy[22] = 2;
    let unknown = read(&legacy)?;
    assert!(unknown.get_root::<host::Reader>()?.ip().is_err());
    assert!(unknown.get_root::<cell::Reader>()?.require_ipv4().is_err());
    Ok(())
}

#[test]
fn discovery_ipv6_validates_network_octets_in_both_bindings() -> capnp::Result<()> {
    use authority::discovery_capnp::socket_address as host;
    use capnp::message;
    use system::discovery_capnp::socket_address as cell;
    let ip = "fe80::1234:abcd".parse::<std::net::Ipv6Addr>().unwrap();
    let mut msg = message::Builder::new_default();
    let mut source = msg.init_root::<cell::Builder>();
    source.set_ip(ip.into());
    source.set_port(49001);
    let decoded = msg.get_root_as_reader::<host::Reader>()?;
    assert_eq!(decoded.ip()?, std::net::IpAddr::V6(ip));
    assert_eq!(decoded.get_port(), 49001);
    assert!(decoded.require_ipv4().is_err());
    let host::Ipv6(bytes) = decoded.which()? else {
        panic!("wrong family")
    };
    assert_eq!(bytes?, &ip.octets());
    // Neither an ordinary IPv6 address nor a mapped IPv4 address can
    // pass an IPv4-only reader, including the Cell callback's reader.
    for v6 in [ip, std::net::Ipv4Addr::LOCALHOST.to_ipv6_mapped()] {
        msg.init_root::<host::Builder>().set_ip(v6.into());
        assert_eq!(
            msg.get_root_as_reader::<cell::Reader>()?
                .require_ipv4()
                .unwrap_err()
                .kind,
            capnp::ErrorKind::Unimplemented
        );
    }
    for length in [0, 1, 15, 17, 32] {
        msg.init_root::<host::Builder>()
            .set_ipv6(&[0; 32][..length]);
        assert!(msg.get_root_as_reader::<cell::Reader>()?.ip().is_err());
        assert!(msg.get_root_as_reader::<host::Reader>()?.ip().is_err());
    }
    Ok(())
}

#[test]
fn discovery_candidate_transports_are_explicit_and_unknown_values_rejected() -> capnp::Result<()> {
    use authority::discovery_capnp::{candidate_sink, Transport};
    use capnp::{message, serialize};

    fn submit(transport: Transport) -> capnp::Result<Vec<u8>> {
        let mut msg = message::Builder::new_default();
        {
            let mut params = msg.init_root::<candidate_sink::submit_params::Builder>();
            params.set_peer_id(b"peer");
            let mut candidates = params.init_candidates(1);
            let mut candidate = candidates.reborrow().get(0);
            candidate.set_transport(transport);
            let mut destination = candidate.init_destination();
            destination.set_ipv4(u32::from_be_bytes([192, 0, 2, 22]));
            destination.set_port(2025);
        }
        let mut bytes = Vec::new();
        serialize::write_message(&mut bytes, &msg)?;
        Ok(bytes)
    }

    let tcp = submit(Transport::Tcp)?;
    let quic = submit(Transport::QuicV1)?;
    assert_eq!(tcp.len(), quic.len());
    let index = tcp
        .iter()
        .zip(&quic)
        .position(|(a, b)| a != b && *a + 1 == *b)
        .expect("transport field byte");
    let mut raw = tcp;
    raw[index] = 2;
    let unknown = serialize::read_message(&raw[..], message::ReaderOptions::new())?;
    let params = unknown.get_root::<candidate_sink::submit_params::Reader>()?;
    let candidates = params.get_candidates()?;
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates.get(0).require_transport().unwrap_err().kind,
        capnp::ErrorKind::Failed
    );
    assert!(Transport::try_from(2).is_err());
    Ok(())
}

#[test]
fn discovery_listen_suffixes_are_bounded_transport_metadata() -> capnp::Result<()> {
    use authority::discovery_capnp as host;
    use authority::discovery_types::{
        encode_listen_suffix, parse_listen_suffix, validate_listen_suffixes, MAX_LISTEN_SUFFIXES,
    };
    use capnp::{message, serialize};
    use system::discovery_capnp as cell;

    let tcp = encode_listen_suffix(host::Transport::Tcp, 2025).unwrap();
    let quic = encode_listen_suffix(host::Transport::QuicV1, 2026).unwrap();
    assert_eq!(tcp, [0x06, 0x07, 0xe9]);
    assert_eq!(quic, [0x91, 0x02, 0x07, 0xea, 0xcd, 0x03]);
    assert_eq!(
        parse_listen_suffix(&tcp),
        Some((host::Transport::Tcp, 2025))
    );
    assert_eq!(
        parse_listen_suffix(&quic),
        Some((host::Transport::QuicV1, 2026))
    );
    assert!(encode_listen_suffix(host::Transport::Tcp, 0).is_none());
    for invalid in [
        &[0x04, 192, 0, 2, 1][..],
        &[0x06, 0, 0],
        &[0x06, 0x07, 0xe9, 0x00],
        &[0x91, 0x02, 0, 0, 0xcd, 0x03],
    ] {
        assert!(parse_listen_suffix(invalid).is_none(), "{invalid:?}");
        assert!(validate_listen_suffixes(&[invalid.to_vec()]).is_err());
    }
    assert!(validate_listen_suffixes(&vec![tcp.clone(); MAX_LISTEN_SUFFIXES + 1]).is_err());

    let mut msg = message::Builder::new_default();
    {
        let mut row = msg.init_root::<host::interface::Builder>();
        row.set_generation(7);
        let mut list = row.init_listen_suffixes(2);
        list.set(0, &tcp);
        list.set(1, &quic);
    }
    let host_row = msg.get_root_as_reader::<host::interface::Reader>()?;
    let cell_row = msg.get_root_as_reader::<cell::interface::Reader>()?;
    assert_eq!(
        host_row.validated_listen_suffixes()?,
        vec![tcp.clone(), quic.clone()]
    );
    assert_eq!(
        cell_row.validated_listen_suffixes()?,
        vec![tcp.clone(), quic.clone()]
    );

    // Older snapshots omit the pointer; an empty list stays request-only.
    let mut msg = message::Builder::new_default();
    msg.init_root::<host::interface::Builder>()
        .set_generation(8);
    let row = msg.get_root_as_reader::<cell::interface::Reader>()?;
    assert!(row.validated_listen_suffixes()?.is_empty());

    let mut msg = message::Builder::new_default();
    {
        let mut row = msg.init_root::<host::interface::Builder>();
        row.set_generation(9);
        row.init_listen_suffixes(2).set(0, &[0x04, 192, 0, 2, 1]);
    }
    let invalid = msg.get_root_as_reader::<host::interface::Reader>()?;
    assert_eq!(
        invalid.validated_listen_suffixes().unwrap_err().kind,
        capnp::ErrorKind::Failed
    );
    let invalid = msg.get_root_as_reader::<cell::interface::Reader>()?;
    assert!(invalid.validated_listen_suffixes().is_err());

    // Entries longer than the bounded suffix size fail before copying.
    let mut msg = message::Builder::new_default();
    {
        let mut row = msg.init_root::<host::interface::Builder>();
        row.set_generation(11);
        let oversized = [0x06; authority::discovery_types::MAX_LISTEN_SUFFIX_BYTES + 1];
        row.init_listen_suffixes(1).set(0, &oversized);
    }
    assert_eq!(
        msg.get_root_as_reader::<host::interface::Reader>()?
            .validated_listen_suffixes()
            .unwrap_err()
            .kind,
        capnp::ErrorKind::Failed
    );
    assert!(msg
        .get_root_as_reader::<cell::interface::Reader>()?
        .validated_listen_suffixes()
        .is_err());

    // Frozen pre-listenSuffixes Interface layout: one data word, two pointers.
    let legacy = [
        0, 0, 0, 0, 4, 0, 0, 0, // one segment, four words
        0, 0, 0, 0, 1, 0, 2, 0, // root: offset 0, data 1, pointers 2
        7, 0, 0, 0, 0, 0, 0, 0, // generation
        0, 0, 0, 0, 0, 0, 0, 0, // topic
        0, 0, 0, 0, 0, 0, 0, 0, // sink
    ];
    let old = serialize::read_message(&legacy[..], message::ReaderOptions::new())?;
    let old_host = old.get_root::<host::interface::Reader>()?;
    assert_eq!(old_host.get_generation(), 7);
    assert!(old_host.validated_listen_suffixes()?.is_empty());
    let old_cell = old.get_root::<cell::interface::Reader>()?;
    assert_eq!(old_cell.get_generation(), 7);
    assert!(old_cell.validated_listen_suffixes()?.is_empty());

    let mut msg = message::Builder::new_default();
    {
        let mut row = msg.init_root::<host::interface::Builder>();
        row.set_generation(10);
        let mut list = row.init_listen_suffixes((MAX_LISTEN_SUFFIXES + 1) as u32);
        for index in 0..=MAX_LISTEN_SUFFIXES {
            list.set(index as u32, &tcp);
        }
    }
    let mut bytes = Vec::new();
    serialize::write_message(&mut bytes, &msg)?;
    let decoded = serialize::read_message(&bytes[..], message::ReaderOptions::new())?;
    assert!(decoded
        .get_root::<host::interface::Reader>()?
        .validated_listen_suffixes()
        .is_err());
    Ok(())
}

#[test]
fn connectivity_bindings_share_method_keys() {
    use authority::discovery_capnp as host;
    use system::discovery_capnp as cell;

    assert_eq!(
        <host::connectivity::Client as HasTypeId>::TYPE_ID,
        0xd7c2_b5a9_e4f1_736c
    );
    let watch = capture(host::connectivity::Client::watch_request);
    assert_eq!(watch, capture(cell::connectivity::Client::watch_request));
    assert_eq!(
        watch,
        MethodKey::new(host::connectivity::Client::TYPE_ID, 0)
    );
    assert_eq!(u16::from(host::Transport::Tcp), 0);
    assert_eq!(u16::from(host::Transport::QuicV1), 1);
    assert_eq!(
        u16::from(cell::Transport::QuicV1),
        u16::from(host::Transport::QuicV1)
    );
}
