//! Cell-side display bounded by the reported frame. Compiler observations
//! use the shared presentation crate; shell-owned values and failures keep the
//! compact scalar display without fabricating compiler observations.
use super::heap::{Root, RootKind};
use super::types::{TypeDisplay, TypeRegistry};
use super::{EvalError, Failure, ModuleErrorKind, Report, Scalar};
use crate::transport::{Display, Fault, DISPLAY_BYTES, FRAME_BYTES};
use glia_diagnostic::{Limits, Source};
use glia_frontend::{
    analysis,
    diagnostic::{Detail, Observation},
    types::{Conflict, Constructor, Error, Origin, Pin, ReplayEvidence, Step, TypeVisibility},
};
use std::fmt::{self, Write};

/// `Kind::Reported` carries mode, outcome and truncation flag before the text.
const REPORTED_PREFIX: usize = 3;
const DIAGNOSTIC_BYTES: usize = DISPLAY_BYTES;
const _: () = assert!(REPORTED_PREFIX + DIAGNOSTIC_BYTES <= FRAME_BYTES);

/// Bound on distinct source revisions referenced by one retained observation.
/// Checker conflict evidence retains at most `MAX_EVIDENCE` (16) steps.
const MAX_SOURCE_REVISIONS: usize = 256;

struct Revisions {
    items: [u32; MAX_SOURCE_REVISIONS],
    len: usize,
}

impl Revisions {
    fn new() -> Self {
        Self {
            items: [0; MAX_SOURCE_REVISIONS],
            len: 0,
        }
    }

    fn add(&mut self, origin: &Origin) {
        let revision = origin.source;
        if self.items[..self.len].contains(&revision) {
            return;
        }
        if self.len < MAX_SOURCE_REVISIONS {
            self.items[self.len] = revision;
            self.len += 1;
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn as_slice(&self) -> &[u32] {
        &self.items[..self.len]
    }
}

fn add_pin(revisions: &mut Revisions, pin: &Pin) {
    revisions.add(&pin.origin);
    if let Some(replay) = &pin.replay {
        add_replay(revisions, replay);
    }
}

fn add_replay(revisions: &mut Revisions, replay: &ReplayEvidence) {
    revisions.add(&replay.original);
    revisions.add(&replay.usage);
    revisions.add(&replay.binding_origin);
    revisions.add(&replay.declaration_origin);
}

fn add_step(revisions: &mut Revisions, step: &Step) {
    revisions.add(&step.origin);
    if let Some(pin) = &step.pin {
        add_pin(revisions, pin);
    }
    if let Some(replay) = &step.replay {
        add_replay(revisions, replay);
    }
}

fn add_conflict(revisions: &mut Revisions, proof: &Conflict) {
    revisions.add(&proof.primary);
    revisions.add(&proof.required);
    if let Some(pin) = proof.pin() {
        add_pin(revisions, pin);
    }
    for step in &proof.absence {
        add_step(revisions, step);
    }
}

fn observation_revisions(observation: &Observation<'_>, revisions: &mut Revisions) {
    if let Some(primary) = &observation.primary {
        revisions.add(primary);
    }
    match &observation.detail {
        Detail::Conflict(effect) => {
            revisions.add(effect.required);
            if let Some(pin) = effect.pin {
                add_pin(revisions, pin);
            }
            for step in effect.steps {
                add_step(revisions, step);
            }
        }
        Detail::Resource(Error::Conflict(proof)) => add_conflict(revisions, proof),
        _ => {}
    }
}

fn brief(report: glia_diagnostic::Report<'_>, sources: &[Source<'_>]) -> Result<Display, Fault> {
    let rendered = glia_diagnostic::human(
        &report,
        sources,
        Limits {
            max_output_bytes: DIAGNOSTIC_BYTES,
            ..Limits::default()
        },
    )
    .map_err(|_| Fault::Protocol)?;
    let text = String::from_utf8(rendered.bytes).map_err(|_| Fault::Protocol)?;
    Ok(Display {
        text,
        truncated: rendered.truncated,
    })
}

fn render_observation<'a>(
    observation: Observation<'_>,
    revision: u32,
    current_source: &'a str,
    retained: impl Fn(u32) -> Option<&'a str>,
) -> Result<Display, Fault> {
    let mut revisions = Revisions::new();
    observation_revisions(&observation, &mut revisions);
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(revisions.len())
        .map_err(|_| Fault::Allocation)?;
    for &source_revision in revisions.as_slice() {
        let text = retained(source_revision)
            .or_else(|| (source_revision == revision).then_some(current_source));
        if let Some(text) = text {
            sources.push(Source::new(source_revision, text));
        }
    }
    brief(glia_diagnostic::Report::Compiler(observation), &sources)
}

