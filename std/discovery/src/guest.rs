//! WASI wiring for the production discovery Cell.

use crate::cell::{self, Clock, Entropy};
use futures::future::LocalBoxFuture;
use system::{
    discovery_capnp::{connectivity, interfaces},
    system_capnp::membrane::Client as Membrane,
    Guest,
};

mod wasi {
    wit_bindgen::generate!({
        path: "../system/wit",
        world: "monotonic-random",
        generate_all,
    });
}

#[derive(Clone, Copy)]
struct WasiClock {
    start_ns: u64,
}

impl WasiClock {
    fn new() -> Self {
        Self {
            start_ns: wasi::wasi::clocks::monotonic_clock::now(),
        }
    }
}

impl Clock for WasiClock {
    fn now_ms(&self) -> u64 {
        wasi::wasi::clocks::monotonic_clock::now().saturating_sub(self.start_ns) / 1_000_000
    }

    fn wait_until_ms(&self, deadline_ms: u64) -> LocalBoxFuture<'static, ()> {
        let start_ns = self.start_ns;
        Box::pin(async move {
            let target = start_ns.saturating_add(deadline_ms.saturating_mul(1_000_000));
            if wasi::wasi::clocks::monotonic_clock::now() < target {
                wasi::wasi::clocks::monotonic_clock::wait_until(target).await;
            }
        })
    }
}

struct WasiEntropy;

impl Entropy for WasiEntropy {
    fn next_u64(&mut self) -> u64 {
        wasi::wasi::random::random::get_random_u64()
    }
}

async fn run(membrane: Membrane) -> capnp::Result<()> {
    let reply = membrane.graft_request().send().promise.await?;
    let graft = reply.get()?;
    let peer_id = graft.get_peer_id()?.to_vec();
    if peer_id.is_empty() {
        return Err(capnp::Error::failed(
            "Membrane.graft result contains an empty peerId".into(),
        ));
    }
    if graft.has_stat()
        || graft.has_network()
        || graft.has_routing()
        || graft.has_runtime()
        || graft.has_authority()
        || graft.has_identity()
    {
        return Err(capnp::Error::failed(
            "discovery Cell requires a narrow Membrane".into(),
        ));
    }
    let extras = graft.get_extras()?;
    let interfaces: interfaces::Client = system::get_extra(&extras, "discovery.interfaces")?;
    let connectivity: connectivity::Client = system::get_extra(&extras, "discovery.connectivity")?;
    cell::serve(
        interfaces,
        connectivity,
        peer_id,
        WasiClock::new(),
        WasiEntropy,
    )
    .await
}

struct DiscoveryCell;

impl Guest for DiscoveryCell {
    async fn run() -> Result<(), ()> {
        system::run(run)
            .await
            .map_err(|error| eprintln!("discovery Cell failed: {error}"))
    }
}

system::export!(DiscoveryCell);
