//! Controlled observations and opt-in multicast use the same Topic adapter.
//! The candidate sink is a separate grant.
mod tests;

use authority::{
    discovery_capnp::{candidate_sink, datagram},
    topic_capnp::{publisher, subscriber, topic},
    EpochGuard,
};
use capnp::Error;
use enforcement::{membrane_with_guarded_handoff, MethodProfile};
use libp2p_identity::PeerId;
use std::{
    cell::{Cell, RefCell},
    net::{Ipv4Addr, SocketAddrV4},
    rc::{Rc, Weak},
    time::Instant,
};
use ww::rpc::topic::{
    datagram::{DatagramLimits, DatagramPort, DatagramTopic},
    Revoker, TopicLimits,
};

const MAX_DATA: usize = 96;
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
    transport: authority::discovery_capnp::Transport,
    address: SocketAddrV4,
    peer: PeerId,
}

// Shared across grants and generations. A manual clock controls the window.
struct Recorder {
    local_peer: PeerId,
    second: Cell<u64>,
    attempts: Cell<(u64, usize)>,
    records: RefCell<Vec<Candidate>>,
    record_limit: usize,
    attempts_per_second: usize,
    accepted_times: RefCell<Vec<Instant>>,
    notify: tokio::sync::Notify,
}

impl Recorder {
    fn charge(&self) -> capnp::Result<()> {
        let now = self.second.get();
        let (window, count) = self.attempts.get();
        let used = if now == window { count } else { 0 };
        if used >= self.attempts_per_second {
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
    port: DatagramPort,
}

impl Scope {
    fn check(&self) -> capnp::Result<()> {
        self.port.check()
    }

    async fn observe(&self, packet: Packet<'_>) -> capnp::Result<()> {
        self.check()?;
        let interface = &*self.interface;
        let source = packet.source.ok_or_else(invalid)?;
        if !std::ptr::eq(interface, packet.generation)
            || packet.ingress != Some(interface.index)
            || packet.destination != Some(self.group)
            || packet.truncated
            // The opt-in loopback probe hears its own publication. The
            // candidate policy still excludes the local address.
            || !(interface.eligible(*source.ip())
                || (interface.local.is_loopback() && *source.ip() == interface.local))
        {
            return Err(invalid());
        }
        self.port.observe(source, packet.data).await
    }

    fn current(scope: &Weak<Self>) -> capnp::Result<Rc<Self>> {
        let scope = scope
            .upgrade()
            .ok_or_else(|| enforcement::revoked_error("interface retired"))?;
        scope.check()?;
        Ok(scope)
    }
}

fn limits() -> DatagramLimits {
    DatagramLimits {
        ingress: TopicLimits {
            payload_bytes: MAX_DATA,
            publications_per_second: 64,
            registrations: 2,
            queue_messages: FIFO,
            queue_bytes: FIFO * (6 + MAX_DATA),
        },
        egress_per_second: 64,
        egress_messages: FIFO,
        egress_bytes: FIFO * MAX_DATA,
    }
}

enum Owner {
    Controlled(DatagramTopic),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Multicast(ww::host::multicast::MulticastTopic),
}

struct Host {
    scope: Rc<Scope>,
    topic: Owner,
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
        let topic = DatagramTopic::new("same", group, epoch.clone(), limits())?;
        let scope = Rc::new(Scope {
            interface: Rc::new(interface),
            group,
            port: topic.port(),
            epoch,
            recorder,
        });
        Ok(Self {
            scope,
            topic: Owner::Controlled(topic),
        })
    }

    async fn observe(&self, packet: Packet<'_>) -> capnp::Result<()> {
        self.scope.observe(packet).await
    }

    fn topic(&self) -> &DatagramTopic {
        match &self.topic {
            Owner::Controlled(topic) => topic,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Owner::Multicast(link) => link.topic(),
        }
    }

    fn grant(&self) -> (Topic, Rc<Revoker>) {
        self.topic().combined()
    }

    fn native_sink(&self) -> Rc<Sink> {
        Rc::new(Sink {
            scope: Rc::downgrade(&self.scope),
            revoked: Cell::new(false),
        })
    }

    fn sink(&self) -> (candidate_sink::Client, Rc<Sink>) {
        let sink = self.native_sink();
        let policy = MethodProfile::new()
            .allow_method(candidate_sink::Client::submit_request)
            .unwrap()
            .build();
        let client = capnp_rpc::new_client_from_rc(sink.clone());
        (membrane_with_guarded_handoff(client, Rc::new(policy)), sink)
    }

    async fn retire(self) {
        match self.topic {
            Owner::Controlled(topic) => topic.shutdown().await,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Owner::Multicast(link) => link.shutdown().await.unwrap(),
        }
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
        let peer = proposal.get_peer_id()?;
        if peer.len() > 64 {
            return Err(invalid());
        }
        let peer = PeerId::from_bytes(peer).map_err(|_| invalid())?;
        if peer == recorder.local_peer {
            return Err(invalid());
        }
        let candidates = proposal.get_candidates()?;
        let count = candidates.len() as usize;
        if count == 0 || count > authority::discovery_types::MAX_CANDIDATES {
            return Err(invalid());
        }
        let mut parsed = Vec::with_capacity(count);
        for candidate in candidates.iter() {
            let transport = candidate.require_transport()?;
            let destination = candidate.get_destination()?;
            let ip = destination.require_ipv4()?;
            let port = destination.get_port();
            let loopback = scope.interface.local.is_loopback() && ip == scope.interface.local;
            if !(scope.interface.eligible(ip) || loopback) || !matches!(port, 43144 | 43145) {
                return Err(invalid());
            }
            parsed.push((transport, ip, port));
        }
        {
            let mut records = recorder.records.borrow_mut();
            if records.len() + parsed.len() > recorder.record_limit {
                return Err(Error::overloaded("recording capacity".into()));
            }
            for (transport, ip, port) in parsed {
                records.push(Candidate {
                    interface: scope.interface.clone(),
                    transport,
                    address: SocketAddrV4::new(ip, port),
                    peer,
                });
            }
        }
        recorder.accepted_times.borrow_mut().push(Instant::now());
        recorder.notify.notify_one();
        Ok(())
    }
}
