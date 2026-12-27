use super::wire::{Frame, Kind, Wire, MAX};
use super::{
    bounded, bounds, number, Action, Candidate, Change, Display, Event, Fault,
    COMPLETION_EXPERIMENTAL, DISPLAY_BYTES, SOURCE_BYTES,
};
use crate::{Mode, Outcome, PasteFraming};
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

/// Time from the native interrupt to confirmed cooperative cessation.
pub const GRACE: Duration = Duration::from_secs(2);

/// The supervisor must act on this independently of both Process streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Control {
    Continue,
    /// Arm a monotonic timer now. Call Client::control when it fires.
    Deadline(Instant),
    /// Stop the session out of band. Only Process.wait confirms cleanup.
    Terminate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Handoff {
    None,
    Pending,
    Cancelling,
}

/// A single outstanding action. Keep the editor's last acknowledged draft
/// until a complete reply arrives. Only a recall transfers text back.
pub struct Client {
    wire: Wire,
    revision: u32,
    mode: Mode,
    request: Option<Kind>,
    outgoing: Option<(Kind, Vec<u8>)>,
    paste: Option<(Vec<u8>, usize)>,
    snapshot: Vec<u8>,
    ticket: u32,
    handoff: Handoff,
    display: Option<Display>,
    deadline: Option<Instant>,
    completion: Option<(u32, usize)>,
    closed: bool,
    lost: bool,
}

