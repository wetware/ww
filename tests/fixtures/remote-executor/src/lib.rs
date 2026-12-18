//! Ordinary Rust Cells for the authenticated remote Executor checkpoint.

use system::system_capnp::membrane::Client as Membrane;
use system::Guest;

const WORKER: &str = "worker";
const LOGIN_SIGNER: &str = "login-signer";

struct Probe;

fn failed(error: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(error.to_string())
}

#[cfg(not(feature = "pid0"))]
mod cell;
#[cfg(feature = "pid0")]
mod pid0;

impl Guest for Probe {
    async fn run() -> Result<(), ()> {
        #[cfg(feature = "pid0")]
        let result = pid0::run().await;
        #[cfg(not(feature = "pid0"))]
        let result = system::run(cell::run).await;

        result.map_err(|error| {
            println!("remote-executor: {error}");
        })
    }
}

system::export!(Probe);
