//! Confinement checks executed by ordinary P3 Cells.
use crate::confinement::*;
use crate::relay_capnp::relay;
use crate::topic_capnp::{consumer, payload, publisher, subscription};
use capnp::capability::FromClientHook;
use futures::{channel::mpsc, StreamExt};
use membrane::{call_failure_code, membrane_with_guarded_handoff, CallFailureCode, MethodProfile};
use std::rc::Rc;
use system::system_capnp::membrane::Client as Membrane;

fn revoked<R>(result: capnp::Result<R>) {
    let Err(err) = result else {
        panic!("revoked call succeeded")
    };
    assert_eq!(
        call_failure_code(&err),
        Some(CallFailureCode::TargetRevoked),
        "{err}"
    );
}

struct Sink(mpsc::Sender<Vec<u8>>);

impl consumer::Server<payload::Owned> for Sink {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<payload::Owned>,
    ) -> capnp::Result<()> {
        self.0
            .clone()
            .try_send(params.get()?.get_msg()?.get_data()?.to_vec())
            .unwrap();
        Ok(())
    }
}

async fn register(topic: &Topic) -> capnp::Result<(subscription::Client, mpsc::Receiver<Vec<u8>>)> {
    // A caller-supplied parameter needs its own boundary.
    let (tx, rx) = mpsc::channel(2);
    let callback: consumer::Client<payload::Owned> = capnp_rpc::new_client(Sink(tx));
    let policy = MethodProfile::new()
        .allow_method(consumer::Client::<payload::Owned>::consume_request)
        .unwrap()
        .build();
    let mut request = topic.clone().cast_to::<Subscriber>().subscribe_request();
    request
        .get()
        .set_consumer(membrane_with_guarded_handoff(callback, Rc::new(policy)));
    let pending = request.send();
    let pipeline = pending.pipeline.get_subscription();
    let forbidden = pipeline.cast_to::<Subscriber>().subscribe_request().send();
    let response = pending.promise.await?;
    denied(forbidden.promise.await, key(Subscriber::subscribe_request));
    let handle = response.get()?.get_subscription()?;
    deny_topic(handle.clone()).await;
    Ok((handle, rx))
}

async fn scopes(membrane: Membrane, extras: system::Extras<'_>) -> capnp::Result<()> {
    let a: Topic = system::get_extra(&extras, "a")?;
    let b: Topic = system::get_extra(&extras, "b")?;
    let sibling: Topic = system::get_extra(&extras, "sibling")?;
    for topic in [&a, &b] {
        assert_eq!(
            topic
                .name_request()
                .send()
                .promise
                .await?
                .get()?
                .get_name()?,
            "same"
        );
    }
    let (first, mut left) = register(&a).await?;
    let (second, mut right) = register(&b).await?;
    publish(&a, b"A").await?;
    publish(&b, b"B").await?;
    assert_eq!(left.next().await.unwrap(), b"A");
    assert_eq!(right.next().await.unwrap(), b"B");
    first.cancel_request().send().promise.await?;
    assert_eq!(left.next().await, None, "unexpected trailing delivery");

    // Each subsequent graft triggers a fixture-controlled revocation.
    let again = membrane.graft_request().send().promise.await?;
    let reissued: Topic = system::get_extra(&again.get()?.get_extras()?, "a")?;
    revoked(reissued.name_request().send().promise.await);
    revoked(publish(&a, b"revoked").await);
    revoked(
        a.cast_to::<Subscriber>()
            .subscribe_request()
            .send()
            .promise
            .await,
    );
    revoked(first.cancel_request().send().promise.await);

    publish(&sibling, b"A sibling").await?;
    deny_subscribe(&sibling).await;
    publish(&b, b"B survives").await?;
    assert_eq!(right.next().await.unwrap(), b"B survives");
    second.cancel_request().send().promise.await?;
    assert_eq!(right.next().await, None, "unexpected trailing delivery");
    membrane.graft_request().send().promise.await?;
    revoked(publish(&b, b"revoked").await);
    publish(&sibling, b"still live").await?;
    Ok(())
}

pub(super) async fn run(membrane: Membrane, role: &str) -> capnp::Result<()> {
    let response = membrane.graft_request().send().promise.await?;
    let extras = response.get()?.get_extras()?;
    if role == "scopes" {
        return scopes(membrane, extras).await;
    }
    assert_eq!(extras.len(), 1);
    let topic: Topic = system::get_extra(&extras, "grant")?;
    match role {
        "name-only" => {
            // Exercise the generated streaming path as well. Its result may
            // only signal available capacity. The native trace must stay empty.
            let mut stream = topic
                .clone()
                .cast_to::<publisher::Client>()
                .publish_request();
            stream.get().set_msg(b"forbidden stream");
            if let Err(error) = stream.send().await {
                denied::<()>(Err(error), key(publisher::Client::publish_request));
            }
            assert_eq!(
                topic
                    .name_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_name()?,
                "same"
            );
            assert!(matches!(
                system::get_extra::<Topic>(&extras, "same"),
                Err(system::ExtraError::NotFound { .. })
            ));
            deny_rights(&topic).await;
        }
        "subscribe-only" => {
            denied(
                publish(&topic, b"forbidden").await,
                key(publisher::Client::publish_request),
            );
            denied(
                topic.name_request().send().promise.await,
                key(Topic::name_request),
            );
            let (handle, mut rx) = register(&topic).await?;
            assert_eq!(rx.next().await.unwrap(), b"forwarder");
            assert_eq!(rx.next().await.unwrap(), b"delegate");
            handle.cancel_request().send().promise.await?;
            assert_eq!(rx.next().await, None, "unexpected trailing delivery");
        }
        "forwarder" => {
            let relay = topic.cast_to::<relay::Client>();
            let pending = relay.get_request().send();
            let pipeline = pending.pipeline.get_topic();
            let attempt = pipeline
                .clone()
                .cast_to::<Subscriber>()
                .subscribe_request()
                .send();
            let answer = pending.promise.await?;
            denied(attempt.promise.await, key(Subscriber::subscribe_request));
            let returned = answer.get()?.get_topic()?;
            deny_subscribe(&returned).await;
            publish(&returned, b"forwarder").await?;
            let mut handoff = relay.forward_request();
            handoff.get().set_topic(returned.clone());
            handoff.send().promise.await?;
            revoked(publish(&returned, b"stale return").await);
            revoked(publish(&pipeline, b"stale pipeline").await);
        }
        "delegate" => {
            deny_subscribe(&topic).await;
            denied(
                topic.name_request().send().promise.await,
                key(Topic::name_request),
            );
            publish(&topic, b"delegate").await?;
            membrane.graft_request().send().promise.await?;
            revoked(publish(&topic, b"stale delegate").await);
        }
        _ => return Err(capnp::Error::failed(format!("unknown role {role}"))),
    }
    Ok(())
}
