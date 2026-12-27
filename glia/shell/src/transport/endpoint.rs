use super::wire::{Frame, Kind, Wire, MAX};
#[cfg(completion_experimental)]
use super::CompletionReply;
use super::{bounded, bounds, number, Display, Fault, DISPLAY_BYTES, SOURCE_BYTES};
use crate::{Error, Mode, Outcome, PasteFraming, Session, State, Submission, Ticket};
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::ops::Range;

struct Paste {
    range: Range<usize>,
    total: usize,
    bytes: Vec<u8>,
}

/// An invalid handoff returns its owner intact. After local settlement a
/// failed response is terminal and cannot authorize another execution.
#[derive(Debug)]
pub enum FinishError {
    Refused(Submission),
    Disconnected(Fault),
}

/// Cell side of a single authenticated Process. The consumer owns the exact
/// Submission returned by receive until finish. It must keep polling control
/// input during work, including while stdout is blocked.
pub struct Endpoint {
    wire: Wire,
    session: Option<Session>,
    revision: u32,
    paste: Option<Paste>,
    snapshot: Option<usize>,
    replies: VecDeque<Vec<u8>>,
    cancellation: Option<Ticket>,
    // Inert data in default builds; only the gated completion methods read
    // or write it.
    #[allow(dead_code, reason = "the slot exists only for gated completion")]
    completion: Option<(usize, u32)>,
    finished: Option<u32>,
    closed: bool,
}

impl Endpoint {
    pub fn new(connection: NonZeroU64) -> Self {
        Self::with_wire(Wire::new(connection))
    }

    pub(crate) fn accepting() -> Self {
        Self::with_wire(Wire::accepting())
    }

