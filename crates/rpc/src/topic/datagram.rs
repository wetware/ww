//! Bounded IPv4 Datagram adapter. The Host supplies validated observations
//! and drains accepted publications. No socket or nomination authority is
//! reachable through a delegated Topic.

use super::{
    consumer, key, payload, publisher, subscriber, subscription, topic, InMemoryTopic,
    PublicationRate, Queue, Revoker, TopicLimits,
};
use crate::local_tasks;
use authority::{discovery_capnp::datagram, EpochGuard};
use capnp::{capability::FromClientHook, Error};
use membrane::{membrane_with_guarded_handoff, Allowlist, CallGuard, GuardedPolicy, MethodKey};
use std::{
    cell::RefCell,
    net::SocketAddrV4,
    rc::{Rc, Weak},
};
use tokio::{sync::Notify, task::JoinHandle};

mod view;
pub use view::InterfaceView;

#[cfg(test)]
mod tests;

const HEADER: usize = 6;
const MAX_IPV4_UDP_PAYLOAD: usize = 65_507;

/// All limits are provisional and supplied by the Host.
#[derive(Clone, Copy, Debug)]
pub struct DatagramLimits {
    /// payload_bytes limits raw data in either direction. Each ingress
    /// queue charges an additional six bytes per datagram for its source.
    pub ingress: TopicLimits,
    /// Successful publications across all grants per fixed second.
    pub egress_per_second: usize,
    /// Maximum queued publications, including empty messages.
    pub egress_messages: usize,
    /// Maximum queued raw bytes. Must fit one maximum-size publication.
    pub egress_bytes: usize,
}

/// One owner per scope. Drop requests cancellation. Use shutdown to join.
pub struct DatagramTopic {
    delivery: InMemoryTopic,
    endpoint: Rc<Endpoint>,
    cleanup: JoinHandle<()>,
}

struct Endpoint {
    name: String,
    destination: SocketAddrV4,
    epoch: EpochGuard,
    limits: DatagramLimits,
    ingress: publisher::Client,
    guard: Rc<Revoker>,
    outbox: RefCell<Queue>,
    rate: PublicationRate,
    ready: Rc<Notify>,
}

/// Host-only access. A retained port cannot extend the owner's lifetime.
#[derive(Clone)]
pub struct DatagramPort(Weak<Endpoint>);

impl DatagramTopic {
    /// Construct on a Tokio LocalSet. The destination is fixed for all grants.
    pub fn new(
        name: impl Into<String>,
        destination: SocketAddrV4,
        epoch: EpochGuard,
        limits: DatagramLimits,
    ) -> capnp::Result<Self> {
        let mut framed = limits.ingress;
        if !destination.ip().is_multicast()
            || destination.port() == 0
            || !(1..=MAX_IPV4_UDP_PAYLOAD).contains(&framed.payload_bytes)
            || limits.egress_per_second == 0
            || limits.egress_messages == 0
            || limits.egress_bytes < framed.payload_bytes
        {
            return Err(Error::failed("invalid Datagram configuration".into()));
        }
        framed.payload_bytes += HEADER;
        let name = name.into();
        let delivery = InMemoryTopic::new(&name, epoch.clone(), framed)?;
        let (ingress, guard) = delivery.publisher();
        guard.check()?;
        let endpoint = Rc::new(Endpoint {
            name,
            destination,
            epoch: epoch.clone(),
            limits,
            ingress,
            guard,
            outbox: RefCell::default(),
            rate: PublicationRate::new(limits.egress_per_second),
            ready: Rc::default(),
        });

        // One watcher per scope, independent of registration capacity.
        // Retirement must discard queued bytes even with no Host reader.
        let weak = Rc::downgrade(&endpoint);
        let ready = endpoint.ready.clone();
        let stop = delivery.state.stop.clone();
        let mut epochs = epoch.receiver;
        let cleanup = tokio::task::spawn_local(local_tasks::track(async move {
            tokio::select! {
                _ = stop.cancelled() => {},
                Ok(_) = epochs.wait_for(|e| e.seq != epoch.issued_seq) => {},
            }
            if let Some(endpoint) = weak.upgrade() {
                endpoint.outbox.take();
            }
            ready.notify_waiters();
        }));
        Ok(Self {
            delivery,
            endpoint,
            cleanup,
        })
    }

    /// Owner-only shutdown authority for a tracked transport task. Cancelling
    /// this token closes all grants. It never keeps the Topic alive.
    pub fn cancellation_token(&self) -> tokio_util::sync::CancellationToken {
        self.delivery.state.stop.clone()
    }

    /// Obtain a weak Host handle. Never export the private ingress publisher.
    pub fn port(&self) -> DatagramPort {
        DatagramPort(Rc::downgrade(&self.endpoint))
    }

    pub fn publisher(&self) -> (publisher::Client, Rc<Revoker>) {
        self.grant(&[key(publisher::Client::publish_request)])
    }

