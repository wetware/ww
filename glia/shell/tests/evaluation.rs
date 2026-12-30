//! Drive the real Cell session through the native codec. Each typed report
//! belongs to one consumed ticket, independent of the wire disposition.
#![cfg(feature = "session")]

use glia_frontend::{
    analysis::Failure,
    types::{Constructor, Error, Origin},
};
use glia_shell::{
    transport::{Action, Change, Client, Control, Endpoint, Event, Fault},
    AdmissionFailure, EvalError, Outcome, PasteFraming, Report, Scalar, Shell, Ticket,
};
use std::future::{pending, Future};
use std::num::NonZeroU64;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Instant;

const WORK: u32 = 1_000_000;
const FUEL: u32 = 10_000;

fn ready<T>(f: impl Future<Output = T>) -> T {
    match pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("a nonblocking control hook must not stall"),
    }
}

async fn idle(_: &mut Endpoint) {}

struct Driver {
    client: Client,
    shell: Shell,
}

impl Driver {
    fn new() -> Self {
        let id = NonZeroU64::new(1).unwrap();
        let mut d = Self {
            client: Client::new(id, PasteFraming::Reliable),
            shell: Shell::accepting(),
        };
        assert_eq!(d.send(), None);
        assert_eq!(d.receive(), Event::Ready);
        d
    }

    fn send(&mut self) -> Option<Ticket> {
        let frame = self.client.next_write().unwrap().unwrap();
        let mut input = frame.as_slice();
        let ticket = self.shell.receive(&mut input).unwrap();
        assert!(input.is_empty());
        ticket
    }

    fn receive(&mut self) -> Event {
        let frame = self.shell.next_write().unwrap().unwrap();
        self.client.receive(&mut frame.as_slice()).unwrap().unwrap()
    }

    fn edit(&mut self, text: &str) {
        let range = 0..self.shell.draft().unwrap().len();
        self.client.request(Action::Edit { range, text }).unwrap();
        assert_eq!(self.send(), None);
        assert_eq!(self.receive(), Event::Draft(Change::Applied));
    }

    fn begin(&mut self, text: &str) -> Ticket {
        self.edit(text);
        self.client.request(Action::Submit).unwrap();
        let ticket = self.send().unwrap();
        assert_eq!(self.receive(), Event::Pending(ticket.revision()));
        ticket
    }

    fn finish(&mut self, ticket: Ticket, work: u32, fuel: u32) -> Report {
        let report = ready(self.shell.evaluate(ticket, work, fuel, idle)).unwrap();
        assert_eq!(report.ticket, ticket);
        assert_eq!(
            self.receive(),
            Event::Finished(ticket.revision(), report.outcome)
        );
        assert!(self.shell.next_write().unwrap().is_none());
        report
    }

    fn run(&mut self, text: &str) -> Report {
        let ticket = self.begin(text);
        self.finish(ticket, WORK, FUEL)
    }

    fn succeeds(&mut self, text: &str, expected: Scalar) {
        let report = self.run(text);
        assert_eq!(report.outcome, Outcome::Consumed, "{text}: {report:?}");
        assert_eq!(report.result, Ok(expected), "{text}");
    }
}

