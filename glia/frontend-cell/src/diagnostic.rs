use glia_frontend::source::{ParseOrigin, SourceTable};
use glia_frontend::types::Constructor;
use glia_frontend::{analysis::Failure, command, Diagnostic, SOURCE_BYTES};
use glia_stdio::InputError;
use std::fmt::{self, Arguments};
use std::io::Write;

// Keep the command diagnostic spelling independent of the integer leaf layout.
struct TypeName(Constructor);

impl fmt::Display for TypeName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Constructor::Byte => formatter.write_str("Byte"),
            Constructor::Integer(kind) => write!(formatter, "{kind:?}"),
            other => write!(formatter, "{other:?}"),
        }
    }
}

// Keep even compiler failures bounded. Never dump a source string, graph or
// solver proof. A failed diagnostic transfer cannot turn rejection into success.
enum Subject<'a> {
    Revision(u32),
    Module(&'a str),
    Source(u32),
}

impl fmt::Display for Subject<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Revision(revision) => write!(formatter, "revision {revision}"),
            Self::Module(path) => write!(formatter, "module {path}"),
            Self::Source(slot) => write!(formatter, "source {slot}"),
        }
    }
}

fn line(subject: Subject<'_>, args: Arguments<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    const LIMIT: usize = 1024;
    if bytes.try_reserve_exact(LIMIT).is_err() {
        return bytes;
    }
    bytes.resize(LIMIT, 0);
    let mut dst = &mut bytes[..];
    if writeln!(dst, "frontend {subject} {args}").is_err() {
        bytes.clear();
        bytes.extend_from_slice(b"frontend diagnostic too long\n");
    } else {
        let len = LIMIT - dst.len();
        bytes.truncate(len);
    }
    bytes
}

fn message(args: Arguments<'_>) -> Vec<u8> {
    line(Subject::Revision(super::REVISION), args)
}

/// Diagnostic renderer for one source table. Translation from local slots to
/// the external command revision or module path happens once while the table is
/// still borrowed. `opaque` preserves legacy caller-supplied origin revisions.
pub(super) struct Context<'a> {
    table: Option<(&'a SourceTable, u32, u32)>,
}

impl<'a> Context<'a> {
    pub(super) fn opaque() -> Self {
        Self { table: None }
    }

    pub(super) fn new(sources: &'a SourceTable, command: u32, revision: u32) -> Self {
        Self {
            table: Some((sources, command, revision)),
        }
    }

    fn default_revision(&self) -> u32 {
        self.table
            .map_or(super::REVISION, |(_, _, revision)| revision)
    }