impl Client {
    pub fn new(connection: NonZeroU64, framing: PasteFraming) -> Self {
        Self {
            wire: Wire::new(connection),
            revision: 0,
            mode: match framing {
                PasteFraming::Reliable => Mode::SingleLine,
                PasteFraming::Unreliable => Mode::Multiline,
            },
            request: Some(Kind::Hello),
            outgoing: Some((
                Kind::Hello,
                vec![u8::from(framing == PasteFraming::Reliable)],
            )),
            paste: None,
            snapshot: Vec::new(),
            ticket: 0,
            handoff: Handoff::None,
            display: None,
            deadline: None,
            completion: None,
            closed: false,
            lost: false,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn editing(&self) -> bool {
        !self.closed && self.request.is_none()
    }

    /// Take the display on Finished, before issuing another action. A
    /// disposition-only consumer sends no display.
    pub fn take_display(&mut self) -> Option<Display> {
        self.display.take()
    }

    /// One edit at a time. Never queue another Enter behind a pending ticket.
    /// On Oversize report the error and drain the queued Explicit downgrade.
    pub fn request(&mut self, action: Action<'_>) -> Result<(), Fault> {
        if self.closed {
            return Err(Fault::Disconnected);
        }
        if !self.editing() {
            return Err(Fault::Busy);
        }
        self.display = None;
        let result = self.queue(action);
        if result == Err(Fault::Oversize) {
            // Preserve the draft, but never let Enter dispatch a surviving prefix.
            if let Err(fatal) = self.queue(Action::Explicit) {
                self.disconnect();
                return Err(fatal);
            }
        } else if result.is_err() {
            self.disconnect()
        }
        result
    }

    fn queue(&mut self, action: Action<'_>) -> Result<(), Fault> {
        let mut payload = bounded(12)?;
        let mut advance_revision = true;
        let kind = match action {
            Action::Edit { ref range, text } | Action::Paste { ref range, text } => {
                if range.start > range.end || range.end > SOURCE_BYTES || text.len() > SOURCE_BYTES
                {
                    return Err(Fault::Oversize);
                }
                payload.extend_from_slice(&(range.start as u32).to_be_bytes());
                payload.extend_from_slice(&(range.end as u32).to_be_bytes());
                if matches!(action, Action::Paste { .. }) {
                    payload.extend_from_slice(&(text.len() as u32).to_be_bytes());
                    let mut data = bounded(text.len())?;
                    data.extend_from_slice(text.as_bytes());
                    self.paste = Some((data, 0));
                    Kind::PasteStart
                } else {
                    if text.len() > MAX - 8 {
                        return Err(Fault::Oversize);
                    }
                    payload
                        .try_reserve_exact(text.len())
                        .map_err(|_| Fault::Allocation)?;
                    payload.extend_from_slice(text.as_bytes());
                    Kind::Edit
                }
            }
            Action::Newline(n) | Action::Enter(n) | Action::Eof(n) | Action::Recall(n) => {
                payload.extend_from_slice(
                    &u32::try_from(n).map_err(|_| Fault::Oversize)?.to_be_bytes(),
                );
                match action {
                    Action::Enter(_) => Kind::Enter,
                    Action::Newline(_) => Kind::Newline,
                    Action::Eof(_) => Kind::Eof,
                    _ => Kind::Recall,
                }
            }
            Action::Submit => Kind::Submit,
            Action::Explicit => Kind::Explicit,
            Action::Complete { at, query } => {
                // Protocol covers both the build gate and an out-of-range
                // cursor: Oversize would wrongly trigger the Explicit
                // downgrade path, which is inappropriate for a read-only
                // query that never touches a ticket.
                if !COMPLETION_EXPERIMENTAL || at > SOURCE_BYTES {
                    return Err(Fault::Protocol);
                }
                payload.extend_from_slice(&(at as u32).to_be_bytes());
                payload.extend_from_slice(&query.to_be_bytes());
                self.completion = Some((query, at));
                advance_revision = false;
                Kind::Complete
            }
            Action::Close => Kind::Close,
        };
        if advance_revision {
            self.revision = self.revision.checked_add(1).ok_or(Fault::Exhausted)?;
        }
        self.request = Some(kind);
        self.outgoing = Some((kind, payload));
        Ok(())
    }

    /// Use only with a granted bootstrap ByteStream. Send Some exactly once
    /// via write, independently of stdin. Acknowledgment does not settle the
    /// ticket. For None, drive next_write as usual unless terminating.
    pub fn interrupt_with_bootstrap(&mut self, received: Instant) -> (Control, Option<Vec<u8>>) {
        let control = self.interrupt(received);
        if !matches!(control, Control::Deadline(_)) || self.handoff != Handoff::Pending {
            return (control, None);
        }
        let key = self.wire.interrupt_key(self.revision, self.ticket);
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(key.len()).is_err() {
            self.disconnect();
            return (Control::Terminate, None);
        }
        bytes.extend_from_slice(&key);
        self.outgoing = None;
        (control, Some(bytes))
    }

    /// Record the time at key receipt, before trying to enqueue or deliver a
    /// control frame. Discard unsent paste fragments. A second key escalates
    /// even if the first frame has not yet reached the Process.
    pub fn interrupt(&mut self, received: Instant) -> Control {
        self.display = None;
        // Keep a pending completion slot: an in-flight Candidates answer is
        // held by the deadline guard until Discarded settles and clears it.
        // Dropping the slot here would turn that answer into a protocol
        // fault and kill a healthy session.
        if self.deadline.is_some()
            || self.closed
            || matches!(self.request, Some(Kind::Hello | Kind::Close))
        {
            self.disconnect();
            return Control::Terminate;
        }
        if self.editing() {
            let Some(next) = self.revision.checked_add(1) else {
                self.disconnect();
                return Control::Terminate;
            };
            self.revision = next;
            self.request = Some(Kind::Interrupt);
        }
        self.deadline = received.checked_add(GRACE);
        if self.deadline.is_none() {
            self.disconnect();
            return Control::Terminate;
        }
        self.paste = None;
        // A framing downgrade survives even if we supersede its unsent frame.
        let payload = match self.outgoing.take() {
            Some((Kind::Explicit, mut bytes)) => {
                bytes.push(1);
                bytes
            }
            _ => Vec::new(),
        };
        self.outgoing = Some((Kind::Interrupt, payload));
        self.control(Instant::now())
    }

    /// Poll from the supervisor, never from a task awaiting stream progress.
    pub fn control(&mut self, now: Instant) -> Control {
        if let Some(deadline) = self.deadline {
            if now < deadline {
                return Control::Deadline(deadline);
            }
            self.disconnect();
        }
        if self.lost {
            Control::Terminate
        } else {
            Control::Continue
        }
    }

    /// A returned frame is consumed. Never request it again after write loss.
    pub fn next_write(&mut self) -> Result<Option<Vec<u8>>, Fault> {
        if self.lost
            || (self.deadline.is_some() && self.control(Instant::now()) == Control::Terminate)
        {
            return Err(Fault::Disconnected);
        }
        if self.closed {
            return Ok(None);
        }
        let result = if let Some((kind, payload)) = self.outgoing.take() {
            let ticket = if self.handoff != Handoff::None {
                self.ticket
            } else {
                0
            };
            self.wire.encode(self.revision, ticket, kind, &payload)
        } else if let Some((bytes, at)) = &mut self.paste {
            let end = (*at + MAX).min(bytes.len());
            let kind = if end == bytes.len() {
                Kind::PasteEnd
            } else {
                Kind::PasteChunk
            };
            let encoded = self.wire.encode(self.revision, 0, kind, &bytes[*at..end]);
            *at = end;
            if kind == Kind::PasteEnd {
                self.paste = None;
            }
            encoded
        } else {
            return Ok(None);
        };
        if result.is_err() {
            self.disconnect();
        }
        result.map(Some)
    }

    pub fn receive(&mut self, input: &mut &[u8]) -> Result<Option<Event>, Fault> {
        if self.closed
            || (self.deadline.is_some() && self.control(Instant::now()) == Control::Terminate)
        {
            return Err(Fault::Disconnected);
        }
        let result = match self.wire.read(input) {
            Ok(Some(frame)) => self.accept(frame),
            Ok(None) => return Ok(None),
            Err(err) => Err(err),
        };
        if result.is_err() {
            self.disconnect();
        }
        result
    }

    fn accept(&mut self, frame: Frame) -> Result<Option<Event>, Fault> {
        let Frame {
            revision,
            ticket,
            kind,
            mut payload,
        } = frame;
        let request = self.request.ok_or(Fault::Protocol)?;
        if revision != self.revision
            || self.paste.is_some()
            || self
                .outgoing
                .as_ref()
                .is_some_and(|(k, _)| *k != Kind::Interrupt)
        {
            return Err(Fault::Protocol);
        }
        if kind == Kind::Pending {
            if self.handoff != Handoff::None
                || !matches!(request, Kind::Enter | Kind::Submit)
                || !payload.is_empty()
                || self.ticket.checked_add(1) != Some(ticket)
            {
                return Err(Fault::Protocol);
            }
            self.handoff = Handoff::Pending;
            self.ticket = ticket;
            return Ok(Some(Event::Pending(ticket)));
        }
        if self.handoff != Handoff::None {
            if ticket != self.ticket {
                return Err(Fault::Protocol);
            }
            if kind == Kind::Cancelling
                && self.handoff == Handoff::Pending
                && self.deadline.is_some()
                && self.outgoing.is_none()
                && payload.is_empty()
            {
                self.handoff = Handoff::Cancelling;
                return Ok(Some(Event::Cancelling(ticket)));
            }
            if !matches!(kind, Kind::Finished | Kind::Reported) {
                return Err(Fault::Protocol);
            }
        } else if ticket != 0 || matches!(kind, Kind::Finished | Kind::Reported | Kind::Cancelling)
        {
            return Err(Fault::Protocol);
        }

        if !self.snapshot.is_empty()
            && !matches!(kind, Kind::Snapshot | Kind::SnapshotEnd | Kind::Discarded)
        {
            return Err(Fault::Protocol);
        }
        if kind == Kind::Snapshot || kind == Kind::SnapshotEnd {
            if request != Kind::Recall
                || payload.len() > SOURCE_BYTES - self.snapshot.len()
                || (kind == Kind::Snapshot && payload.len() != MAX)
            {
                return Err(Fault::Protocol);
            }
            self.snapshot
                .try_reserve(payload.len())
                .map_err(|_| Fault::Allocation)?;
            self.snapshot.extend_from_slice(&payload);
            if kind == Kind::Snapshot {
                return Ok(None);
            }
        }

        let event = match (kind, payload.as_slice()) {
            (Kind::Ready, []) if request == Kind::Hello => Event::Ready,
            (Kind::Closed, []) if matches!(request, Kind::Eof | Kind::Close) => {
                self.closed = true;
                Event::Closed
            }
            (Kind::SnapshotEnd, _) => {
                self.mode = Mode::Multiline;
                Event::Recalled(
                    String::from_utf8(std::mem::take(&mut self.snapshot))
                        .map_err(|_| Fault::Protocol)?,
                )
            }
            (Kind::Discarded, [mode]) if self.deadline.is_some() && self.outgoing.is_none() => {
                self.mode = mode_byte(*mode)?;
                self.snapshot.clear();
                Event::Discarded
            }
            (Kind::Draft, [mode, change]) => {
                self.mode = mode_byte(*mode)?;
                Event::Draft(match (request, change) {
                    (Kind::Edit | Kind::Eof, 0) => Change::Applied,
                    (Kind::PasteStart, 0) if self.mode == Mode::Multiline => Change::Applied,
                    (Kind::Enter | Kind::Submit, 1) => Change::Cleared,
                    (Kind::Enter | Kind::Newline, 2) if self.mode == Mode::Multiline => {
                        Change::InsertNewline
                    }
                    (Kind::Explicit, 3) if self.mode == Mode::Multiline => Change::Explicit,
                    _ => return Err(Fault::Protocol),
                })
            }
            (Kind::Finished, [mode, outcome]) | (Kind::Reported, [mode, outcome, _, ..]) => {
                self.mode = mode_byte(*mode)?;
                let disposition = match outcome {
                    0 => Outcome::Rejected,
                    1 => Outcome::Consumed,
                    2 if self.handoff == Handoff::Cancelling => Outcome::CancelledBeforeStart,
                    _ => return Err(Fault::Protocol),
                };
                if kind == Kind::Reported {
                    if payload.len() > DISPLAY_BYTES + 3 || payload[2] > 1 {
                        return Err(Fault::Protocol);
                    }
                    let truncated = payload[2] != 0;
                    payload.drain(..3);
                    let text = String::from_utf8(payload).map_err(|_| Fault::Protocol)?;
                    self.display = Some(Display { text, truncated });
                }
                Event::Finished(ticket, disposition)
            }
            (Kind::Error, [mode, ..])
                if payload.len() >= 9
                    && !matches!(
                        request,
                        Kind::Hello | Kind::Close | Kind::Interrupt | Kind::Explicit
                    ) =>
            {
                self.mode = mode_byte(*mode)?;
                let span = bounds(&payload[1..9])?;
                payload.drain(..9);
                Event::Error {
                    span,
                    message: String::from_utf8(payload).map_err(|_| Fault::Protocol)?,
                }
            }
            (Kind::Candidates, _) if request == Kind::Complete && COMPLETION_EXPERIMENTAL => {
                let Some((query, _at)) = self.completion else {
                    return Err(Fault::Protocol);
                };
                let bytes = std::mem::take(&mut payload);
                if bytes.len() < 15 {
                    return Err(Fault::Protocol);
                }
                if number(&bytes[..4])? as u32 != query {
                    return Err(Fault::Protocol);
                }
                let start = number(&bytes[4..8])?;
                let end = number(&bytes[8..12])?;
                if start > end || end > SOURCE_BYTES || bytes[12] > 1 {
                    return Err(Fault::Protocol);
                }
                let count = u16::from_be_bytes(bytes[13..15].try_into().unwrap()) as usize;
                let mut offset = 15;
                // Every candidate consumes at least 5 payload bytes; bound
                // the reservation by the payload instead of the wire count.
                let mut candidates = Vec::with_capacity(count.min(bytes.len() / 5 + 1));
                for _ in 0..count {
                    if bytes.len() < offset + 2 {
                        return Err(Fault::Protocol);
                    }
                    let len =
                        u16::from_be_bytes(bytes[offset..offset + 2].try_into().unwrap()) as usize;
                    offset += 2;
                    if bytes.len() < offset + len + 3 {
                        return Err(Fault::Protocol);
                    }
                    let name = String::from_utf8(bytes[offset..offset + len].to_vec())
                        .map_err(|_| Fault::Protocol)?;
                    offset += len;
                    let function = bytes[offset];
                    let arity =
                        u16::from_be_bytes(bytes[offset + 1..offset + 3].try_into().unwrap());
                    offset += 3;
                    if function > 1 {
                        return Err(Fault::Protocol);
                    }
                    candidates.push(Candidate {
                        name,
                        function: function == 1,
                        arity,
                    });
                }
                if offset != bytes.len() {
                    return Err(Fault::Protocol);
                }
                Event::Candidates {
                    query,
                    range: start..end,
                    candidates,
                    truncated: bytes[12] == 1,
                }
            }
            _ => return Err(Fault::Protocol),
        };
        if self.deadline.is_some()
            && !matches!(
                event,
                Event::Discarded | Event::Finished(..) | Event::Closed
            )
        {
            // The edit reply crossed an interrupt. Await the discard confirmation.
            return Ok(None);
        }
        self.request = None;
        self.handoff = Handoff::None;
        self.outgoing = None;
        self.deadline = None;
        self.completion = None;
        Ok(Some(event))
    }

    /// Immediate local invalidation, including on an uncertain partial write.
    pub fn disconnect(&mut self) {
        self.display = None;
        self.lost = true;
        self.closed = true;
        self.deadline = None;
        self.paste = None;
        self.outgoing = None;
        self.completion = None;
        self.snapshot.clear();
    }

    pub fn eof(&mut self) -> Result<(), Fault> {
        if self.closed && !self.lost {
            return Ok(());
        }
        let partial = !self.snapshot.is_empty();
        self.disconnect();
        self.wire.eof()?;
        Err(if partial {
            Fault::Truncated
        } else {
            Fault::Disconnected
        })
    }
}

fn mode_byte(byte: u8) -> Result<Mode, Fault> {
    match byte {
        0 => Ok(Mode::SingleLine),
        1 => Ok(Mode::Multiline),
        _ => Err(Fault::Protocol),
    }
}
