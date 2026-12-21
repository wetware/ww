//! Ordinary Cell probes using the shared guest bindings.
use crate::{
    confinement::{denied, key},
    lifecycle_capnp::{control, Command},
    relay_capnp::handoff,
};
use capnp::capability::FromClientHook;
use futures::channel::oneshot;
use membrane::{call_failure_code, membrane_with_guarded_handoff, CallFailureCode, MethodProfile};
use std::rc::Rc;
use system::{
    system_capnp::membrane::Client as Membrane,
    topic_capnp::{consumer, payload, publisher, subscriber, subscription, topic},
};

type Topic = topic::Client<payload::Owned>;
type Subscriber = subscriber::Client<payload::Owned>;

async fn publish(grant: &Topic, data: &[u8]) -> capnp::Result<()> {
    let mut request = grant
        .clone()
        .cast_to::<publisher::Client>()
        .publish_request();
    request.get().set_msg(data);
    request.send().promise.await?;
    Ok(())
}

async fn deny_publish(grant: &Topic) {
    denied(
        publish(grant, &[99; 4]).await,
        key(publisher::Client::publish_request),
    );
}

async fn deny_subscribe(grant: &Topic) {
    denied(
        grant
            .clone()
            .cast_to::<Subscriber>()
            .subscribe_request()
            .send()
            .promise
            .await,
        key(Subscriber::subscribe_request),
    );
    // A different generic argument shares the method key and the same grant.
    type Other = subscriber::Client<system::system_capnp::node_stat::Owned>;
    denied(
        grant
            .clone()
            .cast_to::<Other>()
            .subscribe_request()
            .send()
            .promise
            .await,
        key(Subscriber::subscribe_request),
    );
}

async fn deny_name(grant: &Topic) {
    denied(
        grant.name_request().send().promise.await,
        key(Topic::name_request),
    );
}

fn rejected<T>(result: capnp::Result<T>, expected: CallFailureCode) {
    let err = result.err().expect("invalid grant accepted");
    assert_eq!(call_failure_code(&err), Some(expected), "{err}");
}

async fn forward(relay: handoff::Client) -> capnp::Result<()> {
    let pending = relay.get_request().send();
    let pipeline = Topic::new(pending.pipeline.get_grant().as_cap());
    let forbidden = pipeline
        .clone()
        .cast_to::<Subscriber>()
        .subscribe_request()
        .send();
    let mut allowed = pipeline
        .clone()
        .cast_to::<publisher::Client>()
        .publish_request();
    allowed.get().set_msg(&[0; 4]);
    let first = allowed.send();
    let response = pending.promise.await?;
    let grant: Topic = response.get()?.get_grant().get_as_capability()?;
    denied(forbidden.promise.await, key(Subscriber::subscribe_request));
    first.promise.await?;
    deny_subscribe(&grant).await;
    deny_name(&grant).await;
    publish(&grant, &[1; 4]).await?;
    let mut forward = relay.forward_request();
    forward
        .get()
        .init_grant()
        .set_as_capability(grant.client.hook.add_ref());
    forward.send().promise.await?;
    // The provisioner revokes the underlying grant after the delegate exits.
    for client in [&grant, &pipeline] {
        rejected(
            publish(client, &[99; 4]).await,
            CallFailureCode::TargetRevoked,
        );
    }
    Ok(())
}

struct Sink {
    control: control::Client,
    _lifetime: oneshot::Sender<()>,
}

impl consumer::Server<payload::Owned> for Sink {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<payload::Owned>,
        _: consumer::ConsumeResults<payload::Owned>,
    ) -> capnp::Result<()> {
        let data = params.get()?.get_msg()?.get_data()?;
        assert_eq!(data, &[data[0]; 4]);
        let mut entered = self.control.entered_request();
        entered.get().set_sequence(data[0].into());
        entered.send().promise.await?;
        Ok(())
    }
}