pub(super) fn render<'a>(
    report: &Report,
    revision: u32,
    current_source: &'a str,
    retained: impl Fn(u32) -> Option<&'a str>,
) -> Result<Display, Fault> {
    match &report.result {
        Err(EvalError::Check(failure)) => {
            render_observation(failure.observation(), revision, current_source, retained)
        }
        Err(EvalError::Cancelled) => brief(
            glia_diagnostic::Report::Interrupted {
                stage: None,
                primary: None,
            },
            &[],
        ),
        _ => render_scalar(report),
    }
}

pub(super) fn composite_scalar(registry: &TypeRegistry, root: &Root) -> Option<Scalar> {
    let descriptor = root.tag(0).and_then(|value| u64::try_from(value).ok())?;
    let mut ty = Line(String::new());
    ty.0.try_reserve_exact(DISPLAY_BYTES).ok()?;
    let mut text = Line(String::new());
    text.0.try_reserve_exact(DISPLAY_BYTES).ok()?;
    let _ = write_type(registry, descriptor, &mut ty, 0);
    let _ = write_root_value(registry, root, descriptor, &mut text, 0);
    Some(Scalar::Composite {
        ty: ty.0,
        text: text.0,
    })
}

fn write_type(
    registry: &TypeRegistry,
    descriptor: u64,
    out: &mut Line,
    depth: usize,
) -> fmt::Result {
    if depth > 16 {
        return out.write_str("...");
    }
    let Some(key) = registry.entry(descriptor) else {
        return out.write_str("?");
    };
    match key {
        TypeDisplay::Unit => out.write_str("unit"),
        TypeDisplay::I32 => out.write_str("i32"),
        TypeDisplay::Bool => out.write_str("bool"),
        TypeDisplay::Byte => out.write_str("byte"),
        TypeDisplay::OptionByte => out.write_str("option<byte>"),
        TypeDisplay::String => out.write_str("string"),
        TypeDisplay::Bytes => out.write_str("bytes"),
        TypeDisplay::Option(inner) => {
            out.write_str("option<")?;
            write_type(registry, *inner, out, depth + 1)?;
            out.write_char('>')
        }
        TypeDisplay::List(inner) => {
            out.write_str("list<")?;
            write_type(registry, *inner, out, depth + 1)?;
            out.write_char('>')
        }
        TypeDisplay::Tuple(items) => {
            out.write_char('(')?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.write_str(", ")?;
                }
                write_type(registry, *item, out, depth + 1)?;
            }
            out.write_char(')')
        }
        TypeDisplay::Nominal(id, arguments) => {
            let name = registry
                .declaration(*id)
                .map_or("declared type", |declaration| declaration.name.as_str());
            out.write_str(name)?;
            if !arguments.is_empty() {
                out.write_char('<')?;
                for (index, argument) in arguments.iter().enumerate() {
                    if index > 0 {
                        out.write_str(", ")?;
                    }
                    write_type(registry, *argument, out, depth + 1)?;
                }
                out.write_char('>')?;
            }
            Ok(())
        }
    }
}

fn write_field(
    registry: &TypeRegistry,
    parent: &Root,
    index: usize,
    descriptor: u64,
    out: &mut Line,
    depth: usize,
) -> fmt::Result {
    if depth > 32 {
        return out.write_str("...");
    }
    let Some(kind) = parent.field_kind(index) else {
        return out.write_str("<value>");
    };
    match kind {
        RootKind::Unit => out.write_str("()"),
        RootKind::Scalar => {
            let Some(bits) = parent.field_i32(index) else {
                return out.write_str("<value>");
            };
            match registry.entry(descriptor) {
                Some(TypeDisplay::Bool) => match bits {
                    0 => out.write_str("false"),
                    1 => out.write_str("true"),
                    _ => out.write_str("<value>"),
                },
                Some(TypeDisplay::I32 | TypeDisplay::Byte) => write!(out, "{bits}"),
                _ => write!(out, "{bits}"),
            }
        }
        RootKind::Record => {
            let Some(mut child) = Root::reserve() else {
                return out.write_str("<value>");
            };
            if !parent.project(index, &mut child) {
                return out.write_str("<value>");
            }
            write_root_value(registry, &child, descriptor, out, depth + 1)
        }
        _ => out.write_str("<value>"),
    }
}

