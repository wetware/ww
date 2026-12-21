//! Local membership for the cluster application.
//!
//! The caller authenticates peers, decides which updates to admit, and advances
//! a monotonic clock. The table stores admitted records and expires them at a
//! fixed deadline. A View provides membership data and carries no execution
//! authority.

mod table;
mod view;

use std::collections::BTreeMap;
use std::time::Duration;

pub use table::{Reader, Table, Transaction};
pub use view::{Attribute, Direction, Operation, Predicate, Projection, Row, Test, Value, View};

pub const MAX_ROWS: usize = 1024;
pub const MAX_VIEWS: usize = 32;
pub const MAX_TTL: Duration = Duration::from_secs(300);
pub const MAX_STAGES: usize = 8;
pub const MAX_PREDICATES: usize = 8;

const MAX_PEER_BYTES: usize = 128;
const MAX_HOST_BYTES: usize = 255;
const MAX_METADATA: usize = 16;
const MAX_KEY_BYTES: usize = 64;
const MAX_VALUE_BYTES: usize = 256;

/// Peer identity is the caller's canonical byte encoding. Incarnation is an
/// opaque process identity scoped to the peer. Neither carries update precedence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub peer: Vec<u8>,
    pub incarnation: u128,
    pub hostname: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

impl Member {
    fn validate(&self) -> Result<(), Error> {
        if self.peer.is_empty()
            || self.peer.len() > MAX_PEER_BYTES
            || self
                .hostname
                .as_ref()
                .is_some_and(|host| host.len() > MAX_HOST_BYTES)
            || self.metadata.len() > MAX_METADATA
            || self
                .metadata
                .iter()
                .any(|(key, value)| !valid_metadata_key(key) || value.len() > MAX_VALUE_BYTES)
        {
            return Err(Error::InvalidRecord);
        }
        Ok(())
    }
}

fn valid_metadata_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_BYTES
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRecord,
    InvalidTtl,
    ClockWentBackwards,
    DeadlineOverflow,
    RevisionOverflow,
    TableFull,
    ViewLimit,
    QueryLimit,
    InvalidPredicate,
    HiddenAttribute,
}
