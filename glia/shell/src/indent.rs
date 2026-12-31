//! Deterministic continuation indentation shared by the Cell and its clients.
use glia_lex::next;

const UNIT: &str = "  ";

fn dedent(indent: &mut String, unit: &str) {
    if unit == "\t" {
        if indent.ends_with('\t') {
            indent.pop();
        }
    } else if indent.ends_with(UNIT) {
        indent.truncate(indent.len() - UNIT.len());
    } else if indent.ends_with(' ') {
        indent.pop();
    }
}

/// Return the exact text inserted by a continuation newline at `at`: a
/// newline followed by automatic indentation for the next line.
///
/// The current line's leading whitespace is preserved. Delimiter nesting on
/// the current line adds or removes one indentation unit, and a line ending
/// after `=`, `->`, `then`, `else`, `in`, `with`, `|`, `&&` or `||` adds one
/// unit. Strings are tokenized, so delimiters inside them do not count.
pub fn newline_with_indent(text: &str, at: usize) -> String {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let line_start = text[..at].rfind('\n').map_or(0, |index| index + 1);
    let line = &text[line_start..at];
    let trimmed = line.trim_start_matches([' ', '\t']);
    let base = &line[..line.len() - trimmed.len()];
    let unit = if base.contains('\t') { "\t" } else { UNIT };
    let mut indent = base.to_owned();
    if !trimmed.is_empty() {
        let mut depth = 0isize;
        let mut last = "";
        let mut offset = 0;
        while offset < trimmed.len() {
            let token = next(trimmed, offset);
            if token.span.is_empty() {
                break;
            }
            offset = token.span.end;
            match token.value {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => depth -= 1,
                _ => {}
            }
            last = token.value;
        }
        let continues = matches!(
            last,
            "=" | "->" | "then" | "else" | "in" | "with" | "|" | "&&" | "||"
        );
        let mut levels = depth;
        if continues && levels <= 0 {
            levels += 1;
        }
        if levels > 0 {
            for _ in 0..levels {
                indent.push_str(unit);
            }
        } else {
            for _ in 0..-levels {
                dedent(&mut indent, unit);
            }
        }
    }
    let mut out = String::with_capacity(1 + indent.len());
    out.push('\n');
    out.push_str(&indent);
    out
}

#[cfg(test)]
mod tests {
    use super::newline_with_indent;

    #[test]
    fn continuation_indents_structural_lines_and_dedents_closers() {
        for (text, expected) in [
            ("match x {", "\n  "),
            ("let x =", "\n  "),
            ("if ready then", "\n  "),
            ("  case Some x ->", "\n    "),
            ("  value", "\n  "),
            ("  }", "\n"),
            ("", "\n"),
            ("  ", "\n  "),
            ("x +", "\n"),
            ("let s = \"{\"", "\n"),
            ("  ]", "\n"),
            ("\tif ready then", "\n\t\t"),
        ] {
            assert_eq!(newline_with_indent(text, text.len()), expected, "{text:?}");
        }

        // Multi-byte characters before the cursor stay on valid boundaries.
        let text = "let s = \"界\" {";
        assert_eq!(newline_with_indent(text, text.len()), "\n  ");
    }
}
