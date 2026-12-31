//! One ordered stream per direction. Each frame uses a big-endian v1 header.
//! The transport owns delivery. A partial write must never be replayed.

use super::{Fault, PROTOCOL_VERSION};
use std::num::NonZeroU64;

const MAGIC: [u8; 2] = *b"GS";
const PREFIX: [u8; 3] = [MAGIC[0], MAGIC[1], PROTOCOL_VERSION];
const HEADER: usize = 32;
pub(super) const MAX: usize = 16 * 1024;

// Keep the encoder and the decoder on the same explicit wire discriminants.
// Version 2 adds read-only completion (tags 25 and 26) and retires the
// Cell-side recall and snapshot frames (former tags 9, 16 and 17). Version 3
// makes inserted newlines carry automatic continuation indentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Kind {
    Hello = 1,
    Edit = 2,
    PasteStart = 3,
    PasteChunk = 4,
    PasteEnd = 5,
    Enter = 6,
    Newline = 7,
    Submit = 8,
    Eof = 10,
    Interrupt = 11,
    Close = 12,
    Explicit = 13,
    Ready = 14,
    Draft = 15,
    Pending = 18,
    Cancelling = 19,
    Finished = 20,
    Discarded = 21,
    Closed = 22,
    Error = 23,
    // Finished plus a truncation flag and bounded display text.
    Reported = 24,
    Complete = 25,
    Candidates = 26,
}

impl Kind {
    fn decode(tag: u8) -> Result<Self, Fault> {
        match tag {
            1 => Ok(Self::Hello),
            2 => Ok(Self::Edit),
            3 => Ok(Self::PasteStart),
            4 => Ok(Self::PasteChunk),
            5 => Ok(Self::PasteEnd),
            6 => Ok(Self::Enter),
            7 => Ok(Self::Newline),
            8 => Ok(Self::Submit),
            10 => Ok(Self::Eof),
            11 => Ok(Self::Interrupt),
            12 => Ok(Self::Close),
            13 => Ok(Self::Explicit),
            14 => Ok(Self::Ready),
            15 => Ok(Self::Draft),
            18 => Ok(Self::Pending),
            19 => Ok(Self::Cancelling),
            20 => Ok(Self::Finished),
            21 => Ok(Self::Discarded),
            22 => Ok(Self::Closed),
            23 => Ok(Self::Error),
            24 => Ok(Self::Reported),
            25 => Ok(Self::Complete),
            26 => Ok(Self::Candidates),
            _ => Err(Fault::Protocol),
        }
    }
}

#[derive(Debug)]
pub(super) struct Frame {
    pub(super) revision: u32,
    pub(super) ticket: u32,
    pub(super) kind: Kind,
    pub(super) payload: Vec<u8>,
}

pub(super) struct Wire {
    connection: Option<NonZeroU64>,
    sent: u64,
    received: u64,
    header: [u8; HEADER],
    filled: usize,
    pending: Option<(usize, Frame)>,
    failed: bool,
}

impl Wire {
    pub(super) fn new(connection: NonZeroU64) -> Self {
        Self {
            connection: Some(connection),
            ..Self::accepting()
        }
    }

    // Only the Cell may learn the launch ID from its first Hello. The
    // authenticated Process owns the stream. The ID carries no authority.
    pub(super) fn accepting() -> Self {
        Self {
            connection: None,
            sent: 0,
            received: 0,
            header: [0; HEADER],
            filled: 0,
            pending: None,
            failed: false,
        }
    }

