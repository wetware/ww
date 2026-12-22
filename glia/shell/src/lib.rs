//! Host-independent editing and submission for interactive Glia sessions.
//!
//! The client decodes command-entry events and owns terminal restoration.
//! This library never reads program input. Only [`Session::enter`] and
//! [`Session::submit`] can hand a phrase to the consumer.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};

use glia_frontend::{parse_phrase_with_status, Diagnostic, ParsedPhrase, SOURCE_BYTES};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteFraming {
    Reliable,
    Unreliable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Enter tries the whole draft. Explicit Newline can extend a complete prefix.
    SingleLine,
    /// Enter inserts a newline. Only explicit Submit can dispatch.
    Multiline,
}

impl PasteFraming {
    fn initial_mode(self) -> Mode {
        match self {
            Self::Reliable => Mode::SingleLine,
            Self::Unreliable => Mode::Multiline,
        }
    }
}

/// Identifies a single handoff within this process. A revision alone is local
/// to its session. Neither number is a transport credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    owner: u32,
    revision: u32,
}

impl Ticket {
    /// Source revision for the frontend. Never reused after rejection.
    pub fn revision(self) -> u32 {
        self.revision
    }
}

/// The consumer borrows `parsed().root()` while preparing this exact source.
/// Return the owner to [`Session::finish`] after releasing the preparation.
/// Losing the owner cannot trigger a retry. Close the session in that case.
#[derive(Debug)]
#[must_use]
pub struct Submission {
    ticket: Ticket,
    source: Box<str>,
    parsed: ParsedPhrase,
}

impl Submission {
    pub fn ticket(&self) -> Ticket {
        self.ticket
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn parsed(&self) -> &ParsedPhrase {
        &self.parsed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Editing,
    Pending(Ticket),
    Cancelling(Ticket),
    Closed,
}

/// Only pre-execution rejection restores the draft. Once execution starts,
/// even failure or interruption consumes the submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Preparation or admission failed before any execution.
    Rejected,
    /// The consumer took responsibility for this phrase, including any effects.
    Consumed,
    /// The consumer acknowledged cancellation without starting the phrase.
    CancelledBeforeStart,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Closed,
    InvalidRange,
    NoHistory,
    SourceLimit,
    Allocation,
    IdentityLimit,
    Parse(Diagnostic),
}

const HISTORY_ENTRIES: usize = 32;

/// One command-entry draft and at most one outstanding submission. The client
/// supplies UTF-8 byte offsets into the current draft. History retains up to
/// 32 submissions and at most [`SOURCE_BYTES`] bytes of source in total.
pub struct Session {
    owner: u32,
    revision: u32,
    framing: PasteFraming,
    mode: Mode,
    state: State,
    draft: String,
    history: VecDeque<Box<str>>,
}

impl Session {
    pub fn new(framing: PasteFraming) -> Result<Self, Error> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let owner = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::IdentityLimit)?;
        let mut history = VecDeque::new();
        history
            .try_reserve(HISTORY_ENTRIES)
            .map_err(|_| Error::Allocation)?;
        Ok(Self {
            owner,
            revision: 0,
            framing,
            mode: framing.initial_mode(),
            state: State::Editing,
            draft: String::new(),
            history,
        })
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Empty while the consumer owns the submitted text.
    pub fn draft(&self) -> &str {
        &self.draft
    }

    fn editing(&self) -> Result<(), Error> {
        match self.state {
            State::Editing => Ok(()),
            State::Closed => Err(Error::Closed),
            _ => Err(Error::Busy),
        }
    }

    fn reset(&mut self) {
        self.draft.clear();
        self.mode = self.framing.initial_mode();
    }

    /// Replace a UTF-8 byte range atomically. A failed edit requires explicit
    /// submission so Enter cannot dispatch a truncated prefix. Removing the
    /// last line break does not restore single-line submission.
    pub fn edit(&mut self, range: Range<usize>, text: &str) -> Result<(), Error> {
        self.editing()?;
        let result = replace(&mut self.draft, range, text);
        if result.is_err() || text.contains(['\n', '\r']) {
            self.mode = Mode::Multiline;
        }
        result
    }

    /// The client must supply the entire paste as data, including control
    /// characters. Even a failed paste disables automatic submission.
    pub fn paste(&mut self, range: Range<usize>, text: &str) -> Result<(), Error> {
        self.editing()?;
        self.mode = Mode::Multiline;
        replace(&mut self.draft, range, text)
    }

    /// Recall a completed submission. Index zero is the most recent one.
    pub fn recall(&mut self, index: usize) -> Result<(), Error> {
        self.editing()?;
        let source = self.history.get(index).ok_or(Error::NoHistory)?;
        self.mode = Mode::Multiline;
        let end = self.draft.len();
        replace(&mut self.draft, 0..end, source)
    }

