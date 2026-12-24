//! One terminal line per report. Rendering never consults a rolled-back graph.
use super::{EvalError, Failure, Report, Scalar};
use crate::transport::{Display, Fault, DISPLAY_BYTES};
use glia_frontend::{
    analysis,
    types::{Conflict, Constructor, Error, Origin},
};
use std::fmt::{self, Write};

struct Line(String);

impl Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for c in text.chars() {
            let c = if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                char::REPLACEMENT_CHARACTER
            } else {
                c
            };
            if c.len_utf8() > DISPLAY_BYTES - self.0.len() {
                return Err(fmt::Error);
            }
            self.0.push(c);
        }
        Ok(())
    }
}

pub(super) fn render(report: &Report) -> Result<Display, Fault> {
    let mut line = Line(String::new());
    line.0
        .try_reserve_exact(DISPLAY_BYTES)
        .map_err(|_| Fault::Allocation)?;
    // The writer's only error is a full buffer. Stop at the first missing scalar.
    let truncated = message(&mut line, &report.result).is_err();
    Ok(Display {
        text: line.0,
        truncated,
    })
}

fn message(out: &mut Line, result: &Result<Scalar, EvalError>) -> fmt::Result {
    let error = match result {
        Ok(Scalar::I32(n)) => return write!(out, "- : i32 = {n}"),
        Ok(Scalar::Unit) => return out.write_str("- : unit = ()"),
        Ok(Scalar::Function) => return out.write_str("- : i32 -> i32 = <fun>"),
        Err(e) => e,
    };
    let (site, reason) = match error {
        EvalError::Check(e) => return check(out, e),
        EvalError::Admission(Failure::Graph(e)) => return graph(out, e),
        EvalError::Admission(Failure::Limit) => {
            return out.write_str("shell storage limit reached")
        }
        EvalError::Admission(Failure::Unsupported(o)) => (o, "unsupported in the scalar shell"),
        EvalError::Cancelled => return out.write_str("interrupted"),
        EvalError::InvalidBody => return out.write_str("invalid checked body"),
        EvalError::Fuel(o) => (o, "evaluation fuel exhausted"),
        EvalError::CallLimit(o) => (o, "call depth limit reached"),
        EvalError::OperandLimit(o) => (o, "operand stack limit reached"),
    };
    write!(out, "{}: {reason}", Site(site))
}

struct Site<'a>(&'a Origin);

impl fmt::Display for Site<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Origin { source, span } = self.0;
        write!(f, "revision {source}, bytes {}..{}", span.start, span.end)
    }
}

fn name(c: Constructor) -> &'static str {
    match c {
        Constructor::Unit => "unit",
        Constructor::I32 => "i32",
        Constructor::Byte => "byte",
        Constructor::String => "string",
        Constructor::Bool => "bool",
        Constructor::Option => "option",
        Constructor::Map => "map",
        Constructor::List => "list",
        Constructor::Pair => "pair",
        Constructor::Function => "function",
    }
}

fn check(out: &mut Line, error: &analysis::Failure) -> fmt::Result {
    use analysis::Failure::*;
    if let Some(site) = error.observation().primary {
        write!(out, "{}: ", Site(&site))?;
    }
    out.write_str(match error {
        Parse { diagnostic, .. } => return write!(out, "{diagnostic}"),
        Entry(_) => "invalid entry point",
        DuplicateOperation(_) => "duplicate operation",
        NonExhaustive(_) => "match does not cover every case",
        RefutablePattern(_) => "use match for a pattern that can fail",
        DuplicateBinder(_) => "name bound twice in one pattern",
        Unresolved(_) => "unbound name",
        NotCallable { actual, .. } => {
            return write!(out, "expected function, found {}", name(*actual))
        }
        Unsupported(_) => "unsupported language construct",
        Mismatch {
            expected, actual, ..
        } => return write!(out, "expected {}, found {}", name(*expected), name(*actual)),
        InfiniteType(_) => "infinite type",
        Conflict(c) => return conflict(out, c),
        Resource(e) => return graph(out, e),
        InvalidHandle => "invalid checker handle",
    })
}

fn conflict(out: &mut Line, c: &Conflict) -> fmt::Result {
    write!(out, "effect {}", c.label.name())?;
    if let Some(argument) = c.label.argument() {
        write!(out, "({argument})")?;
    }
    write!(out, " required at {}", Site(&c.required))?;
    if let Some(pin) = c.pin() {
        write!(out, ", restricted at {}", Site(&pin.origin))?;
    }
    Ok(())
}

fn graph(out: &mut Line, error: &Error) -> fmt::Result {
    out.write_str(match error {
        Error::WorkLimit => "checking work limit reached",
        Error::Allocation => "could not reserve memory",
        Error::IdentityLimit => "identity limit reached",
        Error::RowLimit => "effect row limit reached",
        Error::EqualityLimit => "effect equality limit reached",
        Error::LabelLimit => "effect label limit reached",
        Error::LabelSizeLimit => "effect label too long",
        Error::NodeLimit => "type node limit reached",
        Error::SchemeLimit => "type scheme limit reached",
        Error::InvalidHandle => "invalid checker handle",
        Error::InfiniteType => "infinite type",
        Error::Mismatch { expected, actual } => {
            return write!(out, "expected {}, found {}", name(*expected), name(*actual))
        }
        Error::Conflict(c) => {
            write!(out, "{}: ", Site(&c.primary))?;
            return conflict(out, c);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Ticket};

    #[test]
    fn typed_values_and_revision_qualified_errors() {
        let mut report = Report {
            ticket: Ticket {
                owner: 1,
                revision: 4,
            },
            outcome: Outcome::Consumed,
            result: Ok(Scalar::I32(42)),
        };
        assert_eq!(render(&report).unwrap().text, "- : i32 = 42");
        report.result = Err(EvalError::Fuel(Origin {
            source: 2,
            span: 15..20,
        }));
        assert_eq!(
            render(&report).unwrap().text,
            "revision 2, bytes 15..20: evaluation fuel exhausted"
        );
        report.outcome = Outcome::Rejected;
        report.result = Err(EvalError::Check(analysis::Failure::Mismatch {
            site: Origin {
                source: 4,
                span: 7..9,
            },
            expected: Constructor::I32,
            actual: Constructor::Unit,
        }));
        let line = render(&report).unwrap();
        assert_eq!(
            line.text,
            "revision 4, bytes 7..9: expected i32, found unit"
        );
        assert!(!line.truncated);
    }

    #[test]
    fn bounds_utf8_and_neutralizes_controls() {
        let mut line = Line(String::new());
        line.write_str("a\n\x1b").unwrap();
        assert_eq!(line.0, "a\u{fffd}\u{fffd}");
        line.0 = "x".repeat(DISPLAY_BYTES - 3);
        assert!(line.write_str("éé").is_err());
        assert_eq!(line.0.len(), DISPLAY_BYTES - 1);
        assert!(line.0.ends_with('é'));
    }
}
