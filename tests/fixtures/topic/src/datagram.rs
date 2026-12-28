//! Ordinary test Cell. No discovery protocol or socket imports.
use crate::{
    confinement::{denied, key},
    lifecycle_capnp::{control, Command},
};
use capnp::capability::FromClientHook;
use membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::rc::Rc;
use system::{
    discovery_capnp::{candidate_sink, datagram},
    system_capnp::membrane::Client as Membrane,
    topic_capnp::{consumer, publisher, subscriber, topic},
};

type Topic = topic::Client<datagram::Owned>;
type Subscriber = subscriber::Client<datagram::Owned>;

struct Receiver {
    control: control::Client,
    sink: Option<candidate_sink::Client>,
}

pub(super) async fn nominate(
    sink: &candidate_sink::Client,
    peer: &[u8],
    ip: u32,
    port: u16,
) -> bool {
    nominate_with(sink, peer, ip, port, None).await
}

async fn nominate_with(
    sink: &candidate_sink::Client,
    peer: &[u8],
    ip: u32,
    port: u16,
    transport: Option<system::discovery_capnp::Transport>,
) -> bool {
    let mut request = sink.submit_request();
    {
        let mut proposal = request.get();
        proposal.set_peer_id(peer);
        let mut candidates = proposal.init_candidates(1);
        let mut candidate = candidates.reborrow().get(0);
        candidate.set_transport(transport.unwrap_or(system::discovery_capnp::Transport::Tcp));
        let mut destination = candidate.init_destination();
        destination.set_ipv4(ip);
        destination.set_port(port);
    }
    request.send().promise.await.is_ok()
}

impl consumer::Server<datagram::Owned> for Receiver {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<datagram::Owned>,
        _: consumer::ConsumeResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        let msg = params.get()?.get_msg()?;
        let source = msg.get_source()?;
        let ip = u32::from(source.require_ipv4()?);
        let [seq, high, low, peer @ ..] = msg.get_data()? else {
            return Ok(());
        };
        // Echo the observed UDP socket address and test sequence through
        // the barrier, independently of any proposed TCP destination.
        let mut entered = self.control.entered_request();
        entered.get().set_sequence(
            (u64::from(ip) << 24) | (u64::from(source.get_port()) << 8) | u64::from(*seq),
        );
        entered.send().promise.await?;
        if let Some(sink) = &self.sink {
            let port = u16::from_be_bytes([*high, *low]);
            let accepted = nominate(sink, peer, ip, port).await;
            // A rejected hint does not fail the callback.
            let mut report = self.control.entered_request();
            report.get().set_sequence(u64::from(accepted));
            report.send().promise.await?;
        }
        Ok(())
    }
}

pub(super) async fn run(membrane: Membrane) -> capnp::Result<()> {
    let response = membrane.graft_request().send().promise.await?;
    let graft = response.get()?;
    assert!(!graft.has_network() && !graft.has_routing() && !graft.has_runtime());
    assert!(!graft.has_authority() && !graft.has_identity() && !graft.has_stat());
    let extras = graft.get_extras()?;
    let sink = system::get_extra::<candidate_sink::Client>(&extras, "sink").ok();
    let topic = system::get_extra::<Topic>(&extras, "topic").ok();
    if let Some(sink) = &sink {
        denied(
            sink.clone()
                .cast_to::<Subscriber>()
                .subscribe_request()
                .send()
                .promise
                .await,
            key(Subscriber::subscribe_request),
        );
        denied(
            sink.clone()
                .cast_to::<publisher::Client>()
                .publish_request()
                .send()
                .promise
                .await,
            key(publisher::Client::publish_request),
        );
    }
    let Some(grant) = topic else {
        assert_eq!(extras.len(), 1);
        // A sink-only Cell may nominate an eligible address without receiving
        // a packet or possessing a Topic grant.
        let mut peer = [2; 34];
        peer[..2].copy_from_slice(&[0x12, 32]);
        assert!(
            nominate_with(
                &sink.unwrap(),
                &peer,
                u32::from_be_bytes([192, 0, 2, 77]),
                43145,
                Some(system::discovery_capnp::Transport::QuicV1),
            )
            .await
        );
        return Ok(());
    };
    assert_eq!(extras.len() as usize, 2 + usize::from(sink.is_some()));
    let control: control::Client = system::get_extra(&extras, "control")?;
    denied(
        grant
            .clone()
            .cast_to::<candidate_sink::Client>()
            .submit_request()
            .send()
            .promise
            .await,
        key(candidate_sink::Client::submit_request),
    );
    assert_eq!(
        grant
            .name_request()
            .send()
            .promise
            .await?
            .get()?
            .get_name()?,
        "same"
    );
    let callback: consumer::Client<datagram::Owned> = capnp_rpc::new_client(Receiver {
        control: control.clone(),
        sink,
    });
    let policy = MethodProfile::new()
        .allow_method(consumer::Client::<datagram::Owned>::consume_request)
        .unwrap()
        .build();
    let mut subscribe = grant.clone().cast_to::<Subscriber>().subscribe_request();
    subscribe
        .get()
        .set_consumer(membrane_with_guarded_handoff(callback, Rc::new(policy)));
    let handle = subscribe.send().promise.await?.get()?.get_subscription()?;
    // The Cell supplies only bytes. Egress cannot create a receive event.
    let mut publish = grant.cast_to::<publisher::Client>().publish_request();
    publish.get().set_msg(b"test");
    publish.send().promise.await?;
    loop {
        let command = control
            .next_request()
            .send()
            .promise
            .await?
            .get()?
            .get_command()?;
        match command {
            Command::Exit => return Ok(()),
            Command::Cancel => {
                handle.cancel_request().send().promise.await?;
                handle.wait_request().send().promise.await?;
            }
            Command::CheckFailed => {
                assert!(handle.wait_request().send().promise.await.is_err());
            }
            _ => panic!("unexpected command"),
        }
    }
}
