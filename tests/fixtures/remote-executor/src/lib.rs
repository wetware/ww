//! Ordinary Rust Cells for the authenticated remote Executor checkpoints.

#[cfg(not(any(
    feature = "worker",
    feature = "callback-worker",
    feature = "lifetime-worker"
)))]
mod probe;

#[cfg(feature = "worker")]
mod worker;

#[cfg(feature = "callback-worker")]
mod callback_worker;

#[cfg(any(
    feature = "callback-worker",
    not(any(feature = "worker", feature = "pid0", feature = "lifetime-worker"))
))]
mod result_capnp {
    include!(concat!(env!("OUT_DIR"), "/result_capnp.rs"));
}

#[cfg(any(
    feature = "callback-worker",
    not(any(feature = "worker", feature = "pid0", feature = "lifetime-worker"))
))]
const RESULT_SINK: &str = "result-sink";

#[cfg(feature = "lifetime-worker")]
mod lifetime_worker;
