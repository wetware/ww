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
    not(any(feature = "worker", feature = "lifetime-worker"))
))]
// PID0 serves ResultSink and uses only the submit client method to build its policy.
#[cfg_attr(feature = "pid0", allow(dead_code))]
mod result_capnp {
    include!(concat!(env!("OUT_DIR"), "/result_capnp.rs"));
}

#[cfg(any(
    feature = "callback-worker",
    not(any(feature = "worker", feature = "lifetime-worker"))
))]
const RESULT_SINK: &str = "result-sink";

#[cfg(feature = "lifetime-worker")]
mod lifetime_worker;

#[cfg(not(any(
    feature = "worker",
    feature = "callback-worker",
    feature = "lifetime-worker"
)))]
mod job_result;
