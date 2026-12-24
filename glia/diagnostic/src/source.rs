//! Bound source lookup, validation and excerpt preparation.
//!
//! Byte spans remain exact. Header line and column stay in Unicode scalar
//! values, matching parser diagnostics. Excerpt display columns use extended
//! grapheme clusters and Unicode display width.
use crate::geometry::{grapheme_width, tab_advance};
use crate::{Limits, Source};
use glia_frontend::types::Origin;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) struct ScanBudget {
    remaining: usize,
}

impl ScanBudget {
    pub(crate) fn new(limit: usize) -> Self {
        Self { remaining: limit }
    }

    fn charge(&mut self, bytes: usize) -> bool {
        if bytes > self.remaining {
            self.remaining = 0;
            false
        } else {
            self.remaining -= bytes;
            true
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceStatus {
    Available,
    Unavailable,
    RevisionMismatch,
    InvalidSpan,
    SourceTooLarge,
    ScanLimit,
}

impl SourceStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::RevisionMismatch => "revision_mismatch",
            Self::InvalidSpan => "invalid_span",
            Self::SourceTooLarge => "source_too_large",
            Self::ScanLimit => "scan_limit",
        }
    }

    fn human_suffix(self) -> Option<&'static str> {
        match self {
            Self::Available => None,
            Self::Unavailable => Some("source unavailable"),
            Self::RevisionMismatch => Some("source revision mismatch"),
            Self::InvalidSpan => Some("recorded byte span invalid"),
            Self::SourceTooLarge => Some("source exceeds scan limit"),
            Self::ScanLimit => Some("source scan budget exhausted"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExcerptLine {
    pub(crate) line: usize,
    /// Display-normalized text: tabs expand, controls escape and grapheme
    /// clusters remain whole.
    pub(crate) text: String,
    /// Zero-based display column of the first highlighted cell.
    pub(crate) highlight_start: usize,
    /// Exclusive display column of the last highlighted cell.
    pub(crate) highlight_end: usize,
    /// The line was clipped horizontally to the column bound.
    pub(crate) clipped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SpanPrepared {
    pub(crate) revision: u32,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) source: SourceStatus,
    pub(crate) line: Option<usize>,
    pub(crate) column: Option<usize>,
    pub(crate) excerpt: Vec<ExcerptLine>,
    pub(crate) excerpt_truncated: bool,
}

impl SpanPrepared {
    pub(crate) fn human_suffix(&self) -> Option<&'static str> {
        self.source.human_suffix()
    }
}

pub(crate) fn prepare_span(
    origin: Origin,
    stored: Option<(usize, usize)>,
    sources: &[Source<'_>],
    limits: &Limits,
    scan: &mut ScanBudget,
) -> SpanPrepared {
    let revision = origin.source;
    let start = origin.span.start;
    let end = origin.span.end;
    let mut prepared = SpanPrepared {
        revision,
        start,
        end,
        source: SourceStatus::Unavailable,
        line: stored.map(|v| v.0),
        column: stored.map(|v| v.1),
        excerpt: Vec::new(),
        excerpt_truncated: false,
    };
    let Some(source) = sources.iter().find(|s| s.revision == revision) else {
        prepared.source = if sources.is_empty() {
            SourceStatus::Unavailable
        } else {
            SourceStatus::RevisionMismatch
        };
        return prepared;
    };
    if source.text.len() > limits.max_source_bytes {
        prepared.source = SourceStatus::SourceTooLarge;
        return prepared;
    }
    if start > end
        || end > source.text.len()
        || !source.text.is_char_boundary(start)
        || !source.text.is_char_boundary(end)
    {
        prepared.source = SourceStatus::InvalidSpan;
        return prepared;
    }
    let Some((line, column, line_start)) = locate(source.text, start, scan) else {
        prepared.source = SourceStatus::ScanLimit;
        return prepared;
    };
    prepared.line = Some(line);
    prepared.column = Some(column);
    let Some((excerpt, excerpt_truncated)) =
        excerpt_lines(source.text, start..end, line, line_start, limits, scan)
    else {
        prepared.source = SourceStatus::ScanLimit;
        return prepared;
    };
    prepared.source = SourceStatus::Available;
    prepared.excerpt = excerpt;
    prepared.excerpt_truncated = excerpt_truncated;
    prepared
}

/// Scan to `offset` once, returning one-based line and column in Unicode
/// scalar values, plus the byte start of that line.
fn locate(text: &str, offset: usize, scan: &mut ScanBudget) -> Option<(usize, usize, usize)> {
    let bytes = text.as_bytes();
    let mut line = 1usize;
    let mut column = 1usize;
    let mut line_start = 0usize;
    for (i, &byte) in bytes[..offset].iter().enumerate() {
        if !scan.charge(1) {
            return None;
        }
        if byte == b'\n' {
            line += 1;
            column = 1;
            line_start = i + 1;
        } else if byte & 0xC0 != 0x80 {
            column += 1;
        }
    }
    Some((line, column, line_start))
}

fn excerpt_lines(
    text: &str,
    span: std::ops::Range<usize>,
    first_line: usize,
    first_start: usize,
    limits: &Limits,
    scan: &mut ScanBudget,
) -> Option<(Vec<ExcerptLine>, bool)> {
    let max_lines = limits.max_excerpt_lines.max(1);
    let max_columns = limits.max_excerpt_columns.max(8);
    let mut lines = Vec::new();
    let mut line = first_line;
    let mut line_start = first_start;
    let mut excerpt_truncated = false;
    loop {
        let (content_end, next_start) = line_bounds(text, line_start, scan)?;
        let mut hl_start = span.start.max(line_start).min(content_end);
        let mut hl_end = span.end.min(content_end);
        if span.start == span.end {
            hl_start = span.start.clamp(line_start, content_end);
            hl_end = hl_start;
        } else if hl_end < hl_start {
            hl_end = hl_start;
        }
        lines.push(excerpt_line(
            text,
            line,
            line_start,
            content_end,
            hl_start..hl_end,
            max_columns,
            scan,
        )?);
        if next_start >= text.len() {
            break;
        }
        if span.end > next_start {
            if lines.len() >= max_lines {
                excerpt_truncated = true;
                break;
            }
            line += 1;
            line_start = next_start;
            continue;
        }
        break;
    }
    Some((lines, excerpt_truncated))
}

/// Return `(content_end, next_line_start)`. A trailing CR before LF is a line
/// terminator and is not part of the excerpt.
fn line_bounds(text: &str, line_start: usize, scan: &mut ScanBudget) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut newline = None;
    for (i, &byte) in bytes[line_start..].iter().enumerate() {
        if !scan.charge(1) {
            return None;
        }
        if byte == b'\n' {
            newline = Some(line_start + i);
            break;
        }
    }
    let (mut content_end, next_start) = match newline {
        Some(pos) => (pos, pos + 1),
        None => (text.len(), text.len()),
    };
    if content_end > line_start && bytes[content_end - 1] == b'\r' {
        content_end -= 1;
    }
    Some((content_end, next_start))
}

fn excerpt_line(
    text: &str,
    line: usize,
    line_start: usize,
    content_end: usize,
    highlight: std::ops::Range<usize>,
    max_columns: usize,
    scan: &mut ScanBudget,
) -> Option<ExcerptLine> {
    let hl_start = highlight.start;
    let hl_end = highlight.end;
    let slice = &text[line_start..content_end];
    if !scan.charge(slice.len()) {
        return None;
    }
    let mut column = 0usize;
    let mut hl_start_column = None;
    let mut hl_end_column = None;
    let mut point_column = None;
    let mut offset = 0usize;
    for grapheme in slice.graphemes(true) {
        let absolute = line_start + offset;
        let absolute_end = absolute + grapheme.len();
        let width = unit_width(grapheme, column);
        if hl_start == hl_end {
            if hl_start >= absolute && hl_start < absolute_end {
                point_column.get_or_insert(column);
            }
        } else if absolute < hl_end && absolute_end > hl_start {
            let start = column;
            let end = column + width;
            hl_start_column = Some(hl_start_column.map_or(start, |v: usize| v.min(start)));
            hl_end_column = Some(hl_end_column.map_or(end, |v: usize| v.max(end)));
        }
        column += width;
        offset += grapheme.len();
    }
    if hl_start == hl_end {
        let point = point_column.unwrap_or(column);
        hl_start_column = Some(point);
        hl_end_column = Some(point);
    }
    let hl_start_column = hl_start_column.unwrap_or(0);
    let hl_end_column = hl_end_column.unwrap_or(hl_start_column);
    let total = column;

    let (window_start, window_end, prefix, suffix) = if total <= max_columns {
        (0, total, false, false)
    } else {
        let available = max_columns.saturating_sub(6).max(1);
        let mut target = hl_start_column.saturating_sub(available / 3);
        if target + available >= total {
            target = total.saturating_sub(available);
        }
        if !scan.charge(slice.len()) {
            return None;
        }
        let mut aligned_start = None;
        let mut aligned_end = None;
        let mut col = 0usize;
        for grapheme in slice.graphemes(true) {
            let width = unit_width(grapheme, col);
            let start = col;
            let end = col + width;
            if aligned_start.is_none() {
                if end > target || start >= target {
                    aligned_start = Some(start);
                    aligned_end = Some(end);
                    if end > start + available {
                        break;
                    }
                }
            } else if let Some(first) = aligned_start {
                if end <= first + available {
                    aligned_end = Some(end);
                } else {
                    break;
                }
            }
            col = end;
        }
        let start = aligned_start.unwrap_or(0);
        let end = aligned_end.unwrap_or(start).max(start);
        (start, end, start > 0, end < total)
    };
    let prefix_width = if prefix { 3 } else { 0 };
    let suffix_width = if suffix { 3 } else { 0 };

    if !scan.charge(slice.len()) {
        return None;
    }
    let mut body = String::new();
    let mut source_column = 0usize;
    let mut body_width = 0usize;
    for grapheme in slice.graphemes(true) {
        let width = unit_width(grapheme, source_column);
        let start = source_column;
        let end = source_column + width;
        let included = if width == 0 {
            start >= window_start && start < window_end
        } else {
            start >= window_start && end <= window_end
        };
        if included {
            let written = render_grapheme(&mut body, grapheme, source_column);
            body_width += written;
        }
        source_column = end;
    }
    let mut rendered = String::with_capacity(prefix_width + body.len() + suffix_width);
    if prefix {
        rendered.push_str("...");
    }
    rendered.push_str(&body);
    if suffix {
        rendered.push_str("...");
    }
    let visible_end = prefix_width + body_width;
    let start = hl_start_column
        .saturating_sub(window_start)
        .min(body_width)
        .saturating_add(prefix_width);
    let end = hl_end_column
        .saturating_sub(window_start)
        .min(body_width)
        .saturating_add(prefix_width);
    let start = start.min(visible_end);
    let end = end.max(start);
    let highlight_end = if end == start { start + 1 } else { end };
    Some(ExcerptLine {
        line,
        text: rendered,
        highlight_start: start,
        highlight_end,
        clipped: prefix || suffix,
    })
}

/// Width of one grapheme after diagnostic control escaping.
fn unit_width(grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        tab_advance(column)
    } else if grapheme.chars().any(is_escaped) {
        grapheme
            .chars()
            .map(|ch| {
                if is_escaped(ch) {
                    escape_char(ch).chars().count()
                } else {
                    scalar_width(ch)
                }
            })
            .sum()
    } else {
        grapheme_width(grapheme, column)
    }
}

fn render_grapheme(body: &mut String, grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        let width = tab_advance(column);
        for _ in 0..width {
            body.push(' ');
        }
        return width;
    }
    if grapheme.chars().any(is_escaped) {
        let mut width = 0;
        for ch in grapheme.chars() {
            if is_escaped(ch) {
                let escaped = escape_char(ch);
                width += escaped.chars().count();
                body.push_str(&escaped);
            } else {
                width += scalar_width(ch);
                body.push(ch);
            }
        }
        return width;
    }
    body.push_str(grapheme);
    grapheme_width(grapheme, column)
}

fn scalar_width(ch: char) -> usize {
    let mut buffer = [0u8; 4];
    UnicodeWidthStr::width(ch.encode_utf8(&mut buffer))
}

pub(crate) fn is_escaped(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

pub(crate) fn escape_char(ch: char) -> String {
    match ch {
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '\0' => "\\0".into(),
        other => format!("\\u{{{:x}}}", other as u32),
    }
}