#[test]
fn retained_session_evaluates_42_before_and_after_rejection() {
    let mut d = Driver::new();
    let transcript = [
        ("let x = 21", Ok(Scalar::I32(21))),
        ("let double x = x * 2", Ok(Scalar::Function)),
        ("double x", Ok(Scalar::I32(42))),
        (
            "double ()",
            Err(EvalError::Check(Failure::Mismatch {
                site: Origin {
                    source: 4,
                    span: 7..9,
                },
                expected: Constructor::I32,
                actual: Constructor::Unit,
            })),
        ),
        ("double x", Ok(Scalar::I32(42))),
    ];
    for (i, (source, expected)) in transcript.into_iter().enumerate() {
        let report = d.run(source);
        let revision = report.ticket.revision();
        println!(
            "{revision}  {source}  {:?}  {:?}",
            report.outcome, report.result
        );
        assert_eq!(revision as usize, i + 1);
        assert_eq!(report.result, expected);
        let display = d.client.take_display().unwrap();
        assert_eq!(
            display.text,
            [
                "- : i32 = 21",
                "- : i32 -> i32 = <fun>",
                "- : i32 = 42",
                "error: this expression has type `unit`, but `i32` is required\n  --> source revision 4, line 1, column 8\n   |\n 1 | double ()\n   |        ^^\n  = help: Use an expression with type `i32`.\n",
                "- : i32 = 42",
            ][i]
        );
        assert!(!display.truncated);
        assert_eq!(d.client.take_display(), None);
        if i == 3 {
            assert_eq!(report.outcome, Outcome::Rejected);
            assert_eq!(d.shell.draft(), Some("double ()"));
            assert_eq!(d.shell.source(revision), None);
        } else {
            assert_eq!(report.outcome, Outcome::Consumed);
            let live = source.starts_with("let ");
            assert_eq!(
                d.shell.source(revision),
                live.then_some(source),
                "only live named definitions retain source"
            );
        }
    }

    d.edit("1 )");
    d.client.request(Action::Submit).unwrap();
    assert_eq!(d.send(), None);
    assert!(matches!(d.receive(), Event::Error { .. }));
    assert_eq!(d.shell.draft(), Some("1 )"));
    d.succeeds("double x", Scalar::I32(42));
    d.client.request(Action::Eof(0)).unwrap();
    assert_eq!(d.send(), None);
    assert_eq!(d.receive(), Event::Closed);
    assert!(d.shell.is_closed());
    assert_eq!(d.shell.source(1), None);
    d.shell.eof().unwrap();
}

#[test]
fn string_diagnostics_do_not_extend_scalar_admission() {
    let mut d = Driver::new();
    d.succeeds("let double x = x * 2", Scalar::Function);
    let mismatch = d.run(r#"double "21""#);
    assert_eq!(mismatch.outcome, Outcome::Rejected);
    assert_eq!(
        d.client.take_display().unwrap().text,
        "error: this expression has type `string`, but `i32` is required\n  --> source revision 2, line 1, column 8\n   |\n 1 | double \"21\"\n   |        ^^^^\n  = help: Use an expression with type `i32`.\n"
    );
    let shadow = d.run(r#"let double = "other""#);
    assert_eq!(shadow.outcome, Outcome::Rejected);
    assert!(matches!(
        shadow.result,
        Err(EvalError::Admission(AdmissionFailure::Unsupported(_)))
    ));
    d.succeeds("double 21", Scalar::I32(42));
}

#[test]
fn bootstrap_interrupt_matches_only_one_pending_action_and_preserves_stream_order() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    let ticket = d.begin("let x = 0");
    let (control, key) = d.client.interrupt_with_bootstrap(Instant::now());
    assert!(matches!(control, Control::Deadline(_)));
    let key = key.unwrap();
    assert_eq!(key, d.shell.interrupt_key().unwrap());
    assert!(d.client.next_write().unwrap().is_none());
    assert_eq!(d.client.take_display(), None);
    let report = ready(
        d.shell
            .evaluate(ticket, WORK, FUEL, async |cell: &mut Endpoint| {
                for index in [0, 8, 12] {
                    let mut foreign = key.clone();
                    foreign[index] ^= 1;
                    assert_eq!(cell.interrupt_pending(&foreign), Err(Fault::Protocol));
                }
                assert_eq!(cell.interrupt_pending(&[]), Err(Fault::Protocol));
                cell.interrupt_pending(&key).unwrap();
                assert_eq!(cell.interrupt_pending(&key), Err(Fault::Protocol));
            }),
    )
    .unwrap();
    assert_eq!(report.result, Err(EvalError::Cancelled));
    assert_eq!(d.receive(), Event::Cancelling(2));
    assert!(!d.client.editing());
    assert_eq!(
        d.receive(),
        Event::Finished(2, Outcome::CancelledBeforeStart)
    );
    assert_eq!(
        d.client.take_display().unwrap().text,
        "error: the operation was interrupted before it finished\n  = help: Try again when you are ready.\n"
    );
    let next = d.begin("x * 2");
    let report = ready(
        d.shell
            .evaluate(next, WORK, FUEL, async |cell: &mut Endpoint| {
                assert_eq!(cell.interrupt_pending(&key), Err(Fault::Protocol));
            }),
    )
    .unwrap();
    assert_eq!(report.result, Ok(Scalar::I32(42)));
    assert_eq!(d.receive(), Event::Finished(3, Outcome::Consumed));
    assert_eq!(d.client.take_display().unwrap().text, "- : i32 = 42");

    // At an editing prompt the same API must still send an ordered discard.
    d.edit("do not submit");
    let (_, key) = d.client.interrupt_with_bootstrap(Instant::now());
    assert!(key.is_none());
    assert!(d.send().is_none());
    assert_eq!(d.receive(), Event::Discarded);
    assert_eq!(d.shell.draft(), Some(""));
}

#[test]
fn malformed_display_or_launch_fails_closed() {
    let mut client = Client::new(NonZeroU64::MIN, PasteFraming::Reliable);
    let mut hello = client.next_write().unwrap().unwrap();
    hello[8..16].fill(0);
    let mut shell = Shell::accepting();
    assert_eq!(shell.receive(&mut hello.as_slice()), Err(Fault::Protocol));
    assert!(shell.is_closed());
    for (offset, bad) in [(3, 20), (24, 1), (28, 1), (34, 2), (35, 255)] {
        let mut d = Driver::new();
        let ticket = d.begin("21");
        ready(d.shell.evaluate(ticket, WORK, FUEL, idle)).unwrap();
        let mut frame = d.shell.next_write().unwrap().unwrap();
        frame[offset] = bad;
        assert_eq!(
            d.client.receive(&mut frame.as_slice()),
            Err(Fault::Protocol)
        );
        assert!(d.client.take_display().is_none());
        assert!(!d.client.editing());
    }
}

#[test]
fn lexical_capture_survives_shadowing_aliases_and_eviction() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    d.succeeds("let saved = x", Scalar::I32(21));
    d.succeeds("let f y = x + y", Scalar::Function);
    d.succeeds("let old = (f)", Scalar::Function);
    d.succeeds("let g x = f x - x", Scalar::Function);
    d.succeeds("let x = 9", Scalar::I32(9));
    d.succeeds("let f x = x * 2", Scalar::Function);
    for _ in 0..33 {
        d.succeeds("g 5", Scalar::I32(21));
    }
    d.succeeds("old saved", Scalar::I32(42));
    d.succeeds("f x", Scalar::I32(18));
    d.succeeds("(old) (f x)", Scalar::I32(39));
    d.succeeds("let f n = f n + 1", Scalar::Function);
    d.succeeds("f 10", Scalar::I32(21));
    assert_eq!(d.shell.source(1), Some("let x = 21"));
}

