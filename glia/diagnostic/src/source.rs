//! Bound source lookup, validation and excerpt preparation.
use crate::{Limits, Source};
use glia_frontend::types::Origin;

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
    /// Display-normalized text: tabs expand, controls escape and combining
    /// marks remain attached to their base scalar.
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
    for (index, ch) in slice.char_indices() {
        let absolute = line_start + index;
        let width = scalar_width(ch, column);
        if hl_start == hl_end {
            if absolute == hl_start {
                point_column = Some(column);
            }
        } else {
            let absolute_end = absolute + ch.len_utf8();
            if absolute < hl_end && absolute_end > hl_start {
                let start = column;
                let end = column + width;
                hl_start_column = Some(hl_start_column.map_or(start, |v: usize| v.min(start)));
                hl_end_column = Some(hl_end_column.map_or(end, |v: usize| v.max(end)));
            }
        }
        column += width;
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
        let mut start = hl_start_column.saturating_sub(available / 3);
        if start + available >= total {
            start = total.saturating_sub(available);
        }
        let end = (start + available).min(total);
        (start, end, start > 0, end < total)
    };
    let prefix_width = if prefix { 3 } else { 0 };
    let suffix_width = if suffix { 3 } else { 0 };

    if !scan.charge(slice.len()) {
        return None;
    }
    let mut body = String::new();
    let mut source_column = 0usize;
    let mut emitted_base = false;
    for ch in slice.chars() {
        let (rendered, width) = render_scalar(ch, source_column);
        if width == 0 {
            if emitted_base && source_column >= window_start && source_column <= window_end {
                body.push_str(&rendered);
            }
        } else {
            let overlap_start = window_start.max(source_column);
            let overlap_end = window_end.min(source_column + width);
            if overlap_end > overlap_start {
                let skip = overlap_start - source_column;
                let take = overlap_end - overlap_start;
                for (i, cell) in rendered.chars().enumerate() {
                    if i >= skip && i < skip + take {
                        body.push(cell);
                    }
                }
                emitted_base = true;
            } else {
                emitted_base = false;
            }
            source_column += width;
        }
    }
    let body_width = body
        .chars()
        .map(|c| if is_combining(c) { 0 } else { 1 })
        .sum::<usize>();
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

fn scalar_width(ch: char, column: usize) -> usize {
    if ch == '\t' {
        4 - (column % 4)
    } else if is_combining(ch) {
        0
    } else if is_escaped(ch) {
        escape_char(ch).chars().count()
    } else {
        1
    }
}

/// Render one scalar into terminal-safe display text and its display width.
fn render_scalar(ch: char, column: usize) -> (String, usize) {
    if ch == '\t' {
        let width = 4 - (column % 4);
        return (" ".repeat(width), width);
    }
    if is_combining(ch) {
        return (ch.to_string(), 0);
    }
    if is_escaped(ch) {
        let text = escape_char(ch);
        let width = text.chars().count();
        return (text, width);
    }
    (ch.to_string(), 1)
}

fn is_escaped(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')
}

fn escape_char(ch: char) -> String {
    match ch {
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '\0' => "\\0".into(),
        other => format!("\\u{{{:x}}}", other as u32),
    }
}

