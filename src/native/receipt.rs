//! Private diagnostics are observations, never a source of cleanup authority.
//! One bounded record per attempted launcher. Never record argv or stream data.
use super::Operator;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub(super) struct Receipt {
    pub id: String,
    // Keep the installed asset lease even when the async launcher is cancelled.
    operator: Arc<Operator>,
    start: Instant,
    events: Mutex<Vec<Value>>,
}

impl Receipt {
    pub fn new(operator: Arc<Operator>) -> Arc<Self> {
        Arc::new(Self {
            id: format!("{:032x}", rand::random::<u128>()),
            operator,
            start: Instant::now(),
            events: Mutex::default(),
        })
    }

    pub fn note(&self, event: &'static str, detail: Value) {
        if let Ok(mut events) = self.events.lock() {
            if events.len() < 32 {
                events.push(json!({"event":event,"micros":self.start.elapsed().as_micros(),"detail":detail}));
            }
        }
    }

    // The launcher has already terminated or its slot has been quarantined.
    // Diagnostic storage cannot gate wait or clean refusal responses.
    pub fn save(self: Arc<Self>) {
        tokio::task::spawn_blocking(move || {
            if self.write().is_err() {
                tracing::warn!("native receipt unavailable");
            }
        });
    }

    fn write(&self) -> anyhow::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.operator.state().join(format!("host-{}.json", self.id)))?;
        serde_json::to_writer(file, &self.events)?;
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn observe(&self, socket: std::os::unix::net::UnixDatagram) {
        let mut bytes = [0; 4097];
        for _ in 0..8 {
            match socket.recv(&mut bytes) {
                Ok(n @ 1..=4096) => self.note("supervisor", json!(hex::encode(&bytes[..n]))),
                Ok(_) => self.note("invalid-datagram", Value::Null),
                Err(_) => break,
            }
        }
    }
}