#[test]
fn wraps_at_i32_and_preserves_operand_order() {
    let mut d = Driver::new();
    d.succeeds("()", Scalar::Unit);
    d.succeeds("let _ = 1 + 2 * 3 - 4", Scalar::I32(3));
    d.succeeds("2147483647 + 1", Scalar::I32(i32::MIN));
    d.succeeds("-2147483648 - 1", Scalar::I32(i32::MAX));
    d.succeeds("let neg x = -x", Scalar::Function);
    d.succeeds("neg (-2147483648)", Scalar::I32(i32::MIN));
    d.succeeds("let double x = x * 2", Scalar::Function);
    d.succeeds("double (double 3)", Scalar::I32(12));
    d.succeeds("double 2147483647", Scalar::I32(-2));
    d.succeeds("100 - double 3 - neg 4", Scalar::I32(98));
}

#[test]
fn independent_sessions_refuse_foreign_and_spent_tickets() {
    let (mut a, mut b) = (Driver::new(), Driver::new());
    let x = a.begin("let x = 21");
    let y = b.begin("x");
    assert_eq!(x.revision(), y.revision());
    assert_eq!(
        ready(b.shell.evaluate(x, WORK, FUEL, idle)),
        Err(Fault::Protocol)
    );
    assert_eq!(a.finish(x, WORK, FUEL).result, Ok(Scalar::I32(21)));
    assert_eq!(
        ready(a.shell.evaluate(x, WORK, FUEL, idle)),
        Err(Fault::Protocol)
    );
    assert!(matches!(
        b.finish(y, WORK, FUEL).result,
        Err(EvalError::Check(Failure::Unresolved(_)))
    ));
    b.succeeds("let x = 7", Scalar::I32(7));
    a.succeeds("x", Scalar::I32(21));
    a.shell.disconnect();
    b.succeeds("x", Scalar::I32(7));
}

