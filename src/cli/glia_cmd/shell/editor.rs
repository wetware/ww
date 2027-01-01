//! Native display mirror. Apply an edit only after the Cell accepts it.
use super::{history::History, keys::Key, protocol};
use anyhow::{ensure, Context, Result};
use glia_lex::geometry::{escape_char, grapheme_width, is_escaped, source_column, write_grapheme};
use glia_lex::{lexical_observation, LexicalClass, LexicalObservation};
use glia_shell::{
    transport::{Action, Candidate, Change, Client, Event, FRAME_BYTES},
    Mode, Outcome,
};
use std::cell::Cell;
use std::fmt::Write;
use std::ops::Range;
use unicode_segmentation::GraphemeCursor;

const SEARCH_BYTES: usize = 256;
const HIGHLIGHT_BYTES: usize = 4096;
const HIGHLIGHT_TOKENS: usize = 512;

#[derive(Debug, PartialEq, Eq)]
enum EofPlan {
    Close,
    Delete(Range<usize>),
    Noop,
}

struct Nav {
    original: String,
    original_cursor: usize,
    index: usize,
}

struct Search {
    query: String,
    index: Option<usize>,
}

struct PendingEdit {
    range: Range<usize>,
    text: String,
    cursor: Option<usize>,
    history: bool,
}

struct Completion {
    query: u32,
    cursor: usize,
    text_len: usize,
    range: Range<usize>,
    candidates: Vec<Candidate>,
    selected: usize,
    truncated: bool,
}

#[derive(Default)]
pub(super) struct Editor {
    text: String,
    cursor: usize,
    history: History,
    nav: Option<Nav>,
    search: Option<Search>,
    edit: Option<PendingEdit>,
    completion: Option<Completion>,
    completion_query: u32,
    menu_rows: Cell<usize>,
    pending: bool,
}

impl Editor {
    pub(super) fn with_history(history: History) -> Self {
        Self {
            history,
            ..Self::default()
        }
    }
}

fn previous_boundary(text: &str, at: usize) -> usize {
    if at == 0 {
        return 0;
    }
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    match cursor.prev_boundary(text, 0) {
        Ok(Some(at)) => at,
        _ => text[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at),
    }
}

fn next_boundary(text: &str, at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    let mut cursor = GraphemeCursor::new(at, text.len(), true);
    match cursor.next_boundary(text, 0) {
        Ok(Some(at)) => at,
        _ => at + text[at..].chars().next().map_or(0, char::len_utf8),
    }
}

impl Editor {
    fn left(&self) -> usize {
        previous_boundary(&self.text, self.cursor)
    }

    fn right(&self) -> usize {
        next_boundary(&self.text, self.cursor)
    }

    fn backspace_range(&self) -> Range<usize> {
        self.left()..self.cursor
    }

    fn delete_range(&self) -> Range<usize> {
        self.cursor..self.right()
    }

    // The guest Eof action keeps its one-scalar deletion contract and closes
    // an empty draft. The shell uses ordinary Edit for a nonempty deletion so
    // Ctrl-D removes a whole grapheme cluster without changing that protocol.
    fn eof_plan(&self) -> EofPlan {
        if self.text.is_empty() {
            EofPlan::Close
        } else if self.cursor >= self.text.len() {
            EofPlan::Noop
        } else {
            EofPlan::Delete(self.delete_range())
        }
    }

    /// Erase an open menu row before a terminal event appends output or
    /// resets at the cursor, and drop any completion state: from here the
    /// event owns the screen, and the menu must not survive into its
    /// output.
    fn dismiss_menu(&mut self, output: &mut String) {
        self.completion = None;
        if self.menu_rows.get() > 0 {
            output.push_str("\r\x1b[2K\x1b[1A");
            self.menu_rows.set(0);
        }
    }

    fn reset_draft(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.edit = None;
        self.nav = None;
        self.search = None;
        self.completion = None;
        self.menu_rows.set(0);
        self.pending = false;
    }

    fn remember(&mut self, text: String) {
        self.history.remember(text);
    }

    fn begin_search(&mut self) {
        let index = (!self.history.is_empty()).then_some(0);
        self.search = Some(Search {
            query: String::new(),
            index,
        });
    }

    fn refresh_search(&mut self) {
        let index = match self.search.as_ref() {
            Some(search) => self
                .history
                .entries()
                .iter()
                .position(|e| e.contains(&search.query)),
            None => return,
        };
        if let Some(search) = self.search.as_mut() {
            search.index = index;
        }
    }

    fn search_older(&mut self) {
        let Some((query, current)) = self
            .search
            .as_ref()
            .map(|search| (search.query.clone(), search.index))
        else {
            return;
        };
        let start = current.map_or(0, |index| index + 1);
        let found = self
            .history
            .entries()
            .iter()
            .enumerate()
            .skip(start)
            .find(|(_, entry)| entry.contains(&query))
            .map(|(index, _)| index);
        if let Some(index) = found {
            if let Some(search) = self.search.as_mut() {
                search.index = Some(index);
            }
        } else if current.is_none() {
            self.refresh_search();
        }
    }

    fn search_insert(&mut self, text: &str) {
        let fits = self
            .search
            .as_ref()
            .is_some_and(|search| search.query.len().saturating_add(text.len()) <= SEARCH_BYTES);
        if !fits {
            return;
        }
        if let Some(search) = self.search.as_mut() {
            search.query.push_str(text);
        }
        self.refresh_search();
    }

    fn search_backspace(&mut self) {
        if let Some(search) = self.search.as_mut() {
            let at = search.query.len();
            if at == 0 {
                return;
            }
            let previous = previous_boundary(&search.query, at);
            search.query.truncate(previous);
        }
        self.refresh_search();
    }

    fn search_clear(&mut self) {
        if let Some(search) = self.search.as_mut() {
            search.query.clear();
        }
        self.refresh_search();
    }

    fn search_accept(&mut self) -> Option<String> {
        let index = self.search.as_ref()?.index?;
        let text = self.history.get(index)?.clone();
        self.search = None;
        self.nav = None;
        Some(text)
    }

    fn begin_completion(&mut self, client: &mut Client) -> Result<()> {
        let prefix = &self.text[..self.cursor];
        if !prefix.is_empty() && prefix.bytes().all(|b| matches!(b, b' ' | b'\t')) {
            let range = self.cursor..self.cursor;
            let text = "\t".to_owned();
            protocol(client.request(Action::Edit {
                range: range.clone(),
                text: &text,
            }))?;
            self.edit = Some(PendingEdit {
                range,
                text,
                cursor: Some(self.cursor + 1),
                history: false,
            });
            self.completion = None;
            return Ok(());
        }
        let query = self
            .completion_query
            .checked_add(1)
            .context("completion query exhausted")?;
        self.completion_query = query;
        protocol(client.request(Action::Complete {
            at: self.cursor,
            query,
        }))?;
        self.completion = Some(Completion {
            query,
            cursor: self.cursor,
            text_len: self.text.len(),
            range: 0..0,
            candidates: Vec::new(),
            selected: 0,
            truncated: false,
        });
        Ok(())
    }

    fn cycle_completion(&mut self, backward: bool) {
        let Some(completion) = self.completion.as_mut() else {
            return;
        };
        if completion.candidates.is_empty() {
            return;
        }
        let len = completion.candidates.len();
        completion.selected = if backward {
            (completion.selected + len - 1) % len
        } else {
            (completion.selected + 1) % len
        };
    }

    fn accept_completion(&mut self, client: &mut Client) -> Result<()> {
        let Some(completion) = self.completion.take() else {
            return Ok(());
        };
        let Some(candidate) = completion.candidates.get(completion.selected) else {
            return Ok(());
        };
        if completion.text_len != self.text.len()
            || completion.cursor != self.cursor
            || !self.text.is_char_boundary(completion.range.start)
            || !self.text.is_char_boundary(completion.range.end)
            || completion.range.end > self.text.len()
        {
            return Ok(());
        }
        let range = completion.range.clone();
        let text = candidate.name.clone();
        let cursor = range.start + text.len();
        protocol(client.request(Action::Edit {
            range: range.clone(),
            text: &text,
        }))?;
        self.edit = Some(PendingEdit {
            range,
            text,
            cursor: Some(cursor),
            history: false,
        });
        Ok(())
    }

    fn search_key(&mut self, client: &mut Client, key: Key) -> Result<()> {
        match key {
            Key::Search => self.search_older(),
            Key::Insert(text) | Key::Paste(text) => self.search_insert(&text),
            Key::Backspace => self.search_backspace(),
            Key::Clear => self.search_clear(),
            Key::Escape => self.search = None,
            Key::Enter | Key::Newline => {
                if let Some(text) = self.search_accept() {
                    return self.replace_paste(client, text, false);
                }
                self.search = None;
            }
            _ => {}
        }
        Ok(())
    }

    fn replace_paste(&mut self, client: &mut Client, text: String, history: bool) -> Result<()> {
        let range = 0..self.text.len();
        protocol(client.request(Action::Paste {
            range: range.clone(),
            text: &text,
        }))?;
        self.edit = Some(PendingEdit {
            range,
            text,
            cursor: None,
            history,
        });
        Ok(())
    }

    fn restore_draft(&mut self, client: &mut Client, text: String, cursor: usize) -> Result<()> {
        let range = 0..self.text.len();
        protocol(client.request(Action::Edit {
            range: range.clone(),
            text: &text,
        }))?;
        self.edit = Some(PendingEdit {
            range,
            text,
            cursor: Some(cursor),
            history: false,
        });
        Ok(())
    }

    fn history_older(&mut self, client: &mut Client) -> Result<()> {
        let (index, text, original) = if let Some(nav) = &self.nav {
            let next = nav.index + 1;
            if next >= self.history.len() {
                return Ok(());
            }
            (next, self.history.entries()[next].clone(), None)
        } else {
            if self.history.is_empty() {
                return Ok(());
            }
            (
                0,
                self.history.entries()[0].clone(),
                Some((self.text.clone(), self.cursor)),
            )
        };
        self.replace_paste(client, text, true)?;
        if let Some(nav) = self.nav.as_mut() {
            nav.index = index;
        } else if let Some((original, original_cursor)) = original {
            self.nav = Some(Nav {
                original,
                original_cursor,
                index,
            });
        }
        Ok(())
    }