    /// Correlate a bootstrap write without advancing either stream sequence.
    pub(super) fn interrupt_key(&self, revision: u32, ticket: u32) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(
            &self
                .connection
                .expect("established session")
                .get()
                .to_be_bytes(),
        );
        bytes[8..12].copy_from_slice(&revision.to_be_bytes());
        bytes[12..].copy_from_slice(&ticket.to_be_bytes());
        bytes
    }

    pub(super) fn encode(
        &mut self,
        revision: u32,
        ticket: u32,
        kind: Kind,
        payload: &[u8],
    ) -> Result<Vec<u8>, Fault> {
        if self.failed {
            return Err(Fault::Protocol);
        }
        if payload.len() > MAX {
            return Err(Fault::Oversize);
        }
        let next = self.sent.checked_add(1).ok_or(Fault::Exhausted)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(HEADER + payload.len())
            .map_err(|_| Fault::Allocation)?;
        bytes.extend_from_slice(&PREFIX);
        bytes.push(kind as u8);
        bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&self.connection.ok_or(Fault::Protocol)?.get().to_be_bytes());
        bytes.extend_from_slice(&next.to_be_bytes());
        bytes.extend_from_slice(&revision.to_be_bytes());
        bytes.extend_from_slice(&ticket.to_be_bytes());
        bytes.extend_from_slice(payload);
        self.sent = next;
        Ok(bytes)
    }

    fn begin(&mut self) -> Result<(usize, Frame), Fault> {
        let h = &self.header;
        if h[..3] != PREFIX {
            // A peer speaking another version is reported explicitly at
            // connection time; there is no cross-version compatibility.
            return Err(if h[..2] == MAGIC {
                Fault::Incompatible(h[2])
            } else {
                Fault::Protocol
            });
        }
        let id = NonZeroU64::new(u64::from_be_bytes(h[8..16].try_into().unwrap()))
            .ok_or(Fault::Protocol)?;
        match self.connection {
            None if h[3] == Kind::Hello as u8 => self.connection = Some(id),
            Some(pinned) if pinned == id => {}
            _ => return Err(Fault::Protocol),
        }
        let next = self.received.checked_add(1).ok_or(Fault::Exhausted)?;
        if h[16..24] != next.to_be_bytes() {
            return Err(Fault::Protocol);
        }
        let kind = Kind::decode(h[3])?;
        let size = u32::from_be_bytes(h[4..8].try_into().unwrap()) as usize;
        if size > MAX {
            return Err(Fault::Oversize);
        }
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(size)
            .map_err(|_| Fault::Allocation)?;
        let frame = Frame {
            revision: u32::from_be_bytes(h[24..28].try_into().unwrap()),
            ticket: u32::from_be_bytes(h[28..32].try_into().unwrap()),
            kind,
            payload,
        };
        Ok((size, frame))
    }

    /// Leave coalesced frames in the caller's slice. Fail closed on a bad
    /// header even if the remaining bytes happen to encode a valid frame.
    pub(super) fn read(&mut self, input: &mut &[u8]) -> Result<Option<Frame>, Fault> {
        if self.failed {
            return Err(Fault::Protocol);
        }
        if self.pending.is_none() {
            let count = input.len().min(HEADER - self.filled);
            self.header[self.filled..self.filled + count].copy_from_slice(&input[..count]);
            *input = &input[count..];
            self.filled += count;
            if self.filled != HEADER {
                return Ok(None);
            }
            self.pending = Some(self.begin().inspect_err(|_| self.failed = true)?);
        }
        let (size, frame) = self.pending.as_mut().unwrap();
        let count = input.len().min(*size - frame.payload.len());
        frame.payload.extend_from_slice(&input[..count]);
        *input = &input[count..];
        if frame.payload.len() != *size {
            return Ok(None);
        }
        self.filled = 0;
        self.received += 1; // begin checked the increment before allocation.
        Ok(self.pending.take().map(|(_, frame)| frame))
    }

    pub(super) fn eof(&self) -> Result<(), Fault> {
        if self.failed {
            Err(Fault::Protocol)
        } else if self.filled != 0 {
            Err(Fault::Truncated)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire() -> Wire {
        Wire::new(NonZeroU64::new(0x0102_0304_0506_0708).unwrap())
    }

    #[test]
    fn every_split_of_a_frame_and_a_coalesced_empty_frame() {
        let mut tx = wire();
        let mut bytes = tx
            .encode(0x1122_3344, 0x5566_7788, Kind::Edit, b"abc")
            .unwrap();
        assert_eq!(
            bytes,
            b"GS\x03\x02\0\0\0\x03\x01\x02\x03\x04\x05\x06\x07\x08\
              \0\0\0\0\0\0\0\x01\x11\x22\x33\x44\x55\x66\x77\x88abc"
        );
        let first = bytes.len();
        bytes.extend(tx.encode(3, 0, Kind::Close, &[]).unwrap());
        for split in 0..first {
            let mut rx = wire();
            let (mut prefix, mut rest) = bytes.split_at(split);
            assert!(rx.read(&mut prefix).unwrap().is_none());
            assert!(prefix.is_empty());
            if split != 0 {
                assert_eq!(rx.eof(), Err(Fault::Truncated));
            }
            let frame = rx.read(&mut rest).unwrap().unwrap();
            assert_eq!(frame.kind, Kind::Edit);
            assert_eq!(frame.revision, 0x1122_3344);
            assert_eq!(frame.ticket, 0x5566_7788);
            assert_eq!(frame.payload, b"abc");
            assert_eq!(rest.len(), HEADER);
            let close = rx.read(&mut rest).unwrap().unwrap();
            assert_eq!(close.kind, Kind::Close);
            assert!(close.payload.is_empty() && rest.is_empty());
            assert_eq!(rx.eof(), Ok(()));
        }
    }

    #[test]
    fn maximum_payload_bytewise_and_oversize_header_only() {
        let mut tx = wire();
        let mut rx = wire();
        assert_eq!(
            tx.encode(0, 0, Kind::PasteChunk, &vec![0; MAX + 1]),
            Err(Fault::Oversize)
        );
        let mut bytes = tx.encode(0, 0, Kind::PasteChunk, &vec![7; MAX]).unwrap();
        for byte in bytes[..bytes.len() - 1].chunks(1) {
            assert!(rx.read(&mut &byte[..]).unwrap().is_none());
        }
        let frame = rx.read(&mut &bytes[bytes.len() - 1..]).unwrap().unwrap();
        assert_eq!(frame.payload, vec![7; MAX]);
        for size in [MAX as u32 + 1, u32::MAX] {
            let mut rx = wire();
            bytes[4..8].copy_from_slice(&size.to_be_bytes());
            assert_eq!(rx.read(&mut &bytes[..HEADER]).unwrap_err(), Fault::Oversize);
            assert!(rx.pending.is_none());
        }
    }

    #[test]
    fn reject_invalid_headers_wrong_connections_gaps_and_replays() {
        let valid = wire().encode(0, 0, Kind::Hello, &[]).unwrap();
        for (index, bad) in [(0, 0), (3, 0), (3, 255), (8, 0), (23, 0), (23, 2)] {
            let mut rx = wire();
            let mut bytes = valid.clone();
            bytes[index] = bad;
            bytes.extend_from_slice(&valid);
            let mut input = bytes.as_slice();
            assert_eq!(rx.read(&mut input).unwrap_err(), Fault::Protocol);
            assert_eq!(input, valid);
            assert_eq!(rx.read(&mut input).unwrap_err(), Fault::Protocol);
            assert_eq!(rx.encode(0, 0, Kind::Ready, &[]), Err(Fault::Protocol));
        }
        let mut rx = wire();
        assert!(rx.read(&mut &valid[..]).unwrap().is_some());
        assert_eq!(rx.read(&mut &valid[..]).unwrap_err(), Fault::Protocol);
    }

    #[test]
    fn sequence_numbers_never_wrap() {
        let mut tx = wire();
        let mut rx = wire();
        tx.sent = u64::MAX - 1;
        rx.received = tx.sent;
        let bytes = tx.encode(0, 0, Kind::Close, &[]).unwrap();
        assert!(rx.read(&mut &bytes[..]).unwrap().is_some());
        assert_eq!(tx.encode(0, 0, Kind::Close, &[]), Err(Fault::Exhausted));
        assert_eq!(rx.read(&mut &bytes[..]).unwrap_err(), Fault::Exhausted);
    }

    #[test]
    fn kind_tags_pin_the_documented_wire_values() {
        // The decode arms restate the enum discriminants; pin every
        // mapping so a drift fails here instead of misrouting confusingly.
        let expected = [
            (1, Kind::Hello),
            (2, Kind::Edit),
            (3, Kind::PasteStart),
            (4, Kind::PasteChunk),
            (5, Kind::PasteEnd),
            (6, Kind::Enter),
            (7, Kind::Newline),
            (8, Kind::Submit),
            (10, Kind::Eof),
            (11, Kind::Interrupt),
            (12, Kind::Close),
            (13, Kind::Explicit),
            (14, Kind::Ready),
            (15, Kind::Draft),
            (18, Kind::Pending),
            (19, Kind::Cancelling),
            (20, Kind::Finished),
            (21, Kind::Discarded),
            (22, Kind::Closed),
            (23, Kind::Error),
            (24, Kind::Reported),
            (25, Kind::Complete),
            (26, Kind::Candidates),
        ];
        for (tag, kind) in expected {
            assert_eq!(Kind::decode(tag).unwrap(), kind, "tag {tag}");
            assert_eq!(kind as u8, tag, "discriminant {tag}");
        }
        // Version 2 retires the Cell-side recall and snapshot tags.
        for retired in [9u8, 16, 17] {
            assert_eq!(Kind::decode(retired).unwrap_err(), Fault::Protocol);
        }
        assert_eq!(Kind::decode(0).unwrap_err(), Fault::Protocol);
        assert_eq!(Kind::decode(27).unwrap_err(), Fault::Protocol);
    }

    #[test]
    fn version_mismatch_reports_incompatible() {
        let mut tx = wire();
        let bytes = tx.encode(0, 0, Kind::Hello, &[1]).unwrap();
        let mut old = bytes.clone();
        old[2] = 1;
        let mut rx = wire();
        assert_eq!(rx.read(&mut &old[..]).unwrap_err(), Fault::Incompatible(1));
        let mut foreign = bytes;
        foreign[0] = b'X';
        let mut rx = wire();
        assert_eq!(rx.read(&mut &foreign[..]).unwrap_err(), Fault::Protocol);
    }
}
