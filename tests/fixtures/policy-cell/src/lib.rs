//! Test PID0, ordinary policy Cell and ordinary delegate.
#[allow(dead_code)]
mod registration_capnp {
    include!(concat!(env!("OUT_DIR"), "/registration_capnp.rs"));
}

#[allow(dead_code)]
mod fixture_capnp {
    include!(concat!(env!("OUT_DIR"), "/fixture_capnp.rs"));
}

#[cfg(feature = "delegate")]
mod delegate;
#[cfg(feature = "pid0")]
mod pid0;
#[cfg(not(any(feature = "pid0", feature = "delegate")))]
mod policy;
#[cfg(not(feature = "delegate"))]
mod shared;

struct Probe;

fn failed(message: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(message.to_string())
}

impl system::Guest for Probe {
    async fn run() -> Result<(), ()> {
        #[cfg(feature = "pid0")]
        let result = pid0::run().await;
        #[cfg(feature = "delegate")]
        let result = delegate::run().await;
        #[cfg(not(any(feature = "pid0", feature = "delegate")))]
        let result = policy::run().await;
        result.map_err(|e| eprintln!("policy fixture: {e}"))
    }
}
system::export!(Probe);