    fn history_newer(&mut self, client: &mut Client) -> Result<()> {
        let Some(nav) = self.nav.as_ref() else {
            return Ok(());
        };
        if nav.index > 0 {
            let index = nav.index - 1;
            let text = self.history.entries()[index].clone();
            self.replace_paste(client, text, true)?;
            if let Some(nav) = self.nav.as_mut() {
                nav.index = index;
            }
            return Ok(());
        }
        let Some(nav) = self.nav.take() else {
            return Ok(());
        };
        self.restore_draft(client, nav.original, nav.original_cursor)
    }

    pub(super) fn key(&mut self, client: &mut Client, key: Key) -> Result<()> {
        if self.search.is_some() {
            return self.search_key(client, key);
        }
        if self.completion.is_some() {
            match key {
                Key::Tab => {
                    self.cycle_completion(false);
                    return Ok(());
                }
                Key::BackTab => {
                    self.cycle_completion(true);
                    return Ok(());
                }
                // The confirmation key accepts in either framing mode:
                // reliable CR is Enter, unreliable CR is Newline, and
                // Ctrl-G is Submit. The menu must never close into a draft
                // mutation or an unaccepted submission.
                Key::Enter | Key::Newline | Key::Submit => {
                    return self.accept_completion(client);
                }
                Key::Escape => {
                    self.completion = None;
                    return Ok(());
                }
                _ => self.completion = None,
            }
        }
        let at = self.cursor;
        let empty = String::new();
        let paste = matches!(key, Key::Paste(_));
        let (range, text) = match key {
            Key::Left => {
                self.cursor = self.left();
                return Ok(());
            }
            Key::Right => {
                self.cursor = self.right();
                return Ok(());
            }
            Key::Home => {
                self.cursor = 0;
                return Ok(());
            }
            Key::End => {
                self.cursor = self.text.len();
                return Ok(());
            }
            Key::Enter => return protocol(client.request(Action::Enter(at))),
            Key::Newline => return protocol(client.request(Action::Newline(at))),
            Key::Submit => return protocol(client.request(Action::Submit)),
            Key::Search => {
                self.begin_search();
                return Ok(());
            }
            Key::Escape => return Ok(()),
            Key::Older => return self.history_older(client),
            Key::Newer => return self.history_newer(client),
            Key::Tab => return self.begin_completion(client),
            Key::BackTab => return Ok(()),
            Key::Insert(s) | Key::Paste(s) => (at..at, s),
            Key::Clear => (0..self.text.len(), empty),
            Key::Backspace => (self.backspace_range(), empty),
            Key::Delete => (self.delete_range(), empty),
            Key::Eof => {
                if let EofPlan::Delete(range) = self.eof_plan() {
                    (range, empty)
                } else {
                    self.edit = Some(PendingEdit {
                        range: at..at,
                        text: empty,
                        cursor: None,
                        history: false,
                    });
                    return protocol(client.request(Action::Eof(at)));
                }
            }
        };
        let request = if paste {
            Action::Paste {
                range: range.clone(),
                text: &text,
            }
        } else {
            Action::Edit {
                range: range.clone(),
                text: &text,
            }
        };
        protocol(client.request(request))?;
        self.edit = Some(PendingEdit {
            range,
            text,
            cursor: None,
            history: false,
        });
        Ok(())
    }

    /// The output queue holds only one action's display. Sanitize all text
    /// that came from a Process, including history, before writing to a TTY.
    pub(super) fn event(
        &mut self,
        client: &mut Client,
        event: Event,
        columns: usize,
        output: &mut String,
    ) -> Result<()> {
        match event {
            Event::Ready => {}
            Event::Draft(Change::Applied) => {
                let edit = self.edit.take().context("unexpected edit acknowledgment")?;
                self.cursor = edit.cursor.unwrap_or(edit.range.start + edit.text.len());
                self.text.replace_range(edit.range, &edit.text);
                if !edit.history {
                    self.nav = None;
                }
            }
            Event::Draft(Change::InsertNewline) => {
                let insertion = glia_shell::newline_with_indent(&self.text, self.cursor);
                self.text
                    .replace_range(self.cursor..self.cursor, &insertion);
                self.cursor += insertion.len();
                self.nav = None;
            }
            Event::Draft(Change::Cleared) => {
                self.dismiss_menu(output);
                self.reset_draft();
                output.push_str("\r\n");
            }
            Event::Draft(Change::Explicit) => {}
            Event::Discarded => {
                self.dismiss_menu(output);
                self.reset_draft();
                // Repeated Ctrl-C bypasses the normal one-action display
                // backpressure. Retain at most one pending discard marker.
                if !output.ends_with("^C\r\n") {
                    output.push_str("^C\r\n");
                }
            }
            Event::Error { span, message } => {
                self.dismiss_menu(output);
                self.edit = None;
                self.nav = None;
                self.search = None;
                write!(output, "\r\nbytes {}..{}: ", span.start, span.end)?;
                line(output, &message, false);
            }
            Event::Pending(_) => {
                self.pending = true;
                output.push_str("\r\n");
            }
            Event::Cancelling(_) => {}
            Event::Finished(_, outcome) => {
                self.dismiss_menu(output);
                let display = client.take_display().context("missing shell result")?;
                ensure!(self.pending, "unexpected shell result");
                if display.text.contains('\n') {
                    display_block(output, &display.text, columns, crate::color_allowed());
                } else {
                    line(output, &display.text, display.truncated);
                }
                if outcome == Outcome::Rejected {
                    self.pending = false;
                    self.nav = None;
                    self.search = None;
                } else {
                    if outcome == Outcome::Consumed {
                        let source = std::mem::take(&mut self.text);
                        self.remember(source);
                    }
                    self.reset_draft();
                }
            }
            Event::Candidates {
                query,
                range,
                mut candidates,
                truncated,
            } => {
                let stale = self.completion.as_ref().is_none_or(|completion| {
                    completion.query != query
                        || completion.cursor != self.cursor
                        || completion.text_len != self.text.len()
                });
                if stale {
                    self.completion = None;
                } else if let Some(completion) = self.completion.as_mut() {
                    completion.range = range;
                    // A candidate too large for an Edit frame is unusable;
                    // drop it instead of letting acceptance fail the session.
                    // Dropping may have removed other matches: signal
                    // truncation so no singleton auto-accepts.
                    let matched = candidates.len();
                    candidates.retain(|candidate| candidate.name.len() <= FRAME_BYTES - 8);
                    completion.truncated = truncated || candidates.len() != matched;
                    completion.candidates = candidates;
                    completion.selected = 0;
                }
                match self.completion.as_ref() {
                    // A unique, untruncated match auto-accepts. A truncated
                    // singleton may not be the only match: keep the menu
                    // open for an explicit choice.
                    Some(completion)
                        if completion.candidates.len() == 1 && !completion.truncated =>
                    {
                        return self.accept_completion(client);
                    }
                    Some(_) => {}
                    None => {}
                }
                if self
                    .completion
                    .as_ref()
                    .is_some_and(|completion| completion.candidates.is_empty())
                {
                    self.completion = None;
                }
            }
            Event::Closed => {
                self.dismiss_menu(output);
                output.push_str("\r\n");
            }
        }
        Ok(())
    }

    // One horizontal viewport by display columns. Preserve grapheme clusters,
    // escape controls, and never split source bytes at an edit offset.
    pub(super) fn draw(&self, mode: Mode, columns: usize, output: &mut String) {
        self.draw_styled(mode, columns, crate::color_allowed(), output);
    }

    fn draw_styled(&self, mode: Mode, columns: usize, style: bool, output: &mut String) {
        let previous_rows = self.menu_rows.replace(0);
        if previous_rows > 0 {
            write!(output, "\x1b[{}A", previous_rows).unwrap();
        }
        if let Some(search) = &self.search {
            draw_search(self, search, mode, columns, style, output);
            if previous_rows > 0 {
                output.push_str("\x1b[J");
            }
            return;
        }
        let columns = columns.max(8);
        let cue = (mode == Mode::Multiline).then(|| submit_cue(columns));
        let width = cue.map_or(columns - 3, |(_, length, _, gap)| {
            (columns - 1 - length).saturating_sub(gap + 2).max(1)
        });
        let tokens = (style && !self.text.is_empty() && self.text.len() <= HIGHLIGHT_BYTES)
            .then(|| lexical_observation(&self.text, HIGHLIGHT_BYTES, HIGHLIGHT_TOKENS))
            .filter(|observation| !observation.truncated);
        let view = viewport(&self.text, self.cursor, width);
        output.push_str("\r\x1b[2K");
        output.push_str(if mode == Mode::Multiline && !self.text.is_empty() {
            "  "
        } else {
            "# "
        });
        write_chunks(output, &view.left, tokens.as_ref());
        write_chunks(output, &view.right, tokens.as_ref());
        if let Some((text, length, start, _)) = cue {
            let cursor = 2 + view.left_width;
            let used = cursor + view.right_width;
            for _ in 0..start.saturating_sub(used) {
                output.push(' ');
            }
            if style {
                output.push_str("\x1b[2m");
            }
            output.push_str(text);
            if style {
                output.push_str("\x1b[22m");
            }
            let back = start + length - cursor;
            if back > 0 {
                write!(output, "\x1b[{back}D").unwrap();
            }
        } else if view.right_width > 0 {
            write!(output, "\x1b[{}D", view.right_width).unwrap();
        }
        // Draw the row only once candidates exist: a pending query or an
        // empty answer never flashes a blank row.
        if let Some(completion) = self
            .completion
            .as_ref()
            .filter(|c| !c.candidates.is_empty())
        {
            // Clip one column short of the edge so the row never wraps the
            // cursor onto the next line.
            let row = completion_row(completion, columns.saturating_sub(1).max(1));
            output.push_str("\r\n");
            output.push_str(&row);
            output.push_str("\x1b[J");
            self.menu_rows.set(1);
        } else if previous_rows > 0 {
            output.push_str("\x1b[J");
        }
    }
}

