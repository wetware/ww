//! Controlled observations and opt-in multicast use the same Topic adapter.
//! The candidate sink is a separate grant.
mod tests;

use authority::{
    topic_capnp::{consumer, payload, publisher, subscriber, subscription, topic},
    EpochGuard,
};
use capnp::Error;
use enforcement::{
    membrane_with_guarded_handoff, Allowlist, CallGuard, GuardedPolicy, MethodProfile,
};
use libp2p_identity::PeerId;
use std::{
    cell::{Cell, RefCell},
    net::{Ipv4Addr, SocketAddrV4},
    rc::{Rc, Weak},
};
use topic_probe::{
    confinement::key,
    datagram_capnp::{candidate_sink, datagram},
};
use ww::rpc::topic::{InMemoryTopic, Revoker, TopicLimits};

const MAX_DATA: usize = 96;
const HEADER: usize = 6;
const FIFO: usize = 2;
const ATTEMPTS_PER_SECOND: usize = 6;
const RECORDS: usize = 3;
const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 1, 2, 3), 44000);
type Topic = topic::Client<datagram::Owned>;

// Object identity distinguishes successive generations, even at the same
// address and index. No integer supplied by the Cell selects a generation.
struct Interface {
    index: u32,
    local: Ipv4Addr,
}

impl Interface {
    // Fixture policy for the controlled link 192.0.2.0/24.
    fn eligible(&self, ip: Ipv4Addr) -> bool {
        ip.octets()[..3] == self.local.octets()[..3]
            && ip != self.local
            && !matches!(ip.octets()[3], 0 | 255)
    }
}

struct Packet<'a> {
    generation: &'a Interface,
    ingress: Option<u32>,
    destination: Option<SocketAddrV4>,
    source: Option<SocketAddrV4>,
    truncated: bool,
    data: &'a [u8],
}

struct Candidate {
    interface: Rc<Interface>,
    address: SocketAddrV4,
    peer: PeerId,
}

// Shared across grants and generations. A manual clock controls the window.
struct Recorder {
    local_peer: PeerId,
    second: Cell<u64>,
    attempts: Cell<(u64, usize)>,
    records: RefCell<Vec<Candidate>>,
}

impl Recorder {
    fn charge(&self) -> capnp::Result<()> {
        let now = self.second.get();
        let (window, count) = self.attempts.get();
        let used = if now == window { count } else { 0 };
        if used >= ATTEMPTS_PER_SECOND {
            return Err(Error::overloaded("submission rate".into()));
        }
        self.attempts.set((now, used + 1));
        Ok(())
    }
}

struct Scope {
    interface: Rc<Interface>,
    epoch: EpochGuard,
    recorder: Rc<Recorder>,
    group: SocketAddrV4,
    ingress: publisher::Client,
    egress: RefCell<Vec<(SocketAddrV4, Vec<u8>)>>,
    ready: tokio::sync::Notify,
    // The socket task can outlive the owner. Its strong Scope reference
    // must not keep candidate admission or transmission alive.
    ingress_guard: Rc<Revoker>,
}

impl Scope {
    fn check(&self) -> capnp::Result<()> {
        self.ingress_guard.check()?;
        self.epoch.check()
    }

    async fn observe(&self, packet: Packet<'_>) -> capnp::Result<()> {
        self.check()?;
        let interface = &*self.interface;
        let source = packet.source.ok_or_else(invalid)?;
        if !std::ptr::eq(interface, packet.generation)
            || packet.ingress != Some(interface.index)
            || packet.destination != Some(self.group)
            || packet.truncated
            || packet.data.len() > MAX_DATA
            // The opt-in loopback probe hears its own publication. The
            // candidate policy still excludes the local address.
            || !(interface.eligible(*source.ip())
                || (interface.local.is_loopback() && *source.ip() == interface.local))
            || source.port() == 0
        {
            return Err(invalid());
        }
        // Keep metadata and bytes together in the production bounded FIFO.
        // This internal publisher never crosses the graft.
        let mut call = self.ingress.publish_request();
        let frame = call.get().init_msg((HEADER + packet.data.len()) as u32);
        frame[..4].copy_from_slice(&source.ip().octets());
        frame[4..HEADER].copy_from_slice(&source.port().to_be_bytes());
        frame[HEADER..].copy_from_slice(packet.data);
        call.send().promise.await?;
        Ok(())
    }

    fn current(scope: &Weak<Self>) -> capnp::Result<Rc<Self>> {
        let scope = scope
            .upgrade()
            .ok_or_else(|| enforcement::revoked_error("interface retired"))?;
        scope.check()?;
        Ok(scope)
    }
}

struct Host {
    scope: Rc<Scope>,
    topic: InMemoryTopic,
}

impl Host {
    fn new(epoch: EpochGuard, recorder: Rc<Recorder>) -> capnp::Result<Self> {
        Self::configured(
            epoch,
            recorder,
            Interface {
                index: 7,
                local: Ipv4Addr::new(192, 0, 2, 1),
            },
            GROUP,
        )
    }

    fn configured(
        epoch: EpochGuard,
        recorder: Rc<Recorder>,
        interface: Interface,
        group: SocketAddrV4,
    ) -> capnp::Result<Self> {
        let topic = InMemoryTopic::new(
            "same",
            epoch.clone(),
            TopicLimits {
                payload_bytes: HEADER + MAX_DATA,
                publications_per_second: 64,
                registrations: 2,
                queue_messages: FIFO,
                queue_bytes: FIFO * (HEADER + MAX_DATA),
            },
        )?;
        let (ingress, ingress_guard) = topic.publisher();
        let scope = Rc::new(Scope {
            interface: Rc::new(interface),
            group,
            ingress,
            ingress_guard,
            ready: Default::default(),
            epoch,
            recorder,
            egress: RefCell::default(),
        });
        Ok(Self { scope, topic })
    }

