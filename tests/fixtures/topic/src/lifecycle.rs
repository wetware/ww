//! Test-only subscriber controlled independently of the callback.
use crate::{
    lifecycle_capnp::{control, Command},
    pressure_capnp::{ack_consumer, ack_subscriber},
    topic_capnp::{frame, subscription},
};
use futures::channel::oneshot;
use membrane::{call_failure_code, membrane_with_guarded_handoff, CallFailureCode, MethodProfile};
use std::rc::Rc;
use system::system_capnp::membrane::Client as Membrane;

struct Sink {
    control: control::Client,
    // The test observes destruction of the exported callback server.
    _lifetime: oneshot::Sender<()>,
}

impl ack_consumer::Server<frame::Owned> for Sink {
    async fn consume(
        self: Rc<Self>,
        params: ack_consumer::ConsumeParams<frame::Owned>,
        _: ack_consumer::ConsumeResults<frame::Owned>,
    ) -> capnp::Result<()> {
        let msg = params.get()?.get_msg()?;
        let sequence = msg.get_sequence();
        assert_eq!(msg.get_data()?, &[sequence as u8; 1024]);
        let mut entered = self.control.entered_request();
        entered.get().set_sequence(sequence);
        entered.send().promise.await?;
        Ok(())
    }
}

async fn subscribe(
    topic: &ack_subscriber::Client<frame::Owned>,
    control: &control::Client,
) -> capnp::Result<(subscription::Client, oneshot::Receiver<()>)> {
    let (lifetime, released) = oneshot::channel();
    let callback: ack_consumer::Client<frame::Owned> = capnp_rpc::new_client(Sink {
        control: control.clone(),
        _lifetime: lifetime,
    });
    let policy = MethodProfile::new()
        .allow_method(ack_consumer::Client::<frame::Owned>::consume_request)
        .unwrap()
        .build();
    let mut request = topic.subscribe_request();
    request
        .get()
        .set_consumer(membrane_with_guarded_handoff(callback, Rc::new(policy)));
    // No response or pipeline may retain the returned handle.
    let handle = request.send().promise.await?.get()?.get_subscription()?;
    Ok((handle, released))
}

pub(super) async fn run(membrane: Membrane) -> capnp::Result<()> {
    loop {
        let response = membrane.graft_request().send().promise.await?;
        let extras = response.get()?.get_extras()?;
        if extras.is_empty() {
            return Ok(());
        }
        let topic: ack_subscriber::Client<frame::Owned> = system::get_extra(&extras, "topic")?;
        let control: control::Client = system::get_extra(&extras, "control")?;
        let (first, mut released) = subscribe(&topic, &control).await?;
        let mut handle = Some(first);
        let mut alias = handle.clone();
        loop {
            let response = control.next_request().send().promise.await?;
            let command = response.get()?.get_command()?;
            match command {
                Command::Cancel => {
                    handle
                        .as_ref()
                        .unwrap()
                        .cancel_request()
                        .send()
                        .promise
                        .await?;
                }
                Command::DropOne => drop(alias.take().unwrap()),
                Command::DropLast => drop(handle.take().unwrap()),
                Command::CheckRevoked | Command::CheckStale => {
                    let expected = if command == Command::CheckRevoked {
                        CallFailureCode::TargetRevoked
                    } else {
                        CallFailureCode::StaleEpoch
                    };
                    let err = handle
                        .as_ref()
                        .unwrap()
                        .cancel_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("invalid handle accepted");
                    assert_eq!(call_failure_code(&err), Some(expected), "{err}");
                    let err = topic
                        .subscribe_request()
                        .send()
                        .promise
                        .await
                        .err()
                        .expect("invalid grant accepted");
                    assert_eq!(call_failure_code(&err), Some(expected), "{err}");
                }
                Command::CheckReleased => assert!((&mut released).await.is_err()),
                Command::Replace => {
                    let (next, lifetime) = subscribe(&topic, &control).await?;
                    // Exercise both cancel and final release of the old
                    // handle while its replacement is active.
                    let old = handle.replace(next).unwrap();
                    old.cancel_request().send().promise.await?;
                    drop(alias.take());
                    released = lifetime;
                }
                Command::CheckFailed => unreachable!("production wait probe only"),
                Command::Finish => break,
                Command::Exit => return Ok(()),
            }
        }
    }
}