#[test]
fn exact_fuel_proves_delayed_bodies_and_single_initialization() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    let ticket = d.begin("let double x = x * 2");
    // Closure creation costs one. The body alone would require four.
    assert_eq!(d.finish(ticket, WORK, 1).result, Ok(Scalar::Function));

    // Two references (4), invocation (3), formal (2), literal and multiply (2).
    let ticket = d.begin("let x = double x");
    let report = d.finish(ticket, WORK, 10);
    assert_eq!(
        report.result,
        Err(EvalError::Fuel(Origin {
            source: 2,
            span: 15..20
        }))
    );
    assert_eq!(report.outcome, Outcome::Consumed);
    assert_eq!(d.shell.source(3), None);
    d.succeeds("x", Scalar::I32(21));
    let ticket = d.begin("let y = double x");
    assert_eq!(d.finish(ticket, WORK, 11).result, Ok(Scalar::I32(42)));
    d.succeeds("let x = 4", Scalar::I32(4));
    // Only the two units for the lookup are available. No initializer can run.
    for _ in 0..2 {
        let ticket = d.begin("y");
        assert_eq!(d.finish(ticket, WORK, 2).result, Ok(Scalar::I32(42)));
    }
}

#[test]
fn check_and_admission_limits_restore_the_editor_and_previous_value() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    let ticket = d.begin("let x = 1");
    let result = d.finish(ticket, 0, FUEL);
    assert_eq!(result.outcome, Outcome::Rejected);
    assert_eq!(
        result.result,
        Err(EvalError::Check(Failure::Resource(Error::WorkLimit)))
    );
    assert_eq!(d.shell.draft(), Some("let x = 1"));
    assert_eq!(d.shell.source(2), None);
    let rejected = d.run("let x = [1]");
    assert!(matches!(
        rejected.result,
        Err(EvalError::Admission(AdmissionFailure::Unsupported(_)))
    ));
    assert_eq!(rejected.outcome, Outcome::Rejected);
    assert_eq!(d.shell.source(3), None);
    d.succeeds("x * 2", Scalar::I32(42));
}

#[test]
fn bounded_frames_and_operands_recover_without_using_the_native_call_stack() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    d.succeeds("let f a = a * 2", Scalar::Function);
    for _ in 0..127 {
        d.succeeds("let f a = f a + 0", Scalar::Function);
    }
    d.succeeds("f x", Scalar::I32(42));
    d.succeeds("let f a = f a + 0", Scalar::Function);
    let report = d.run("let x = f x");
    assert!(
        matches!(report.result, Err(EvalError::CallLimit(_))),
        "{report:?}"
    );
    assert_eq!(report.outcome, Outcome::Consumed);
    d.succeeds("x * 2", Scalar::I32(42));

    let full = format!("let x = {}0{}", "1 + (".repeat(1024), ")".repeat(1024));
    let report = d.run(&full);
    assert!(
        matches!(report.result, Err(EvalError::OperandLimit(_))),
        "{report:?}"
    );
    assert_eq!(report.outcome, Outcome::Consumed);
    d.succeeds("x * 2", Scalar::I32(42));
}

#[test]
fn cooperative_interrupt_before_start_during_work_and_at_publication() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    d.succeeds("let double x = x * 2", Scalar::Function);
    d.succeeds(
        "let rec down n = if n > 0 then down (n - 1) else 0",
        Scalar::Function,
    );
    let long = format!("let x = {}1", "1 + ".repeat(128));
    for (source, stop, outcome) in [
        ("let x = 0", 1, Outcome::CancelledBeforeStart),
        (long.as_str(), 2, Outcome::Consumed),
        ("let x = down 10000", 3, Outcome::Consumed),
        ("let x = double x", 2, Outcome::Consumed),
        (
            "let rec double n = n + 4 and more n = double n",
            2,
            Outcome::Consumed,
        ),
    ] {
        let ticket = d.begin(source);
        let mut polls = 0;
        let client = &mut d.client;
        let result = ready(
            d.shell
                .evaluate(ticket, WORK, FUEL, async |cell: &mut Endpoint| {
                    polls += 1;
                    if polls == stop {
                        assert!(matches!(
                            client.interrupt(Instant::now()),
                            Control::Deadline(_)
                        ));
                        let frame = client.next_write().unwrap().unwrap();
                        assert!(cell.receive(&mut frame.as_slice()).unwrap().is_none());
                        assert_eq!(cell.cancellation(), Some(ticket));
                        assert_eq!(cell.cancellation(), None);
                    }
                }),
        )
        .unwrap();
        assert_eq!(polls, stop);
        assert_eq!(result.result, Err(EvalError::Cancelled));
        assert_eq!(result.outcome, outcome);
        assert_eq!(d.receive(), Event::Cancelling(ticket.revision()));
        assert!(!d.client.editing());
        assert_eq!(d.receive(), Event::Finished(ticket.revision(), outcome));
        assert_eq!(d.shell.source(ticket.revision()), None);
        d.succeeds("double x", Scalar::I32(42));
    }
}

