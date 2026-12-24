//! Native display mirror. Apply an edit only after the Cell accepts it.
use super::{keys::Key, protocol};
use anyhow::{ensure, Context, Result};
use glia_shell::{
    transport::{Action, Change, Client, Event},
    Mode, Outcome,
};
use std::fmt::Write;
use std::ops::Range;
use unicode_segmentation::GraphemeCursor;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, PartialEq, Eq)]
enum EofPlan {
    Close,
    Delete(Range<usize>),
    Noop,
}

#[derive(Default)]
pub(super) struct Editor {
    text: String,
    cursor: usize,
    history: Option<usize>,
    edit: Option<(Range<usize>, String)>,
    recall: Option<usize>,
    pending: bool,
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
            Key::Backspace => (self.backspace_range(), empty),
            Key::Delete => (self.delete_range(), empty),
            Key::Eof => {
                if let EofPlan::Delete(range) = self.eof_plan() {
                    (range, empty)
                } else {
                    self.edit = Some((at..at, empty));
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
                result(output, &display.text, display.truncated);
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

    // One horizontal viewport by display columns. Preserve grapheme clusters,
    // escape controls, and never split source bytes at an edit offset.
    pub(super) fn draw(&self, mode: Mode, columns: usize, output: &mut String) {
        self.draw_styled(mode, columns, crate::color_allowed(), output);
    }

    fn draw_styled(&self, mode: Mode, columns: usize, style: bool, output: &mut String) {
        let columns = columns.max(8);
        let cue = (mode == Mode::Multiline).then(|| submit_cue(columns));
        let width = cue.map_or(columns - 3, |(_, length, _, gap)| {
            (columns - 1 - length).saturating_sub(gap + 2).max(1)
        });
        let view = viewport(&self.text, self.cursor, width);
        output.push_str("\r\x1b[2K");
        output.push_str(if mode == Mode::Multiline && !self.text.is_empty() {
            "  "
        } else {
            "# "
        });
        output.push_str(&view.left);
        output.push_str(&view.right);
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
    }
}

struct Viewport {
    left: String,
    right: String,
    left_width: usize,
    right_width: usize,
}

fn viewport(text: &str, cursor: usize, width: usize) -> Viewport {
    let cursor = text.floor_char_boundary(cursor.min(text.len()));
    let max_segments = width.max(1).saturating_mul(2).max(64);
    let mut ranges = Vec::new();
    let mut left_width = 0;
    let mut at = cursor;
    while at > 0 && left_width < width && ranges.len() < max_segments {
        let start = previous_boundary(text, at);
        if start == at {
            break;
        }
        let grapheme = &text[start..at];
        let grapheme_width = display_width(grapheme);
        if left_width.saturating_add(grapheme_width) > width {
            break;
        }
        left_width += grapheme_width;
        ranges.push(start..at);
        at = start;
    }
    let mut left = String::new();
    for range in ranges.iter().rev() {
        write_grapheme(&mut left, &text[range.clone()]);
    }

    let budget = width - left_width;
    let mut right = String::new();
    let mut right_width = 0;
    let mut at = cursor;
    let mut segments = 0;
    while at < text.len() && right_width < budget && segments < max_segments {
        let end = next_boundary(text, at);
        if end == at {
            break;
        }
        let grapheme = &text[at..end];
        let grapheme_width = display_width(grapheme);
        if right_width.saturating_add(grapheme_width) > budget {
            break;
        }
        write_grapheme(&mut right, grapheme);
        right_width += grapheme_width;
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

fn printable(ch: char) -> bool {
    !ch.is_control()
        && !matches!(
            ch,
            '\u{2028}'
                | '\u{2029}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{061c}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

fn display_width(grapheme: &str) -> usize {
    if grapheme.chars().all(printable) {
        UnicodeWidthStr::width(grapheme)
    } else {
        grapheme
            .chars()
            .map(|ch| {
                if (' '..='~').contains(&ch) {
                    1
                } else {
                    ch.escape_default().count()
                }
            })
            .sum()
    }
}

fn write_grapheme(out: &mut String, grapheme: &str) {
    if grapheme.chars().all(printable) {
        out.push_str(grapheme);
    } else {
        for ch in grapheme.chars() {
            if (' '..='~').contains(&ch) {
                out.push(ch);
            } else {
                for escaped in ch.escape_default() {
                    out.push(escaped);
                }
            }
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

fn result(out: &mut String, text: &str, truncated: bool) {
    if text.contains('\n') {
        multiline(out, text, truncated);
    } else {
        line(out, text, truncated);
    }
}

fn multiline(out: &mut String, text: &str, truncated: bool) {
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\r\n"),
            ch if printable(ch) => out.push(ch),
            _ => out.push(char::REPLACEMENT_CHARACTER),
        }
    }
    if truncated && !text.contains("[diagnostic output truncated]") && !text.contains("[truncated]")
    {
        out.push_str("[truncated]\r\n");
    }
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
    fn multiline_result_preserves_layout_with_one_truncation_marker() {
        let brief = "error: this name is not defined in this scope\n  --> source revision 1, line 1, column 14\n   |\n 1 | let square = x * x\n   |              ^\n  = help: Check the spelling, or define the name before using it.\n";
        let mut out = String::new();
        result(&mut out, brief, false);
        assert_eq!(out, brief.replace('\n', "\r\n"));
        assert!(!out.contains(" [truncated]"));

        let mut truncated = String::new();
        result(
            &mut truncated,
            "error: long\n\n[diagnostic output truncated]\n",
            true,
        );
        assert_eq!(
            truncated,
            "error: long\r\n\r\n[diagnostic output truncated]\r\n"
        );
        assert_eq!(truncated.matches("truncated").count(), 1);

        let mut legacy = String::new();
        result(&mut legacy, "result", true);
        assert_eq!(legacy, "result [truncated]\r\n");

        let mut controls = String::new();
        result(
            &mut controls,
            "error: a\u{202e}b\u{feff}c\n  = help: x\n",
            false,
        );
        assert!(!controls.contains('\u{202e}'));
        assert!(!controls.contains('\u{feff}'));
        assert!(controls.contains("a\u{fffd}b\u{fffd}c\r\n"));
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
}
