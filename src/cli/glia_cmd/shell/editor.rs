//! Native display mirror. Apply an edit only after the Cell accepts it.
use super::{keys::Key, protocol};
use anyhow::{ensure, Context, Result};
use glia_shell::{
    transport::{Action, Change, Client, Event},
    Mode, Outcome,
};
use std::fmt::Write;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Editor {
    text: String,
    cursor: usize,
    history: Option<usize>,
    edit: Option<(Range<usize>, String)>,
    recall: Option<usize>,
    pending: bool,
}

impl Editor {
    fn left(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at)
    }

    fn right(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8)
    }

    pub(super) fn key(&mut self, client: &mut Client, key: Key) -> Result<()> {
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
            Key::Older | Key::Newer => {
                let index = if key == Key::Older {
                    self.history.map_or(0, |i| i + 1)
                } else if let Some(i) = self.history.and_then(|i| i.checked_sub(1)) {
                    i
                } else {
                    return Ok(());
                };
                self.recall = Some(index);
                return protocol(client.request(Action::Recall(index)));
            }
            Key::Insert(s) | Key::Paste(s) => (at..at, s),
            Key::Clear => (0..self.text.len(), empty),
            Key::Backspace => (self.left()..at, empty),
            Key::Delete => (at..self.right(), empty),
            Key::Eof => {
                self.edit = Some((at..self.right(), empty));
                return protocol(client.request(Action::Eof(at)));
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
        self.edit = Some((range, text));
        Ok(())
    }

    /// The output queue holds only one action's display. Sanitize all text
    /// that came from a Process, including history, before writing to a TTY.
    pub(super) fn event(
        &mut self,
        client: &mut Client,
        event: Event,
        output: &mut String,
    ) -> Result<()> {
        match event {
            Event::Ready => {}
            Event::Draft(Change::Applied) => {
                let (range, text) = self.edit.take().context("unexpected edit acknowledgment")?;
                self.cursor = range.start + text.len();
                self.text.replace_range(range, &text);
                self.history = None;
            }
            Event::Draft(Change::InsertNewline) => {
                self.text.insert(self.cursor, '\n');
                self.cursor += 1;
            }
            Event::Draft(Change::Cleared) => {
                *self = Self::default();
                output.push_str("\r\n");
            }
            Event::Draft(Change::Explicit) => {}
            Event::Recalled(text) => {
                self.cursor = text.len();
                self.text = text;
                self.history = self.recall.take();
            }
            Event::Discarded => {
                *self = Self::default();
                // Repeated Ctrl-C bypasses the normal one-action display
                // backpressure. Retain at most one pending discard marker.
                if !output.ends_with("^C\r\n") {
                    output.push_str("^C\r\n");
                }
            }
            Event::Error { span, message } => {
                self.edit = None;
                self.recall = None;
                write!(output, "\r\nbytes {}..{}: ", span.start, span.end)?;
                line(output, &message, false);
            }
            Event::Pending(_) => {
                self.pending = true;
                output.push_str("\r\n");
            }
            Event::Cancelling(_) => {}
            Event::Finished(_, outcome) => {
                let display = client.take_display().context("missing shell result")?;
                ensure!(self.pending, "unexpected shell result");
                line(output, &display.text, display.truncated);
                if outcome == Outcome::Rejected {
                    self.pending = false;
                } else {
                    *self = Self::default();
                }
            }
            Event::Closed => output.push_str("\r\n"),
        }
        Ok(())
    }

    // One horizontal viewport, including escaped line breaks. Never send
    // opaque control characters or split a UTF-8 scalar at an edit offset.
    pub(super) fn draw(&self, mode: Mode, columns: usize, output: &mut String) {
        self.draw_styled(mode, columns, crate::color_allowed(), output);
    }

    fn draw_styled(&self, mode: Mode, columns: usize, style: bool, output: &mut String) {
        let columns = columns.max(8);
        let cue = (mode == Mode::Multiline).then(|| submit_cue(columns));
        let width = cue.map_or(columns - 3, |(_, length, _, gap)| {
            (columns - 1 - length).saturating_sub(gap + 2).max(1)
        });
        let start = self
            .text
            .floor_char_boundary(self.cursor.saturating_sub(width));
        let left = visible(&self.text[start..self.cursor]);
        let left = &left[left.len().saturating_sub(width)..];
        let end = self
            .text
            .floor_char_boundary(self.text.len().min(self.cursor + width));
        let right = visible(&self.text[self.cursor..end]);
        let right = &right[..right.len().min(width - left.len())];
        output.push_str("\r\x1b[2K");
        output.push_str(if mode == Mode::Multiline && !self.text.is_empty() {
            "  "
        } else {
            "# "
        });
        output.push_str(left);
        output.push_str(right);
        if let Some((text, length, start, _)) = cue {
            let cursor = 2 + left.len();
            let used = cursor + right.len();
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
        } else if !right.is_empty() {
            write!(output, "\x1b[{}D", right.len()).unwrap();
        }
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

fn visible(text: &str) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        match ch {
            ' '..='~' => result.push(ch),
            _ => result.extend(ch.escape_default()),
        }
    }
    result
}

fn line(out: &mut String, text: &str, truncated: bool) {
    for ch in text.chars() {
        out.push(
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                char::REPLACEMENT_CHARACTER
            } else {
                ch
            },
        );
    }
    if truncated {
        out.push_str(" [truncated]");
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn displayed(output: &str) -> (String, Option<usize>) {
        let output = output.strip_prefix("\r\x1b[2K").unwrap();
        let (line, back) = match output.rfind("\x1b[") {
            Some(at) if output[at..].ends_with('D') => {
                let count = output[at + 2..output.len() - 1].parse().unwrap();
                (&output[..at], Some(count))
            }
            _ => (output, None),
        };
        (line.replace("\x1b[2m", "").replace("\x1b[22m", ""), back)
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
}