#[test]
fn dropping_an_in_flight_future_or_losing_transport_never_reopens_a_session() {
    for suspend_at in [1, 2] {
        let mut d = Driver::new();
        d.succeeds("let x = 21", Scalar::I32(21));
        let ticket = d.begin("let x = x * 2");
        let mut polls = 0;
        {
            let future = pin!(d
                .shell
                .evaluate(ticket, WORK, FUEL, async |_: &mut Endpoint| {
                    polls += 1;
                    if polls == suspend_at {
                        pending::<()>().await;
                    }
                }));
            assert!(future
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending());
        }
        assert_eq!(polls, suspend_at);
        assert!(d.shell.is_closed());
        assert!(d.shell.source(1).is_none());
        assert_eq!(
            ready(d.shell.evaluate(ticket, WORK, FUEL, idle)),
            Err(Fault::Protocol)
        );
    }
    let mut d = Driver::new();
    let ticket = d.begin("let x = 1");
    assert_eq!(
        ready(
            d.shell
                .evaluate(ticket, WORK, FUEL, async |cell: &mut Endpoint| {
                    cell.disconnect()
                })
        ),
        Err(Fault::Disconnected)
    );
    assert!(d.shell.is_closed());
    assert!(d.shell.next_write().unwrap().is_none());
}

#[test]
fn interrupt_queued_before_first_poll_never_starts_the_shadow() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    let ticket = d.begin("let x = 0");
    assert!(matches!(
        d.client.interrupt(Instant::now()),
        Control::Deadline(_)
    ));
    assert_eq!(d.send(), None);
    assert_eq!(d.receive(), Event::Cancelling(ticket.revision()));
    let report = d.finish(ticket, 0, 0);
    assert_eq!(report.result, Err(EvalError::Cancelled));
    assert_eq!(report.outcome, Outcome::CancelledBeforeStart);
    assert_eq!(d.shell.source(ticket.revision()), None);
    d.succeeds("x * 2", Scalar::I32(42));
}

#[path = "../../frontend/tests/fixtures/faults.rs"]
mod faults;

#[test]
fn stack_reservation_is_fallible_before_start_and_execution_needs_no_allocation() {
    use faults::TRIAL;
    let setup = || {
        let mut d = Driver::new();
        d.succeeds("let x = 21", Scalar::I32(21));
        d.succeeds("let double x = x * 2", Scalar::Function);
        let t = d.begin("let x = double x");
        (d, t)
    };
    let (mut d, ticket) = setup();
    let mut allocations = Vec::with_capacity(2);
    TRIAL.set(Some((0, 0)));
    let report = ready(
        d.shell
            .evaluate(ticket, WORK, FUEL, async |_: &mut Endpoint| {
                allocations.push(TRIAL.take().unwrap().0);
                TRIAL.set(Some((0, 0)));
            }),
    );
    TRIAL.take();
    assert_eq!(report.unwrap().result, Ok(Scalar::I32(42)));
    let [before_start, while_running] = allocations[..] else {
        panic!()
    };
    assert_eq!(while_running, 0);
    // The final two reservations before the first control hook are
    // the continuation and operand buffers.
    for fail in [before_start - 1, before_start] {
        let (mut d, ticket) = setup();
        TRIAL.set(Some((0, fail)));
        let report = ready(d.shell.evaluate(ticket, WORK, FUEL, idle));
        TRIAL.take();
        let report = report.unwrap();
        assert_eq!(report.outcome, Outcome::Rejected);
        assert_eq!(
            report.result,
            Err(EvalError::Admission(AdmissionFailure::Graph(
                Error::Allocation
            )))
        );
        assert_eq!(d.receive(), Event::Finished(3, Outcome::Rejected));
        assert_eq!(d.shell.draft(), Some("let x = double x"));
        assert_eq!(d.shell.source(3), None);
        d.succeeds("double x", Scalar::I32(42));
    }
}

