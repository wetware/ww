//! Ordered, bounded frames for one shell Process. The client writes stdin
//! and reads stdout. Drain stderr separately. Both sides use the same nonzero
//! launch ID. It correlates frames and conveys no authority.
//!
//! Drive input, output, interrupts and the native timer independently. Pass
//! each received chunk repeatedly until empty. Each call consumes at most
//! one frame. Hand off at most one write at a time, retaining its unsent
//! suffix on short writes. On uncertain delivery, disconnect and never replay.
//! No program input or terminal control sequences belong to this protocol.

mod client;
#[cfg(feature = "session")]
mod endpoint;
mod wire;

pub use client::{Client, Control, GRACE};
#[cfg(feature = "session")]
pub use endpoint::{Endpoint, FinishError};

use crate::Outcome;
use std::ops::Range;

/// The frame limit excludes the 32-byte header. Paste may span multiple
/// frames. Ordinary edits must fit in one frame including the range.
pub const FRAME_BYTES: usize = wire::MAX;
/// Maximum UTF-8 bytes in the display attached to a completed submission.
pub const DISPLAY_BYTES: usize = 4096;

/// One Cell-rendered result or diagnostic. Treat the text as untrusted
/// terminal data. A display is never program output or a prompt redraw.
#[derive(Debug, PartialEq, Eq)]
pub struct Display {
    pub text: String,
    pub truncated: bool,
}

pub const SOURCE_BYTES: usize = 1 << 20;
#[cfg(feature = "session")]
const _: () = assert!(SOURCE_BYTES == glia_frontend::SOURCE_BYTES);

/// Shell protocol version carried by every frame prefix. Version 2 adds
/// read-only completion and retires Cell-side command history (the recall
/// and snapshot frames). Version 3 makes inserted newlines carry automatic
/// continuation indentation. A peer speaking another version is reported as
/// incompatible at connection time.
pub const PROTOCOL_VERSION: u8 = 3;

/// One bounded read-only completion candidate. The executable identity stays
/// inside the shell Cell; only spelling and display shape cross the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub function: bool,
    pub arity: u16,
}

/// A bounded read-only completion answer for one exact draft cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionReply {
    pub range: Range<usize>,
    pub candidates: Vec<Candidate>,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Local flow control. No part of the new action was accepted.
    Busy,
    Protocol,
    /// The peer speaks another shell protocol version.
    Incompatible(u8),
    Oversize,
    Truncated,
    Allocation,
    Exhausted,
    Disconnected,
}

/// The native editor maps keys to these actions. Positions are UTF-8 byte
/// offsets into the last acknowledged draft. A paste is one entire event.
#[derive(Debug)]
pub enum Action<'a> {
    Edit {
        range: Range<usize>,
        text: &'a str,
    },
    Paste {
        range: Range<usize>,
        text: &'a str,
    },
    Newline(usize),
    Enter(usize),
    Submit,
    Eof(usize),
    /// Lost confidence in paste boundaries. Disable automatic Enter for
    /// this session, including after resetting the current draft.
    Explicit,
    /// Ask the Cell for bounded candidates at one exact cursor. It never
    /// submits or evaluates and never advances an evaluation revision; the
    /// wire action revision advances like every other action.
    Complete {
        at: usize,
        query: u32,
    },
    Close,
}

/// Update the local display from the action that the Cell acknowledged.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Applied,
    Cleared,
    /// The Cell inserted a newline plus the indentation computed by
    /// [`crate::newline_with_indent`] at the acknowledged draft cursor.
    InsertNewline,
    /// Only the submission mode changed. No source bytes were applied.
    Explicit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Ready,
    Draft(Change),
    /// Keep the original text. Treat this diagnostic as untrusted display data.
    Error {
        span: Range<usize>,
        message: String,
    },
    Pending(u32),
    /// Receipt only. Keep the timer and the pending ticket.
    Cancelling(u32),
    /// Bounded candidates for one pending completion query.
    Candidates {
        query: u32,
        range: Range<usize>,
        candidates: Vec<Candidate>,
        truncated: bool,
    },
    Finished(u32, Outcome),
    Discarded,
    Closed,
}

fn number(bytes: &[u8]) -> Result<usize, Fault> {
    Ok(u32::from_be_bytes(bytes.try_into().map_err(|_| Fault::Protocol)?) as usize)
}

fn bounds(bytes: &[u8]) -> Result<Range<usize>, Fault> {
    let (a, b) = bytes.split_at_checked(4).ok_or(Fault::Protocol)?;
    let range = number(a)?..number(b)?;
    if range.start > range.end || range.end > SOURCE_BYTES {
        return Err(Fault::Protocol);
    }
    Ok(range)
}

fn bounded(len: usize) -> Result<Vec<u8>, Fault> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| Fault::Allocation)?;
    Ok(buffer)
}
