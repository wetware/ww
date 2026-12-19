//! Ordinary publisher and subscriber Cells for the pressure experiment.
use super::*;
use crate::pressure_capnp::{ack_consumer, ack_subscriber, driver, meter};
use futures::FutureExt;
use system::system_capnp::membrane::Client as Membrane;

async fn publish(topic: publisher::Client, driver: driver::Client) -> capnp::Result<()> {
    let mut sequence = 0u64;
    loop {
        let reply = driver.next_request().send().promise.await?;
        let batch = reply.get()?;
        if batch.get_count() == 0 {
            return Ok(());
        }
        for _ in 0..batch.get_count() {
            let mut request = topic.publish_request();
            request
                .get()
                .init_msg(batch.get_size())
                .fill(sequence as u8);
            request.send().await?;
            sequence += 1;
        }
    }
}

struct Sink {
    meter: meter::Client,
    gate: Option<futures::future::Shared<capnp::capability::Promise<(), capnp::Error>>>,
}

impl Sink {
    async fn receive(&self, frame: frame::Reader<'_>) -> capnp::Result<()> {
        if let Some(gate) = &self.gate {
            gate.clone().await?;
        }
        let sequence = frame.get_sequence();
        let data = frame.get_data()?;
        assert!(data.iter().all(|&b| b == sequence as u8));
        // Identical one-way telemetry in both modes. The worker never uses
        // this signal to grant itself another send.
        let mut report = self.meter.observed_request();
        report.get().set_sequence(sequence);
        report.get().set_size(data.len() as u32);
        report.send().await
    }
}

impl consumer::Server<frame::Owned> for Sink {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<frame::Owned>,
    ) -> capnp::Result<()> {
        self.receive(params.get()?.get_msg()?).await
    }
}

impl ack_consumer::Server<frame::Owned> for Sink {
    async fn consume(
        self: Rc<Self>,
        params: ack_consumer::ConsumeParams<frame::Owned>,
        _: ack_consumer::ConsumeResults<frame::Owned>,
    ) -> capnp::Result<()> {
        self.receive(params.get()?.get_msg()?).await
    }
}

pub(super) async fn run(membrane: Membrane) -> capnp::Result<()> {
    loop {
        let graft = membrane.graft_request().send().promise.await?;
        let extras = graft.get()?.get_extras()?;
        if extras.is_empty() {
            return Ok(());
        }
        let role = extras.get(1).get_name()?.to_str()?;
        if role == "driver" {
            publish(
                system::get_extra(&extras, "topic")?,
                system::get_extra(&extras, role)?,
            )
            .await?;
        } else {
            subscribe(extras, role).await?;
        }
    }
}

async fn subscribe(extras: system::Extras<'_>, role: &str) -> capnp::Result<()> {
    let meter: meter::Client = system::get_extra(&extras, role)?;
    let gate = role.ends_with("-held").then(|| {
        let client = meter.clone();
        capnp::capability::Promise::from_future(async move {
            client.hold_request().send().promise.await?;
            Ok(())
        })
        .shared()
    });
    let sink = Sink {
        meter: meter.clone(),
        gate,
    };
    let (handle, err) = if role.starts_with("stream") {
        let topic: subscriber::Client<frame::Owned> = system::get_extra(&extras, "topic")?;
        let client: consumer::Client<frame::Owned> = capnp_rpc::new_client(sink);
        let register = || {
            let mut request = topic.subscribe_request();
            request.get().set_consumer(client.clone());
            request.send().promise
        };
        let handle = register().await?.get()?.get_subscription()?;
        (handle, register().await.err())
    } else {
        let topic: ack_subscriber::Client<frame::Owned> = system::get_extra(&extras, "topic")?;
        let client: ack_consumer::Client<frame::Owned> = capnp_rpc::new_client(sink);
        let register = || {
            let mut request = topic.subscribe_request();
            request.get().set_consumer(client.clone());
            request.send().promise
        };
        let handle = register().await?.get()?.get_subscription()?;
        (handle, register().await.err())
    };
    assert_eq!(
        err.expect("accepted duplicate registration").kind,
        capnp::ErrorKind::Overloaded
    );
    meter.ready_request().send().promise.await?;
    handle.cancel_request().send().promise.await?;
    Ok(())
}