#[test]
fn a_failed_completion_frame_after_publication_invalidates_the_owner() {
    use faults::TRIAL;
    let mut d = Driver::new();
    let ticket = d.begin("let x = 21");
    let mut polls = 0;
    let report = ready(
        d.shell
            .evaluate(ticket, WORK, FUEL, async |_: &mut Endpoint| {
                polls += 1;
                if polls == 2 {
                    // Fail the display allocation after publication.
                    TRIAL.set(Some((0, 1)));
                }
            }),
    );
    TRIAL.take();
    assert_eq!(report, Err(Fault::Allocation));
    assert!(d.shell.is_closed());
    assert_eq!(d.shell.source(1), None);
    assert_eq!(d.shell.next_write(), Ok(None));
    assert_eq!(
        ready(d.shell.evaluate(ticket, WORK, FUEL, idle)),
        Err(Fault::Protocol)
    );
}

#[test]
fn bool_mismatch_preserves_scalar_bindings() {
    let mut d = Driver::new();
    d.succeeds("let double x = x * 2", Scalar::Function);
    assert_eq!(d.run("double true").outcome, Outcome::Rejected);
    assert_eq!(
        d.client.take_display().unwrap().text,
        "error: this expression has type `bool`, but `i32` is required\n  --> source revision 2, line 1, column 8\n   |\n 1 | double true\n   |        ^^^^\n  = help: Use an expression with type `i32`.\n"
    );
    d.succeeds("double 21", Scalar::I32(42));
}

#[test]
fn patterns_distinguish_incomplete_coverage_from_unsupported_execution() {
    let mut d = Driver::new();
    d.succeeds("let n = 21", Scalar::I32(21));
    let bad = d.run("match None { case Some n -> n }");
    assert_eq!(bad.outcome, Outcome::Rejected);
    assert!(d
        .client
        .take_display()
        .unwrap()
        .text
        .contains("match does not cover every case"));
    for source in [
        "Some n",
        "[n]",
        "match [n] { case [] -> 0 case [x, .._] -> x }",
    ] {
        let result = d.run(source);
        assert_eq!(result.outcome, Outcome::Rejected);
        assert!(matches!(
            result.result,
            Err(EvalError::Admission(AdmissionFailure::Unsupported(_)))
        ));
    }
    let supported = d.run("let (n, _) = (0, n) in n");
    assert_eq!(supported.outcome, Outcome::Consumed);
    assert_eq!(supported.result, Ok(Scalar::I32(0)));
    d.succeeds("n * 2", Scalar::I32(42));
}

#[test]
fn discarded_function_does_not_panic_or_retain_source() {
    let mut fresh = Driver::new();
    let report = fresh.run("let _ x = x + 1");
    assert_eq!(report.outcome, Outcome::Consumed);
    assert_eq!(report.result, Ok(Scalar::Function));
    assert_eq!(fresh.shell.source(1), None);
    fresh.succeeds("21", Scalar::I32(21));

    let mut retained = Driver::new();
    retained.succeeds("let x = 21", Scalar::I32(21));
    let report = retained.run("let _ y = y + 1");
    assert_eq!(report.outcome, Outcome::Consumed);
    assert_eq!(report.result, Ok(Scalar::Function));
    assert_eq!(retained.shell.source(1), Some("let x = 21"));
    assert_eq!(retained.shell.source(2), None);
    retained.succeeds("x", Scalar::I32(21));
    retained.succeeds("21", Scalar::I32(21));
}