    pub fn newline(&mut self, at: usize) -> Result<(), Error> {
        self.edit(at..at, "\n")
    }

    /// Try the entire single line, or insert a newline at the cursor when
    /// continuing. An empty result gives the consumer no work.
    pub fn enter(&mut self, at: usize) -> Result<Option<Submission>, Error> {
        self.editing()?;
        if !self.draft.is_char_boundary(at) {
            return Err(Error::InvalidRange);
        }
        match self.mode {
            Mode::SingleLine => self.dispatch(Some(at)),
            Mode::Multiline => {
                self.newline(at)?;
                Ok(None)
            }
        }
    }

    /// Explicit Submit never inserts a continuation on a parse error.
    pub fn submit(&mut self) -> Result<Option<Submission>, Error> {
        self.editing()?;
        self.dispatch(None)
    }

    fn dispatch(&mut self, enter: Option<usize>) -> Result<Option<Submission>, Error> {
        if self.draft.trim().is_empty() {
            self.reset();
            return Ok(None);
        }
        let parsed = match parse_phrase_with_status(&self.draft) {
            Ok(parsed) => parsed,
            Err(error) => {
                if let Some(at) = enter.filter(|_| error.unexpected_eof) {
                    self.newline(at)?;
                    return Ok(None);
                }
                return Err(Error::Parse(error.diagnostic));
            }
        };
        self.revision = self.revision.checked_add(1).ok_or(Error::IdentityLimit)?;
        let ticket = Ticket {
            owner: self.owner,
            revision: self.revision,
        };
        self.state = State::Pending(ticket);
        Ok(Some(Submission {
            ticket,
            source: std::mem::take(&mut self.draft).into_boxed_str(),
            parsed,
        }))
    }

    /// Settle once. Return a foreign or late submission to its caller intact.
    pub fn finish(&mut self, submission: Submission, outcome: Outcome) -> Result<(), Submission> {
        match self.state {
            State::Pending(t) | State::Cancelling(t) if t == submission.ticket => (),
            _ => return Err(submission),
        }
        self.state = State::Editing;
        if outcome == Outcome::Rejected {
            self.draft = submission.source.into_string();
            return Ok(());
        }
        if outcome == Outcome::Consumed {
            if self.history.len() == HISTORY_ENTRIES {
                self.history.pop_back();
            }
            self.history.push_front(submission.source);
            let mut bytes = 0;
            self.history.retain(|entry| {
                bytes += entry.len();
                bytes <= SOURCE_BYTES
            });
        }
        self.reset();
        Ok(())
    }

    /// Discard an edit, or request cancellation exactly once. Keep the
    /// session busy until the consumer acknowledges cessation via finish.
    #[must_use]
    pub fn cancel(&mut self) -> Option<Ticket> {
        match self.state {
            State::Editing => self.reset(),
            State::Pending(ticket) => {
                self.state = State::Cancelling(ticket);
                return Some(ticket);
            }
            State::Cancelling(_) | State::Closed => (),
        }
        None
    }

    /// The editing EOF key deletes one scalar at the cursor. Only an empty
    /// prompt closes the session. At the end of a nonempty draft do nothing.
    pub fn eof(&mut self, at: usize) -> Result<(), Error> {
        self.editing()?;
        let tail = self.draft.get(at..).ok_or(Error::InvalidRange)?;
        if self.draft.is_empty() {
            let _ = self.close();
        } else if !tail.is_empty() {
            self.draft.remove(at);
        }
        Ok(())
    }

    /// Transport loss or explicit exit. Discard residual input and return
    /// any outstanding cancellation request. No late reply can reopen us.
    #[must_use]
    pub fn close(&mut self) -> Option<Ticket> {
        let cancel = self.cancel();
        self.state = State::Closed;
        self.draft = String::new();
        self.history.clear();
        cancel
    }
}

fn replace(draft: &mut String, range: Range<usize>, text: &str) -> Result<(), Error> {
    let removed = draft.get(range.clone()).ok_or(Error::InvalidRange)?.len();
    if text.len() > SOURCE_BYTES - (draft.len() - removed) {
        return Err(Error::SourceLimit);
    }
    draft
        .try_reserve(text.len().saturating_sub(removed))
        .map_err(|_| Error::Allocation)?;
    draft.replace_range(range, text);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_revisions_never_wrap_or_lose_the_draft() {
        let mut s = Session::new(PasteFraming::Reliable).unwrap();
        s.revision = u32::MAX - 1;
        s.edit(0..0, "x").unwrap();
        let last = s.submit().unwrap().unwrap();
        assert_eq!(last.ticket().revision(), u32::MAX);
        s.finish(last, Outcome::Rejected).unwrap();
        assert_eq!(s.submit().unwrap_err(), Error::IdentityLimit);
        assert_eq!(s.draft(), "x");
        assert_eq!(s.state(), State::Editing);
    }
}
