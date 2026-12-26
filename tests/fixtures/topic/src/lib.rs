#[allow(clippy::extra_unused_type_parameters)]
pub mod topic_capnp {
    include!(concat!(env!("OUT_DIR"), "/topic_capnp.rs"));
}

pub mod relay_capnp {
    include!(concat!(env!("OUT_DIR"), "/relay_capnp.rs"));
}

// Generic metadata helpers emitted by capnpc, as in topic_capnp.
#[allow(clippy::extra_unused_type_parameters)]
pub mod pressure_capnp {
    include!(concat!(env!("OUT_DIR"), "/pressure_capnp.rs"));
}

pub mod lifecycle_capnp {
    include!(concat!(env!("OUT_DIR"), "/lifecycle_capnp.rs"));
}

#[allow(clippy::extra_unused_type_parameters)]
pub mod survey_capnp {
    include!(concat!(env!("OUT_DIR"), "/survey_capnp.rs"));
}

#[allow(clippy::extra_unused_type_parameters)]
pub mod survey_fixture_capnp {
    include!(concat!(env!("OUT_DIR"), "/survey_fixture_capnp.rs"));
}

#[allow(clippy::extra_unused_type_parameters)]
pub mod survey_gradual_capnp {
    include!(concat!(env!("OUT_DIR"), "/survey_gradual_capnp.rs"));
}

#[allow(clippy::extra_unused_type_parameters)]
pub mod survey_v1_fixture_capnp {
    include!(concat!(env!("OUT_DIR"), "/survey_v1_fixture_capnp.rs"));
}

pub mod confinement;
pub mod survey_engine;
pub mod survey_gradual;
pub mod survey_v1_engine;
pub mod survey_v1_wire;

use capnp::capability::{FromClientHook, FromTypelessPipeline};
use capnp::traits::{Owned, Pipelined};
use std::rc::Rc;
use topic_capnp::{consumer, frame, payload, publisher, subscriber, topic};

pub struct Probe;

impl consumer::Server<payload::Owned> for Probe {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<payload::Owned>,
    ) -> capnp::Result<()> {
        assert_eq!(params.get()?.get_msg()?.get_data()?, b"payload");
        Ok(())
    }
}

impl consumer::Server<frame::Owned> for Probe {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<frame::Owned>,
    ) -> capnp::Result<()> {
        let msg = params.get()?.get_msg()?;
        assert_eq!(msg.get_sequence(), 7);
        assert_eq!(msg.get_data()?, b"frame");
        Ok(())
    }
}

pub async fn inspect<T>(client: topic::Client<T>) -> capnp::Result<()>
where
    T: Owned + Unpin + Pipelined + 'static,
    T::Pipeline: FromTypelessPipeline,
    Probe: consumer::Server<T>,
{
    let response = client.name_request().send().promise.await?;
    assert_eq!(response.get()?.get_name()?, "example");

    let publisher: publisher::Client = client.clone().cast_to();
    let mut publish = publisher.publish_request();
    publish.get().set_msg(b"probe");
    publish.send().await?;

    let subscriber: subscriber::Client<T> = client.cast_to();
    let mut subscribe = subscriber.subscribe_request();
    subscribe.get().set_consumer(capnp_rpc::new_client(Probe));
    // Send cancellation before the subscribe response, then repeat it
    // through the resolved handle. Both calls must acknowledge success.
    let pending = subscribe.send();
    let first = pending.pipeline.get_subscription().cancel_request().send();
    let response = pending.promise.await?;
    first.promise.await?;
    response
        .get()?
        .get_subscription()?
        .cancel_request()
        .send()
        .promise
        .await?;
    Ok(())
}

#[cfg(target_arch = "wasm32")]
mod access;
#[cfg(target_arch = "wasm32")]
mod datagram;
#[cfg(target_arch = "wasm32")]
mod fanout;
#[cfg(target_arch = "wasm32")]
mod interfaces;
#[cfg(target_arch = "wasm32")]
mod lifecycle;
#[cfg(target_arch = "wasm32")]
mod pressure;
#[cfg(target_arch = "wasm32")]
mod production;
#[cfg(target_arch = "wasm32")]
mod survey;
#[cfg(target_arch = "wasm32")]
mod survey_v1;

#[cfg(target_arch = "wasm32")]
mod cell {
    use super::*;
    use system::{system_capnp::membrane::Client as Membrane, Guest};

    impl Guest for Probe {
        async fn run() -> Result<(), ()> {
            let completion = system::CompletionGuard::new();
            let done = completion.clone();
            system::run(|membrane: Membrane| async move {
                if let Some(role) = std::env::args().nth(1) {
                    match role.as_str() {
                        "publisher" | "payload" | "frame" => fanout::run(membrane, &role).await?,
                        "datagram" => datagram::run(membrane).await?,
                        "pid0" | "filtered-pid0" => {
                            interfaces::pid0(membrane, role == "filtered-pid0").await?
                        }
                        "discovery" => interfaces::discovery(membrane).await?,
                        "lifecycle" => lifecycle::run(membrane).await?,
                        "pressure" => pressure::run(membrane).await?,
                        "survey" => survey::run(membrane).await?,
                        "survey-v1" => survey_v1::run(membrane).await?,
                        role if role.starts_with("prod-") => {
                            production::run(membrane, role).await?
                        }
                        _ => access::run(membrane, &role).await?,
                    }
                    done.complete();
                    return Ok(());
                }
                let graft = membrane.graft_request().send().promise.await?;
                let extras = graft.get()?.get_extras()?;
                inspect::<payload::Owned>(system::get_extra(&extras, "payload")?).await?;
                inspect::<frame::Owned>(system::get_extra(&extras, "frame")?).await?;
                done.complete();
                Ok(())
            })
            .await
            .and_then(|()| completion.require("Topic probe"))
            .map_err(|error| eprintln!("Topic probe failed: {error}"))
        }
    }

    system::export!(Probe);
}

#[cfg(test)]
mod survey_gradual_tests;
#[cfg(test)]
mod survey_tests;
#[cfg(test)]
mod survey_v1_tests;
#[cfg(test)]
mod tests;