    async fn observe(&self, packet: Packet<'_>) -> capnp::Result<()> {
        self.scope.observe(packet).await
    }

    fn grant(&self) -> (Topic, Rc<Revoker>) {
        let (subscriber, revoker) = self.topic.subscriber();
        let methods = [
            key(Topic::name_request),
            key(publisher::Client::publish_request),
            key(subscriber::Client::<datagram::Owned>::subscribe_request),
            key(subscription::Client::cancel_request),
            key(subscription::Client::wait_request),
        ]
        .into_iter()
        .fold(Allowlist::new(), |p, k| {
            p.allow(k.interface_id, k.method_id)
        });
        let policy = GuardedPolicy::new(Box::new(methods))
            .with_guard(Rc::new(self.scope.epoch.clone()))
            .with_guard(revoker.clone());
        let client: Topic = capnp_rpc::new_client(Grant {
            scope: Rc::downgrade(&self.scope),
            subscriber,
            revoker: revoker.clone(),
        });
        (
            membrane_with_guarded_handoff(client, Rc::new(policy)),
            revoker,
        )
    }

    fn sink(&self) -> (candidate_sink::Client, Rc<Sink>) {
        let sink = Rc::new(Sink {
            scope: Rc::downgrade(&self.scope),
            revoked: Cell::new(false),
        });
        let policy = MethodProfile::new()
            .allow_method(candidate_sink::Client::submit_request)
            .unwrap()
            .build();
        let client = capnp_rpc::new_client_from_rc(sink.clone());
        (membrane_with_guarded_handoff(client, Rc::new(policy)), sink)
    }

    async fn retire(self) {
        self.topic.shutdown().await;
    }
}

fn invalid() -> Error {
    Error::failed("ineligible address, peer or datagram".into())
}

struct Sink {
    scope: Weak<Scope>,
    revoked: Cell<bool>,
}

impl candidate_sink::Server for Sink {
    async fn submit(
        self: Rc<Self>,
        params: candidate_sink::SubmitParams,
        _: candidate_sink::SubmitResults,
    ) -> capnp::Result<()> {
        if self.revoked.get() {
            return Err(enforcement::revoked_error("sink revoked"));
        }
        let scope = Scope::current(&self.scope)?;
        let recorder = &scope.recorder;
        // Invalid proposals spend the same aggregate budget. No await between
        // checking the generation, charging the budget and recording a hint.
        recorder.charge()?;
        let proposal = params.get()?;
        let destination = proposal.get_destination()?;
        let ip = Ipv4Addr::from(destination.get_ipv4());
        let port = destination.get_port();
        let peer = proposal.get_peer_id()?;
        if !scope.interface.eligible(ip) || !matches!(port, 43144 | 43145) || peer.len() > 64 {
            return Err(invalid());
        }
        let peer = PeerId::from_bytes(peer).map_err(|_| invalid())?;
        if peer == recorder.local_peer {
            return Err(invalid());
        }
        let mut records = recorder.records.borrow_mut();
        if records.len() >= RECORDS {
            return Err(Error::overloaded("recording capacity".into()));
        }
        records.push(Candidate {
            interface: scope.interface.clone(),
            address: SocketAddrV4::new(ip, port),
            peer,
        });
        Ok(())
    }
}

struct Grant {
    scope: Weak<Scope>,
    subscriber: subscriber::Client<payload::Owned>,
    revoker: Rc<Revoker>,
}

impl topic::Server<datagram::Owned> for Grant {
    async fn name(
        self: Rc<Self>,
        _: topic::NameParams<datagram::Owned>,
        mut results: topic::NameResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        results.get().set_name("same");
        Ok(())
    }
}

impl publisher::Server for Grant {
    async fn publish(
        self: Rc<Self>,
        params: publisher::PublishParams,
        _: publisher::PublishResults,
    ) -> capnp::Result<()> {
        self.revoker.check()?;
        let scope = Scope::current(&self.scope)?;
        let data = params.get()?.get_msg()?;
        if data.len() > MAX_DATA {
            return Err(invalid());
        }
        let mut out = scope.egress.borrow_mut();
        if out.len() >= FIFO {
            return Err(Error::overloaded("egress capacity".into()));
        }
        out.push((scope.group, data.to_vec()));
        scope.ready.notify_one();
        Ok(())
    }
}

impl subscriber::Server<datagram::Owned> for Grant {
    async fn subscribe(
        self: Rc<Self>,
        params: subscriber::SubscribeParams<datagram::Owned>,
        mut results: subscriber::SubscribeResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        let mut call = self.subscriber.subscribe_request();
        call.get()
            .set_consumer(capnp_rpc::new_client(Bridge(params.get()?.get_consumer()?)));
        let handle = call.send().promise.await?.get()?.get_subscription()?;
        results.get().set_subscription(handle);
        Ok(())
    }
}

// One adapter per subscription. The production worker awaits the real
// callback and owns cancellation, queueing and the subscription handle.
struct Bridge(consumer::Client<datagram::Owned>);

impl consumer::Server<payload::Owned> for Bridge {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<payload::Owned>,
        _: consumer::ConsumeResults<payload::Owned>,
    ) -> capnp::Result<()> {
        let frame = params.get()?.get_msg()?.get_data()?;
        let mut call = self.0.consume_request();
        let mut msg = call.get().init_msg();
        msg.set_data(&frame[HEADER..]);
        let mut source = msg.init_source();
        source.set_ipv4(u32::from_be_bytes(frame[..4].try_into().unwrap()));
        source.set_port(u16::from_be_bytes(frame[4..HEADER].try_into().unwrap()));
        call.send().promise.await?;
        Ok(())
    }
}
