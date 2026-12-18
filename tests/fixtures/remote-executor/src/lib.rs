//! Ordinary Rust Cells for the authenticated remote Executor checkpoints.

#[cfg(not(feature = "worker"))]
mod probe;

#[cfg(feature = "worker")]
mod worker;
