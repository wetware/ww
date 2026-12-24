//! Shared Unicode display geometry and source-text escaping conventions.
//! Byte spans remain UTF-8 half-open ranges; display columns use extended
//! grapheme clusters, Unicode width and four-column tab stops from the
//! logical source-line origin.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Tab stops use fixed four-column advances.
pub const TAB_WIDTH: usize = 4;

/// Columns advanced by a tab starting at `column`.
pub fn tab_advance(column: usize) -> usize {
    TAB_WIDTH - (column % TAB_WIDTH)
}

/// Display columns occupied by one extended grapheme cluster. Tabs expand
/// to the next stop; combining marks and emoji clusters stay atomic.
pub fn grapheme_width(grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        tab_advance(column)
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

/// ASCII escape spelling shared with diagnostic rendering.
pub fn escape_char(ch: char) -> String {
    match ch {
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '\0' => "\\0".into(),
        other => format!("\\u{{{:x}}}", other as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_vectors_match_diagnostic_geometry() {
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
}