fn completion_row(completion: &Completion, columns: usize) -> String {
    let Some(candidate) = completion.candidates.get(completion.selected) else {
        return String::new();
    };
    let mut suffix = format!(
        " ({}/{})",
        completion.selected + 1,
        completion.candidates.len()
    );
    if completion.truncated {
        suffix.push_str(" …");
    }
    if candidate.function {
        write!(suffix, " fn/{}", candidate.arity).unwrap();
    }
    let (content, _) = clip_segments(&["> ", &candidate.name, &suffix], columns);
    content
}

struct Chunk {
    range: Range<usize>,
    text: String,
}

struct Viewport {
    left: Vec<Chunk>,
    right: Vec<Chunk>,
    left_width: usize,
    right_width: usize,
}

fn draw_search(
    editor: &Editor,
    search: &Search,
    mode: Mode,
    columns: usize,
    style: bool,
    output: &mut String,
) {
    let columns = columns.max(8);
    let cue = (mode == Mode::Multiline).then(|| submit_cue(columns));
    let prompt = "^R ";
    let prompt_width = 3;
    let width = cue.map_or(columns - prompt_width - 1, |(_, length, _, gap)| {
        (columns - 1 - length)
            .saturating_sub(gap + prompt_width)
            .max(1)
    });
    let matched = search
        .index
        .and_then(|index| editor.history.get(index).map(String::as_str));
    let mut segments = Vec::new();
    if !search.query.is_empty() {
        segments.push(search.query.as_str());
    }
    if let Some(matched) = matched {
        if !search.query.is_empty() {
            segments.push(" -> ");
        }
        segments.push(matched);
    } else if !search.query.is_empty() {
        segments.push(" (no match)");
    }
    let (content, content_width) = clip_segments(&segments, width);
    output.push_str("\r\x1b[2K");
    output.push_str(prompt);
    output.push_str(&content);
    let cursor = prompt_width + content_width;
    if let Some((text, length, start, _)) = cue {
        for _ in 0..start.saturating_sub(cursor) {
            output.push(' ');
        }
        if style {
            output.push_str("\x1b[2m");
        }
        output.push_str(text);
        if style {
            output.push_str("\x1b[22m");
        }
        let back = start + length - cursor;
        if back > 0 {
            write!(output, "\x1b[{back}D").unwrap();
        }
    }
}

fn clip_segments(segments: &[&str], width: usize) -> (String, usize) {
    let max_segments = width.max(1).saturating_mul(2).max(64);
    let mut output = String::new();
    let mut used: usize = 0;
    let mut segments_seen: usize = 0;
    'outer: for segment in segments {
        let mut at = 0;
        while at < segment.len() {
            if segments_seen >= max_segments {
                break 'outer;
            }
            let end = next_boundary(segment, at);
            if end == at {
                break;
            }
            let grapheme = &segment[at..end];
            let column = if grapheme == "\t" {
                source_column(segment, at)
            } else {
                0
            };
            let cell_width = grapheme_width(grapheme, column);
            if grapheme == "\t" {
                let visible = cell_width.min(width.saturating_sub(used));
                if visible == 0 {
                    break 'outer;
                }
                for _ in 0..visible {
                    output.push(' ');
                }
                used += visible;
                at = end;
                segments_seen += 1;
                if visible < cell_width {
                    break 'outer;
                }
                continue;
            }
            if used.saturating_add(cell_width) > width {
                break 'outer;
            }
            write_grapheme(&mut output, grapheme, column);
            used += cell_width;
            at = end;
            segments_seen += 1;
        }
    }
    (output, used)
}

fn write_chunks(out: &mut String, chunks: &[Chunk], tokens: Option<&LexicalObservation>) {
    let Some(observation) = tokens else {
        for chunk in chunks {
            out.push_str(&chunk.text);
        }
        return;
    };
    let mut index = 0;
    let mut active = None;
    for chunk in chunks {
        while index < observation.tokens.len()
            && observation.tokens[index].span.end <= chunk.range.start
        {
            index += 1;
        }
        let style = observation
            .tokens
            .get(index)
            .filter(|token| {
                token.span.start <= chunk.range.start && chunk.range.start < token.span.end
            })
            .map(|token| token.class)
            .and_then(style_for);
        if style != active {
            if active.is_some() {
                out.push_str("\x1b[0m");
            }
            if let Some(code) = style {
                out.push_str(code);
            }
            active = style;
        }
        out.push_str(&chunk.text);
    }
    if active.is_some() {
        out.push_str("\x1b[0m");
    }
}

fn style_for(class: LexicalClass) -> Option<&'static str> {
    match class {
        LexicalClass::Keyword => Some("\x1b[1;34m"),
        LexicalClass::String => Some("\x1b[32m"),
        LexicalClass::Number => Some("\x1b[35m"),
        LexicalClass::Operator => Some("\x1b[36m"),
        LexicalClass::Identifier | LexicalClass::Punctuation => None,
    }
}

fn viewport(text: &str, cursor: usize, width: usize) -> Viewport {
    let cursor = text.floor_char_boundary(cursor.min(text.len()));
    let max_segments = width.max(1).saturating_mul(2).max(64);
    let mut ranges = Vec::new();
    let mut left_width = 0;
    let mut at = cursor;
    let mut segments = 0;
    while at > 0 && left_width < width && segments < max_segments {
        let start = previous_boundary(text, at);
        if start == at {
            break;
        }
        let grapheme = &text[start..at];
        let column = if grapheme == "\t" {
            source_column(text, start)
        } else {
            0
        };
        let full = grapheme_width(grapheme, column);
        if grapheme == "\t" {
            let visible = full.min(width - left_width);
            if visible == 0 {
                break;
            }
            left_width += visible;
            ranges.push((start..at, column, visible));
            at = start;
            segments += 1;
            if visible < full {
                break;
            }
            continue;
        }
        if left_width.saturating_add(full) > width {
            break;
        }
        left_width += full;
        ranges.push((start..at, column, full));
        at = start;
        segments += 1;
    }
    let mut left = Vec::with_capacity(ranges.len());
    for (range, column, visible) in ranges.into_iter().rev() {
        let grapheme = &text[range.clone()];
        if grapheme == "\t" {
            for _ in 0..visible {
                left.push(Chunk {
                    range: range.clone(),
                    text: " ".into(),
                });
            }
        } else {
            let mut rendered = String::new();
            write_grapheme(&mut rendered, grapheme, column);
            left.push(Chunk {
                range,
                text: rendered,
            });
        }
    }

    let budget = width - left_width;
    let mut right = Vec::new();
    let mut right_width = 0;
    let mut at = cursor;
    let mut segments = 0;
    while at < text.len() && right_width < budget && segments < max_segments {
        let end = next_boundary(text, at);
        if end == at {
            break;
        }
        let grapheme = &text[at..end];
        let column = if grapheme == "\t" {
            source_column(text, at)
        } else {
            0
        };
        let full = grapheme_width(grapheme, column);
        let remaining = budget - right_width;
        if grapheme == "\t" {
            let visible = full.min(remaining);
            if visible == 0 {
                break;
            }
            for _ in 0..visible {
                right.push(Chunk {
                    range: at..end,
                    text: " ".into(),
                });
            }
            right_width += visible;
            segments += 1;
            at = end;
            if visible < full {
                break;
            }
            continue;
        }
        if full > remaining {
            break;
        }
        let mut rendered = String::new();
        write_grapheme(&mut rendered, grapheme, column);
        right.push(Chunk {
            range: at..end,
            text: rendered,
        });
        right_width += full;
        at = end;
        segments += 1;
    }
    Viewport {
        left,
        right,
        left_width,
        right_width,
    }
}

// The cue occupies the right margin while retaining at least eight columns
// for the draft. Narrower terminals fall back to a shorter key spelling.
fn submit_cue(columns: usize) -> (&'static str, usize, usize, usize) {
    let (text, gap) = if columns >= 26 {
        ("Ctrl-G submit", 2)
    } else if columns >= 22 {
        ("^G submit", 2)
    } else {
        ("^G", 1)
    };
    (text, text.len(), columns - 1 - text.len(), gap)
}

fn display_line(out: &mut String, line: &str, max_columns: usize) {
    let mut column: usize = 0;
    let mut total: usize = 0;
    let mut at = 0;
    while at < line.len() {
        let end = next_boundary(line, at);
        if end == at {
            break;
        }
        let grapheme = &line[at..end];
        let width = grapheme_width(grapheme, column);
        total += width;
        column += width;
        at = end;
    }
    let limit = if total > max_columns {
        max_columns.saturating_sub(3)
    } else {
        max_columns
    };
    let mut at = 0;
    let mut column: usize = 0;
    let mut used: usize = 0;
    while at < line.len() {
        let end = next_boundary(line, at);
        if end == at {
            break;
        }
        let grapheme = &line[at..end];
        let width = grapheme_width(grapheme, column);
        if used.saturating_add(width) > limit {
            break;
        }
        write_grapheme(out, grapheme, column);
        used += width;
        column += width;
        at = end;
    }
    if total > max_columns {
        out.push_str("...");
    }
}

fn display_block(out: &mut String, text: &str, columns: usize, style: bool) {
    let columns = columns.max(8);
    let max_columns = columns.saturating_sub(1).max(1);
    let body = text.strip_suffix('\n').unwrap_or(text);
    for line_text in body.split('\n') {
        let code = if line_text.starts_with("error:") || line_text.starts_with("error[") {
            Some("\x1b[1;31m")
        } else if line_text.starts_with("  = help:") || line_text.starts_with("= help:") {
            Some("\x1b[2;36m")
        } else if line_text.starts_with("  = warning:") || line_text.starts_with("= warning:") {
            Some("\x1b[1;33m")
        } else {
            None
        };
        if style {
            if let Some(code) = code {
                out.push_str(code);
            }
        }
        display_line(out, line_text, max_columns);
        if style && code.is_some() {
            out.push_str("\x1b[0m");
        }
        out.push_str("\r\n");
    }
}