#[test]
fn releases_captures_only_after_the_last_function_alias_is_displaced() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    d.succeeds("let saved = x", Scalar::I32(21));
    d.succeeds("let add n = x + n", Scalar::Function);
    d.succeeds("let old = add", Scalar::Function);
    d.succeeds("let twice n = old n + old n", Scalar::Function);
    d.succeeds("let x = 99", Scalar::I32(99));
    d.succeeds("let add n = n * 2", Scalar::Function);
    d.succeeds("let old = add", Scalar::Function);
    d.succeeds("twice 0", Scalar::I32(42));
    for n in [1, 3, 4, 5] {
        assert!(d.shell.source(n).is_some());
    }
    d.succeeds("let twice = add", Scalar::Function);
    for n in [1, 3, 4, 5] {
        assert_eq!(d.shell.source(n), None);
    }
    d.succeeds("twice saved", Scalar::I32(42));
    d.succeeds("x", Scalar::I32(99));
}

#[test]
fn redefinition_does_not_retain_initializer_inputs() {
    let mut d = Driver::new();
    d.succeeds("let x = 21", Scalar::I32(21));
    d.succeeds("let saved = x", Scalar::I32(21));
    // Exceeds the retained code budget if every obsolete body survives.
    for i in 1..=2100 {
        d.succeeds("let x = x + 1", Scalar::I32(21 + i));
        assert!(d
            .shell
            .source(if i == 1 { 1 } else { i as u32 + 1 })
            .is_none());
    }
    d.succeeds("saved + x", Scalar::I32(2142));
}

#[test]
fn recursion_preserves_frames_fuel_and_lexical_identity() {
    let mut d = Driver::new();
    d.succeeds(
        "let rec sum n = if n == 0 then 0 else n + sum (n - 1)",
        Scalar::Function,
    );
    d.succeeds("sum 10", Scalar::I32(55));
    assert!(matches!(
        d.run("sum 150").result,
        Err(EvalError::CallLimit(_))
    ));
    d.succeeds("sum 2", Scalar::I32(3));
    d.succeeds(
        "let rec down n = if n > 0 then (down (n - 1)) else 42",
        Scalar::Function,
    );
    let ticket = d.begin("down 100000");
    assert_eq!(
        d.finish(ticket, WORK, 2_000_000).result,
        Ok(Scalar::I32(42))
    );
    assert!(matches!(
        d.run("down 10000").result,
        Err(EvalError::Fuel(_))
    ));
    d.succeeds("let saved = down", Scalar::Function);
    d.succeeds("let down n = n + 1", Scalar::Function);
    d.succeeds("saved 10", Scalar::I32(42));
    d.succeeds("down 10", Scalar::I32(11));
}

#[test]
fn recursive_group_publication_and_failure_are_atomic() {
    let mut d = Driver::new();
    let source = "let rec even n = if n == 0 then 1 else odd (n - 1) and odd n = if n == 0 then 0 else even (n - 1)";
    d.succeeds(source, Scalar::Function);
    d.succeeds("even 500", Scalar::I32(1));
    d.succeeds("odd 501", Scalar::I32(1));
    let ticket = d.begin("let rec even n = n + 1 and odd n = n + 2");
    assert!(matches!(
        d.finish(ticket, WORK, 1).result,
        Err(EvalError::Fuel(_))
    ));
    assert_eq!(d.shell.source(ticket.revision()), None);
    assert!(matches!(
        d.run("let rec even n = n + 2 and odd n = n + ()").result,
        Err(EvalError::Check(_))
    ));
    assert!(matches!(
        d.run("let rec even n = n + 2 and odd n = (n, n)").result,
        Err(EvalError::Admission(_))
    ));
    d.succeeds("even 2", Scalar::I32(1));
    d.succeeds("odd 2", Scalar::I32(0));
    d.succeeds("let saved = odd", Scalar::Function);
    d.succeeds("let even n = n + 1", Scalar::Function);
    d.succeeds("let odd n = n + 2", Scalar::Function);
    d.succeeds("saved 3", Scalar::I32(1));
    d.succeeds("even 3", Scalar::I32(4));
    d.succeeds("odd 3", Scalar::I32(5));
}