/// Combining marks occupy no new display cell. This covers the common mark
/// blocks and variation selectors without a Unicode table dependency.
fn is_combining(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0711
            | 0x0730..=0x074A
            | 0x07A6..=0x07B0
            | 0x07EB..=0x07F3
            | 0x0816..=0x0819
            | 0x081B..=0x0823
            | 0x0825..=0x0827
            | 0x0829..=0x082D
            | 0x0859..=0x085B
            | 0x08D3..=0x08E1
            | 0x08E3..=0x0902
            | 0x093A
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x0981
            | 0x09BC
            | 0x09C1..=0x09C4
            | 0x09CD
            | 0x09E2..=0x09E3
            | 0x09FE
            | 0x0A01..=0x0A02
            | 0x0A3C
            | 0x0A41..=0x0A42
            | 0x0A47..=0x0A48
            | 0x0A4B..=0x0A4D
            | 0x0A51
            | 0x0A70..=0x0A71
            | 0x0A75
            | 0x0A81..=0x0A82
            | 0x0ABC
            | 0x0AC1..=0x0AC5
            | 0x0AC7..=0x0AC8
            | 0x0ACD
            | 0x0AE2..=0x0AE3
            | 0x0AFA..=0x0AFF
            | 0x0B01
            | 0x0B3C
            | 0x0B3F
            | 0x0B41..=0x0B44
            | 0x0B4D
            | 0x0B55..=0x0B56
            | 0x0B62..=0x0B63
            | 0x0B82
            | 0x0BC0
            | 0x0BCD
            | 0x0C00
            | 0x0C04
            | 0x0C3E..=0x0C40
            | 0x0C46..=0x0C48
            | 0x0C4A..=0x0C4D
            | 0x0C55..=0x0C56
            | 0x0C62..=0x0C63
            | 0x0C81
            | 0x0CBC
            | 0x0CBF
            | 0x0CC6
            | 0x0CCC..=0x0CCD
            | 0x0CE2..=0x0CE3
            | 0x0D00..=0x0D01
            | 0x0D3B..=0x0D3C
            | 0x0D41..=0x0D44
            | 0x0D4D
            | 0x0D62..=0x0D63
            | 0x0DCA
            | 0x0DD2..=0x0DD4
            | 0x0DD6
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            | 0x0F18..=0x0F19
            | 0x0F35
            | 0x0F37
            | 0x0F39
            | 0x0F71..=0x0F7E
            | 0x0F80..=0x0F84
            | 0x0F86..=0x0F87
            | 0x0F8D..=0x0F97
            | 0x0F99..=0x0FBC
            | 0x0FC6
            | 0x102D..=0x1030
            | 0x1032..=0x1037
            | 0x1039..=0x103A
            | 0x103D..=0x103E
            | 0x1058..=0x1059
            | 0x105E..=0x1060
            | 0x1071..=0x1074
            | 0x1082
            | 0x1085..=0x1086
            | 0x108D
            | 0x109D
            | 0x135D..=0x135F
            | 0x1712..=0x1714
            | 0x1732..=0x1734
            | 0x1752..=0x1753
            | 0x1772..=0x1773
            | 0x17B4..=0x17B5
            | 0x17B7..=0x17BD
            | 0x17C6
            | 0x17C9..=0x17D3
            | 0x17DD
            | 0x180B..=0x180D
            | 0x1885..=0x1886
            | 0x18A9
            | 0x1920..=0x1922
            | 0x1927..=0x1928
            | 0x1932
            | 0x1939..=0x193B
            | 0x1A17..=0x1A18
            | 0x1A1B
            | 0x1A56
            | 0x1A58..=0x1A5E
            | 0x1A60
            | 0x1A62
            | 0x1A65..=0x1A6C
            | 0x1A73..=0x1A7C
            | 0x1A7F
            | 0x1AB0..=0x1AFF
            | 0x1B00..=0x1B03
            | 0x1B34
            | 0x1B36..=0x1B3A
            | 0x1B3C
            | 0x1B42
            | 0x1B6B..=0x1B73
            | 0x1B80..=0x1B81
            | 0x1BA2..=0x1BA5
            | 0x1BA8..=0x1BA9
            | 0x1BAB..=0x1BAD
            | 0x1BE6
            | 0x1BE8..=0x1BE9
            | 0x1BED
            | 0x1BEF..=0x1BF1
            | 0x1C2C..=0x1C33
            | 0x1C36..=0x1C37
            | 0x1CD0..=0x1CD2
            | 0x1CD4..=0x1CE0
            | 0x1CE2..=0x1CE8
            | 0x1CED
            | 0x1CF4
            | 0x1CF8..=0x1CF9
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20F0
            | 0x2CEF..=0x2CF1
            | 0x2D7F
            | 0x2DE0..=0x2DFF
            | 0x302A..=0x302D
            | 0x3099..=0x309A
            | 0xA66F
            | 0xA674..=0xA67D
            | 0xA69E..=0xA69F
            | 0xA6F0..=0xA6F1
            | 0xA802
            | 0xA806
            | 0xA80B
            | 0xA825..=0xA826
            | 0xA8C4..=0xA8C5
            | 0xA8E0..=0xA8F1
            | 0xA926..=0xA92D
            | 0xA947..=0xA951
            | 0xA980..=0xA982
            | 0xA9B3
            | 0xA9B6..=0xA9B9
            | 0xA9BC..=0xA9BD
            | 0xA9E5
            | 0xAA29..=0xAA2E
            | 0xAA31..=0xAA32
            | 0xAA35..=0xAA36
            | 0xAA43
            | 0xAA4C
            | 0xAA7C
            | 0xAAB0
            | 0xAAB2..=0xAAB4
            | 0xAAB7..=0xAAB8
            | 0xAABE..=0xAABF
            | 0xAAC1
            | 0xAAEC..=0xAAED
            | 0xAAF6
            | 0xABE5
            | 0xABE8
            | 0xABED
            | 0xFB1E
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x101FD
            | 0x102E0
            | 0x10376..=0x1037A
            | 0x10A01..=0x10A03
            | 0x10A05..=0x10A06
            | 0x10A0C..=0x10A0F
            | 0x10A38..=0x10A3A
            | 0x10A3F
            | 0x10AE5..=0x10AE6
            | 0x1D167..=0x1D169
            | 0x1D17B..=0x1D182
            | 0x1D185..=0x1D18B
            | 0x1D1AA..=0x1D1AD
            | 0x1D242..=0x1D244
            | 0xE0100..=0xE01EF
    )
}