fn line(out: &mut String, text: &str, truncated: bool) {
    for ch in text.chars() {
        if is_escaped(ch) {
            out.push_str(&escape_char(ch));
        } else {
            out.push(ch);
        }
    }
    if truncated {
        out.push_str(" [truncated]");
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::super::history::HISTORY_ENTRIES;
    use super::*;
    use glia_shell::transport::{PROTOCOL_VERSION, SOURCE_BYTES};
    use unicode_width::UnicodeWidthStr;

    fn strip_sgr(line: &str) -> String {
        let mut output = String::new();
        let mut rest = line;
        while let Some(at) = rest.find("\x1b[") {
            output.push_str(&rest[..at]);
            let tail = &rest[at + 2..];
            if let Some(end) = tail.find(|c: char| ('@'..='~').contains(&c)) {
                rest = &tail[end + 1..];
            } else {
                rest = "";
            }
        }
        output.push_str(rest);
        output
    }

    fn displayed(output: &str) -> (String, Option<usize>) {
        let output = output.strip_prefix("\r\x1b[2K").unwrap();
        let (line, back) = match output.rfind("\x1b[") {
            Some(at) if output[at..].ends_with('D') => {
                let count = output[at + 2..output.len() - 1].parse().unwrap();
                (&output[..at], Some(count))
            }
            _ => (output, None),
        };
        (strip_sgr(line), back)
    }

    #[test]
    fn multiline_result_preserves_layout_with_one_truncation_marker() {
        let brief = "error: this name is not defined in this scope\n  --> source revision 1, line 1, column 14\n   |\n 1 | let square = x * x\n   |              ^\n  = help: Check the spelling, or define the name before using it.\n";
        let mut out = String::new();
        display_block(&mut out, brief, 80, false);
        assert_eq!(out, brief.replace('\n', "\r\n"));
        assert!(!out.contains(" [truncated]"));

        let mut truncated = String::new();
        display_block(
            &mut truncated,
            "error: long\n\n[diagnostic output truncated]\n",
            80,
            false,
        );
        assert_eq!(
            truncated,
            "error: long\r\n\r\n[diagnostic output truncated]\r\n"
        );
        assert_eq!(truncated.matches("truncated").count(), 1);

        let mut legacy = String::new();
        line(&mut legacy, "result", true);
        assert_eq!(legacy, "result [truncated]\r\n");

        let mut controls = String::new();
        display_block(
            &mut controls,
            "error: a\u{202e}b\u{feff}c\n  = help: x\n",
            80,
            false,
        );
        assert!(!controls.contains('\u{202e}'));
        assert!(!controls.contains('\u{feff}'));
        assert!(controls.contains("a\\u{202e}b\\u{feff}c\r\n"));
    }

    #[test]
    fn explicit_mode_always_shows_a_subdued_right_aligned_cue() {
        let mut editor = Editor::default();
        let mut out = String::new();
        editor.draw_styled(Mode::SingleLine, 80, true, &mut out);
        let (line, back) = displayed(&out);
        assert_eq!(line, "# ");
        assert_eq!(back, None);
        assert!(!out.contains("Ctrl-G"));

        for (text, expected) in [
            ("", "# "),
            ("let x = 7", "  let x = 7"),
            ("let x =\n  x", "  let x =\\n  x"),
        ] {
            editor.text = text.into();
            editor.cursor = text.len();
            let mut out = String::new();
            editor.draw_styled(Mode::Multiline, 80, true, &mut out);
            assert!(out.contains("\x1b[2mCtrl-G submit\x1b[22m"));
            let (line, back) = displayed(&out);
            assert!(line.starts_with(expected), "{line:?}");
            assert_eq!(line.len(), 79, "{line:?}");
            assert!(line.ends_with("Ctrl-G submit"), "{line:?}");
            let gap = line.len() - expected.len() - "Ctrl-G submit".len();
            assert!(gap >= 2, "{line:?}");
            assert_eq!(back, Some(line.len() - expected.len()));
        }

        editor.text = "let x = 7".into();
        editor.cursor = editor.text.len();
        let mut styled = String::new();
        editor.draw_styled(Mode::Multiline, 80, true, &mut styled);
        let mut plain = String::new();
        editor.draw_styled(Mode::Multiline, 80, false, &mut plain);
        assert!(!plain.contains("\x1b[2m"));
        assert_eq!(displayed(&plain), displayed(&styled));
    }

    #[test]
    fn cue_keeps_the_cursor_at_the_draft_position() {
        let editor = Editor {
            text: "abc".into(),
            cursor: 1,
            ..Editor::default()
        };
        let mut out = String::new();
        editor.draw_styled(Mode::Multiline, 80, true, &mut out);
        let (line, back) = displayed(&out);
        assert!(line.starts_with("  abc"), "{line:?}");
        assert_eq!(line.len(), 79);
        // The cursor follows one byte of draft after the two-column prompt.
        assert_eq!(back, Some(line.len() - 3));
    }

    #[test]
    fn narrow_terminals_keep_the_cue_inside_the_margin() {
        for columns in [8, 12, 21, 22, 25, 26, 80, 120] {
            let cue = if columns >= 26 {
                "Ctrl-G submit"
            } else if columns >= 22 {
                "^G submit"
            } else {
                "^G"
            };
            let editor = Editor::default();
            let mut out = String::new();
            editor.draw_styled(Mode::Multiline, columns, false, &mut out);
            let (line, back) = displayed(&out);
            assert_eq!(line.len(), columns - 1, "{columns}: {line:?}");
            assert!(line.starts_with("# "), "{columns}: {line:?}");
            assert!(line.ends_with(cue), "{columns}: {line:?}");
            assert_eq!(back, Some(line.len() - 2));

            let editor = Editor {
                text: "abcdefghijklmnop".into(),
                cursor: 16,
                ..Editor::default()
            };
            let mut out = String::new();
            editor.draw_styled(Mode::Multiline, columns, false, &mut out);
            let (line, back) = displayed(&out);
            assert_eq!(line.len(), columns - 1, "{columns}: {line:?}");
            assert!(line.ends_with(cue), "{columns}: {line:?}");
            let cursor = line.len() - back.unwrap();
            assert!(cursor >= 2 && cursor < line.len() - cue.len());
        }
    }

    fn editor(text: &str, cursor: usize) -> Editor {
        Editor {
            text: text.into(),
            cursor,
            ..Editor::default()
        }
    }

    #[test]
    fn grapheme_boundaries_and_deletion_cover_unicode_clusters() {
        for (text, boundaries) in [
            ("e\u{301}x", &[0, 3, 4][..]),
            ("👍🏽x", &[0, 8, 9][..]),
            ("👨\u{200d}👩\u{200d}👧\u{200d}👦x", &[0, 25, 26][..]),
            ("🇺🇸x", &[0, 8, 9][..]),
            ("界x", &[0, 3, 4][..]),
            ("a\u{301}\u{327}x", &[0, 5, 6][..]),
        ] {
            let mut e = editor(text, text.len());
            let mut left = vec![e.cursor];
            while e.cursor > 0 {
                let before = e.cursor;
                e.cursor = e.left();
                assert!(e.cursor < before);
                left.push(e.cursor);
            }
            let expected: Vec<_> = boundaries.iter().rev().copied().collect();
            assert_eq!(left, expected, "{text:?}");

            let mut right = vec![0];
            let mut at = 0;
            while at < text.len() {
                at = next_boundary(text, at);
                assert!(at > right[right.len() - 1]);
                right.push(at);
            }
            assert_eq!(right, boundaries, "{text:?}");

            let cluster_end = boundaries[1];
            let mut e = editor(text, cluster_end);
            assert_eq!(e.backspace_range(), 0..cluster_end);
            e.text.replace_range(e.backspace_range(), "");
            assert_eq!(e.text, "x");

            let mut e = editor(text, 0);
            assert_eq!(e.delete_range(), 0..cluster_end);
            e.text.replace_range(e.delete_range(), "");
            assert_eq!(e.text, "x");
        }

        let e = editor("e\u{301}", 0);
        assert_eq!(e.right(), 3);
        assert_eq!(e.eof_plan(), EofPlan::Delete(0..3));
    }

    #[test]
    fn ctrl_d_plan_closes_empty_noops_at_end_and_deletes_whole_clusters() {
        assert_eq!(Editor::default().eof_plan(), EofPlan::Close);
        for (text, end) in [
            ("e\u{301}x", 3),
            ("👍🏽x", 8),
            ("👨\u{200d}👩\u{200d}👧\u{200d}👦x", 25),
            ("🇺🇸x", 8),
            ("界x", 3),
        ] {
            assert_eq!(
                editor(text, 0).eof_plan(),
                EofPlan::Delete(0..end),
                "{text:?}"
            );
            assert_eq!(
                editor(text, text.len()).eof_plan(),
                EofPlan::Noop,
                "{text:?}"
            );
            assert_eq!(
                editor(text, end).eof_plan(),
                EofPlan::Delete(end..text.len()),
                "{text:?}"
            );
        }
    }

    #[test]
    fn display_columns_preserve_clusters_and_source_bytes() {
        for (text, expected) in [
            ("e\u{301}x", "# e\u{301}x"),
            ("👍🏽x", "# 👍🏽x"),
            (
                "👨\u{200d}👩\u{200d}👧\u{200d}👦x",
                "# 👨\u{200d}👩\u{200d}👧\u{200d}👦x",
            ),
            ("🇺🇸x", "# 🇺🇸x"),
            ("界x", "# 界x"),
        ] {
            let source = text.to_owned();
            let e = editor(text, text.len());
            let mut out = String::new();
            e.draw_styled(Mode::SingleLine, 20, false, &mut out);
            let (line, back) = displayed(&out);
            assert_eq!(line, expected, "{text:?}");
            assert_eq!(back, None);
            assert_eq!(e.text, source);
            assert!(UnicodeWidthStr::width(line.as_str()) <= 19);
        }

        let e = editor("a界b", 4);
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 12, false, &mut out);
        let (line, back) = displayed(&out);
        assert_eq!(line, "# a界b");
        assert_eq!(back, Some(1));

        let mut out = String::new();
        e.draw_styled(Mode::Multiline, 80, true, &mut out);
        let (line, back) = displayed(&out);
        assert!(line.starts_with("  a界b"), "{line:?}");
        assert!(line.ends_with("Ctrl-G submit"), "{line:?}");
        assert_eq!(UnicodeWidthStr::width(line.as_str()), 79);
        assert_eq!(back, Some(79 - (2 + 1 + 2)));
    }

    #[test]
    fn narrow_viewport_drops_whole_clusters_and_escapes_controls() {
        let e = editor("界界界x", "界界界x".len());
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 8, false, &mut out);
        let (line, back) = displayed(&out);
        assert_eq!(line, "# 界界x");
        assert_eq!(back, None);
        assert_eq!(e.text, "界界界x");

        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let text = format!("{family}{family}{family}x");
        let e = editor(&text, text.len());
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 8, false, &mut out);
        let (line, _) = displayed(&out);
        assert_eq!(line, format!("# {family}{family}x"));
        assert_eq!(line.matches(family).count(), 2);
        assert_eq!(e.text, text);

        let e = editor("界", "界".len());
        let mut out = String::new();
        e.draw_styled(Mode::Multiline, 8, false, &mut out);
        let (line, back) = displayed(&out);
        assert_eq!(line, "  界 ^G");
        assert_eq!(UnicodeWidthStr::width(line.as_str()), 7);
        assert_eq!(back, Some(3));

        let text = "a\u{1b}\u{202e}\nb";
        let e = editor(text, text.len());
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 80, false, &mut out);
        let (line, _) = displayed(&out);
        assert!(!line.chars().any(char::is_control));
        assert!(!line.contains('\u{202e}'));
        assert!(line.contains("\\u{1b}"), "{line:?}");
        assert!(line.contains("\\u{202e}"), "{line:?}");
        assert!(line.contains("\\n"), "{line:?}");
        assert_eq!(e.text, text);
    }

    #[test]
    fn source_tabs_and_escapes_match_shared_geometry() {
        for (source, expected) in [
            ("a\tb", "# a   b"),
            ("ab\tc", "# ab  c"),
            ("abcd\tc", "# abcd    c"),
            ("ab\n\tc", "# ab\\n    c"),
            ("a\u{202e}b", "# a\\u{202e}b"),
            ("a\u{feff}b", "# a\\u{feff}b"),
            ("界\t😀e\u{301}x", "# 界  😀e\u{301}x"),
        ] {
            let e = editor(source, source.len());
            let mut out = String::new();
            e.draw_styled(Mode::SingleLine, 80, false, &mut out);
            let (line, back) = displayed(&out);
            assert_eq!(line, expected, "{source:?}");
            assert_eq!(back, None);
            assert_eq!(e.text, source);
        }
        let e = editor("abcdef\tg", "abcdef\tg".len());
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 10, false, &mut out);
        let (line, _) = displayed(&out);
        assert_eq!(line, "# cdef  g");
    }

    #[test]
    fn diagnostic_blocks_preserve_placement_style_and_shared_geometry() {
        use glia_diagnostic::{geometry, human_observation, Limits, Source};
        use glia_frontend::{analysis, types::Origin};
        assert_eq!(geometry::text_width("a\tb"), 5);
        assert_eq!(geometry::text_width("界"), 2);
        assert_eq!(geometry::text_width("e\u{301}"), 1);
        assert_eq!(geometry::text_width("😀"), 2);
        assert_eq!(geometry::text_width("👍🏽"), 2);
        assert_eq!(geometry::text_width("🇺🇳"), 2);
        for (source, expected, width) in [
            ("a\tb", "a   b", 5),
            ("界\t😀e\u{301}x", "界  😀e\u{301}x", 8),
            ("a\u{202e}b", "a\\u{202e}b", 10),
            ("a\u{feff}b", "a\\u{feff}b", 10),
        ] {
            let mut line = String::new();
            display_line(&mut line, source, 80);
            assert_eq!(line, expected);
            assert_eq!(geometry::text_width(&line), width);
        }

        let source = "界\t😀e\u{301}x";
        let failure = analysis::Failure::Unsupported(Origin {
            source: 1,
            span: 11..12,
        });
        let rendered = human_observation(
            failure.observation(),
            &[Source::new(1, source)],
            Limits::default(),
        )
        .unwrap();
        assert!(!rendered.truncated);
        let brief = String::from_utf8(rendered.bytes).unwrap();
        assert!(
            brief.starts_with("error: this language feature is not supported here\n"),
            "{brief:?}"
        );
        assert!(brief.contains(" 1 | 界  😀e\u{301}x\n"), "{brief:?}");
        assert!(brief.contains("  = help:"), "{brief:?}");
        let mut styled = String::new();
        display_block(&mut styled, &brief, 80, true);
        assert!(styled.starts_with("\x1b[1;31merror:"), "{styled:?}");
        assert!(styled.contains("\x1b[2;36m  = help:"), "{styled:?}");
        let expected = brief.replace('\n', "\r\n");
        let stripped = styled
            .replace("\x1b[1;31m", "")
            .replace("\x1b[2;36m", "")
            .replace("\x1b[1;33m", "")
            .replace("\x1b[0m", "");
        assert_eq!(stripped, expected);
        let mut plain = String::new();
        display_block(&mut plain, &brief, 80, false);
        assert!(!plain.contains('\x1b'));
        assert_eq!(plain, expected);

        let bidi_source = "a\u{202e}b界界界界界界界界";
        let failure = analysis::Failure::Unsupported(Origin {
            source: 2,
            span: 0..1,
        });
        let brief2 = String::from_utf8(
            human_observation(
                failure.observation(),
                &[Source::new(2, bidi_source)],
                Limits::default(),
            )
            .unwrap()
            .bytes,
        )
        .unwrap();
        assert!(!brief2.contains('\u{202e}'));
        assert!(brief2.contains("\\u{202e}"));
        let mut narrow = String::new();
        display_block(&mut narrow, &brief2, 12, false);
        for line in narrow.split("\r\n").filter(|line| !line.is_empty()) {
            assert!(UnicodeWidthStr::width(line) <= 11, "{line:?}");
            assert!(!line.contains('\u{202e}'));
        }

        let marked = "error: operation interrupted\n  = help: Try again when you are ready.\n[diagnostic output truncated]\n";
        let mut truncated = String::new();
        display_block(&mut truncated, marked, 80, false);
        assert_eq!(
            truncated.matches("[diagnostic output truncated]").count(),
            1
        );
        assert!(!truncated.contains("[truncated]"));
    }

    #[test]
    fn history_mirror_is_bounded_and_survives_draft_resets() {
        let mut e = Editor::default();
        for i in 0..40 {
            e.remember(format!("let v{i} = {i}"));
        }
        assert_eq!(e.history.len(), HISTORY_ENTRIES);
        assert_eq!(e.history.entries().front().unwrap(), "let v39 = 39");
        assert_eq!(e.history.entries().back().unwrap(), "let v8 = 8");
        e.text = "draft".into();
        e.cursor = 5;
        e.begin_search();
        e.search_insert("v39");
        e.reset_draft();
        assert!(e.text.is_empty());
        assert!(e.search.is_none());
        assert_eq!(e.history.len(), HISTORY_ENTRIES);

        let mut bounded = Editor::default();
        for i in 0..3 {
            let mut entry = "x".repeat(400_000);
            entry.push(char::from(b'0' + i));
            bounded.remember(entry);
        }
        assert_eq!(bounded.history.len(), 2);
        assert!(
            bounded
                .history
                .entries()
                .iter()
                .map(String::len)
                .sum::<usize>()
                <= SOURCE_BYTES
        );
        assert!(bounded.history.entries().front().unwrap().ends_with('2'));
        assert!(bounded.history.entries().back().unwrap().ends_with('1'));
    }

    #[test]
    fn unicode_reverse_search_uses_grapheme_geometry() {
        let mut e = Editor::default();
        e.remember("let 界 = 1".into());
        e.remember("let 名 = \"👨\u{200d}👩\u{200d}👧\u{200d}👦\"".into());
        e.begin_search();
        e.search_insert("界");
        assert_eq!(e.search.as_ref().unwrap().index, Some(1));
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 32, false, &mut out);
        let (line, back) = displayed(&out);
        assert_eq!(line, "^R 界 -> let 界 = 1");
        assert_eq!(back, None);
        assert!(UnicodeWidthStr::width(line.as_str()) <= 31);

        e.search_insert("e\u{301}");
        assert!(e.search.as_ref().unwrap().index.is_none());
        e.search_backspace();
        assert_eq!(e.search.as_ref().unwrap().query, "界");
        e.search_clear();
        assert!(e.search.as_ref().unwrap().query.is_empty());
        assert_eq!(e.search.as_ref().unwrap().index, Some(0));
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 20, false, &mut out);
        let (line, _) = displayed(&out);
        assert!(line.starts_with("^R let 名"), "{line:?}");
        assert_eq!(e.text, "");
    }

    #[test]
    fn reverse_search_selects_newest_then_older_and_preserves_draft() {
        let mut e = Editor::default();
        e.remember("let x = 21".into());
        e.remember("let y = 7".into());
        e.text = "draft".into();
        e.cursor = 5;
        e.begin_search();
        assert_eq!(e.search.as_ref().unwrap().index, Some(0));
        e.search_insert("let");
        assert_eq!(e.search.as_ref().unwrap().index, Some(0));
        e.search_older();
        assert_eq!(e.search.as_ref().unwrap().index, Some(1));
        e.search_older();
        assert_eq!(e.search.as_ref().unwrap().index, Some(1));
        e.search_insert(" x");
        assert_eq!(e.search.as_ref().unwrap().index, Some(1));
        assert_eq!(e.search_accept().as_deref(), Some("let x = 21"));
        assert!(e.search.is_none());
        assert_eq!(e.text, "draft");

        e.begin_search();
        e.search_insert("zzz\n");
        assert!(e.search.as_ref().unwrap().index.is_none());
        assert_eq!(e.text, "draft");
        e.search = None;
        assert_eq!(e.text, "draft");
    }

    #[test]
    fn search_line_uses_display_geometry_and_fits_narrow_terminals() {
        let mut e = Editor::default();
        e.remember("let x = 21".into());
        e.begin_search();
        e.search_insert("let x");
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 40, false, &mut out);
        let (line, back) = displayed(&out);
        assert_eq!(line, "^R let x -> let x = 21");
        assert_eq!(back, None);
        assert!(UnicodeWidthStr::width(line.as_str()) <= 39);

        let mut out = String::new();
        e.draw_styled(Mode::Multiline, 8, false, &mut out);
        let (line, back) = displayed(&out);
        assert!(line.starts_with("^R "), "{line:?}");
        assert!(line.ends_with("^G"), "{line:?}");
        assert_eq!(UnicodeWidthStr::width(line.as_str()), 7);
        assert_eq!(back, Some(3));
    }

    #[test]
    fn search_line_expands_source_tabs_from_line_origin() {
        let mut e = Editor::default();
        e.remember("let\tx = 1".into());
        e.begin_search();
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 40, false, &mut out);
        let (line, _) = displayed(&out);
        assert_eq!(line, "^R let x = 1");
    }

    #[test]
    fn syntax_highlighting_uses_frontend_classes_and_preserves_source() {
        let text = "let value = 21 + \"界e\u{301}\"";
        let e = editor(text, text.len());
        let mut styled = String::new();
        e.draw_styled(Mode::SingleLine, 80, true, &mut styled);
        assert!(styled.contains("\x1b[1;34mlet\x1b[0m "), "{styled:?}");
        assert!(styled.contains("\x1b[36m=\x1b[0m "), "{styled:?}");
        assert!(styled.contains("\x1b[35m21\x1b[0m "), "{styled:?}");
        assert!(
            styled.contains("\x1b[32m\"界e\u{301}\"\x1b[0m"),
            "{styled:?}"
        );

        let mut plain = String::new();
        e.draw_styled(Mode::SingleLine, 80, false, &mut plain);
        let plain_line = plain.strip_prefix("\r\x1b[2K").unwrap();
        assert!(!plain_line.contains('\x1b'));
        assert_eq!(displayed(&plain), displayed(&styled));
        assert_eq!(e.text, text);
    }

    #[test]
    fn highlighting_covers_pipelines_boolean_and_current_keywords() {
        let text = "let flag = func x -> if true || false && x | perform emit 1 else 0";
        let e = editor(text, text.len());
        let mut styled = String::new();
        e.draw_styled(Mode::SingleLine, 120, true, &mut styled);
        for marker in [
            "\x1b[1;34mlet\x1b[0m",
            "\x1b[1;34mfunc\x1b[0m",
            "\x1b[1;34mif\x1b[0m",
            "\x1b[1;34mtrue\x1b[0m",
            "\x1b[1;34mfalse\x1b[0m",
            "\x1b[1;34mperform\x1b[0m",
            "\x1b[1;34melse\x1b[0m",
            "\x1b[36m->\x1b[0m",
            "\x1b[36m||\x1b[0m",
            "\x1b[36m&&\x1b[0m",
            "\x1b[36m|\x1b[0m",
            "\x1b[35m1\x1b[0m",
            "\x1b[35m0\x1b[0m",
        ] {
            assert!(styled.contains(marker), "missing {marker:?} in {styled:?}");
        }
        let mut plain = String::new();
        e.draw_styled(Mode::SingleLine, 120, false, &mut plain);
        assert_eq!(displayed(&styled), displayed(&plain));
        assert_eq!(e.text, text);
    }

    #[test]
    fn highlighting_covers_match_list_map_and_spread_constructs() {
        let text = "let f = match Some x { case None -> [1, ..rest] case Some y -> { \"k\": y } }";
        let e = editor(text, text.len());
        let mut styled = String::new();
        e.draw_styled(Mode::SingleLine, 120, true, &mut styled);
        for marker in [
            "\x1b[1;34mlet\x1b[0m",
            "\x1b[1;34mmatch\x1b[0m",
            "\x1b[1;34mSome\x1b[0m",
            "\x1b[1;34mcase\x1b[0m",
            "\x1b[1;34mNone\x1b[0m",
            "\x1b[36m->\x1b[0m",
            "\x1b[36m..\x1b[0m",
            "\x1b[35m1\x1b[0m",
            "\x1b[32m\"k\"\x1b[0m",
        ] {
            assert!(styled.contains(marker), "missing {marker:?} in {styled:?}");
        }
        let mut plain = String::new();
        e.draw_styled(Mode::SingleLine, 120, false, &mut plain);
        assert_eq!(displayed(&styled), displayed(&plain));
        assert_eq!(e.text, text);
    }

    #[test]
    fn highlighting_handles_incomplete_narrow_and_large_inputs() {
        for text in ["let x =", "let x = \"unterminated", "let x = \"界"] {
            let e = editor(text, text.len());
            let mut styled = String::new();
            e.draw_styled(Mode::SingleLine, 80, true, &mut styled);
            let mut plain = String::new();
            e.draw_styled(Mode::SingleLine, 80, false, &mut plain);
            assert_eq!(displayed(&styled), displayed(&plain), "{text:?}");
            assert_eq!(e.text, text);
        }

        let e = editor("let x = 1", "let x = 1".len());
        let mut styled = String::new();
        e.draw_styled(Mode::SingleLine, 8, true, &mut styled);
        let mut plain = String::new();
        e.draw_styled(Mode::SingleLine, 8, false, &mut plain);
        let (line, back) = displayed(&styled);
        assert_eq!(line, displayed(&plain).0);
        assert!(UnicodeWidthStr::width(line.as_str()) <= 7);
        assert_eq!(back, None);
        assert!(styled.contains('\x1b'));

        let text = format!("let x = {}", "1 ".repeat(3000));
        let e = editor(&text, text.len());
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 80, true, &mut out);
        assert!(!out.contains("\x1b[1;34m"));
        assert!(!out.contains("\x1b[35m"));
        assert_eq!(e.text, text);

        let text = format!("let x = {}", "1 ".repeat(600));
        assert!(text.len() <= HIGHLIGHT_BYTES);
        let e = editor(&text, text.len());
        let mut styled = String::new();
        e.draw_styled(Mode::SingleLine, 80, true, &mut styled);
        let mut plain = String::new();
        e.draw_styled(Mode::SingleLine, 80, false, &mut plain);
        assert_eq!(displayed(&styled), displayed(&plain));
        assert!(!styled.contains("\x1b[1;34m"));
        assert!(!styled.contains("\x1b[35m"));
        assert_eq!(e.text, text);
    }

    #[test]
    fn shared_geometry_alignment_covers_tabs_unicode_and_bidi() {
        for (source, expected) in [
            ("e\u{301}", "# e\u{301}"),
            ("界", "# 界"),
            ("😀", "# 😀"),
            ("👍🏽", "# 👍🏽"),
            (
                "👩\u{200d}👩\u{200d}👧\u{200d}👦",
                "# 👩\u{200d}👩\u{200d}👧\u{200d}👦",
            ),
            ("🇺🇳", "# 🇺🇳"),
            ("a\tb", "# a   b"),
            ("ab\tc", "# ab  c"),
            ("abcd\tc", "# abcd    c"),
            ("a\u{202e}b", "# a\\u{202e}b"),
            ("a\u{feff}b", "# a\\u{feff}b"),
            ("ab\n\tc", "# ab\\n    c"),
            ("界\t😀e\u{301}x", "# 界  😀e\u{301}x"),
        ] {
            let e = editor(source, source.len());
            let mut out = String::new();
            e.draw_styled(Mode::SingleLine, 80, false, &mut out);
            let (line, back) = displayed(&out);
            assert_eq!(line, expected, "{source:?}");
            assert_eq!(back, None);
            assert_eq!(e.text, source);
        }

        let e = editor("abcdef\tg", "abcdef\tg".len());
        let mut out = String::new();
        e.draw_styled(Mode::SingleLine, 10, false, &mut out);
        let (line, _) = displayed(&out);
        assert_eq!(line, "# cdef  g");
        assert_eq!(UnicodeWidthStr::width(line.as_str()), 9);
    }

    fn candidate(name: &str, function: bool, arity: u16) -> Candidate {
        Candidate {
            name: name.into(),
            function,
            arity,
        }
    }

    #[test]
    fn continuation_newline_inserts_automatic_indentation_in_editor() {
        let mut client = ready_client(99);
        let mut editor = Editor {
            text: "match x {".into(),
            cursor: 9,
            ..Editor::default()
        };
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Draft(Change::InsertNewline),
                80,
                &mut out,
            )
            .unwrap();
        assert_eq!(editor.text, "match x {\n  ");
        assert_eq!(editor.cursor, 12);
    }

    fn ready_client(id: u64) -> Client {
        let mut client = Client::new(
            std::num::NonZeroU64::new(id).unwrap(),
            glia_shell::PasteFraming::Reliable,
        );
        let mut frame = Vec::new();
        assert!(client.next_write().unwrap().is_some());
        frame.extend_from_slice(&[b'G', b'S', PROTOCOL_VERSION]);
        frame.push(14); // Ready
        frame.extend_from_slice(&0u32.to_be_bytes());
        frame.extend_from_slice(&id.to_be_bytes());
        frame.extend_from_slice(&1u64.to_be_bytes());
        frame.extend_from_slice(&0u32.to_be_bytes());
        frame.extend_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            client.receive(&mut frame.as_slice()).unwrap(),
            Some(Event::Ready)
        ));
        client
    }

    fn completion_editor() -> Editor {
        Editor {
            text: "let val".into(),
            cursor: 7,
            completion: Some(Completion {
                query: 1,
                cursor: 7,
                text_len: 7,
                range: 4..7,
                candidates: vec![
                    candidate("value_count", true, 1),
                    candidate("value", false, 0),
                ],
                selected: 0,
                truncated: false,
            }),
            ..Editor::default()
        }
    }

    #[test]
    fn completion_menu_renders_selected_candidate_and_clips_narrow() {
        let mut editor = completion_editor();
        let mut out = String::new();
        editor.draw(Mode::SingleLine, 80, &mut out);
        assert!(out.contains("value_count"));
        assert!(out.contains("(1/2)"));
        assert!(out.ends_with("\x1b[J"));

        editor.completion.as_mut().unwrap().selected = 1;
        out.clear();
        editor.draw(Mode::SingleLine, 80, &mut out);
        assert!(out.contains("(2/2)"));
        assert!(out.contains("> value"));

        out.clear();
        editor.draw(Mode::SingleLine, 8, &mut out);
        let row = out
            .rsplit("\r\n")
            .next()
            .unwrap()
            .split("\x1b[")
            .next()
            .unwrap();
        assert!(UnicodeWidthStr::width(row) <= 8, "{row:?}");
    }

    #[test]
    fn completion_acceptance_is_an_edit_not_a_submission() {
        let mut client = ready_client(7);
        let mut editor = completion_editor();
        editor.completion.as_mut().unwrap().selected = 1;
        editor.accept_completion(&mut client).unwrap();
        assert!(editor.edit.is_some());

        let mut out = String::new();
        editor
            .event(&mut client, Event::Draft(Change::Applied), 80, &mut out)
            .unwrap();
        assert_eq!(editor.text, "let value");
        assert_eq!(editor.cursor, 9);
        assert!(editor.completion.is_none());
        assert!(editor.edit.is_none());
    }

    #[test]
    fn stale_completion_response_is_dropped() {
        let mut client = Client::new(
            std::num::NonZeroU64::new(8).unwrap(),
            glia_shell::PasteFraming::Reliable,
        );
        let mut editor = completion_editor();
        editor.text = "let value_count".into();
        editor.cursor = editor.text.len();
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: 4..7,
                    candidates: vec![candidate("value", false, 0)],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        assert!(editor.completion.is_none());
        assert_eq!(editor.text, "let value_count");
    }

    #[test]
    fn tab_indentation_in_leading_whitespace_does_not_query() {
        let mut client = ready_client(9);
        let mut editor = Editor {
            text: "  ".into(),
            cursor: 2,
            ..Editor::default()
        };
        editor.begin_completion(&mut client).unwrap();
        assert!(editor.completion.is_none());
        assert!(editor.edit.is_some());
        assert_eq!(editor.edit.as_ref().unwrap().text, "\t");
    }

    #[test]
    fn tab_cycles_candidates_in_both_directions_and_wraps() {
        let mut client = ready_client(10);
        let mut editor = completion_editor();
        assert_eq!(editor.completion.as_ref().unwrap().selected, 0);
        // Tab cycles forward while the menu is open; it never re-queries,
        // edits or submits.
        editor.key(&mut client, Key::Tab).unwrap();
        assert_eq!(editor.completion.as_ref().unwrap().selected, 1);
        editor.key(&mut client, Key::Tab).unwrap();
        assert_eq!(editor.completion.as_ref().unwrap().selected, 0);
        editor.key(&mut client, Key::BackTab).unwrap();
        assert_eq!(editor.completion.as_ref().unwrap().selected, 1);
        assert!(editor.edit.is_none());
        assert_eq!(editor.text, "let val");
        assert_eq!(editor.cursor, 7);
    }

    #[test]
    fn escape_during_a_pending_query_dismisses_and_later_replies_are_dropped() {
        let mut client = ready_client(11);
        let mut editor = completion_editor();
        // Escape dismisses the menu without touching the draft or creating
        // an edit, and leaves no history trace.
        editor.key(&mut client, Key::Escape).unwrap();
        assert!(editor.completion.is_none());
        assert_eq!(editor.text, "let val");
        assert!(editor.edit.is_none());
        assert!(editor.history.is_empty());
        // The late reply for the dismissed query is dropped, not applied.
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: 4..7,
                    candidates: vec![candidate("value", false, 0)],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        assert!(editor.completion.is_none());
        assert_eq!(editor.text, "let val");
    }

    #[test]
    fn completion_acceptance_never_records_history() {
        let mut client = ready_client(12);
        let mut editor = completion_editor();
        editor.completion.as_mut().unwrap().selected = 1;
        editor.accept_completion(&mut client).unwrap();
        let mut out = String::new();
        editor
            .event(&mut client, Event::Draft(Change::Applied), 80, &mut out)
            .unwrap();
        // The accepted spelling is draft text with history suppressed: the
        // history mirror stays empty until an explicit submission consumes
        // the draft.
        assert!(editor.history.is_empty());
        assert_eq!(editor.text, "let value");
        assert_eq!(editor.cursor, 9);
    }

    #[test]
    fn the_confirmation_key_accepts_in_every_framing_mode() {
        for key in [Key::Enter, Key::Newline, Key::Submit] {
            let mut client = ready_client(13);
            let mut editor = completion_editor();
            editor.completion.as_mut().unwrap().selected = 1;
            editor.key(&mut client, key).unwrap();
            // The menu consumed the confirmation key as acceptance: an
            // editable edit is pending and the draft is untouched.
            let edit = editor.edit.as_ref().expect("acceptance edit");
            assert_eq!(edit.text, "value");
            assert!(editor.completion.is_none());
            assert_eq!(editor.text, "let val");
        }
    }

    #[test]
    fn a_discarded_event_erases_an_open_menu_row() {
        let mut client = ready_client(14);
        let mut editor = completion_editor();
        // Draw once so the menu row and its accounting exist.
        let mut out = String::new();
        editor.draw(Mode::SingleLine, 80, &mut out);
        assert_eq!(editor.menu_rows.get(), 1);
        out.clear();
        editor
            .event(&mut client, Event::Discarded, 80, &mut out)
            .unwrap();
        // The menu row is erased before the discard marker is appended.
        assert!(out.starts_with("\r\x1b[2K\x1b[1A"), "{out:?}");
        assert!(out.contains("^C\r\n"));
        assert_eq!(editor.menu_rows.get(), 0);
        assert!(editor.completion.is_none());
    }

    #[test]
    fn a_single_candidate_auto_accepts_as_an_edit() {
        let mut client = ready_client(15);
        let mut editor = completion_editor();
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: 4..7,
                    candidates: vec![candidate("value", false, 0)],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        // The reply auto-accepted: an edit is pending, the menu is gone.
        assert!(editor.completion.is_none());
        let edit = editor.edit.as_ref().expect("auto-accepted edit");
        assert_eq!(edit.range, 4..7);
        assert_eq!(edit.text, "value");
        assert!(!edit.history);
    }

    #[test]
    fn an_empty_answer_auto_clears_the_menu() {
        let mut client = ready_client(16);
        let mut editor = completion_editor();
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: 4..7,
                    candidates: vec![],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        assert!(editor.completion.is_none());
        assert!(editor.edit.is_none());
        assert_eq!(editor.text, "let val");
    }

    #[test]
    fn acceptance_and_indentation_send_edit_frames_not_submissions() {
        // Acceptance: the outgoing frame is an Edit (tag 2), never Enter
        // (6) or Submit (8).
        let mut client = ready_client(17);
        let mut editor = completion_editor();
        editor.accept_completion(&mut client).unwrap();
        let frame = client.next_write().unwrap().expect("outgoing frame");
        assert_eq!(frame[3], 2, "expected an Edit frame, got tag {}", frame[3]);
        // Indentation: leading-whitespace Tab also sends an Edit.
        let mut client = ready_client(18);
        let mut editor = Editor {
            text: "  ".into(),
            cursor: 2,
            ..Editor::default()
        };
        editor.begin_completion(&mut client).unwrap();
        let frame = client.next_write().unwrap().expect("outgoing frame");
        assert_eq!(frame[3], 2);
    }

    #[test]
    fn completion_menu_never_splits_wide_clusters() {
        let family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
        let mut editor = completion_editor();
        editor.completion.as_mut().unwrap().candidates = vec![
            candidate("界", false, 0),
            candidate(family, false, 0),
            candidate("wide_name_x", false, 0),
        ];
        editor.completion.as_mut().unwrap().selected = 1;
        let mut out = String::new();
        editor.draw(Mode::SingleLine, 8, &mut out);
        let row = out
            .rsplit("\r\n")
            .next()
            .unwrap()
            .split("\x1b[")
            .next()
            .unwrap();
        assert!(UnicodeWidthStr::width(row) <= 8, "{row:?}");
        // The ZWJ family cluster is either fully present or fully absent;
        // its leading codepoint never appears alone.
        assert!(
            row.contains(family) || !row.contains('👨'),
            "split cluster: {row:?}"
        );
    }

    #[test]
    fn history_load_is_bounded_and_rejects_corrupt_files() {
        use super::super::history::History;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell-history");
        // An over-cap file retains only the first bounded entries.
        let entries: Vec<String> = (0..100).map(|i| format!("let v{i} = {i}")).collect();
        std::fs::write(&path, serde_json::to_vec(&entries).unwrap()).unwrap();
        let history = History::open(path.clone());
        assert_eq!(history.len(), HISTORY_ENTRIES);
        assert_eq!(history.entries().front().unwrap(), entries[0].as_str());
        assert_eq!(
            history.entries().back().unwrap(),
            entries[HISTORY_ENTRIES - 1].as_str()
        );
        // Wrong shapes, invalid UTF-8 and trailing garbage load empty.
        for bytes in [
            &b"[1, 2, 3]"[..],
            &b"{\"a\": 1}"[..],
            &[0xff, 0xfe][..],
            &b"[\"ok\"] trailing"[..],
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert!(History::open(path.clone()).is_empty());
        }
    }

    #[test]
    fn history_tightens_a_preexisting_directory() {
        use super::super::history::History;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ww = dir.path().join(".ww");
        std::fs::create_dir_all(&ww).unwrap();
        std::fs::set_permissions(&ww, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = ww.join("shell-history");
        let mut history = History::open(path.clone());
        history.remember("let x = 1".into());
        let dir_mode = std::fs::metadata(&ww).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    #[test]
    fn multiline_history_entries_recall_through_the_editor() {
        use super::super::history::History;
        let dir = tempfile::tempdir().unwrap();
        let mut editor = Editor::with_history(History::open(dir.path().join("shell-history")));
        let mut client = ready_client(21);
        editor.remember("let first = 1\nlet second = 2".into());
        editor.history_older(&mut client).unwrap();
        let edit = editor.edit.as_ref().expect("recall edit");
        assert_eq!(edit.text, "let first = 1\nlet second = 2");
        assert!(client.next_write().unwrap().is_some());
        // Applying the acknowledgment restores the multiline entry as
        // editable draft text with the cursor at the end.
        let mut out = String::new();
        editor
            .event(&mut client, Event::Draft(Change::Applied), 80, &mut out)
            .unwrap();
        assert_eq!(editor.text, "let first = 1\nlet second = 2");
        assert_eq!(editor.cursor, editor.text.len());
    }

    #[test]
    fn a_truncated_singleton_does_not_auto_accept() {
        let mut client = ready_client(20);
        let mut editor = completion_editor();
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: 4..7,
                    candidates: vec![candidate("value", false, 0)],
                    truncated: true,
                },
                80,
                &mut out,
            )
            .unwrap();
        // More matches may exist behind the truncation: the sole returned
        // candidate stays in the menu until an explicit confirmation.
        assert!(editor.completion.is_some());
        assert!(editor.edit.is_none());
        // Confirmation accepts it as an editable edit.
        editor.key(&mut client, Key::Enter).unwrap();
        assert!(editor.completion.is_none());
        let edit = editor.edit.as_ref().expect("accepted edit");
        assert_eq!(edit.text, "value");
    }

    #[test]
    fn history_persists_across_sessions_with_private_permissions() {
        use super::super::history::History;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".ww").join("shell-history");

        // First session: submitted text is remembered and persisted,
        // including multiline entries; drafts and edits are not.
        let mut history = History::open(path.clone());
        history.remember("let first = 1".into());
        history.remember("let main () = ()\n".into());
        drop(history);

        // Reopening recovers the entries newest-first as editable text.
        let history = History::open(path.clone());
        assert_eq!(
            history.entries().iter().cloned().collect::<Vec<_>>(),
            vec!["let main () = ()\n".to_owned(), "let first = 1".to_owned()]
        );
        // The file is user-private (0600) and its directory private (0700).
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);

        // A malformed file never breaks the shell: history starts empty.
        std::fs::write(&path, b"not json").unwrap();
        assert!(History::open(path).is_empty());
    }

    #[test]
    fn history_persists_within_the_entry_and_byte_bounds() {
        use super::super::history::History;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell-history");
        let mut history = History::open(path.clone());
        for i in 0..40 {
            history.remember(format!("let v{i} = {i}"));
        }
        assert_eq!(history.len(), HISTORY_ENTRIES);
        let reloaded = History::open(path);
        assert_eq!(reloaded.len(), HISTORY_ENTRIES);
        assert_eq!(reloaded.entries().front().unwrap(), "let v39 = 39");
        assert_eq!(reloaded.entries().back().unwrap(), "let v8 = 8");
    }

    #[test]
    fn oversized_candidate_names_are_dropped_not_fatal() {
        let mut client = ready_client(19);
        let mut editor = completion_editor();
        let oversized = "x".repeat(FRAME_BYTES);
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: 4..7,
                    candidates: vec![candidate("ok", false, 0), candidate(&oversized, false, 0)],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        // The oversized spelling is dropped and the answer is marked
        // truncated: the remaining candidate is not auto-accepted.
        assert!(editor.completion.is_some());
        assert!(editor.completion.as_ref().unwrap().truncated);
        assert!(editor.edit.is_none());
        // Explicit confirmation accepts the remaining spelling as an edit.
        editor.key(&mut client, Key::Enter).unwrap();
        assert!(editor.completion.is_none());
        let edit = editor.edit.as_ref().expect("accepted edit");
        assert_eq!(edit.text, "ok");
    }

    #[test]
    fn qualified_completion_replaces_only_the_prefix_in_the_middle_of_a_draft() {
        let mut client = ready_client(22);
        let text = "let x = List::fo + 1";
        let start = text.find("List::fo").unwrap() + "List::".len();
        let end = start + "fo".len();
        let cursor = end;
        let mut editor = Editor {
            text: text.into(),
            cursor,
            completion: Some(Completion {
                query: 1,
                cursor,
                text_len: text.len(),
                range: start..end,
                candidates: vec![candidate("fold", true, 3)],
                selected: 0,
                truncated: false,
            }),
            ..Editor::default()
        };
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: start..end,
                    candidates: vec![candidate("fold", true, 3)],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        assert!(editor.completion.is_none());
        let edit = editor.edit.as_ref().expect("auto-accepted edit");
        assert_eq!(edit.range, start..end);
        assert_eq!(edit.text, "fold");
        assert!(!edit.history);
        let frame = client.next_write().unwrap().expect("outgoing edit frame");
        assert_eq!(
            frame[3], 2,
            "acceptance must send Edit, not Enter or Submit"
        );
        editor
            .event(&mut client, Event::Draft(Change::Applied), 80, &mut out)
            .unwrap();
        assert_eq!(editor.text, "let x = List::fold + 1");
        assert_eq!(editor.cursor, end + 2);
        assert!(editor.history.is_empty());
        assert!(editor.edit.is_none());
    }

    #[test]
    fn qualified_empty_range_inserts_the_export_at_the_cursor() {
        let mut client = ready_client(23);
        let text = "let x = List:: + 1";
        let cursor = text.find("List::").unwrap() + "List::".len();
        let mut editor = Editor {
            text: text.into(),
            cursor,
            completion: Some(Completion {
                query: 1,
                cursor,
                text_len: text.len(),
                range: cursor..cursor,
                candidates: vec![candidate("map", true, 2)],
                selected: 0,
                truncated: false,
            }),
            ..Editor::default()
        };
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: cursor..cursor,
                    candidates: vec![candidate("map", true, 2)],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        assert!(editor.completion.is_none());
        let edit = editor.edit.as_ref().expect("auto-accepted edit");
        assert_eq!(edit.range, cursor..cursor);
        assert_eq!(edit.text, "map");
        editor
            .event(&mut client, Event::Draft(Change::Applied), 80, &mut out)
            .unwrap();
        assert_eq!(editor.text, "let x = List::map + 1");
        assert_eq!(editor.cursor, cursor + "map".len());
    }

    #[test]
    fn qualified_module_prefix_acceptance_preserves_the_member_suffix() {
        let mut client = ready_client(25);
        let text = "let x = Li::map + 1";
        let start = text.find("Li::").unwrap();
        let end = start + "Li".len();
        let cursor = end;
        let mut editor = Editor {
            text: text.into(),
            cursor,
            completion: Some(Completion {
                query: 1,
                cursor,
                text_len: text.len(),
                range: start..end,
                candidates: vec![candidate("List", false, 0)],
                selected: 0,
                truncated: false,
            }),
            ..Editor::default()
        };
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: start..end,
                    candidates: vec![candidate("List", false, 0)],
                    truncated: false,
                },
                80,
                &mut out,
            )
            .unwrap();
        assert!(editor.completion.is_none());
        let edit = editor.edit.as_ref().expect("auto-accepted edit");
        assert_eq!(edit.range, start..end);
        assert_eq!(edit.text, "List");
        editor
            .event(&mut client, Event::Draft(Change::Applied), 80, &mut out)
            .unwrap();
        assert_eq!(editor.text, "let x = List::map + 1");
        assert_eq!(editor.cursor, start + "List".len());
        assert!(editor.history.is_empty());
    }

    #[test]
    fn qualified_truncated_singleton_does_not_auto_accept() {
        let mut client = ready_client(24);
        let text = "let x = List::ma + 1";
        let start = text.find("List::ma").unwrap() + "List::".len();
        let end = start + "ma".len();
        let cursor = end;
        let mut editor = Editor {
            text: text.into(),
            cursor,
            completion: Some(Completion {
                query: 1,
                cursor,
                text_len: text.len(),
                range: start..end,
                candidates: vec![candidate("many", true, 1)],
                selected: 0,
                truncated: false,
            }),
            ..Editor::default()
        };
        let mut out = String::new();
        editor
            .event(
                &mut client,
                Event::Candidates {
                    query: 1,
                    range: start..end,
                    candidates: vec![candidate("many", true, 1)],
                    truncated: true,
                },
                80,
                &mut out,
            )
            .unwrap();
        assert!(editor.completion.is_some());
        assert!(editor.completion.as_ref().unwrap().truncated);
        assert!(editor.edit.is_none());
        editor.key(&mut client, Key::Enter).unwrap();
        assert!(editor.completion.is_none());
        let edit = editor.edit.as_ref().expect("accepted edit");
        assert_eq!(edit.range, start..end);
        assert_eq!(edit.text, "many");
        let frame = client.next_write().unwrap().expect("outgoing edit frame");
        assert_eq!(
            frame[3], 2,
            "acceptance must send Edit, not Enter or Submit"
        );
        editor
            .event(&mut client, Event::Draft(Change::Applied), 80, &mut out)
            .unwrap();
        assert_eq!(editor.text, "let x = List::many + 1");
        assert_eq!(editor.cursor, start + "many".len());
        assert!(editor.history.is_empty());
    }
}
