//! Shared Unicode display geometry and terminal-safe text escaping.
//!
//! Byte spans remain UTF-8 half-open ranges; display columns use extended
//! grapheme clusters, Unicode width and four-column tab stops from the
//! logical source-line origin. Diagnostic rendering, lexer observations and
//! native shell presentation all use this single implementation.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Tab stops use fixed four-column advances.
pub const TAB_WIDTH: usize = 4;

/// Columns advanced by a tab starting at `column`.
pub fn tab_advance(column: usize) -> usize {
    TAB_WIDTH - (column % TAB_WIDTH)
}

fn scalar_width(ch: char) -> usize {
    let mut buffer = [0u8; 4];
    UnicodeWidthStr::width(ch.encode_utf8(&mut buffer))
}

/// Characters escaped before terminal display.
pub fn is_escaped(ch: char) -> bool {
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

/// ASCII escape spelling shared with diagnostic rendering and shell display.
pub fn escape_char(ch: char) -> String {
    match ch {
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '\0' => "\\0".into(),
        other => format!("\\u{{{:x}}}", other as u32),
    }
}

/// Display columns occupied by one extended grapheme cluster after escaping.
/// Tabs expand to the next stop; controls and bidi/BOM controls use their
/// ASCII escape widths; combining marks and emoji clusters stay atomic.
pub fn grapheme_width(grapheme: &str, column: usize) -> usize {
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
        UnicodeWidthStr::width(grapheme)
    }
}

/// Display columns occupied by text starting at column zero.
pub fn text_width(text: &str) -> usize {
    let mut column = 0;
    for grapheme in text.graphemes(true) {
        column += grapheme_width(grapheme, column);
    }
    column
}

/// Write one grapheme using shared tab and escaping geometry. Returns the
/// display width written.
pub fn write_grapheme(out: &mut String, grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        let width = tab_advance(column);
        for _ in 0..width {
            out.push(' ');
        }
        return width;
    }
    if grapheme.chars().any(is_escaped) {
        let mut width = 0;
        for ch in grapheme.chars() {
            if is_escaped(ch) {
                let escaped = escape_char(ch);
                width += escaped.chars().count();
                out.push_str(&escaped);
            } else {
                width += scalar_width(ch);
                out.push(ch);
            }
        }
        return width;
    }
    out.push_str(grapheme);
    UnicodeWidthStr::width(grapheme)
}

/// Display column of byte offset within its logical source line, starting at
/// column zero independent of prompt width or horizontal scrolling.
pub fn source_column(text: &str, offset: usize) -> usize {
    let offset = text.floor_char_boundary(offset.min(text.len()));
    let start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let mut column = 0;
    for grapheme in text[start..offset].graphemes(true) {
        column += grapheme_width(grapheme, column);
    }
    column
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_vectors_cover_tabs_unicode_and_escapes() {
        assert_eq!(text_width("a"), 1);
        assert_eq!(text_width("界"), 2);
        assert_eq!(text_width("e\u{301}"), 1);
        assert_eq!(text_width("😀"), 2);
        assert_eq!(text_width("👍🏽"), 2);
        assert_eq!(text_width("🇺🇳"), 2);
        assert_eq!(text_width("a\tb"), 5);
        assert_eq!(text_width("ab\tc"), 5);
        assert_eq!(text_width("abcd\tc"), 9);
        assert_eq!(text_width("👩\u{200d}👩\u{200d}👧\u{200d}👦"), 2);
        assert_eq!(text_width("a\u{202e}b"), 10);
        assert_eq!(text_width("a\u{feff}b"), 10);
        assert_eq!(tab_advance(0), 4);
        assert_eq!(tab_advance(1), 3);
        assert_eq!(tab_advance(4), 4);
        assert_eq!(escape_char('\n'), "\\n");
        assert_eq!(escape_char('\0'), "\\0");
        assert_eq!(escape_char('\u{202e}'), "\\u{202e}");
        assert_eq!(escape_char('\u{feff}'), "\\u{feff}");
        assert!(is_escaped('\u{061c}'));
        assert!(is_escaped('\u{2066}'));
        assert!(!is_escaped('界'));
    }

    #[test]
    fn write_grapheme_matches_width_and_source_columns() {
        for (source, expected) in [
            ("a\tb", "a   b"),
            ("ab\tc", "ab  c"),
            ("abcd\tc", "abcd    c"),
            ("a\u{202e}b", "a\\u{202e}b"),
            ("a\u{feff}b", "a\\u{feff}b"),
            ("界\t😀e\u{301}x", "界  😀e\u{301}x"),
        ] {
            let mut written = String::new();
            let mut column = 0;
            for grapheme in source.graphemes(true) {
                let width = write_grapheme(&mut written, grapheme, column);
                assert_eq!(width, grapheme_width(grapheme, column));
                column += width;
            }
            assert_eq!(written, expected, "{source:?}");
            assert_eq!(column, text_width(source));
        }
        assert_eq!(source_column("let\tx", 4), 4);
        assert_eq!(source_column("ab\ncd\te", 7), 5);
    }
}