async fn listen(grant: Topic, control: control::Client, role: &str) -> capnp::Result<()> {
    let (lifetime, mut released) = oneshot::channel();
    let callback: consumer::Client<payload::Owned> = capnp_rpc::new_client(Sink {
        control: control.clone(),
        _lifetime: lifetime,
    });
    let policy = MethodProfile::new()
        .allow_method(consumer::Client::<payload::Owned>::consume_request)
        .unwrap()
        .build();
    let subscriber = grant.clone().cast_to::<Subscriber>();
    let mut request = subscriber.subscribe_request();
    request
        .get()
        .set_consumer(membrane_with_guarded_handoff(callback, Rc::new(policy)));
    if role == "prod-overflow" {
        let err = request
            .send()
            .promise
            .await
            .err()
            .expect("third registration admitted");
        assert_eq!(err.kind, capnp::ErrorKind::Overloaded, "{err}");
        return Ok(());
    }
    let (handle, mut observations) = {
        let pending = request.send();
        let first = pending
            .pipeline
            .get_subscription()
            .wait_request()
            .send()
            .promise;
        let forbidden = pending
            .pipeline
            .get_subscription()
            .cast_to::<publisher::Client>()
            .publish_request()
            .send();
        let response = pending.promise.await?;
        denied(
            forbidden.promise.await,
            key(publisher::Client::publish_request),
        );
        let handle = response.get()?.get_subscription()?;
        let second = handle.wait_request().send().promise;
        // A later round trip through this handle precedes the ready barrier.
        deny_subscribe(&handle.clone().cast_to()).await;
        (handle, vec![first, second])
    };
    for observation in &mut observations {
        assert!(futures::poll!(observation).is_pending());
    }
    let mut handle = Some(handle);
    if role == "prod-combined" {
        publish(&grant, &[9; 4]).await?;
    }
    loop {
        let command = control
            .next_request()
            .send()
            .promise
            .await?
            .get()?
            .get_command()?;
        match command {
            Command::Cancel => {
                let handle = handle.as_ref().unwrap();
                handle.cancel_request().send().promise.await?;
                for observation in observations.drain(..) {
                    observation.await?;
                }
                handle.wait_request().send().promise.await?;
            }
            Command::DropLast => {
                drop(handle.take().unwrap());
                for observation in observations.drain(..) {
                    observation.await?;
                }
            }
            Command::CheckFailed => {
                let handle = handle.as_ref().unwrap();
                observations.push(handle.wait_request().send().promise);
                for observation in observations.drain(..) {
                    let err = observation.await.err().expect("expected callback failure");
                    assert_eq!(err.kind, capnp::ErrorKind::Failed);
                    assert!(err.to_string().contains("Topic callback failed"), "{err}");
                }
                handle.cancel_request().send().promise.await?;
            }
            Command::CheckReleased => assert!((&mut released).await.is_err()),
            Command::CheckRevoked | Command::CheckStale => {
                let expected = if command == Command::CheckRevoked {
                    CallFailureCode::TargetRevoked
                } else {
                    CallFailureCode::StaleEpoch
                };
                let handle = handle.as_ref().unwrap();
                observations.push(handle.wait_request().send().promise);
                for observation in observations.drain(..) {
                    rejected(observation.await, expected);
                }
                rejected(handle.cancel_request().send().promise.await, expected);
                rejected(
                    subscriber.subscribe_request().send().promise.await,
                    expected,
                );
            }
            Command::Exit => return Ok(()),
            _ => panic!("unexpected command"),
        }
    }
}

pub(super) async fn run(membrane: Membrane, role: &str) -> capnp::Result<()> {
    let response = membrane.graft_request().send().promise.await?;
    let graft = response.get()?;
    assert!(!graft.has_network() && !graft.has_routing() && !graft.has_runtime());
    assert!(!graft.has_stat() && !graft.has_authority() && !graft.has_identity());
    let extras = graft.get_extras()?;
    assert!(system::get_extra::<Topic>(&extras, "same").is_err());
    if role == "prod-forward" {
        return forward(system::get_extra(&extras, "relay")?).await;
    }
    let grant: Topic = system::get_extra(&extras, "topic")?;
    if matches!(role, "prod-name" | "prod-combined") {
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
    } else {
        deny_name(&grant).await;
    }
    if matches!(role, "prod-name" | "prod-publisher" | "prod-delegate") {
        denied(
            grant
                .clone()
                .cast_to::<subscription::Client>()
                .wait_request()
                .send()
                .promise
                .await,
            key(subscription::Client::wait_request),
        );
    }
    match role {
        "prod-name" => {
            assert_eq!(extras.len(), 1);
            deny_publish(&grant).await;
            deny_subscribe(&grant).await;
        }
        "prod-delegate" => {
            deny_subscribe(&grant).await;
            publish(&grant, &[2; 4]).await?;
        }
        "prod-publisher" => {
            deny_subscribe(&grant).await;
            let control: control::Client = system::get_extra(&extras, "control")?;
            let err = publish(&grant, &[99; 5]).await.unwrap_err();
            assert!(err.to_string().contains("Topic payload too large"), "{err}");
            for seq in 0..=6 {
                publish(&grant, &[seq; 4]).await?;
                let mut admitted = control.entered_request();
                admitted.get().set_sequence(seq.into());
                admitted.send().promise.await?;
            }
        }
        "prod-subscriber" | "prod-combined" | "prod-overflow" => {
            if role == "prod-subscriber" {
                deny_publish(&grant).await;
            }
            listen(grant, system::get_extra(&extras, "control")?, role).await?;
        }
        _ => panic!("unexpected role"),
    }
    Ok(())
}
