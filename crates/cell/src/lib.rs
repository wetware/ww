//! Cell runtime implementation for Wetware
//!
//! This module provides cell execution capabilities using Wasmtime, supporting
//! per-stream instantiation with duplex pipe communication.

pub mod engine;
pub mod executable;
pub mod fs_intercept;
pub mod fuel_inspector;
pub mod image;
pub mod lifecycle;
pub mod metrics;
pub mod mount;
pub mod p3;
pub mod packaging;
pub mod proc;
pub mod resource;
pub mod routing_key;
pub mod sched;
pub mod vfs;

pub use proc::{Builder, FilesystemOwnership, Proc, Program};