    fn subject(&self, slot: u32) -> Subject<'_> {
        let Some((sources, command, revision)) = self.table else {
            return Subject::Revision(slot);
        };
        if slot == command {
            return Subject::Revision(revision);
        }
        if let Some(path) = sources.get(slot).and_then(|entry| entry.path) {
            return Subject::Module(path);
        }
        Subject::Source(slot)
    }

    fn origin(&self, slot: u32, args: Arguments<'_>) -> Vec<u8> {
        line(self.subject(slot), args)
    }

    fn fallback(&self, args: Arguments<'_>) -> Vec<u8> {
        line(Subject::Revision(self.default_revision()), args)
    }

    pub(super) fn parse(&self, origin: &ParseOrigin, diagnostic: &Diagnostic) -> Vec<u8> {
        let args = format_args!(
            "parse {:?} {:?} expected {}",
            diagnostic.kind, diagnostic.span, diagnostic.expected
        );
        match origin {
            ParseOrigin::Source(slot) => self.origin(*slot, args),
            ParseOrigin::Module { path, .. } => line(Subject::Module(path.as_ref()), args),
        }
    }

    pub(super) fn check(&self, error: Failure) -> Vec<u8> {
        use Failure::*;
        match error {
            Parse {
                diagnostic: d,
                revision,
            } => self.origin(
                revision,
                format_args!("parse {:?} {:?} expected {}", d.kind, d.span, d.expected),
            ),
            Conflict(c) => self.origin(
                c.primary.source,
                format_args!("check Conflict {:?}", c.primary.span),
            ),
            IntegerRange { site, kind } => self.origin(
                site.source,
                format_args!("check IntegerRange {:?} for {}", site.span, kind.name()),
            ),
            UnsignedNegation { site, kind } => self.origin(
                site.source,
                format_args!("check UnsignedNegation {:?} for {}", site.span, kind.name()),
            ),
            Mismatch {
                site,
                expected,
                actual,
            } => self.origin(
                site.source,
                format_args!(
                    "check Mismatch {:?} expected {}, found {}",
                    site.span,
                    TypeName(expected),
                    TypeName(actual)
                ),
            ),
            Resource(e) => self.fallback(format_args!("check resource {e:?}")),
            Entry(o) => self.origin(o.source, format_args!("check Entry {:?}", o.span)),
            DuplicateOperation(o) => self.origin(
                o.source,
                format_args!("check DuplicateOperation {:?}", o.span),
            ),
            NonExhaustive(o) => {
                self.origin(o.source, format_args!("check NonExhaustive {:?}", o.span))
            }
            RefutablePattern(o) => self.origin(
                o.source,
                format_args!("check RefutablePattern {:?}", o.span),
            ),
            DuplicateBinder(o) => {
                self.origin(o.source, format_args!("check DuplicateBinder {:?}", o.span))
            }
            Unresolved(o) => self.origin(o.source, format_args!("check Unresolved {:?}", o.span)),
            NotCallable { site, .. } => self.origin(
                site.source,
                format_args!("check NotCallable {:?}", site.span),
            ),
            InfiniteType(o) => {
                self.origin(o.source, format_args!("check InfiniteType {:?}", o.span))
            }
            Unsupported(o) => self.origin(o.source, format_args!("check Unsupported {:?}", o.span)),
            InconsistentAnalysis(o) => self.origin(
                o.source,
                format_args!("check InconsistentAnalysis {:?}", o.span),
            ),
            InvalidHandle => self.fallback(format_args!("check InvalidHandle")),
        }
    }

    pub(super) fn lower(&self, error: command::Failure) -> Vec<u8> {
        use command::Failure::*;
        match error {
            Ir(command::IrFailure::Unsupported(o)) => {
                self.origin(o.source, format_args!("IR Unsupported {:?}", o.span))
            }
            Ir(command::IrFailure::InconsistentAnalysis(o)) => self.origin(
                o.source,
                format_args!("IR InconsistentAnalysis {:?}", o.span),
            ),
            Specialization(command::SpecializationFailure::Unsupported(o)) => self.origin(
                o.source,
                format_args!("specialization Unsupported {:?}", o.span),
            ),
            Ir(e) => self.fallback(format_args!("IR {e:?}")),
            Specialization(e) => self.fallback(format_args!("specialization {e:?}")),
            Emission(e) => self.fallback(format_args!("emission {e:?}")),
        }
    }

    pub(super) fn source(&self, error: impl fmt::Display) -> Vec<u8> {
        self.fallback(format_args!("source {error}"))
    }
}

pub(super) fn input(error: InputError) -> Vec<u8> {
    match error {
        InputError::Limit => message(format_args!("input SourceLimit at byte {SOURCE_BYTES}")),
        InputError::Allocation => message(format_args!("input Allocation")),
        other => message(format_args!("stdin {other:?}")),
    }
}

pub(super) fn encoding(error: std::str::Utf8Error, input_len: usize) -> Vec<u8> {
    let start = error.valid_up_to();
    let end = error.error_len().map_or(input_len, |len| start + len);
    message(format_args!("input InvalidUtf8 {start}..{end}"))
}

pub(super) fn check(error: Failure) -> Vec<u8> {
    Context::opaque().check(error)
}

pub(super) fn source(error: impl std::fmt::Display) -> Vec<u8> {
    Context::opaque().source(error)
}

pub(super) fn lower(error: command::Failure) -> Vec<u8> {
    Context::opaque().lower(error)
}

#[test]
fn oversized_diagnostic_has_a_bounded_fallback() {
    let source = "a".repeat(16 * 1024 + 1);
    assert_eq!(
        message(format_args!("{source}")),
        b"frontend diagnostic too long\n"
    );
}
