//! Ordinary Rust Cells for the authenticated remote Executor checkpoints.

#[cfg(not(any(feature = "worker", feature = "callback-worker")))]
mod probe;

#[cfg(feature = "worker")]
mod worker;

#[cfg(feature = "callback-worker")]
mod callback_worker;

#[cfg(any(
    feature = "callback-worker",
    not(any(feature = "worker", feature = "pid0"))
))]
mod result_capnp {
    include!(concat!(env!("OUT_DIR"), "/result_capnp.rs"));
}

#[cfg(any(
    feature = "callback-worker",
    not(any(feature = "worker", feature = "pid0"))
))]
const RESULT_SINK: &str = "result-sink";
