use crate::Spanned;

pub(crate) type Token<'a> = Spanned<&'a str>;

impl Token<'_> {
    pub fn identifier(&self) -> bool {
        self.value.starts_with(|c: char| c.is_ascii_alphabetic())
            && !matches!(self.value, "let" | "in" | "func" | "perform" | "operation")
    }

    pub fn decimal(&self) -> bool {
        self.value.starts_with(|c: char| c.is_ascii_digit())
    }

    pub fn branch_keyword(&self) -> bool {
        matches!(
            self.value,
            "if" | "then"
                | "else"
                | "true"
                | "false"
                | "match"
                | "case"
                | "record"
                | "Some"
                | "None"
        )
    }

    pub fn starts_atom(&self) -> bool {
        (self.identifier()
            && !matches!(
                self.value,
                "if" | "then" | "else" | "match" | "case" | "record"
            ))
            || self.decimal()
            || self.value.starts_with('"')
            || matches!(self.value, "(" | "[" | "{")
    }
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Keep unexpected characters as single tokens so the parser can report
/// the expectation at that position. The empty token denotes EOF.
pub(crate) fn next(source: &str, offset: usize) -> Token<'_> {
    let tail = source[offset..].trim_start();
    let start = source.len() - tail.len();
    let len = match tail.chars().next() {
        None => 0,
        Some(c) if c.is_ascii_alphabetic() => tail.find(|c| !word_char(c)).unwrap_or(tail.len()),
        Some(c) if c.is_ascii_digit() => tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len()),
        // A quoted token includes its delimiters. Keep punctuation and
        // keywords inside the literal invisible to parser lookahead.
        Some('"') => {
            let mut chars = tail.char_indices().skip(1);
            let mut end = tail.len();
            while let Some((i, ch)) = chars.next() {
                match ch {
                    '\\' => {
                        chars.next();
                    }
                    '"' | '\n' | '\r' => {
                        end = i + 1;
                        break;
                    }
                    _ => {}
                }
            }
            end
        }
        Some('=' | '!' | '<' | '>') if tail.as_bytes().get(1) == Some(&b'=') => 2,
        // Keep short-circuit operators distinct from single-bar forward stages.
        Some('|') if tail.starts_with("||") => 2,
        Some('.') if tail.starts_with("..") => 2,
        Some('&') if tail.starts_with("&&") => 2,
        Some(':') if tail.starts_with("::") => 2,
        Some('-') if tail.starts_with("->") => 2,
        Some('!')
            if tail
                .strip_prefix("!pure")
                .is_some_and(|s| !s.starts_with(word_char)) =>
        {
            5
        }
        Some(c) => c.len_utf8(),
    };
    Token {
        span: start..start + len,
        value: &tail[..len],
    }
}
