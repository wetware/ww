use glia_frontend::{analysis::Failure, command, SOURCE_BYTES};
use glia_stdio::InputError;
use std::fmt::Arguments;
use std::io::Write;

// Keep even compiler failures bounded. Never dump a source string, graph or
// solver proof. A failed diagnostic transfer cannot turn rejection into success.
fn message(args: Arguments<'_>) -> Vec<u8> {
    at(super::REVISION, args)
}

fn at(revision: u32, args: Arguments<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    const LIMIT: usize = 1024;
    if bytes.try_reserve_exact(LIMIT).is_err() {
        return bytes;
    }
    bytes.resize(LIMIT, 0);
    let mut dst = &mut bytes[..];
    if writeln!(dst, "frontend revision {revision} {args}").is_err() {
        bytes.clear();
        bytes.extend_from_slice(b"frontend diagnostic too long\n");
    } else {
        let len = LIMIT - dst.len();
        bytes.truncate(len);
    }
    bytes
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
    use Failure::*;
    match error {
        Parse {
            diagnostic: d,
            revision,
        } => at(
            revision,
            format_args!("parse {:?} {:?} expected {}", d.kind, d.span, d.expected),
        ),
        Conflict(c) => at(
            c.primary.source,
            format_args!("check Conflict {:?}", c.primary.span),
        ),
        Mismatch {
            site,
            expected,
            actual,
        } => at(
            site.source,
            format_args!(
                "check Mismatch {:?} expected {expected:?}, found {actual:?}",
                site.span
            ),
        ),
        Resource(e) => message(format_args!("check resource {e:?}")),
        Entry(o) => at(o.source, format_args!("check Entry {:?}", o.span)),
        DuplicateOperation(o) => at(
            o.source,
            format_args!("check DuplicateOperation {:?}", o.span),
        ),
        NonExhaustive(o) => at(o.source, format_args!("check NonExhaustive {:?}", o.span)),
        RefutablePattern(o) => at(
            o.source,
            format_args!("check RefutablePattern {:?}", o.span),
        ),
        DuplicateBinder(o) => at(o.source, format_args!("check DuplicateBinder {:?}", o.span)),
        Unresolved(o) => at(o.source, format_args!("check Unresolved {:?}", o.span)),
        NotCallable { site, .. } => at(
            site.source,
            format_args!("check NotCallable {:?}", site.span),
        ),
        InfiniteType(o) => at(o.source, format_args!("check InfiniteType {:?}", o.span)),
        Unsupported(o) => at(o.source, format_args!("check Unsupported {:?}", o.span)),
        InconsistentAnalysis(o) => at(
            o.source,
            format_args!("check InconsistentAnalysis {:?}", o.span),
        ),
        InvalidHandle => message(format_args!("check InvalidHandle")),
    }
}

pub(super) fn source(error: impl std::fmt::Display) -> Vec<u8> {
    message(format_args!("source {error}"))
}

pub(super) fn lower(error: command::Failure) -> Vec<u8> {
    use command::Failure::*;
    match error {
        Ir(command::IrFailure::Unsupported(o)) => {
            message(format_args!("IR Unsupported {:?}", o.span))
        }
        Specialization(command::SpecializationFailure::Unsupported(o)) => {
            message(format_args!("specialization Unsupported {:?}", o.span))
        }
        Ir(e) => message(format_args!("IR {e:?}")),
        Specialization(e) => message(format_args!("specialization {e:?}")),
        Emission(e) => message(format_args!("emission {e:?}")),
    }
}

#[test]
fn oversized_diagnostic_has_a_bounded_fallback() {
    let source = "a".repeat(16 * 1024 + 1);
    assert_eq!(
        message(format_args!("{source}")),
        b"frontend diagnostic too long\n"
    );
}
