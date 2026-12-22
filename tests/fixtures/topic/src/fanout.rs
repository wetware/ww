//! Ordinary Cell roles for the native fan-out test.
use super::*;
use futures::channel::oneshot;
use std::cell::{Cell, RefCell};
use system::system_capnp::membrane::Client as Membrane;

const MESSAGES: [&[u8]; 4] = [b"first", b"\x00\xff", b"third", b"last"];
const FIRST_BATCH: usize = 2;

struct Receiver {
    expected: usize,
    received: Cell<usize>,
    done: RefCell<Option<oneshot::Sender<()>>>,
}

impl Receiver {
    fn record(&self, sequence: Option<u64>, data: &[u8]) {
        let index = self.received.get();
        assert!(index < self.expected, "unexpected callback {index}");
        if let Some(sequence) = sequence {
            assert_eq!(sequence, index as u64);
        }
        assert_eq!(data, MESSAGES[index], "message {index}");
        self.received.set(index + 1);
        if index + 1 == self.expected {
            self.done.borrow_mut().take().unwrap().send(()).unwrap();
        }
    }
}

impl consumer::Server<payload::Owned> for Receiver {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<payload::Owned>,
    ) -> capnp::Result<()> {
        self.record(None, params.get()?.get_msg()?.get_data()?);
        Ok(())
    }
}

impl consumer::Server<frame::Owned> for Receiver {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<frame::Owned>,
    ) -> capnp::Result<()> {
        let frame = params.get()?.get_msg()?;
        self.record(Some(frame.get_sequence()), frame.get_data()?);
        Ok(())
    }
}

async fn subscribe<T: Owned + Unpin + 'static>(
    membrane: Membrane,
    subscriber: subscriber::Client<T>,
    expected: usize,
) -> capnp::Result<()>
where
    Receiver: consumer::Server<T>,
{
    let (done, delivered) = oneshot::channel();
    let mut request = subscriber.subscribe_request();
    request.get().set_consumer(capnp_rpc::new_client(Receiver {
        expected,
        received: Cell::new(0),
        done: RefCell::new(Some(done)),
    }));
    let response = request.send().promise.await?;
    let handle = response.get()?.get_subscription()?;
    // The test Membrane releases the publisher only after both Cells hold handles.
    membrane.graft_request().send().promise.await?;
    delivered
        .await
        .map_err(|_| capnp::Error::failed("Consumer released early".into()))?;
    handle.cancel_request().send().promise.await?;
    // Keep this Cell alive through the final batch, even after cancellation.
    membrane.graft_request().send().promise.await?;
    Ok(())
}

pub(super) async fn run(membrane: Membrane, role: &str) -> capnp::Result<()> {
    let graft = membrane.graft_request().send().promise.await?;
    let extras = graft.get()?.get_extras()?;
    assert_eq!(extras.len(), 1);
    match role {
        "publisher" => {
            let client: publisher::Client = system::get_extra(&extras, "topic")?;
            for batch in MESSAGES.chunks(FIRST_BATCH) {
                for bytes in batch {
                    let mut request = client.publish_request();
                    request.get().set_msg(bytes);
                    request.send().await?;
                }
                // A streaming send alone does not confirm delivery.
                membrane.graft_request().send().promise.await?;
            }
            Ok(())
        }
        "payload" => {
            subscribe::<payload::Owned>(membrane, system::get_extra(&extras, "topic")?, FIRST_BATCH)
                .await
        }
        "frame" => {
            subscribe::<frame::Owned>(
                membrane,
                system::get_extra(&extras, "topic")?,
                MESSAGES.len(),
            )
            .await
        }
        _ => Err(capnp::Error::failed(format!("unknown Topic role {role}"))),
    }
}
