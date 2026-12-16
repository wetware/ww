//! Glia first-command syntax. Parse each input separately. All spans are
//! half-open UTF-8 byte ranges in the corresponding source string.

mod lexer;
mod parser;
mod syntax;

pub use parser::{parse_file, parse_phrase, parse_prelude};
pub use syntax::*;

#[derive(Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    Syntax,
    LiteralOutOfRange,
    /// An implementation limit on recursive descent, independent of syntax.
    NestingLimit,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub span: Span,
    /// One-based line at the start of the span.
    pub line: usize,
    /// One-based column in Unicode scalar values.
    pub column: usize,
    pub expected: &'static str,
    /// Up to 48 characters of the offending text. None denotes end of input.
    pub found: Option<String>,
}

impl Diagnostic {
    fn new(kind: DiagnosticKind, source: &str, span: Span, expected: &'static str) -> Self {
        let prefix = &source[..span.start];
        let last_line = prefix.rsplit('\n').next().unwrap();
        let found = &source[span.clone()];
        Self {
            kind,
            span,
            line: 1 + prefix.matches('\n').count(),
            column: 1 + last_line.chars().count(),
            expected,
            found: (!found.is_empty()).then(|| found.chars().take(48).collect()),
        }
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}: expected {}, found ",
            self.line, self.column, self.expected
        )?;
        match &self.found {
            Some(text) => write!(f, "{text:?}"),
            None => f.write_str("end of input"),
        }
    }
}

impl std::error::Error for Diagnostic {}
