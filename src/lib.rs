//! Wetware - P2P sandbox for Web3 applications
//!
//! This library provides cell execution capabilities using Wasmtime, supporting
//! per-stream instantiation with duplex pipe communication.

#[allow(dead_code)]
mod registration_capnp {
    include!(concat!(env!("OUT_DIR"), "/registration_capnp.rs"));
}

#[cfg(test)]
#[allow(dead_code, clippy::all)]
mod legacy_executor_capnp {
    include!(concat!(env!("OUT_DIR"), "/legacy_executor_capnp.rs"));
}

/// Runtime package version embedded at build time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Git revision embedded by the root build, including `+dirty` when applicable.
pub const GIT_COMMIT: &str = env!("GIT_COMMIT");

#[cfg(native_cells)]
#[allow(dead_code)]
mod native_capnp {
    include!(concat!(env!("OUT_DIR"), "/native_capnp.rs"));
}

#[cfg(native_pull)]
pub mod container_store;
#[cfg(native_cells)]
pub mod native;
#[cfg(native_pull)]
pub mod oci_images;

// Host-only modules (not available for WASM guests)
#[cfg(not(target_arch = "wasm32"))]
pub use cell;
#[cfg(not(target_arch = "wasm32"))]
pub mod deployment;
#[cfg(not(target_arch = "wasm32"))]
pub mod discovery;
#[cfg(not(target_arch = "wasm32"))]
pub mod dispatcher;
#[cfg(not(target_arch = "wasm32"))]
pub mod host;
#[cfg(not(target_arch = "wasm32"))]
pub mod image;
#[cfg(not(target_arch = "wasm32"))]
pub mod installation_state;
#[cfg(not(target_arch = "wasm32"))]
pub mod ipns;
#[cfg(not(target_arch = "wasm32"))]
pub mod kernel;
#[cfg(not(target_arch = "wasm32"))]
pub use ipfs;
#[cfg(not(target_arch = "wasm32"))]
pub mod launcher;
#[cfg(not(target_arch = "wasm32"))]
mod logging;
#[cfg(not(target_arch = "wasm32"))]
pub mod metrics;
#[cfg(not(target_arch = "wasm32"))]
pub mod ns;
#[cfg(not(target_arch = "wasm32"))]
pub mod packaging;
#[cfg(not(target_arch = "wasm32"))]
pub mod release;
#[cfg(not(target_arch = "wasm32"))]
pub mod telemetry;
#[cfg(not(target_arch = "wasm32"))]
pub mod upgrade;
#[cfg(not(target_arch = "wasm32"))]
pub use rpc;
#[cfg(not(target_arch = "wasm32"))]
pub use rpc::keys;
#[cfg(not(target_arch = "wasm32"))]
pub mod services;
#[cfg(not(target_arch = "wasm32"))]
pub mod stem;

// Re-export capnp schema modules from the authority crate so host code can
// use `crate::system_capnp`, `crate::routing_capnp`, `crate::auth_capnp`, etc.
#[cfg(not(target_arch = "wasm32"))]
pub use authority::auth_capnp;
#[cfg(not(target_arch = "wasm32"))]
pub use authority::discovery_capnp;
#[cfg(not(target_arch = "wasm32"))]
pub use authority::discovery_types;
#[cfg(not(target_arch = "wasm32"))]
pub use authority::http_capnp;
#[cfg(not(target_arch = "wasm32"))]
pub use authority::routing_capnp;
#[cfg(not(target_arch = "wasm32"))]
pub use authority::system_capnp;
#[cfg(not(target_arch = "wasm32"))]
pub use authority::topic_capnp;

// Example schemas compiled by build.rs for integration tests.
#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
pub mod greeter_capnp {
    include!(concat!(env!("OUT_DIR"), "/greeter_capnp.rs"));
}
// Modules available for both host and guest
pub mod config;
pub mod default_kernel;
pub mod namespace;
