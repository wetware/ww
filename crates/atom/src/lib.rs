//! Off-chain Atom runtime: ABI decoding and observed-event indexing for the Atom contract.
//!
//! - **AtomIndexer**: observed-only indexing of HeadUpdated events (WebSocket + HTTP backfill;
//!   no reorg safety or confirmations in the indexer itself).
//!
//! The host's `stem::atom::Source` owns authoritative polling at the trusted node's finalized block hash.

pub use authority::auth_capnp;
pub use authority::system_capnp;
pub use authority::{
    membrane_client, Epoch, EpochGuard, GraftBuilder, MembraneServer, NoExtension, TerminalServer,
};

pub mod abi;
pub mod config;
pub mod cursor;
pub mod indexer;

pub use abi::{CurrentHead, HeadUpdatedObserved};
pub use config::{IndexerConfig, ReconnectionConfig};
pub use cursor::Cursor;
pub use indexer::{current_block_number, AtomIndexer};

/// Current head state (alias for ABI CurrentHead).
pub type Head = CurrentHead;

#[cfg(test)]
mod tests {
    #[test]
    fn stub() {}
}
