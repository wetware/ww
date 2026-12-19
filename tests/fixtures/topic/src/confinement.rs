//! Shared assertions for the fixture's native and guest sides.
use crate::topic_capnp::{frame, payload, publisher, subscriber, topic};
use capnp::capability::FromClientHook;
use membrane::{call_failure_code, denied_method_key, CallFailureCode, MethodKey, MethodProfile};

pub type Topic = topic::Client<payload::Owned>;
pub type Subscriber = subscriber::Client<payload::Owned>;

pub fn key<C: FromClientHook, R>(method: fn(&C) -> R) -> MethodKey {
    MethodProfile::new()
        .allow_method(method)
        .unwrap()
        .method_keys()[0]
}

pub fn denied<R>(result: capnp::Result<R>, expected: MethodKey) {
    let Err(err) = result else {
        panic!("unexpected access to {expected:?}")
    };
    assert_eq!(
        call_failure_code(&err),
        Some(CallFailureCode::PermissionDenied),
        "{err}"
    );
    assert_eq!(
        denied_method_key(&err),
        Some((expected.interface_id, expected.method_id)),
        "{err}"
    );
}

// Ask for the RPC result on the generated publish request. Remote streaming
// flow control can release a normal send before the server decides access.
pub async fn publish(topic: &Topic, data: &[u8]) -> capnp::Result<()> {
    let mut request = topic
        .clone()
        .cast_to::<publisher::Client>()
        .publish_request();
    request.get().set_msg(data);
    request.hook.send().promise.await?;
    Ok(())
}

pub async fn deny_subscribe(topic: &Topic) {
    let expected = key(Subscriber::subscribe_request);
    denied(
        topic
            .clone()
            .cast_to::<Subscriber>()
            .subscribe_request()
            .send()
            .promise
            .await,
        expected,
    );
    // Changing the type argument leaves the method ID and the hook unchanged.
    denied(
        topic
            .clone()
            .cast_to::<subscriber::Client<frame::Owned>>()
            .subscribe_request()
            .send()
            .promise
            .await,
        expected,
    );
}

pub async fn deny_rights(topic: &Topic) {
    denied(
        publish(topic, b"forbidden").await,
        key(publisher::Client::publish_request),
    );
    deny_subscribe(topic).await;
}

pub async fn deny_topic(client: impl FromClientHook) {
    let topic = client.cast_to::<Topic>();
    deny_rights(&topic).await;
    denied(
        topic.name_request().send().promise.await,
        key(Topic::name_request),
    );
}