fn write_root_value(
    registry: &TypeRegistry,
    root: &Root,
    descriptor: u64,
    out: &mut Line,
    depth: usize,
) -> fmt::Result {
    if depth > 32 {
        return out.write_str("...");
    }
    let Some(key) = registry.entry(descriptor) else {
        return out.write_str("<value>");
    };
    match key {
        TypeDisplay::Tuple(items) => {
            let Some(count) = root.field_count() else {
                return out.write_str("<value>");
            };
            if count != items.len() {
                return out.write_str("<value>");
            }
            out.write_char('(')?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.write_str(", ")?;
                }
                write_field(registry, root, index, *item, out, depth + 1)?;
            }
            out.write_char(')')
        }
        TypeDisplay::Nominal(id, _) => {
            let info = registry.declaration(*id);
            if info.is_some_and(|info| info.visibility == TypeVisibility::Opaque) {
                let name = info.map_or("declared type", |info| info.name.as_str());
                return write!(out, "<opaque {name}>");
            }
            let Some(ordinal) = root.tag(1).and_then(|value| u32::try_from(value).ok()) else {
                return out.write_str("<value>");
            };
            let name = info
                .and_then(|info| info.constructor(ordinal))
                .unwrap_or("?");
            out.write_str(name)?;
            match root.field_count() {
                Some(0) => Ok(()),
                Some(1) => {
                    out.write_char(' ')?;
                    match root.tag(2).unwrap_or(0) {
                        -1 => out.write_str("()"),
                        -2 => {
                            let Some(bits) = root.field_i32(0) else {
                                return out.write_str("<value>");
                            };
                            write!(out, "{bits}")
                        }
                        -3 => match root.field_i32(0) {
                            Some(0) => out.write_str("false"),
                            Some(1) => out.write_str("true"),
                            _ => out.write_str("<value>"),
                        },
                        payload if payload > 0 => {
                            write_field(registry, root, 0, payload as u64, out, depth + 1)
                        }
                        _ => out.write_str("<value>"),
                    }
                }
                _ => out.write_str(" <value>"),
            }
        }
        _ => out.write_str("<value>"),
    }
}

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

