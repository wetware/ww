//! Glia first-command frontend. Parse each input separately. All spans are
//! half-open UTF-8 byte ranges in the corresponding source string.

pub mod analysis;
#[cfg(test)]
#[path = "../tests/fixtures/arithmetic_cases.rs"]
mod arithmetic_cases;
pub mod diagnostic;
#[cfg(test)]
#[path = "../tests/fixtures/faults.rs"]
mod faults;
pub mod lookup;
pub mod numeric;
pub mod source;
pub use ir::{command, specialize::phrase};
#[cfg_attr(not(test), allow(dead_code))]
mod ir;
use glia_lex as lexer;
mod parser;
pub use glia_lex::{lexical_observation, LexicalClass, LexicalObservation, LexicalToken};
mod syntax;
pub mod types;

pub use parser::{
    parse_file, parse_phrase, parse_phrase_for_check_with_status, parse_phrase_with_status,
    parse_prelude, ParseFailure, SOURCE_BYTES, TOKEN_BUDGET,
};
pub use syntax::*;

#[derive(Debug)]
pub(crate) enum Failure {
    Allocation(usize),
    Literal(Span),
    Syntax(Span, &'static str),
    UnclosedString(usize),
    Tokens(Span),
}

#[derive(Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    Syntax,
    LiteralOutOfRange,
    SourceLimit,
    TokenLimit,
    AllocationFailure,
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
    /// Up to 48 characters of the offending text. An empty span gives None.
    /// Use [`ParseFailure::unexpected_eof`] to identify unexpected end of input.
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
        if self.kind == DiagnosticKind::AllocationFailure {
            return write!(
                f,
                "{}:{}: could not reserve memory for syntax storage",
                self.line, self.column
            );
        }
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