    pub fn subscriber(&self) -> (subscriber::Client<datagram::Owned>, Rc<Revoker>) {
        self.grant(&[
            key(subscriber::Client::<datagram::Owned>::subscribe_request),
            key(subscription::Client::cancel_request),
            key(subscription::Client::wait_request),
        ])
    }

    pub fn combined(&self) -> (topic::Client<datagram::Owned>, Rc<Revoker>) {
        self.grant(&[
            key(topic::Client::<datagram::Owned>::name_request),
            key(publisher::Client::publish_request),
            key(subscriber::Client::<datagram::Owned>::subscribe_request),
            key(subscription::Client::cancel_request),
            key(subscription::Client::wait_request),
        ])
    }

    fn grant<C: FromClientHook>(&self, keys: &[MethodKey]) -> (C, Rc<Revoker>) {
        let (subscriber, revoker) = self.delivery.subscriber();
        let methods = keys.iter().fold(Allowlist::new(), |p, k| {
            p.allow(k.interface_id, k.method_id)
        });
        let policy = GuardedPolicy::new(Box::new(methods))
            .with_guard(Rc::new(self.endpoint.epoch.clone()))
            .with_guard(revoker.clone());
        let client: topic::Client<datagram::Owned> = capnp_rpc::new_client(Grant {
            port: self.port(),
            subscriber,
            revoker: revoker.clone(),
        });
        (
            membrane_with_guarded_handoff(client, Rc::new(policy)).cast_to(),
            revoker,
        )
    }

    /// Stop admission and join the outbox watcher and all delivery workers.
    pub async fn shutdown(self) {
        self.delivery.shutdown().await;
        self.cleanup.await.expect("Datagram cleanup task failed");
    }
}

impl DatagramPort {
    fn endpoint(&self) -> capnp::Result<Rc<Endpoint>> {
        let endpoint = self
            .0
            .upgrade()
            .ok_or_else(|| membrane::revoked_error("Datagram owner released"))?;
        endpoint.epoch.check()?;
        endpoint.guard.check()?;
        Ok(endpoint)
    }

    /// Check the same scope before admitting other Host work, e.g. nominations.
    pub fn check(&self) -> capnp::Result<()> {
        self.endpoint().map(drop)
    }

    /// The Host must verify the ingress interface, destination, truncation
    /// and source eligibility first. Only this method constructs frames.
    pub async fn observe(&self, source: SocketAddrV4, data: &[u8]) -> capnp::Result<()> {
        let endpoint = self.endpoint()?;
        if source.port() == 0
            || source.ip().is_unspecified()
            || source.ip().is_multicast()
            || source.ip().is_broadcast()
            || data.len() > endpoint.limits.ingress.payload_bytes
        {
            return Err(Error::failed("invalid Datagram observation".into()));
        }
        let mut call = endpoint.ingress.publish_request();
        drop(endpoint);
        let frame = call.get().init_msg((HEADER + data.len()) as u32);
        frame[..4].copy_from_slice(&source.ip().octets());
        frame[4..HEADER].copy_from_slice(&source.port().to_be_bytes());
        frame[HEADER..].copy_from_slice(data);
        call.send().promise.await?;
        Ok(())
    }

    /// Transfer one publication to the Host. No retry or delivery tracking.
    pub fn try_recv(&self) -> capnp::Result<Option<(SocketAddrV4, Rc<[u8]>)>> {
        let endpoint = self.endpoint()?;
        let bytes = endpoint.outbox.borrow_mut().pop();
        Ok(bytes.map(|bytes| (endpoint.destination, bytes)))
    }

    /// Wait for egress or retirement. Cancelling the wait leaves the FIFO intact.
    pub async fn recv(&self) -> capnp::Result<(SocketAddrV4, Rc<[u8]>)> {
        let ready = self.endpoint()?.ready.clone();
        loop {
            if let Some(message) = self.try_recv()? {
                return Ok(message);
            }
            ready.notified().await;
        }
    }
}

struct Grant {
    port: DatagramPort,
    subscriber: subscriber::Client<payload::Owned>,
    revoker: Rc<Revoker>,
}

impl topic::Server<datagram::Owned> for Grant {
    async fn name(
        self: Rc<Self>,
        _: topic::NameParams<datagram::Owned>,
        mut results: topic::NameResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        self.revoker.check()?;
        results.get().set_name(self.port.endpoint()?.name.as_str());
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
        let endpoint = self.port.endpoint()?;
        let data = params.get()?.get_msg()?;
        let limits = endpoint.limits;
        if data.len() > limits.ingress.payload_bytes {
            return Err(Error::failed("Datagram payload too large".into()));
        }
        let mut out = endpoint.outbox.borrow_mut();
        if out.messages.len() >= limits.egress_messages
            || out.bytes > limits.egress_bytes - data.len()
        {
            return Err(Error::overloaded("Datagram egress capacity".into()));
        }
        endpoint.rate.admit()?;
        out.push(Rc::from(data));
        endpoint.ready.notify_one();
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
