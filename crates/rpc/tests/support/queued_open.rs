//! Observe queue insertion after the native queue releases its locks.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use tracing::{field, Event, Subscriber};
use tracing_subscriber::{layer::Context, prelude::*, Layer};

#[derive(Default)]
pub struct QueuedOpens {
    counts: Mutex<HashMap<String, usize>>,
    changed: tokio::sync::Notify,
}

impl QueuedOpens {
    pub fn install() -> &'static Self {
        static OPENS: OnceLock<Arc<QueuedOpens>> = OnceLock::new();
        OPENS.get_or_init(|| {
            let opens = Arc::new(QueuedOpens::default());
            tracing::subscriber::set_global_default(
                tracing_subscriber::registry().with(EnqueueLayer(opens.clone())),
            )
            .expect("install native queue observer");
            opens
        })
    }

    pub async fn wait(&self, peer: libp2p::PeerId, count: usize) {
        let peer = peer.to_string();
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.counts.lock().unwrap().get(&peer).copied().unwrap_or(0) >= count {
                return;
            }
            changed.await;
        }
    }
}

struct EnqueueLayer(Arc<QueuedOpens>);

#[derive(Default)]
struct EnqueueEvent {
    matched: bool,
    peer: String,
}

impl field::Visit for EnqueueEvent {
    fn record_debug(&mut self, field: &field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.matched = format!("{value:?}") == "Queued withdrawable stream",
            "peer" => self.peer = format!("{value:?}"),
            _ => {}
        }
    }
}

impl<S: Subscriber> Layer<S> for EnqueueLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if event.metadata().target().starts_with("libp2p_stream::") {
            let mut fields = EnqueueEvent::default();
            event.record(&mut fields);
            if fields.matched {
                *self
                    .0
                    .counts
                    .lock()
                    .unwrap()
                    .entry(fields.peer)
                    .or_default() += 1;
                self.0.changed.notify_waiters();
            }
        }
    }
}