fn render_scalar(report: &Report) -> Result<Display, Fault> {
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
        Ok(Scalar::Bool(value)) => return write!(out, "- : bool = {value}"),
        Ok(Scalar::Unit) => return out.write_str("- : unit = ()"),
        Ok(Scalar::Function) => return out.write_str("- : i32 -> i32 = <fun>"),
        Ok(Scalar::FunctionWithType { ty }) => return write!(out, "- : {ty} = <fun>"),
        Ok(Scalar::Composite { ty, text }) => return write!(out, "- : {ty} = {text}"),
        Err(e) => e,
    };
    let (site, reason) = match error {
        EvalError::Check(e) => return check(out, e),
        EvalError::Admission(Failure::Graph(e)) => return graph(out, e),
        EvalError::Admission(Failure::Limit) => {
            return out.write_str("shell storage limit reached")
        }
        EvalError::Admission(Failure::Module(message)) => return out.write_str(message),
        EvalError::Admission(Failure::Unsupported(o)) => (o, "unsupported in the scalar shell"),
        EvalError::Cancelled => return out.write_str("interrupted"),
        EvalError::InvalidBody => return out.write_str("invalid checked body"),
        EvalError::Fuel(o) => (o, "evaluation fuel exhausted"),
        EvalError::CallLimit(o) => (o, "call depth limit reached"),
        EvalError::OperandLimit(o) => (o, "operand stack limit reached"),
        EvalError::Storage(o) => (o, "shell storage limit reached"),
        EvalError::Equality(o) => (o, "equality comparison limit reached"),
        EvalError::Module { kind, module, span } => {
            let reason = match kind {
                ModuleErrorKind::Fuel => "evaluation fuel exhausted",
                ModuleErrorKind::CallLimit => "call depth limit reached",
                ModuleErrorKind::OperandLimit => "operand stack limit reached",
                ModuleErrorKind::Storage => "shell storage limit reached",
                ModuleErrorKind::Equality => "equality comparison limit reached",
            };
            return write!(
                out,
                "module {}, bytes {}..{}: {reason}",
                module.path(),
                span.start,
                span.end
            );
        }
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
        Constructor::Byte => "byte",
        Constructor::Integer(kind) => kind.name(),
        Constructor::String => "string",
        Constructor::Bytes => "bytes",
        Constructor::Bool => "bool",
        Constructor::Option => "option",
        Constructor::Map => "map",
        Constructor::List => "list",
        Constructor::Pair => "pair",
        Constructor::Tuple => "tuple",
        Constructor::Nominal(_) => "declared type",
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
        IntegerRange { kind, .. } => {
            return write!(out, "integer literal out of range for {}", kind.name())
        }
        UnsignedNegation { kind, .. } => return write!(out, "cannot negate {}", kind.name()),
        Entry(_) => "invalid entry point",
        DuplicateOperation(_) => "duplicate operation",
        NonExhaustive(_) => "match does not cover every case",
        RefutablePattern(_) => "use match for a pattern that can fail",
        DuplicateBinder(_) => "duplicate name in this scope",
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
        InconsistentAnalysis(_) => "inconsistent analysis provenance",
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
    use glia_frontend::DiagnosticKind;

    fn report(result: Result<Scalar, EvalError>) -> Report {
        Report {
            ticket: Ticket {
                owner: 1,
                revision: 4,
            },
            outcome: Outcome::Rejected,
            result,
        }
    }

    #[test]
    fn storage_and_equality_limits_render_distinctly() {
        let origin = Origin {
            source: 2,
            span: 3..7,
        };
        for (error, reason) in [
            (
                EvalError::Storage(origin.clone()),
                "shell storage limit reached",
            ),
            (
                EvalError::Equality(origin.clone()),
                "equality comparison limit reached",
            ),
        ] {
            let report = report(Err(error));
            assert_eq!(
                render(&report, 2, "source", |_| None).unwrap().text,
                format!("revision 2, bytes 3..7: {reason}")
            );
        }
    }

    #[test]
    fn typed_values_and_shell_failures_keep_line_display() {
        let mut report = report(Ok(Scalar::I32(42)));
        report.outcome = Outcome::Consumed;
        assert_eq!(
            render(&report, 4, "42", |_| None).unwrap().text,
            "- : i32 = 42"
        );
        report.result = Err(EvalError::Fuel(Origin {
            source: 2,
            span: 15..20,
        }));
        assert_eq!(
            render(&report, 4, "42", |_| None).unwrap().text,
            "revision 2, bytes 15..20: evaluation fuel exhausted"
        );
        report.result = Err(EvalError::Check(analysis::Failure::Mismatch {
            site: Origin {
                source: 4,
                span: 7..9,
            },
            expected: Constructor::I32,
            actual: Constructor::Unit,
        }));
        let display = render(&report, 4, "double ()", |_| None).unwrap();
        assert_eq!(
            display.text,
            "error: this expression has type `unit`, but `i32` is required\n  --> source revision 4, line 1, column 8\n   |\n 1 | double ()\n   |        ^^\n  = help: Use an expression with type `i32`.\n"
        );
        assert!(!display.truncated);
    }

    #[test]
    fn interruption_is_explicit_brief_output() {
        let report = report(Err(EvalError::Cancelled));
        let display = render(&report, 4, "double ()", |_| None).unwrap();
        assert_eq!(
            display.text,
            "error: the operation was interrupted before it finished\n  = help: Try again when you are ready.\n"
        );
        assert!(!display.truncated);
    }

    #[test]
    fn exact_revision_sources_are_used_and_missing_sources_warn() {
        let report = report(Err(EvalError::Check(analysis::Failure::Mismatch {
            site: Origin {
                source: 2,
                span: 7..9,
            },
            expected: Constructor::I32,
            actual: Constructor::Unit,
        })));
        let display = render(&report, 4, "newer source", |revision| {
            (revision == 2).then_some("double ()")
        })
        .unwrap();
        assert!(display.text.contains("1 | double ()"), "{}", display.text);
        assert!(!display.text.contains("newer source"));
        let missing = render(&report, 4, "newer source", |_| None).unwrap();
        assert!(missing
            .text
            .contains("source code for revision 2 is unavailable"));
        assert!(!missing.text.contains("newer source"));
    }

    #[test]
    fn oversized_brief_is_bounded_with_one_marker() {
        let report = report(Err(EvalError::Check(analysis::Failure::Parse {
            revision: 4,
            diagnostic: glia_frontend::Diagnostic {
                kind: DiagnosticKind::Syntax,
                span: 0..1,
                line: 1,
                column: 1,
                expected: "token",
                found: Some("a".repeat(10_000)),
            },
        })));
        let display = render(&report, 4, "a", |_| None).unwrap();
        assert!(display.truncated);
        assert!(display.text.len() <= DIAGNOSTIC_BYTES);
        assert_eq!(
            display
                .text
                .matches("[diagnostic output truncated]")
                .count()
                + display.text.matches("[truncated]").count(),
            1
        );
    }

    #[test]
    fn syntax_error_brief_is_rendered_from_current_source() {
        let report = report(Err(EvalError::Check(analysis::Failure::Parse {
            revision: 4,
            diagnostic: glia_frontend::Diagnostic {
                kind: DiagnosticKind::Syntax,
                span: 18..19,
                line: 1,
                column: 19,
                expected: "an operand",
                found: Some(")".into()),
            },
        })));
        let display = render(&report, 4, "let main () = 1 + )", |_| None).unwrap();
        assert_eq!(
            display.text,
            "error: expected an operand, but found \")\"\n  --> source revision 4, line 1, column 19\n   |\n 1 | let main () = 1 + )\n   |                   ^\n  = help: Add or correct the syntax at the marked location.\n"
        );
        assert!(!display.truncated);
    }

    #[test]
    fn effect_conflict_brief_uses_compiler_observation_and_retained_source() {
        use glia_frontend::analysis::{analyze_with_prelude, Prelude};
        const SOURCE: &str = "let w () = perform emit 7 let h () = w () let p () f !pure = f () let a = p let q = a () let main () = q h";
        const PRELUDE: &str = "operation emit : i32 -> unit !{output}";
        let mut work = 1 << 20;
        let failure = analyze_with_prelude(
            SOURCE,
            1,
            Prelude {
                source: PRELUDE,
                revision: 2,
                contracts: &[],
            },
            &mut work,
        )
        .err()
        .expect("expected effect conflict");
        let report = Report {
            ticket: Ticket {
                owner: 1,
                revision: 1,
            },
            outcome: Outcome::Rejected,
            result: Err(EvalError::Check(failure)),
        };
        let display = render(&report, 1, SOURCE, |revision| {
            (revision == 2).then_some(PRELUDE)
        })
        .unwrap();
        assert_eq!(
            display.text,
            include_str!("../../../../diagnostic/tests/fixtures/conflict.human")
        );
        assert!(!display.truncated);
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
    #[test]
    #[ignore = "measurement; run with --ignored --nocapture"]
    fn measure_brief_rendering() {
        use glia_frontend::analysis::{analyze_with_prelude, Prelude};
        use std::time::Instant;
        const SOURCE: &str = "let w () = perform emit 7 let h () = w () let p () f !pure = f () let a = p let q = a () let main () = q h";
        const PRELUDE: &str = "operation emit : i32 -> unit !{output}";
        let mut work = 1 << 20;
        let failure = analyze_with_prelude(
            SOURCE,
            1,
            Prelude {
                source: PRELUDE,
                revision: 2,
                contracts: &[],
            },
            &mut work,
        )
        .err()
        .expect("expected effect conflict");
        let conflict = Report {
            ticket: Ticket {
                owner: 1,
                revision: 1,
            },
            outcome: Outcome::Rejected,
            result: Err(EvalError::Check(failure)),
        };
        let mismatch = report(Err(EvalError::Check(analysis::Failure::Mismatch {
            site: Origin {
                source: 4,
                span: 7..9,
            },
            expected: Constructor::I32,
            actual: Constructor::Unit,
        })));
        let syntax = report(Err(EvalError::Check(analysis::Failure::Parse {
            revision: 4,
            diagnostic: glia_frontend::Diagnostic {
                kind: DiagnosticKind::Syntax,
                span: 18..19,
                line: 1,
                column: 19,
                expected: "an operand",
                found: Some(")".into()),
            },
        })));
        let interrupted = report(Err(EvalError::Cancelled));
        let oversized = report(Err(EvalError::Check(analysis::Failure::Parse {
            revision: 4,
            diagnostic: glia_frontend::Diagnostic {
                kind: DiagnosticKind::Syntax,
                span: 0..1,
                line: 1,
                column: 1,
                expected: "token",
                found: Some("a".repeat(10_000)),
            },
        })));
        let cases: [(&str, &Report, &str, &str); 5] = [
            ("effect_conflict", &conflict, SOURCE, PRELUDE),
            ("type_mismatch", &mismatch, "double ()", ""),
            ("syntax_error", &syntax, "let main () = 1 + )", ""),
            ("interruption", &interrupted, "double ()", ""),
            ("oversized_fallback", &oversized, "a", ""),
        ];
        for (name, report, source, prelude) in cases {
            let iterations = 1_000;
            let start = Instant::now();
            let mut bytes = 0;
            for _ in 0..iterations {
                let display = render(report, report.ticket.revision(), source, |revision| {
                    (revision == 2 && !prelude.is_empty()).then_some(prelude)
                })
                .unwrap();
                bytes = display.text.len();
            }
            let elapsed = start.elapsed();
            eprintln!(
                "{name}: bytes={bytes} iterations={iterations} total_ms={:.3} ns_iter={}",
                elapsed.as_secs_f64() * 1_000.0,
                elapsed.as_nanos() / iterations
            );
        }
    }
}