#[test]
fn function_valued_conditionals_select_published_unary_functions() {
    let mut d = Driver::new();
    d.succeeds("let f x = x + 1", Scalar::Function);
    d.succeeds("let g x = x + 2", Scalar::Function);
    d.succeeds("if 1 == 1 then f else g", Scalar::Function);
    d.succeeds(
        "if 1 == 2 then f else (if 2 == 2 then g else f)",
        Scalar::Function,
    );
    d.succeeds("(if 1 == 1 then f else g) 41", Scalar::I32(42));
    d.succeeds("(if 1 == 2 then f else g) 41", Scalar::I32(43));
    d.succeeds("let h = if 1 == 1 then f else g", Scalar::Function);
    d.succeeds("h 41", Scalar::I32(42));
    d.succeeds("let saved = h", Scalar::Function);
    d.succeeds("let f x = x + 100", Scalar::Function);
    d.succeeds("let h x = x + 100", Scalar::Function);
    d.succeeds("saved 41", Scalar::I32(42));
    d.succeeds("h 41", Scalar::I32(141));
    d.succeeds("f 41", Scalar::I32(141));
}

#[test]
fn conditional_selection_of_recursive_peer_uses_group_handles() {
    let mut d = Driver::new();
    d.succeeds(
        "let rec a n = if n == 0 then 10 else (if n == 1 then a else b) (n - 1) and b n = a n + 1",
        Scalar::Function,
    );
    d.succeeds("a 1", Scalar::I32(10));
    d.succeeds("a 2", Scalar::I32(11));
    d.succeeds("b 2", Scalar::I32(12));
    d.succeeds("let old = b", Scalar::Function);
    d.succeeds("let rec a n = n + 1 and b n = n + 2", Scalar::Function);
    d.succeeds("old 2", Scalar::I32(12));
}

#[test]
fn mutual_non_tail_recursion_reaches_the_call_limit_and_preserves_bindings() {
    let mut d = Driver::new();
    d.succeeds("let seed = 21", Scalar::I32(21));
    d.succeeds(
        "let rec even n = if n == 0 then seed else 1 + odd (n - 1) and odd n = if n == 0 then 0 else even (n - 1)",
        Scalar::Function,
    );
    d.succeeds("even 4", Scalar::I32(23));
    assert!(matches!(
        d.run("even 1000").result,
        Err(EvalError::CallLimit(_))
    ));
    d.succeeds("even 4", Scalar::I32(23));
    d.succeeds("seed", Scalar::I32(21));
}

#[test]
fn recursive_peers_share_outer_captures_until_the_last_alias_is_displaced() {
    let mut d = Driver::new();
    d.succeeds("let x = 42", Scalar::I32(42));
    let group =
        "let rec a n = if n == 0 then x else b (n - 1) and b n = if n == 0 then x else a (n - 1)";
    d.succeeds(group, Scalar::Function);
    d.succeeds("let saved = b", Scalar::Function);
    d.succeeds("let x = 99", Scalar::I32(99));
    d.succeeds("let a n = n + 1", Scalar::Function);
    d.succeeds("b 500", Scalar::I32(42));
    d.succeeds("let b n = n + 2", Scalar::Function);
    d.succeeds("saved 501", Scalar::I32(42));
    assert_eq!(d.shell.source(2), Some(group));
    d.succeeds("let saved = b", Scalar::Function);
    for revision in 1..=3 {
        assert_eq!(d.shell.source(revision), None);
    }
    d.succeeds("saved 40", Scalar::I32(42));
    d.succeeds("x", Scalar::I32(99));
}

#[test]
fn replacing_both_recursive_members_reclaims_one_group_per_publication() {
    let mut d = Driver::new();
    let group = "let rec a n = b n and b n = if n == 0 then 42 else a (n - 1)";
    d.succeeds(group, Scalar::Function);
    for revision in 1..=512 {
        d.succeeds(group, Scalar::Function);
        assert_eq!(d.shell.source(revision), None);
    }
    d.succeeds("a 2", Scalar::I32(42));
}

#[test]
fn wide_tuple_1024_executes_and_display_is_bounded() {
    let mut d = Driver::new();
    let fields = (0..1024)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let report = d.run(&format!("let wide = ({fields})"));
    assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
    assert!(
        matches!(report.result, Ok(Scalar::Composite { .. })),
        "{report:?}"
    );
    let display = d.client.take_display().unwrap();
    assert!(display.truncated);
    assert!(display.text.starts_with("- : ("), "{}", display.text);
    assert!(display.text.len() <= 4096, "{}", display.text.len());
}