    fn with_wire(wire: Wire) -> Self {
        Self {
            wire,
            session: None,
            revision: 0,
            paste: None,
            snapshot: None,
            replies: VecDeque::new(),
            cancellation: None,
            completion: None,
            finished: None,
            closed: false,
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Borrow the live editor for ticket checks. Do not retain this borrow
    /// while polling input or waiting for the consumer.
    pub(crate) fn editor(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// Take the single request for the active consumer. Receipt does not
    /// authorize another phrase. The consumer must acknowledge cessation.
    pub fn cancellation(&mut self) -> Option<Ticket> {
        self.cancellation.take()
    }

    pub(crate) fn interrupt_key(&self) -> Option<[u8; 16]> {
        let State::Pending(ticket) = self.session.as_ref()?.state() else {
            return None;
        };
        Some(self.wire.interrupt_key(self.revision, ticket.revision()))
    }

    /// Disposable #1256 experiment: take one pending read-only completion query.
    #[cfg(completion_experimental)]
    pub fn take_completion(&mut self) -> Option<(usize, u32)> {
        self.completion.take()
    }

    /// Disposable #1256 experiment: answer one pending completion query with
    /// the query sequence taken by [`Self::take_completion`].
    #[cfg(completion_experimental)]
    pub fn respond_completion(&mut self, query: u32, reply: CompletionReply) -> Result<(), Fault> {
        if reply.candidates.len() > u16::MAX as usize {
            return Err(Fault::Oversize);
        }
        if reply.range.start > reply.range.end {
            return Err(Fault::Protocol);
        }
        if reply.range.end > SOURCE_BYTES {
            return Err(Fault::Oversize);
        }
        let mut payload = bounded(15)?;
        payload.extend_from_slice(&query.to_be_bytes());
        payload.extend_from_slice(&(reply.range.start as u32).to_be_bytes());
        payload.extend_from_slice(&(reply.range.end as u32).to_be_bytes());
        payload.push(u8::from(reply.truncated));
        payload.extend_from_slice(&(reply.candidates.len() as u16).to_be_bytes());
        for candidate in &reply.candidates {
            if candidate.name.len() > u16::MAX as usize {
                return Err(Fault::Oversize);
            }
            payload.extend_from_slice(&(candidate.name.len() as u16).to_be_bytes());
            payload.extend_from_slice(candidate.name.as_bytes());
            payload.push(u8::from(candidate.function));
            payload.extend_from_slice(&candidate.arity.to_be_bytes());
        }
        self.reply(Kind::Candidates, 0, &payload)
    }

    /// Deliver only a bootstrap write matching the current launch, action
    /// and pending ticket. Stale RPCs cannot cancel a later submission.
    pub fn interrupt_pending(&mut self, key: &[u8]) -> Result<(), Fault> {
        if self.interrupt_key().as_ref().map(|k| k.as_slice()) != Some(key) {
            return Err(Fault::Protocol);
        }
        let ticket = u32::from_be_bytes(key[12..].try_into().unwrap());
        self.interrupt(self.revision, ticket, false)
            .inspect_err(|_| self.disconnect())
    }

    /// A frame is handed off once. Drain the final Closed response on a
    /// normal close. Never retry a write with unknown progress.
    pub fn next_write(&mut self) -> Result<Option<Vec<u8>>, Fault> {
        if let Some(reply) = self.replies.pop_front() {
            return Ok(Some(reply));
        }
        let Some(at) = self.snapshot else {
            return Ok(None);
        };
        let draft = self.session.as_ref().unwrap().draft().as_bytes();
        let end = (at + MAX).min(draft.len());
        let kind = if end == draft.len() {
            self.snapshot = None;
            Kind::SnapshotEnd
        } else {
            self.snapshot = Some(end);
            Kind::Snapshot
        };
        let result = self.wire.encode(self.revision, 0, kind, &draft[at..end]);
        if result.is_err() {
            self.disconnect();
        }
        result.map(Some)
    }

    fn reply(&mut self, kind: Kind, ticket: u32, payload: &[u8]) -> Result<(), Fault> {
        // At most Pending, Cancelling and Finished. Never grow a queue
        // behind a slow reader, even for an invalid sequence of commands.
        if self.replies.len() >= 3 {
            return Err(Fault::Protocol);
        }
        self.replies.try_reserve(1).map_err(|_| Fault::Allocation)?;
        self.replies
            .push_back(self.wire.encode(self.revision, ticket, kind, payload)?);
        Ok(())
    }

    /// Consume at most one frame. A partial edit or paste cannot dispatch.
    /// On failure the stream is terminal. Check cancellation even on error.
    pub fn receive(&mut self, input: &mut &[u8]) -> Result<Option<Submission>, Fault> {
        if self.closed {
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

    fn accept(&mut self, frame: Frame) -> Result<Option<Submission>, Fault> {
        let Frame {
            revision,
            ticket,
            kind,
            payload,
        } = frame;
        let bytes = payload.as_slice();
        if self.session.is_none() {
            if kind != Kind::Hello || revision != 0 || ticket != 0 {
                return Err(Fault::Protocol);
            }
            let framing = match bytes {
                [0] => PasteFraming::Unreliable,
                [1] => PasteFraming::Reliable,
                _ => return Err(Fault::Protocol),
            };
            self.session = Some(Session::new(framing).map_err(fatal)?);
            self.reply(Kind::Ready, 0, &[])?;
            return Ok(None);
        }
        if kind == Kind::Interrupt && matches!(bytes, [] | [1]) {
            self.interrupt(revision, ticket, bytes == [1])?;
            return Ok(None);
        }
        let session = self.session.as_mut().unwrap();
        // Gated: the wire never decodes Kind::Complete in default builds, so
        // this block is the only place a completion slot can be filled.
        #[cfg(completion_experimental)]
        if kind == Kind::Complete {
            if bytes.len() != 8
                || ticket != 0
                || session.state() != State::Editing
                || !self.replies.is_empty()
                || self.paste.is_some()
                || self.snapshot.is_some()
                || revision != self.revision
            {
                return Err(Fault::Protocol);
            }
            let at = number(&bytes[..4])?;
            let query = number(&bytes[4..])?;
            if at > SOURCE_BYTES {
                return Err(Fault::Oversize);
            }
            // Complete never advances the revision, so a finished
            // submission's disposition must not swallow a later interrupt
            // of this read-only query window.
            self.finished = None;
            self.completion = Some((at, query as u32));
            return Ok(None);
        }
        if ticket != 0
            || !self.replies.is_empty()
            || self.snapshot.is_some()
            || session.state() != State::Editing
        {
            return Err(Fault::Protocol);
        }
        if let Some(paste) = &mut self.paste {
            if revision != self.revision
                || !matches!(kind, Kind::PasteChunk | Kind::PasteEnd)
                || bytes.len() > paste.total - paste.bytes.len()
            {
                return Err(Fault::Protocol);
            }
            paste.bytes.extend_from_slice(bytes);
            if kind == Kind::PasteChunk {
                if bytes.len() != MAX || paste.bytes.len() >= paste.total {
                    return Err(Fault::Protocol);
                }
                return Ok(None);
            }
            let paste = self.paste.take().unwrap();
            if paste.bytes.len() != paste.total {
                return Err(Fault::Truncated);
            }
            let result = session.paste(
                paste.range,
                std::str::from_utf8(&paste.bytes).map_err(|_| Fault::Protocol)?,
            );
            return self.edited(result.map(|_| None), kind);
        }

        if self.revision.checked_add(1) != Some(revision) {
            return Err(Fault::Protocol);
        }
        self.revision = revision;
        self.finished = None;
        let result = match kind {
            Kind::PasteStart if bytes.len() == 12 => {
                let range = bounds(&bytes[..8])?;
                let total = number(&bytes[8..])?;
                if total > SOURCE_BYTES {
                    return Err(Fault::Oversize);
                }
                self.paste = Some(Paste {
                    range,
                    total,
                    bytes: bounded(total)?,
                });
                return Ok(None);
            }
            Kind::Edit if bytes.len() >= 8 => {
                let range = bounds(&bytes[..8])?;
                let text = std::str::from_utf8(&bytes[8..]).map_err(|_| Fault::Protocol)?;
                session.edit(range, text).map(|_| None)
            }
            Kind::Enter => session.enter(number(bytes)?),
            Kind::Newline => session.newline(number(bytes)?).map(|_| None),
            Kind::Eof => session.eof(number(bytes)?).map(|_| None),
            Kind::Recall => session.recall(number(bytes)?).map(|_| None),
            Kind::Submit if bytes.is_empty() => session.submit(),
            Kind::Explicit if bytes.is_empty() => session.require_explicit().map(|_| None),
            Kind::Close if bytes.is_empty() => {
                let _ = session.close();
                Ok(None)
            }
            _ => return Err(Fault::Protocol),
        };
        self.edited(result, kind)
    }

    fn edited(
        &mut self,
        result: Result<Option<Submission>, Error>,
        kind: Kind,
    ) -> Result<Option<Submission>, Fault> {
        let session = self.session.as_ref().unwrap();
        let mode = mode_byte(session);
        match result {
            Err(error) => {
                let (span, message) = match error {
                    Error::Parse(d) => (d.span.clone(), d.to_string()),
                    Error::NoHistory => (0..0, "no such history entry".into()),
                    Error::InvalidRange => (0..0, "invalid edit range".into()),
                    Error::SourceLimit => (0..0, "draft exceeds source limit".into()),
                    other => return Err(fatal(other)),
                };
                let mut payload = bounded(9 + message.len())?;
                payload.push(mode);
                payload.extend_from_slice(&(span.start as u32).to_be_bytes());
                payload.extend_from_slice(&(span.end as u32).to_be_bytes());
                payload.extend_from_slice(message.as_bytes());
                self.reply(Kind::Error, 0, &payload)?;
            }
            Ok(Some(submission)) => {
                // A submission boundary abandons any pre-submission query.
                self.completion = None;
                self.reply(Kind::Pending, submission.ticket().revision(), &[])?;
                return Ok(Some(submission));
            }
            Ok(None) if session.state() == State::Closed => {
                self.closed = true;
                self.reply(Kind::Closed, 0, &[])?;
            }
            Ok(None) if kind == Kind::Recall => self.snapshot = Some(0),
            Ok(None) => {
                let change = match kind {
                    Kind::Enter | Kind::Submit if session.draft().is_empty() => 1,
                    Kind::Enter | Kind::Newline => 2,
                    Kind::Explicit => 3,
                    _ => 0,
                };
                self.reply(Kind::Draft, 0, &[mode, change])?;
            }
        }
        Ok(None)
    }

    fn interrupt(&mut self, revision: u32, ticket: u32, explicit: bool) -> Result<(), Fault> {
        // An interrupt abandons any pending completion query: the client
        // holds or drops its in-flight answer, and a direct Endpoint
        // consumer must never answer an interrupted query. In default
        // builds the slot is inert (nothing fills it).
        self.completion = None;
        let session = self.session.as_mut().unwrap();
        if revision == 0 {
            return Err(Fault::Protocol);
        }
        // An interrupt can cross Pending before its ticket is known. In
        // that case the draft revision identifies the exact action.
        if revision != self.revision {
            if self.revision.checked_add(1) != Some(revision)
                || session.state() != State::Editing
                || !self.replies.is_empty()
                || self.paste.is_some()
                || self.snapshot.is_some()
            {
                return Err(Fault::Protocol);
            }
            self.revision = revision;
            self.finished = None;
        } else if let Some(done) = self.finished {
            // Completion won. Its existing reply owns this disposition.
            if ticket == 0 || ticket == done {
                return Ok(());
            }
            return Err(Fault::Protocol);
        }
        match session.state() {
            State::Pending(active) if ticket == 0 || ticket == active.revision() => {
                self.cancellation = session.cancel();
                self.reply(Kind::Cancelling, active.revision(), &[])
            }
            State::Editing if ticket == 0 => {
                if explicit {
                    session.require_explicit().map_err(fatal)?;
                }
                self.paste = None;
                self.snapshot = None;
                let _ = session.cancel();
                let mode = mode_byte(session);
                self.reply(Kind::Discarded, 0, &[mode])
            }
            _ => Err(Fault::Protocol),
        }
    }

    /// Call once after confirmed cessation. After evaluation starts use
    /// Consumed even on failure. A cancellation request alone is insufficient.
    pub fn finish(&mut self, submission: Submission, outcome: Outcome) -> Result<(), FinishError> {
        self.complete(submission, outcome, None)
    }

    pub(crate) fn complete(
        &mut self,
        submission: Submission,
        outcome: Outcome,
        display: Option<Display>,
    ) -> Result<(), FinishError> {
        let Some(session) = self.session.as_mut() else {
            return Err(FinishError::Refused(submission));
        };
        let ticket = submission.ticket();
        if outcome == Outcome::CancelledBeforeStart && session.state() != State::Cancelling(ticket)
        {
            return Err(FinishError::Refused(submission));
        }
        session
            .finish(submission, outcome)
            .map_err(FinishError::Refused)?;
        self.cancellation = None;
        self.finished = Some(ticket.revision());
        let result = [
            mode_byte(session),
            match outcome {
                Outcome::Rejected => 0,
                Outcome::Consumed => 1,
                Outcome::CancelledBeforeStart => 2,
            },
        ];
        let sent = if let Some(display) = display {
            self.report(ticket, result, display)
        } else {
            self.reply(Kind::Finished, ticket.revision(), &result)
        };
        if sent.is_err() {
            self.disconnect();
        }
        sent.map_err(FinishError::Disconnected)
    }

    fn report(&mut self, ticket: Ticket, result: [u8; 2], display: Display) -> Result<(), Fault> {
        if display.text.len() > DISPLAY_BYTES {
            return Err(Fault::Oversize);
        }
        let mut bytes = bounded(3 + display.text.len())?;
        bytes.extend_from_slice(&result);
        bytes.push(u8::from(display.truncated));
        bytes.extend_from_slice(display.text.as_bytes());
        self.reply(Kind::Reported, ticket.revision(), &bytes)
    }

    pub fn disconnect(&mut self) {
        self.closed = true;
        self.paste = None;
        self.snapshot = None;
        self.completion = None;
        self.replies.clear();
        if let Some(mut session) = self.session.take() {
            if let Some(ticket) = session.close() {
                self.cancellation = Some(ticket);
            }
        }
    }

    pub fn eof(&mut self) -> Result<(), Fault> {
        if self.closed {
            return self.editor().map(|_| ()).ok_or(Fault::Disconnected);
        }
        let partial = self.paste.is_some();
        self.disconnect();
        self.wire.eof()?;
        Err(if partial {
            Fault::Truncated
        } else {
            Fault::Disconnected
        })
    }
}

fn mode_byte(session: &Session) -> u8 {
    u8::from(session.mode() == Mode::Multiline)
}

fn fatal(error: Error) -> Fault {
    match error {
        Error::Allocation => Fault::Allocation,
        Error::IdentityLimit => Fault::Exhausted,
        _ => Fault::Protocol,
    }
}
