pub use glia_geometry as geometry;

pub type Span = std::ops::Range<usize>;

#[derive(Debug, PartialEq, Eq)]
pub struct Spanned<T> {
    pub span: Span,
    pub value: T,
}

pub type Token<'a> = Spanned<&'a str>;

impl Token<'_> {
    pub fn byte_literal(&self) -> bool {
        self.value.starts_with("b\"")
    }

    pub fn identifier(&self) -> bool {
        self.value.starts_with(|c: char| c.is_ascii_alphabetic())
            && !self.byte_literal()
            && !matches!(self.value, "let" | "in" | "func" | "perform" | "operation")
    }

    /// A decimal digit starts every integer candidate, including prefixed forms.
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
                | "type"
                | "opaque"
                | "pub"
                | "Some"
                | "None"
                | "rec"
                | "and"
        )
    }

    pub fn starts_atom(&self) -> bool {
        (self.identifier()
            && !matches!(
                self.value,
                "if" | "then"
                    | "else"
                    | "match"
                    | "case"
                    | "record"
                    | "type"
                    | "opaque"
                    | "pub"
                    | "rec"
                    | "and"
            ))
            || self.decimal()
            || self.byte_literal()
            || self.value.starts_with('"')
            || matches!(self.value, "(" | "[" | "{")
    }
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Keep unexpected characters as single tokens so the parser can report
/// the expectation at that position. The empty token denotes EOF.
pub fn next(source: &str, offset: usize) -> Token<'_> {
    let tail = source[offset..].trim_start();
    let start = source.len() - tail.len();
    let len = match tail.chars().next() {
        None => 0,
        Some(c) if c.is_ascii_digit() => tail.find(|c: char| !word_char(c)).unwrap_or(tail.len()),
        // A quoted token includes its delimiters. Keep punctuation and
        // keywords inside the literal invisible to parser lookahead.
        Some(_) if tail.starts_with('"') || tail.starts_with("b\"") => {
            let mut chars = tail
                .char_indices()
                .skip(if tail.starts_with('b') { 2 } else { 1 });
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
        Some(c) if c.is_ascii_alphabetic() => tail.find(|c| !word_char(c)).unwrap_or(tail.len()),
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

/// Bounded lexical classes for presentation. Spans stay half-open UTF-8
/// byte ranges in the observation's source string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexicalClass {
    Keyword,
    Identifier,
    Number,
    String,
    Operator,
    Punctuation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexicalToken {
    pub span: Span,
    pub class: LexicalClass,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LexicalObservation {
    pub tokens: Vec<LexicalToken>,
    pub truncated: bool,
}

/// Scan with the production lexer only. Stop at `max_bytes` or `max_tokens`
/// and mark the optional summary truncated; never panic on incomplete input.
pub fn lexical_observation(
    source: &str,
    max_bytes: usize,
    max_tokens: usize,
) -> LexicalObservation {
    let mut observation = LexicalObservation::default();
    let limit = source.floor_char_boundary(max_bytes.min(source.len()));
    let mut offset = 0;
    while offset < source.len() {
        let token = next(source, offset);
        if token.span.is_empty() {
            break;
        }
        if token.span.start >= limit || token.span.end > limit {
            observation.truncated = true;
            break;
        }
        if observation.tokens.len() == max_tokens {
            observation.truncated = true;
            break;
        }
        if observation.tokens.try_reserve(1).is_err() {
            observation.truncated = true;
            break;
        }
        observation.tokens.push(LexicalToken {
            span: token.span.clone(),
            class: classify(&token),
        });
        offset = token.span.end;
    }
    observation
}

fn classify(token: &Token<'_>) -> LexicalClass {
    let value = token.value;
    if matches!(
        value,
        "let"
            | "in"
            | "func"
            | "perform"
            | "operation"
            | "if"
            | "then"
            | "else"
            | "true"
            | "false"
            | "!pure"
    ) || token.branch_keyword()
    {
        LexicalClass::Keyword
    } else if token.identifier() {
        LexicalClass::Identifier
    } else if token.decimal() {
        LexicalClass::Number
    } else if token.byte_literal() || value.starts_with('"') {
        LexicalClass::String
    } else if matches!(
        value,
        "=" | "=="
            | "!="
            | "<="
            | ">="
            | "<"
            | ">"
            | "+"
            | "-"
            | "*"
            | "/"
            | "->"
            | "::"
            | "!"
            | "|"
            | "||"
            | "&&"
            | ".."
    ) {
        LexicalClass::Operator
    } else {
        LexicalClass::Punctuation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_cover_current_tokens_and_exact_spans() {
        let source = "let x = 21 + f \"a\\\"b\"";
        let observation = lexical_observation(source, source.len(), 64);
        assert!(!observation.truncated);
        let classes: Vec<_> = observation
            .tokens
            .iter()
            .map(|token| (token.class, &source[token.span.clone()]))
            .collect();
        assert_eq!(
            classes,
            vec![
                (LexicalClass::Keyword, "let"),
                (LexicalClass::Identifier, "x"),
                (LexicalClass::Operator, "="),
                (LexicalClass::Number, "21"),
                (LexicalClass::Operator, "+"),
                (LexicalClass::Identifier, "f"),
                (LexicalClass::String, "\"a\\\"b\""),
            ]
        );
        let text = "if true then f else false";
        let observation = lexical_observation(text, text.len(), 64);
        assert_eq!(observation.tokens[0].class, LexicalClass::Keyword);
        assert_eq!(observation.tokens[1].class, LexicalClass::Keyword);
        assert_eq!(observation.tokens[2].class, LexicalClass::Keyword);
        assert_eq!(observation.tokens[4].class, LexicalClass::Keyword);
        assert_eq!(observation.tokens[5].class, LexicalClass::Keyword);
    }

    #[test]
    fn classes_cover_pipelines_boolean_and_current_constructs() {
        let source = "let _ = match Some x { case None -> [1, 2, ..rest] case Some y -> y } || false && f | g";
        let observation = lexical_observation(source, source.len(), 128);
        assert!(!observation.truncated);
        let classes: Vec<_> = observation
            .tokens
            .iter()
            .map(|token| (token.class, &source[token.span.clone()]))
            .collect();
        assert_eq!(
            classes,
            vec![
                (LexicalClass::Keyword, "let"),
                (LexicalClass::Punctuation, "_"),
                (LexicalClass::Operator, "="),
                (LexicalClass::Keyword, "match"),
                (LexicalClass::Keyword, "Some"),
                (LexicalClass::Identifier, "x"),
                (LexicalClass::Punctuation, "{"),
                (LexicalClass::Keyword, "case"),
                (LexicalClass::Keyword, "None"),
                (LexicalClass::Operator, "->"),
                (LexicalClass::Punctuation, "["),
                (LexicalClass::Number, "1"),
                (LexicalClass::Punctuation, ","),
                (LexicalClass::Number, "2"),
                (LexicalClass::Punctuation, ","),
                (LexicalClass::Operator, ".."),
                (LexicalClass::Identifier, "rest"),
                (LexicalClass::Punctuation, "]"),
                (LexicalClass::Keyword, "case"),
                (LexicalClass::Keyword, "Some"),
                (LexicalClass::Identifier, "y"),
                (LexicalClass::Operator, "->"),
                (LexicalClass::Identifier, "y"),
                (LexicalClass::Punctuation, "}"),
                (LexicalClass::Operator, "||"),
                (LexicalClass::Keyword, "false"),
                (LexicalClass::Operator, "&&"),
                (LexicalClass::Identifier, "f"),
                (LexicalClass::Operator, "|"),
                (LexicalClass::Identifier, "g"),
            ]
        );
        let map = "{ \"k\": true }";
        let observation = lexical_observation(map, map.len(), 64);
        let classes: Vec<_> = observation
            .tokens
            .iter()
            .map(|token| (token.class, &map[token.span.clone()]))
            .collect();
        assert_eq!(
            classes,
            vec![
                (LexicalClass::Punctuation, "{"),
                (LexicalClass::String, "\"k\""),
                (LexicalClass::Punctuation, ":"),
                (LexicalClass::Keyword, "true"),
                (LexicalClass::Punctuation, "}"),
            ]
        );
        for keyword in ["record", "Some", "None", "match", "case"] {
            assert_eq!(
                classify(&next(keyword, 0)),
                LexicalClass::Keyword,
                "{keyword}"
            );
        }
    }

    #[test]
    fn atom_start_rules_match_grammar() {
        for atom in ["x", "Some", "None", "12", "\"s\"", "(", "[", "{"] {
            assert!(next(atom, 0).starts_atom(), "{atom}");
        }
        for non_atom in ["if", "then", "else", "match", "case", "record"] {
            assert!(!next(non_atom, 0).starts_atom(), "{non_atom}");
        }
    }

    #[test]
    fn incomplete_input_and_unicode_keep_exact_byte_spans() {
        let source = "let x = \"unterminated";
        let observation = lexical_observation(source, source.len(), 64);
        let last = observation.tokens.last().unwrap();
        assert_eq!(last.class, LexicalClass::String);
        assert_eq!(last.span, 8..source.len());
        assert_eq!(&source[last.span.clone()], "\"unterminated");
        assert!(!observation.truncated);

        let source = "let x = \"界e\u{301}\"";
        let observation = lexical_observation(source, source.len(), 64);
        let last = observation.tokens.last().unwrap();
        assert_eq!(last.class, LexicalClass::String);
        assert_eq!(last.span, 8..source.len());
        assert_eq!(&source[last.span.clone()], "\"界e\u{301}\"");
        assert_eq!(observation.tokens[1].class, LexicalClass::Identifier);
    }

    #[test]
    fn observation_stops_at_budgets_with_truncation() {
        let source = "let alpha = beta";
        let tokens = lexical_observation(source, source.len(), 2);
        assert_eq!(tokens.tokens.len(), 2);
        assert!(tokens.truncated);
        let bytes = lexical_observation(source, 5, 64);
        assert_eq!(bytes.tokens.len(), 1);
        assert!(bytes.truncated);
        let bytes = lexical_observation(source, 9, 64);
        assert_eq!(bytes.tokens.len(), 2);
        assert!(bytes.truncated);
        let empty = lexical_observation("", 64, 64);
        assert!(empty.tokens.is_empty());
        assert!(!empty.truncated);
    }
}
