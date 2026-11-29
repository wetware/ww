//! Cell runtime implementation for Wetware
//!
//! This module provides cell execution capabilities using Wasmtime, supporting
//! per-stream instantiation with duplex pipe communication.

use anyhow::Result;
use async_trait::async_trait;

pub mod engine;
pub mod fs_intercept;
pub mod fuel_inspector;
pub mod image;
pub mod lifecycle;
pub mod loaders;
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

/// Trait for loading bytecode from various sources (IPFS, filesystem, etc.)
///
/// This allows the cell package to be agnostic about how bytecode is resolved,
/// following the Go pattern where packages declare interfaces and callers
/// provide implementations.
#[async_trait]
pub trait Loader: Send + Sync {
    /// Load bytecode from the given path
    ///
    /// The path can be an IPFS path (/ipfs/, /ipns/, /ipld/), filesystem path,
    /// or any other format supported by the implementation.
    async fn load(&self, path: &str) -> Result<Vec<u8>>;
}
