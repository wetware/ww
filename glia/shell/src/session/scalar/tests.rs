use super::evaluate::Stored;
use super::plan::Resolved;
use super::*;
use crate::{Outcome, PasteFraming};
use glia_frontend::analysis::{ArithmeticOperator, Failure as Check};
use glia_frontend::phrase::Kind;
use glia_frontend::types::{Constructor, JoinSource};
use glia_frontend::Operator;

// Non-cloneable slot markers exercise ownership. No phrase is evaluated.
#[derive(Debug, PartialEq, Eq)]
struct Token(u32);

fn editor() -> Session {
    Session::new(PasteFraming::Reliable).unwrap()
}
fn id(handle: Handle) -> BindingId {
    match handle {
        Handle::User { id, .. } => id,
        Handle::Module { .. } => panic!("expected user handle"),
    }
}

fn index(handle: Handle) -> usize {
    match handle {
        Handle::User { index, .. } => index,
        Handle::Module { .. } => panic!("expected user handle"),
    }
}

fn submit(editor: &mut Session, text: &str) -> Submission {
    editor.edit(0..editor.draft().len(), text).unwrap();
    editor.submit().unwrap().unwrap()
}

fn bind(editor: &mut Session, state: &mut Scalars<Token>, text: &str) -> Handle {
    let input = submit(editor, text);
    let mut work = 10_000;
    let running = state
        .prepare(editor, &input, &mut work)
        .unwrap()
        .begin_evaluation(editor)
        .unwrap();
    let id = running
        .publish(editor, Token(input.ticket().revision()))
        .unwrap();
    editor.finish(input, Outcome::Consumed).unwrap();
    Handle::User {
        member: 0,
        index: state.store.revisions.len() - 1,
        id,
    }
}

#[test]
fn owns_original_formal_body_and_both_call_joins_across_rejection() {
    let mut e = editor();
    let mut s = Scalars::new(&e);
    let x = bind(&mut e, &mut s, "let x = 21");
    let double = bind(&mut e, &mut s, "let double x = x * 2");
    let (plan, _) = s.store.lookup(double).unwrap();
    let def = plan.definition().unwrap();
    let formal = def.parameter.unwrap();
    assert_ne!(formal, id(x));
    assert_eq!(def.parameter_origin.as_ref().unwrap().span, 11..12);
    assert_eq!(def.origin.source, 2);
    let [param, two, mul] = plan.plan.operations() else {
        panic!()
    };
    let Kind::Load(reference) = &param.kind else {
        panic!()
    };
    assert_eq!(reference.binding, formal);
    assert_eq!(two.kind, Kind::I32(2));
    let Kind::Arithmetic(ArithmeticOperator::Infix(Operator::Multiply)) = &mul.kind else {
        panic!()
    };
    let (effect, operator) = mul.arithmetic.as_ref().unwrap();
    assert_eq!(&s.source(2).unwrap()[operator.clone()], "*");
    assert_eq!(
        mul.origin,
        Origin {
            source: 2,
            span: 15..20
        }
    );
    assert_eq!(mul.result.evaluation, effect.row());
    assert_ne!(plan.plan.effect(), *effect);

    for revision in 3..=5 {
        let mut work = 10_000;
        if revision == 4 {
            let input = submit(&mut e, "double ()");
            assert_eq!(
                s.prepare(&e, &input, &mut work).err(),
                Some(Rejected::Check(Check::Mismatch {
                    site: Origin {
                        source: 4,
                        span: 7..9
                    },
                    expected: Constructor::I32,
                    actual: Constructor::Unit,
                }))
            );
            e.finish(input, Outcome::Rejected).unwrap();
            assert_eq!(e.draft(), "double ()");
            assert_eq!(s.source(4), None);
            continue;
        }
        let input = submit(&mut e, "double x");
        let running = s
            .prepare(&e, &input, &mut work)
            .unwrap()
            .begin_evaluation(&e)
            .unwrap();
        let [arg, call_op] = running.plan.plan.operations() else {
            panic!()
        };
        let Kind::Load(reference) = &arg.kind else {
            panic!()
        };
        assert_eq!(reference.binding, id(x));
        let Kind::Call(reference) = &call_op.kind else {
            panic!()
        };
        assert_eq!(reference.binding, id(double));
        let [call] = running.plan.calls() else {
            panic!()
        };
        assert_eq!(call.operation, 1);
        assert!(!call.tail);
        assert_eq!(
            call.reference_origin,
            Origin {
                source: revision,
                span: 0..6
            }
        );
        assert_eq!(
            call_op.origin,
            Origin {
                source: revision,
                span: 0..8
            }
        );
        assert_eq!(call.argument, arg.result);
        assert_eq!(call.latent.source(), JoinSource::Call(reference.instance));
        assert_eq!(call.effect, running.plan.plan.effect());
        assert_eq!(call_op.result, running.plan.plan.judgment());
        assert_eq!(call_op.result.evaluation, call.effect.row());
        assert_eq!(running.store().lookup(x).unwrap().1, Some(&Token(1)));
        assert_eq!(running.publish(&e, Token(999)), Err(Token(999)));
        e.finish(input, Outcome::Consumed).unwrap();
    }
}

#[test]
fn aliases_and_captures_keep_original_slots_after_shadow_and_history_eviction() {
    let mut e = editor();
    let mut s = Scalars::new(&e);
    let x = bind(&mut e, &mut s, "let x = 21");
    let f = bind(&mut e, &mut s, "let f y = x + y");
    let alias = bind(&mut e, &mut s, "let copy = f");
    let next = bind(&mut e, &mut s, "let x = 9");
    assert_ne!(next, x);
    for _ in 0..33 {
        let input = submit(&mut e, "(copy) x");
        let mut work = 10_000;
        let running = s
            .prepare(&e, &input, &mut work)
            .unwrap()
            .begin_evaluation(&e)
            .unwrap();
        let [arg, call] = running.plan.plan.operations() else {
            panic!()
        };
        let Kind::Load(reference) = &arg.kind else {
            panic!()
        };
        assert_eq!(reference.binding, id(next));
        let Kind::Call(reference) = &call.kind else {
            panic!()
        };
        assert_eq!(reference.binding, id(alias));
        assert_eq!(reference.original, id(f));
        assert_eq!(running.plan.calls()[0].reference_origin.span, 1..5);
        drop(running);
        e.finish(input, Outcome::Consumed).unwrap();
    }
    let (captured, _) = s.store.lookup(f).unwrap();
    let Kind::Load(reference) = &captured.plan.operations()[0].kind else {
        panic!()
    };
    assert_eq!(reference.binding, id(x));
    assert_eq!(captured.refs[0], Resolved::Prior(x));
    let (alias_plan, _) = s.store.lookup(alias).unwrap();
    assert_eq!(alias_plan.definition().unwrap().alias, Some(id(f)));
    assert_eq!(s.source(1), Some("let x = 21"));
    assert_eq!(s.store.lookup(x).unwrap().1, Some(&Token(1)));
}

#[test]
fn cancellation_before_start_and_abandonment_after_start_release_source() {
    let mut e = editor();
    let mut s = Scalars::new(&e);
    let x = bind(&mut e, &mut s, "let x = 21");
    let mut work = 10_000;
    let input = submit(&mut e, "let x = ()");
    let ready = s.prepare(&e, &input, &mut work).unwrap();
    assert_eq!(e.cancel(), Some(input.ticket()));
    assert!(ready.begin_evaluation(&e).is_none());
    e.finish(input, Outcome::CancelledBeforeStart).unwrap();
    assert_eq!(s.source(2), None);

    let input = submit(&mut e, "let x = ()");
    let active = s
        .prepare(&e, &input, &mut work)
        .unwrap()
        .begin_evaluation(&e)
        .unwrap();
    let abandoned = active.plan.first_target().unwrap();
    assert_eq!(e.cancel(), Some(input.ticket()));
    assert_eq!(active.publish(&e, Token(3)), Err(Token(3)));
    e.finish(input, Outcome::Consumed).unwrap();
    assert_eq!(s.source(3), None);
    assert_eq!(s.store.revisions.len(), 1);
    assert!(s
        .store
        .lookup(Handle::User {
            member: 0,
            index: 1,
            id: abandoned
        })
        .is_none());
    let saved = bind(&mut e, &mut s, "let saved = x");
    let (plan, _) = s.store.lookup(saved).unwrap();
    assert_eq!(plan.definition().unwrap().binding, id(saved));
    let Kind::Load(reference) = &plan.plan.operations()[0].kind else {
        panic!()
    };
    assert_eq!(reference.binding, id(x));
    assert_eq!(plan.refs[0], Resolved::Prior(x));
}

#[test]
fn foreign_owner_stale_ticket_and_mismatched_handle_cannot_access_another_session() {
    let (mut a, mut b) = (editor(), editor());
    let (mut left, mut right) = (Scalars::new(&a), Scalars::new(&b));
    let x = bind(&mut a, &mut left, "let x = 1");
    let y = bind(&mut b, &mut right, "let x = 2");
    assert_eq!(index(x), index(y));
    assert!(left.store.lookup(y).is_none());
    let s = submit(&mut a, "x");
    let t = submit(&mut b, "x");
    let mut work = 10_000;
    assert!(left.prepare(&b, &t, &mut work).is_err());
    let ready = left.prepare(&a, &s, &mut work).unwrap();
    assert!(ready.begin_evaluation(&b).is_none());
    assert_eq!(
        left.prepare(&a, &s, &mut work).err(),
        Some(Rejected::Check(Check::InvalidHandle))
    );
    assert!(left.store.source(2).is_none());
    a.finish(s, Outcome::Rejected).unwrap();
    b.finish(t, Outcome::Rejected).unwrap();
}

#[test]
fn exact_work_budget_and_limits_fail_before_publication() {
    let text = "let answer = 21 * 2";
    let mut e = editor();
    let mut s = Scalars::<Token>::new(&e);
    let mut work = 10000;
    let input = submit(&mut e, text);
    drop(s.prepare(&e, &input, &mut work).unwrap());
    let needed = 10000 - work;
    e.finish(input, Outcome::Rejected).unwrap();
    for mut budget in [needed - 1, needed] {
        let input = submit(&mut e, text);
        let short = budget < needed;
        let result = s.prepare(&e, &input, &mut budget);
        if short {
            assert_eq!(
                result.err(),
                Some(Rejected::Admission(Failure::Graph(Error::WorkLimit)))
            );
        } else {
            drop(result.unwrap());
        }
        assert_eq!(budget, 0);
        e.finish(input, Outcome::Rejected).unwrap();
    }
    assert!(s.store.revisions.is_empty());
    let input = submit(&mut e, text);
    s.store.bytes = SOURCE_BYTES;
    assert_eq!(
        s.prepare(&e, &input, &mut work).err(),
        Some(Rejected::Admission(Failure::Limit))
    );
    e.finish(input, Outcome::Rejected).unwrap();
    s.store.bytes = 0;
    s.store.records = MAX_RECORDS;
    let input = submit(&mut e, text);
    assert_eq!(
        s.prepare(&e, &input, &mut work).err(),
        Some(Rejected::Admission(Failure::Limit))
    );
    e.finish(input, Outcome::Rejected).unwrap();
    assert!(s.store.revisions.is_empty());
}

#[test]
fn retained_plan_bytes_are_bounded_and_refunded_on_displacement() {
    let mut e = editor();
    let mut s = Scalars::<Token>::new(&e);
    let mut handles = Vec::new();
    for i in 0..12 {
        let source = if i == 0 {
            "let a0 = 0".to_owned()
        } else {
            format!("let a{i} = a{}", i - 1)
        };
        handles.push(bind(&mut e, &mut s, &source));
    }
    let retained: Vec<_> = handles
        .iter()
        .map(|&handle| s.store.lookup(handle).unwrap().0.retained)
        .collect();
    assert!(retained[0] > 0);
    assert!(retained[11] > retained[0]);
    assert_eq!(s.store.retained, retained.iter().sum::<usize>());

    let input = submit(&mut e, "let a12 = a11");
    let mut work = 10_000;
    let saved = s.store.retained;
    s.store.retained = MAX_RETAINED_BYTES;
    assert_eq!(
        s.prepare(&e, &input, &mut work).err(),
        Some(Rejected::Admission(Failure::Limit))
    );
    e.finish(input, Outcome::Rejected).unwrap();
    s.store.retained = saved;

    let last = *handles.last().unwrap();
    let last_retained = *retained.last().unwrap();
    let unit = bind(&mut e, &mut s, "let a11 = ()");
    let unit_retained = s.store.lookup(unit).unwrap().0.retained;
    assert_eq!(s.store.retained, saved - last_retained + unit_retained);
    assert!(s.store.lookup(last).is_none());
    assert!(s.store.lookup(handles[0]).is_some());
}

#[test]
fn operator_order_and_unsupported_checked_forms_are_explicit() {
    let mut e = editor();
    let mut s = Scalars::<Token>::new(&e);
    let mut work = 10_000;
    let input = submit(&mut e, "1 + 2 * 3 - 4");
    let active = s
        .prepare(&e, &input, &mut work)
        .unwrap()
        .begin_evaluation(&e)
        .unwrap();
    let order: Vec<_> = active
        .plan
        .plan
        .operations()
        .iter()
        .map(|operation| operation.origin.span.clone())
        .collect();
    assert_eq!(order, [0..1, 4..5, 8..9, 4..9, 0..9, 12..13, 0..13]);
    drop(active);
    e.finish(input, Outcome::Consumed).unwrap();
    for text in ["let id x = x", "let y = 1 in y"] {
        let input = submit(&mut e, text);
        assert!(
            matches!(s.prepare(&e, &input, &mut work), Err(Rejected::Admission(Failure::Unsupported(Origin { source, .. }))) if source == input.ticket().revision())
        );
        e.finish(input, Outcome::Rejected).unwrap();
    }
    assert_eq!(s.store.revisions.len(), 0);
}
#[test]
fn transport_can_interrupt_sealed_preparation_and_reuse_the_original_binding() {
    use crate::transport::{Action, Client, Control, Endpoint, Event};
    use std::{num::NonZeroU64, time::Instant};

    fn send(client: &mut Client, cell: &mut Endpoint) -> Option<Submission> {
        let bytes = client.next_write().unwrap().unwrap();
        cell.receive(&mut bytes.as_slice()).unwrap()
    }
    fn receive(client: &mut Client, cell: &mut Endpoint) -> Event {
        let bytes = cell.next_write().unwrap().unwrap();
        client.receive(&mut bytes.as_slice()).unwrap().unwrap()
    }

    let id = NonZeroU64::new(1).unwrap();
    let mut client = Client::new(id, PasteFraming::Reliable);
    let mut cell = Endpoint::new(id);
    assert!(send(&mut client, &mut cell).is_none());
    assert_eq!(receive(&mut client, &mut cell), Event::Ready);
    let mut state = Scalars::new(cell.editor().unwrap());
    for text in [
        "let x = 21",
        "let double x = x * 2",
        "let x = ()",
        "double x",
    ] {
        client.request(Action::Edit { range: 0..0, text }).unwrap();
        assert!(send(&mut client, &mut cell).is_none());
        assert!(matches!(receive(&mut client, &mut cell), Event::Draft(_)));
        client.request(Action::Submit).unwrap();
        let input = send(&mut client, &mut cell).unwrap();
        let n = input.ticket().revision();
        assert_eq!(receive(&mut client, &mut cell), Event::Pending(n));
        let mut work = 10_000;
        let ready = state
            .prepare(cell.editor().unwrap(), &input, &mut work)
            .unwrap();
        let outcome = if n == 3 {
            assert!(matches!(
                client.interrupt(Instant::now()),
                Control::Deadline(_)
            ));
            assert!(send(&mut client, &mut cell).is_none());
            assert_eq!(receive(&mut client, &mut cell), Event::Cancelling(n));
            assert_eq!(cell.cancellation(), Some(input.ticket()));
            assert!(ready.begin_evaluation(cell.editor().unwrap()).is_none());
            Outcome::CancelledBeforeStart
        } else {
            let active = ready.begin_evaluation(cell.editor().unwrap()).unwrap();
            if n == 4 {
                assert!(active.plan.plan.definition().is_none());
                assert!(active.store().source(3).is_none());
            } else {
                active.publish(cell.editor().unwrap(), Token(n)).unwrap();
            }
            Outcome::Consumed
        };
        cell.finish(input, outcome).unwrap();
        assert_eq!(receive(&mut client, &mut cell), Event::Finished(n, outcome));
    }
}

#[test]
fn long_flat_arithmetic_is_bounded_before_start() {
    let mut e = editor();
    let mut s = Scalars::<Token>::new(&e);
    let input = submit(&mut e, &format!("{}1", "1 + ".repeat(MAX_RECORDS / 2)));
    let mut work = 10_000_000;
    assert_eq!(
        s.prepare(&e, &input, &mut work).err(),
        Some(Rejected::Admission(Failure::Limit))
    );
    e.finish(input, Outcome::Rejected).unwrap();
    assert!(s.store.revisions.is_empty());
    assert!(!e.draft().is_empty());
    bind(&mut e, &mut s, "let x = 21");
}
#[path = "../../../../frontend/tests/fixtures/faults.rs"]
mod faults;

#[test]
fn allocation_and_work_cutoffs_do_not_publish_or_damage_earlier_handles() {
    use faults::TRIAL;
    let setup = || {
        let mut e = editor();
        let mut s = Scalars::new(&e);
        let x = bind(&mut e, &mut s, "let x = 21");
        bind(&mut e, &mut s, "let double x = x * 2");
        let input = submit(&mut e, "let y = double x");
        (e, s, x, input)
    };
    let (e, mut s, _, input) = setup();
    let mut budget = 10000;
    TRIAL.set(Some((0, 0)));
    let ready = s.prepare(&e, &input, &mut budget);
    let count = TRIAL.take().unwrap().0;
    let ready = ready.unwrap();
    TRIAL.set(Some((0, 0)));
    let result = ready.begin_evaluation(&e).unwrap().publish(&e, Token(3));
    assert_eq!(TRIAL.take().unwrap().0, 0);
    result.unwrap();
    let cost = 10000 - budget;
    println!("scalar preparation used {count} allocations and {cost} work units");
    for (fail, mut work) in (1..=count)
        .map(|i| (i, cost))
        .chain((0..cost).map(|w| (0, w)))
    {
        let (mut e, mut s, x, input) = setup();
        TRIAL.set(Some((0, fail)));
        let failure = s.prepare(&e, &input, &mut work).err();
        TRIAL.take();
        let reason = match failure.unwrap() {
            Rejected::Check(Check::Resource(error))
            | Rejected::Admission(Failure::Graph(error)) => error,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            reason,
            if fail == 0 {
                Error::WorkLimit
            } else {
                Error::Allocation
            }
        );
        assert_eq!(s.store.revisions.len(), 2);
        assert_eq!(s.store.lookup(x).unwrap().1, Some(&Token(1)));
        e.finish(input, Outcome::Rejected).unwrap();
        let retry = e.submit().unwrap().unwrap();
        assert_eq!(retry.ticket().revision(), 4);
        let mut exact = cost;
        let active = s
            .prepare(&e, &retry, &mut exact)
            .unwrap()
            .begin_evaluation(&e)
            .unwrap();
        active.publish(&e, Token(4)).unwrap();
        assert_eq!(exact, 0);
        e.finish(retry, Outcome::Consumed).unwrap();
    }
}

struct RealDriver {
    client: crate::transport::Client,
    endpoint: crate::transport::Endpoint,
    state: Scalars<Stored>,
}

impl RealDriver {
    fn new(directory: &std::path::Path) -> Self {
        use crate::transport::{Client, Endpoint};
        use std::num::NonZeroU64;
        let id = NonZeroU64::new(1).unwrap();
        let mut client = Client::new(id, PasteFraming::Reliable);
        let mut endpoint = Endpoint::new(id);
        let bytes = client.next_write().unwrap().unwrap();
        assert!(endpoint.receive(&mut bytes.as_slice()).unwrap().is_none());
        let bytes = endpoint.next_write().unwrap().unwrap();
        assert!(client.receive(&mut bytes.as_slice()).unwrap().is_some());
        let mut state = Scalars::<Stored>::new(endpoint.editor().unwrap());
        state.library = Some(FhsLibrary::new(directory.to_str().unwrap()).unwrap());
        Self {
            client,
            endpoint,
            state,
        }
    }

    fn send(&mut self) -> Option<Submission> {
        let bytes = self.client.next_write().unwrap().unwrap();
        self.endpoint.receive(&mut bytes.as_slice()).unwrap()
    }

    fn receive(&mut self) -> crate::transport::Event {
        let bytes = self.endpoint.next_write().unwrap().unwrap();
        self.client.receive(&mut bytes.as_slice()).unwrap().unwrap()
    }

    fn run(&mut self, text: &str, fuel: u32) -> Report {
        self.run_until(text, fuel, None).0
    }

    fn run_until(&mut self, text: &str, fuel: u32, stop: Option<usize>) -> (Report, usize) {
        let (report, polls, _) = self.run_until_observed(text, fuel, stop);
        (report, polls)
    }

    fn run_until_observed(
        &mut self,
        text: &str,
        fuel: u32,
        stop: Option<usize>,
    ) -> (Report, usize, usize) {
        use crate::transport::{Action, Event};
        let len = self.endpoint.editor().unwrap().draft().len();
        self.client
            .request(Action::Edit {
                range: 0..len,
                text,
            })
            .unwrap();
        assert!(self.send().is_none());
        assert!(matches!(self.receive(), Event::Draft(_)));
        self.client.request(Action::Submit).unwrap();
        let input = self.send().unwrap();
        let ticket = input.ticket();
        assert!(matches!(self.receive(), Event::Pending(_)));
        let mut work = 1_000_000;
        let Self {
            client,
            endpoint,
            state,
        } = self;
        let mut polls = 0usize;
        let mut observed = 0usize;
        let report = {
            let mut service = async |cell: &mut crate::transport::Endpoint| {
                polls += 1;
                if stop == Some(polls) {
                    observed = crate::session::scalar::heap::Root::live_count();
                    let control = client.interrupt(std::time::Instant::now());
                    assert!(matches!(control, crate::transport::Control::Deadline(_)));
                    let frame = client.next_write().unwrap().unwrap();
                    assert!(cell.receive(&mut frame.as_slice()).unwrap().is_none());
                }
            };
            ready(state.run(endpoint, &input, &mut work, fuel, &mut service)).unwrap()
        };
        let _ = ticket;
        endpoint.complete(input, report.outcome, None).unwrap();
        loop {
            let frame = endpoint.next_write().unwrap().unwrap();
            if matches!(
                client.receive(&mut frame.as_slice()).unwrap().unwrap(),
                Event::Finished(..)
            ) {
                break;
            }
        }
        (report, polls, observed)
    }
}
fn ready<T>(f: impl std::future::Future<Output = T>) -> T {
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};
    match pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("nonblocking test hook stalled"),
    }
}

struct RetainedLimitGuard(usize);

impl RetainedLimitGuard {
    fn set(limit: usize) -> Self {
        let previous = crate::session::scalar::heap::set_retained_limit(limit)
            .expect("test limit must cover live values");
        Self(previous)
    }
}

impl Drop for RetainedLimitGuard {
    fn drop(&mut self) {
        let _ = crate::session::scalar::heap::set_retained_limit(self.0);
    }
}

fn module_directory() -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let directory =
        std::env::temp_dir().join(format!("ww-glia-shell-imports-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn imported_module_values_and_functions_execute_in_the_persistent_session() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Mod.glia"),
        "pub let offset = 21\npub let add n = offset + n\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    let report = d.run("let x = Mod::offset", 10_000);
    assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
    assert_eq!(report.result, Ok(Scalar::I32(21)));
    assert_eq!(d.run("Mod::add x", 10_000).result, Ok(Scalar::I32(42)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn imported_module_initialization_is_cached_replaced_and_restored() {
    let directory = module_directory();
    let original = "let base = 1\nlet helper n = n + base\npub let make = helper\npub let offset = helper 0\npub let sum = 1 + 2 + 3\nlet _ = 40 + 2\n";
    std::fs::write(directory.join("Mod.glia"), original).unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("Mod::offset", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("Mod::make 4", 10_000).result, Ok(Scalar::I32(5)));
    assert_eq!(
        d.run("let old = Mod::make", 10_000).result,
        Ok(Scalar::Function)
    );
    assert_eq!(
        d.run("let old_value = Mod::make 0", 10_000).result,
        Ok(Scalar::I32(1))
    );
    assert_eq!(d.run("Mod::sum", 10_000).result, Ok(Scalar::I32(6)));
    assert_eq!(d.run("Mod::sum", 2).result, Ok(Scalar::I32(6)));

    let replaced = "let base = 10\nlet helper n = n + base\npub let make = helper\npub let offset = helper 0\npub let sum = 1 + 2 + 3\nlet _ = 40 + 2\n";
    std::fs::write(directory.join("Mod.glia"), replaced).unwrap();
    let failed = d.run("Mod::sum", 2);
    assert_eq!(failed.outcome, Outcome::Consumed);
    assert!(matches!(
        failed.result,
        Err(EvalError::Module {
            kind: ModuleErrorKind::Fuel,
            ..
        })
    ));
    assert_eq!(d.run("Mod::sum", 10_000).result, Ok(Scalar::I32(6)));
    assert_eq!(d.run("Mod::make 4", 10_000).result, Ok(Scalar::I32(14)));
    assert_eq!(d.run("old 0", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("old_value", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("Mod::offset", 10_000).result, Ok(Scalar::I32(10)));

    std::fs::write(directory.join("Mod.glia"), original).unwrap();
    assert_eq!(d.run("Mod::sum", 2).result, Ok(Scalar::I32(6)));
    assert_eq!(d.run("Mod::make 4", 10_000).result, Ok(Scalar::I32(5)));
    assert_eq!(d.run("Mod::offset", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("old 0", 10_000).result, Ok(Scalar::I32(1)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn mutually_recursive_module_functions_use_persistent_handles() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Mod.glia"),
        "let rec even n = if n == 0 then 1 else odd (n - 1) and odd n = if n == 0 then 0 else even (n - 1)\npub let check n = even n\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("Mod::check 10", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("Mod::check 501", 10_000).result, Ok(Scalar::I32(0)));
    assert_eq!(
        d.run("let saved = Mod::check", 10_000).result,
        Ok(Scalar::Function)
    );
    assert_eq!(d.run("saved 500", 10_000).result, Ok(Scalar::I32(1)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn non_tail_module_recursion_reaches_the_call_limit_and_preserves_handles() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Mod.glia"),
        "pub let rec slow n = if n == 0 then 0 else n + slow (n - 1)\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("Mod::slow 10", 10_000).result, Ok(Scalar::I32(55)));
    assert!(matches!(
        d.run("Mod::slow 1000", 10_000).result,
        Err(EvalError::Module {
            kind: ModuleErrorKind::CallLimit,
            ..
        })
    ));
    assert_eq!(d.run("Mod::slow 4", 10_000).result, Ok(Scalar::I32(10)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn failed_module_initializer_preserves_user_bindings_and_retries() {
    let directory = module_directory();
    std::fs::write(directory.join("Mod.glia"), "pub let sum = 1 + 2 + 3\n").unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("let keep = 7", 10_000).result, Ok(Scalar::I32(7)));
    let roots = super::heap::Root::live_count();
    let failed = d.run("let broken = Mod::sum", 2);
    assert_eq!(failed.outcome, Outcome::Consumed);
    assert!(matches!(
        failed.result,
        Err(EvalError::Module {
            kind: ModuleErrorKind::Fuel,
            ..
        })
    ));
    assert_eq!(super::heap::Root::live_count(), roots);
    assert_eq!(d.run("keep", 2).result, Ok(Scalar::I32(7)));
    assert!(matches!(
        d.run("broken", 10_000).result,
        Err(EvalError::Check(_))
    ));
    assert_eq!(
        d.run("let value = Mod::sum", 10_000).result,
        Ok(Scalar::I32(6))
    );
    assert_eq!(super::heap::Root::live_count(), roots + 2);
    assert_eq!(d.run("Mod::sum", 2).result, Ok(Scalar::I32(6)));
    assert_eq!(d.run("keep", 2).result, Ok(Scalar::I32(7)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn cancelled_module_initializer_preserves_user_bindings_and_retries() {
    let directory = module_directory();
    let mut source = String::from("pub let sum = ");
    for _ in 0..100 {
        source.push_str("1 + ");
    }
    source.push_str("1\n");
    std::fs::write(directory.join("Mod.glia"), source).unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("let keep = 7", 10_000).result, Ok(Scalar::I32(7)));
    let (report, polls) = d.run_until("let broken = Mod::sum", 10_000, Some(2));
    assert_eq!(polls, 2);
    assert_eq!(report.outcome, Outcome::Consumed);
    assert_eq!(report.result, Err(EvalError::Cancelled));
    assert_eq!(d.run("keep", 2).result, Ok(Scalar::I32(7)));
    assert!(matches!(
        d.run("broken", 10_000).result,
        Err(EvalError::Check(_))
    ));
    assert_eq!(d.run("Mod::sum", 10_000).result, Ok(Scalar::I32(101)));
    assert_eq!(d.run("Mod::sum", 2).result, Ok(Scalar::I32(101)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn successful_module_initializer_survives_later_cancellation() {
    let directory = module_directory();
    std::fs::write(directory.join("Mod.glia"), "pub let sum = 1 + 2 + 3\n").unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("let keep = 7", 10_000).result, Ok(Scalar::I32(7)));
    let (report, polls) = d.run_until("let broken = Mod::sum", 10_000, Some(2));
    assert_eq!(polls, 2);
    assert_eq!(report.outcome, Outcome::Consumed);
    assert_eq!(report.result, Err(EvalError::Cancelled));
    assert_eq!(d.run("keep", 2).result, Ok(Scalar::I32(7)));
    assert!(matches!(
        d.run("broken", 10_000).result,
        Err(EvalError::Check(_))
    ));
    assert_eq!(d.run("Mod::sum", 2).result, Ok(Scalar::I32(6)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn cancelled_before_start_module_preparation_leaves_no_initializer() {
    let directory = module_directory();
    let mut source = String::from("pub let sum = ");
    for _ in 0..100 {
        source.push_str("1 + ");
    }
    source.push_str("1\n");
    std::fs::write(directory.join("Mod.glia"), source).unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("let keep = 7", 10_000).result, Ok(Scalar::I32(7)));
    let (report, polls) = d.run_until("let broken = Mod::sum", 10_000, Some(1));
    assert_eq!(polls, 1);
    assert_eq!(report.outcome, Outcome::CancelledBeforeStart);
    assert_eq!(report.result, Err(EvalError::Cancelled));
    assert_eq!(d.run("keep", 2).result, Ok(Scalar::I32(7)));
    assert!(matches!(
        d.run("broken", 10_000).result,
        Err(EvalError::Check(_))
    ));
    assert_eq!(d.run("Mod::sum", 10_000).result, Ok(Scalar::I32(101)));
    assert_eq!(d.run("Mod::sum", 2).result, Ok(Scalar::I32(101)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn selected_module_function_initializes_once_and_isolates_replacements() {
    let directory = module_directory();
    let original = "let f n = n + 1\nlet g n = n - 1\npub let h = if 1 == 1 then f else g\n";
    std::fs::write(directory.join("Mod.glia"), original).unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("Mod::h 41", 10_000).result, Ok(Scalar::I32(42)));
    assert_eq!(
        d.run("let saved = Mod::h", 10_000).result,
        Ok(Scalar::Function)
    );
    let replaced = "let f n = n + 10\nlet g n = n - 10\npub let h = if 1 == 1 then f else g\n";
    std::fs::write(directory.join("Mod.glia"), replaced).unwrap();
    assert_eq!(d.run("Mod::h 41", 10_000).result, Ok(Scalar::I32(51)));
    assert_eq!(d.run("saved 41", 10_000).result, Ok(Scalar::I32(42)));
    std::fs::write(directory.join("Mod.glia"), original).unwrap();
    assert_eq!(d.run("Mod::h 41", 10_000).result, Ok(Scalar::I32(42)));
    assert_eq!(d.run("saved 41", 10_000).result, Ok(Scalar::I32(42)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn module_function_body_selects_and_applies_a_module_function() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Mod.glia"),
        "let f n = n + 1\nlet g n = n - 1\npub let pick n = (if n == 0 then f else g) n\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("Mod::pick 0", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("Mod::pick 5", 10_000).result, Ok(Scalar::I32(4)));
    assert_eq!(d.run("Mod::pick 1", 10_000).result, Ok(Scalar::I32(0)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn successful_earlier_module_initializer_survives_later_initializer_failure() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Mod.glia"),
        "pub let first = 1 + 2 + 3\npub let second = 1 + 2 + 3\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("let keep = 7", 10_000).result, Ok(Scalar::I32(7)));
    let failed = d.run("let broken = Mod::second", 7);
    assert_eq!(failed.outcome, Outcome::Consumed);
    assert!(matches!(
        failed.result,
        Err(EvalError::Module {
            kind: ModuleErrorKind::Fuel,
            ..
        })
    ));
    assert_eq!(d.run("keep", 2).result, Ok(Scalar::I32(7)));
    assert!(matches!(
        d.run("broken", 10_000).result,
        Err(EvalError::Check(_))
    ));
    assert_eq!(d.run("Mod::second", 10_000).result, Ok(Scalar::I32(6)));
    assert_eq!(d.run("Mod::second", 2).result, Ok(Scalar::I32(6)));
    assert_eq!(d.run("Mod::first", 2).result, Ok(Scalar::I32(6)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn transitive_module_replacement_isolates_and_restores_dependency_generations() {
    let directory = module_directory();
    std::fs::write(directory.join("Leaf.glia"), "pub let offset = 1\n").unwrap();
    std::fs::write(
        directory.join("Mod.glia"),
        "pub let add n = Leaf::offset + n\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(
        d.run("let old = Mod::add", 10_000).result,
        Ok(Scalar::Function)
    );
    assert_eq!(d.run("old 0", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("Mod::add 0", 10_000).result, Ok(Scalar::I32(1)));
    std::fs::write(directory.join("Leaf.glia"), "pub let offset = 10\n").unwrap();
    assert_eq!(d.run("Mod::add 0", 10_000).result, Ok(Scalar::I32(10)));
    assert_eq!(d.run("old 0", 10_000).result, Ok(Scalar::I32(1)));
    std::fs::write(directory.join("Leaf.glia"), "pub let offset = 1\n").unwrap();
    assert_eq!(d.run("Mod::add 0", 10_000).result, Ok(Scalar::I32(1)));
    assert_eq!(d.run("old 0", 10_000).result, Ok(Scalar::I32(1)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn imported_module_resolution_and_parse_errors_reject_before_start() {
    let directory = module_directory();
    std::fs::write(directory.join("Broken.glia"), "pub let value =").unwrap();
    std::fs::write(directory.join("A.glia"), "pub let x = B::y\n").unwrap();
    std::fs::write(directory.join("Bad.glia"), "pub let bad x = x + ()\n").unwrap();
    std::fs::write(directory.join("B.glia"), "pub let y = A::x\n").unwrap();
    let mut d = RealDriver::new(&directory);
    assert_eq!(d.run("let keep = 7", 10_000).result, Ok(Scalar::I32(7)));
    let bad = d.run("Bad::bad 1", 10_000);
    assert_eq!(bad.outcome, Outcome::Rejected);
    assert_eq!(bad.ticket.revision(), 2);
    let display = super::display::render(&bad, bad.ticket.revision(), "Bad::bad 1", |revision| {
        d.state.diagnostic_source(revision)
    })
    .unwrap();
    assert!(display.text.contains("type"), "{}", display.text);
    assert!(display.text.contains("x + ()"), "{}", display.text);
    assert!(!display.text.contains("unavailable"), "{}", display.text);
    let malformed = d.run("Broken::value", 10_000);
    assert_eq!(malformed.outcome, Outcome::Rejected);
    let display = super::display::render(
        &malformed,
        malformed.ticket.revision(),
        "Broken::value",
        |revision| d.state.diagnostic_source(revision),
    )
    .unwrap();
    assert!(display.text.contains("Broken.glia"), "{}", display.text);
    match malformed.result {
        Err(EvalError::Admission(Failure::Module(message))) => {
            assert!(message.contains("Broken"), "{message}");
            assert!(message.contains("Broken.glia"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    let cycle = d.run("A::x", 10_000);
    assert_eq!(cycle.outcome, Outcome::Rejected);
    assert!(
        matches!(cycle.result, Err(EvalError::Admission(Failure::Module(ref message))) if message.contains("cycle"))
    );
    let missing = d.run("Missing::value", 10_000);
    assert_eq!(missing.outcome, Outcome::Rejected);
    assert!(
        matches!(missing.result, Err(EvalError::Check(Check::Unsupported(_)))),
        "{missing:?}"
    );
    assert_eq!(d.run("keep", 10_000).result, Ok(Scalar::I32(7)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn cached_module_errors_report_module_path_and_span() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Mod.glia"),
        "pub let rec down n = if n == 0 then 0 else down (n - 1)\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    let report = d.run("Mod::down 10000", 50);
    assert_eq!(report.outcome, Outcome::Consumed);
    let (module, span) = match &report.result {
        Err(EvalError::Module {
            kind: ModuleErrorKind::Fuel,
            module,
            span,
        }) => (module, span),
        other => panic!("{other:?}"),
    };
    assert_eq!(module.path(), "lib/glia/stdlib/Mod.glia");
    assert!(span.start < span.end);
    let display = super::display::render(
        &report,
        report.ticket.revision(),
        "Mod::down 10000",
        |revision| d.state.diagnostic_source(revision),
    )
    .unwrap();
    assert!(
        display.text.contains("module lib/glia/stdlib/Mod.glia"),
        "{}",
        display.text
    );
    assert!(display.text.contains("bytes "), "{}", display.text);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn module_code_shares_the_retained_record_budget() {
    let directory = module_directory();
    std::fs::write(directory.join("Mod.glia"), "pub let offset = 21\n").unwrap();
    let mut d = RealDriver::new(&directory);
    let base = d.state.store.records;
    d.state.store.records = MAX_RECORDS;
    let full = d.run("Mod::offset", 10_000);
    assert_eq!(full.outcome, Outcome::Rejected);
    assert!(matches!(
        full.result,
        Err(EvalError::Admission(Failure::Limit))
    ));
    assert_eq!(d.state.store.records, MAX_RECORDS);
    d.state.store.records = base;
    assert_eq!(d.run("Mod::offset", 10_000).result, Ok(Scalar::I32(21)));
    assert_eq!(d.state.store.records, base);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn completion_uses_module_library_exports_without_evaluating_initializers() {
    let directory =
        std::env::temp_dir().join(format!("ww-glia-shell-completion-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("Alpha.glia"),
        "pub type opaque token { Token i32 }\n\
         pub type choice { First Second i32 }\n\
         pub let answer = 21\npub let double x = x * 2\n",
    )
    .unwrap();
    std::fs::write(
        directory.join("Output.glia"),
        "pub let greeting = perform IO::write_string \"not evaluated\"\n",
    )
    .unwrap();
    let library = FhsLibrary::new(directory.to_str().unwrap()).unwrap();

    let mut e = editor();
    let mut s: Scalars<Token> = Scalars::new(&e);
    s.library = Some(library);
    let prior = bind(&mut e, &mut s, "let previous = 42");
    let before = (s.store.revisions.len(), s.store.bytes, s.store.records);
    e.edit(0..0, "let x = Al + 1").unwrap();
    let module = s.completion(&e, 10);
    assert_eq!(module.range, 8..10);
    assert_eq!(
        module.candidates,
        vec![Candidate {
            name: "Alpha".into(),
            function: false,
            arity: 0,
        }]
    );
    assert!(!module.truncated);

    e.edit(0..e.draft().len(), "let x = Alpha::dou + 1")
        .unwrap();
    let export = s.completion(&e, 18);
    assert_eq!(export.range, 15..18);
    assert_eq!(
        export.candidates,
        vec![Candidate {
            name: "double".into(),
            function: true,
            arity: 1,
        }]
    );
    assert!(!export.truncated);

    e.edit(0..e.draft().len(), "Alpha::Fir").unwrap();
    let constructor = s.completion(&e, e.draft().len());
    assert_eq!(constructor.range, 7..10);
    assert_eq!(
        constructor.candidates,
        vec![Candidate {
            name: "First".into(),
            function: false,
            arity: 0,
        }]
    );
    assert!(!constructor.truncated);

    e.edit(0..e.draft().len(), "Alpha::Tok").unwrap();
    let opaque = s.completion(&e, e.draft().len());
    assert!(opaque.candidates.is_empty());
    assert!(!opaque.truncated);

    e.edit(0..e.draft().len(), "Output::gr").unwrap();
    let impure = s.completion(&e, e.draft().len());
    assert_eq!(impure.range, 8..10);
    assert_eq!(
        impure.candidates,
        vec![Candidate {
            name: "greeting".into(),
            function: false,
            arity: 0,
        }]
    );
    assert!(!impure.truncated);
    assert_eq!(
        s.completion(&e, e.draft().len()).candidates,
        impure.candidates
    );
    assert_eq!(
        (s.store.revisions.len(), s.store.bytes, s.store.records),
        before
    );
    assert_eq!(s.store.lookup(prior).unwrap().1, Some(&Token(1)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn algebraic_adt_values_tuples_patterns_and_bool_execute() {
    let directory = module_directory();
    let mut d = RealDriver::new(&directory);
    assert_eq!(
        d.run("type tree { Empty Leaf i32 Branch (tree, tree) }", 10_000)
            .result,
        Ok(Scalar::Unit)
    );
    let report = d.run("let t = Branch (Leaf 42, Empty)", 10_000);
    assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
    assert_eq!(
        report.result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 42, Empty)".into(),
        })
    );
    assert_eq!(
        d.run(
            "match t { case Branch (Leaf x, _) -> x case _ -> 0 }",
            10_000
        )
        .result,
        Ok(Scalar::I32(42))
    );
    assert_eq!(
        d.run("let saved = t", 10_000).result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 42, Empty)".into(),
        })
    );
    assert_eq!(
        d.run(
            "match t { case Leaf x -> x case Branch (Leaf x, _) -> x case _ -> 0 }",
            10_000
        )
        .result,
        Ok(Scalar::I32(42))
    );
    let sum = d.run(
        "let rec sum t = match t { case Empty -> 0 case Leaf n -> n case Branch (l, r) -> sum l + sum r }",
        10_000,
    );
    assert_eq!(
        sum.result,
        Ok(Scalar::FunctionWithType {
            ty: "tree -> i32".into()
        })
    );
    let display = super::display::render(&sum, 7, "", |_| None).unwrap();
    assert_eq!(display.text, "- : tree -> i32 = <fun>");
    assert_eq!(d.run("sum saved", 10_000).result, Ok(Scalar::I32(42)));
    assert_eq!(
        d.run("let eq = t == saved", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    assert_eq!(
        d.run("t == Branch (Leaf 43, Empty)", 10_000).result,
        Ok(Scalar::Bool(false))
    );
    assert_eq!(
        d.run("t == Branch (Leaf 42, Empty)", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    assert_eq!(
        d.run("let pair = (1, (2, 3))", 10_000).result,
        Ok(Scalar::Composite {
            ty: "(i32, (i32, i32))".into(),
            text: "(1, (2, 3))".into(),
        })
    );
    assert_eq!(
        d.run("match pair { case (a, (b, c)) -> a + b + c }", 10_000)
            .result,
        Ok(Scalar::I32(6))
    );
    assert_eq!(
        d.run("pair == (1, (2, 3))", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    assert_eq!(
        d.run("pair == (1, (2, 4))", 10_000).result,
        Ok(Scalar::Bool(false))
    );
    assert_eq!(
        d.run("let b = 1 == 1", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    assert_eq!(
        d.run("if b then 3 else 4", 10_000).result,
        Ok(Scalar::I32(3))
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn imported_module_adt_values_isolate_generations_and_keep_old_aliases() {
    let directory = module_directory();
    let original = "pub type tree { Empty Leaf i32 Branch (tree, tree) }\npub let value = Branch (Leaf 7, Empty)\npub let unwrap t = match t { case Branch (Leaf x, _) -> x case _ -> 0 }\n";
    let replaced = "pub type tree { Empty Leaf i32 Branch (tree, tree) }\npub let value = Branch (Leaf 9, Empty)\npub let unwrap t = match t { case Branch (Leaf x, _) -> x case _ -> 0 }\n";
    std::fs::write(directory.join("Mod.glia"), original).unwrap();
    let mut d = RealDriver::new(&directory);
    let old = d.run("let old = Mod::value", 10_000);
    assert_eq!(old.outcome, Outcome::Consumed, "{old:?}");
    assert_eq!(
        old.result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 7, Empty)".into(),
        })
    );
    assert_eq!(
        d.run("Mod::unwrap", 10_000).result,
        Ok(Scalar::FunctionWithType {
            ty: "tree -> i32".into()
        })
    );
    assert_eq!(
        d.run("let old_unwrapped = Mod::unwrap old", 10_000).result,
        Ok(Scalar::I32(7))
    );
    std::fs::write(directory.join("Mod.glia"), replaced).unwrap();
    let next = d.run("let next = Mod::value", 10_000);
    assert_eq!(next.outcome, Outcome::Consumed, "{next:?}");
    assert_eq!(
        d.run("Mod::unwrap Mod::value", 10_000).result,
        Ok(Scalar::I32(9))
    );
    assert_eq!(
        next.result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 9, Empty)".into(),
        })
    );
    let mixed = d.run("old == next", 10_000);
    assert_eq!(mixed.outcome, Outcome::Rejected);
    assert!(matches!(
        mixed.result,
        Err(EvalError::Check(
            glia_frontend::analysis::Failure::Mismatch { .. }
        ))
    ));
    assert_eq!(d.run("old == old", 10_000).result, Ok(Scalar::Bool(true)));
    assert_eq!(d.run("next == next", 10_000).result, Ok(Scalar::Bool(true)));
    assert_eq!(
        d.run("let old_value = old", 10_000).result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 7, Empty)".into(),
        })
    );
    std::fs::write(directory.join("Mod.glia"), original).unwrap();
    assert_eq!(
        d.run("Mod::value", 10_000).result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 7, Empty)".into(),
        })
    );
    assert_eq!(
        d.run("next", 10_000).result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 9, Empty)".into(),
        })
    );
    let restored_mixed = d.run("next == Mod::value", 10_000);
    assert_eq!(restored_mixed.outcome, Outcome::Rejected);
    assert!(matches!(
        restored_mixed.result,
        Err(EvalError::Check(
            glia_frontend::analysis::Failure::Mismatch { .. }
        ))
    ));
    assert_eq!(
        d.run("old == Mod::value", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    assert_eq!(d.run("Mod::unwrap old", 10_000).result, Ok(Scalar::I32(7)));
    assert_eq!(d.run("old_unwrapped", 10_000).result, Ok(Scalar::I32(7)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn algebraic_equality_memoizes_shared_dag_and_reports_limits() {
    let directory = module_directory();
    let mut d = RealDriver::new(&directory);
    assert_eq!(
        d.run("type tree { Empty Leaf i32 Branch (tree, tree) }", 10_000)
            .result,
        Ok(Scalar::Unit)
    );
    for name in ["a", "b"] {
        let leaf = d.run(&format!("let {name}0 = Leaf 1"), 100_000);
        assert_eq!(leaf.outcome, Outcome::Consumed, "{leaf:?}");
        for level in 1..=16 {
            let report = d.run(
                &format!(
                    "let {name}{level} = Branch ({name}{}, {name}{})",
                    level - 1,
                    level - 1
                ),
                100_000,
            );
            assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
        }
    }
    assert_eq!(d.run("a16 == b16", 10_000).result, Ok(Scalar::Bool(true)));
    assert_eq!(
        d.run("a16 == Branch (a15, a15)", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    assert_eq!(
        d.run("a16 == Leaf 1", 10_000).result,
        Ok(Scalar::Bool(false))
    );

    let tuple = format!("({})", vec!["Leaf 1"; 260].join(","));
    let a = d.run(&format!("let wide_a = {tuple}"), 1_000_000);
    assert_eq!(a.outcome, Outcome::Consumed, "{a:?}");
    let b = d.run(&format!("let wide_b = {tuple}"), 1_000_000);
    assert_eq!(b.outcome, Outcome::Consumed, "{b:?}");
    let scratch = d.run("wide_a == wide_b", 1_000_000);
    assert_eq!(scratch.outcome, Outcome::Consumed);
    assert!(
        matches!(scratch.result, Err(EvalError::Equality(_))),
        "{scratch:?}"
    );
    assert_eq!(
        d.run("wide_a == wide_a", 100_000).result,
        Ok(Scalar::Bool(true))
    );
    let fuel = d.run("wide_a == wide_b", 5);
    assert_eq!(fuel.outcome, Outcome::Consumed);
    assert!(matches!(fuel.result, Err(EvalError::Fuel(_))), "{fuel:?}");
    assert_eq!(d.run("a16 == b16", 10_000).result, Ok(Scalar::Bool(true)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn imported_opaque_adt_hides_its_representation() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Secret.glia"),
        "pub type opaque secret { Secret i32 }\npub let value = Secret 42\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    let report = d.run("let hidden = Secret::value", 10_000);
    assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
    assert_eq!(
        report.result,
        Ok(Scalar::Composite {
            ty: "secret".into(),
            text: "<opaque secret>".into(),
        })
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn algebraic_failed_construction_preserves_prior_composites() {
    let directory = module_directory();
    let mut d = RealDriver::new(&directory);
    assert_eq!(
        d.run("type tree { Empty Leaf i32 Branch (tree, tree) }", 10_000)
            .result,
        Ok(Scalar::Unit)
    );
    assert_eq!(
        d.run("let t = Branch (Leaf 7, Empty)", 10_000).result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 7, Empty)".into(),
        })
    );
    let failed = d.run("let bad = Branch (Leaf 1, Empty)", 1);
    assert_eq!(failed.outcome, Outcome::Consumed);
    assert!(
        matches!(failed.result, Err(EvalError::Fuel(_))),
        "{failed:?}"
    );
    assert_eq!(
        d.run(
            "match t { case Branch (Leaf x, _) -> x case _ -> 0 }",
            10_000
        )
        .result,
        Ok(Scalar::I32(7))
    );
    assert_eq!(
        d.run("t == Branch (Leaf 7, Empty)", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn algebraic_cancellation_before_publication_releases_provisional_composite() {
    let directory = module_directory();
    let mut d = RealDriver::new(&directory);
    assert_eq!(
        d.run("type tree { Empty Leaf i32 Branch (tree, tree) }", 10_000)
            .result,
        Ok(Scalar::Unit)
    );
    assert_eq!(
        d.run("let t = Branch (Leaf 7, Empty)", 10_000).result,
        Ok(Scalar::Composite {
            ty: "tree".into(),
            text: "Branch (Leaf 7, Empty)".into(),
        })
    );
    let baseline = crate::session::scalar::heap::Root::live_count();
    let items = vec!["Leaf 1"; 40].join(",");
    let tuple = format!("let big = ({items})");
    let (report, _, observed) = d.run_until_observed(&tuple, 100_000, Some(2));
    assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
    assert_eq!(report.result, Err(EvalError::Cancelled));
    assert!(
        observed > baseline,
        "expected staged composite roots before cancellation: {observed} <= {baseline}"
    );
    assert_eq!(crate::session::scalar::heap::Root::live_count(), baseline);
    let unresolved = d.run("big", 10_000);
    assert_eq!(unresolved.outcome, Outcome::Rejected, "{unresolved:?}");
    assert_eq!(
        d.run(
            "match t { case Branch (Leaf x, _) -> x case _ -> 0 }",
            10_000
        )
        .result,
        Ok(Scalar::I32(7))
    );
    assert_eq!(
        d.run("t != Branch (Leaf 8, Empty)", 10_000).result,
        Ok(Scalar::Bool(true))
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn algebraic_equality_cancellation_releases_scratch_and_preserves_bindings() {
    let directory = module_directory();
    let mut d = RealDriver::new(&directory);
    assert_eq!(
        d.run("type tree { Empty Leaf i32 Branch (tree, tree) }", 10_000)
            .result,
        Ok(Scalar::Unit)
    );
    for name in ["a", "b"] {
        d.run(&format!("let {name}0 = Leaf 1"), 100_000);
        for level in 1..=16 {
            let report = d.run(
                &format!(
                    "let {name}{level} = Branch ({name}{}, {name}{})",
                    level - 1,
                    level - 1
                ),
                100_000,
            );
            assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
        }
    }
    let baseline = crate::session::scalar::heap::Root::live_count();
    let (report, _) = d.run_until("a16 == b16", 100_000, Some(2));
    assert_eq!(report.outcome, Outcome::Consumed, "{report:?}");
    assert_eq!(report.result, Err(EvalError::Cancelled));
    assert_eq!(crate::session::scalar::heap::Root::live_count(), baseline);
    assert_eq!(d.run("a16 == b16", 10_000).result, Ok(Scalar::Bool(true)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn algebraic_storage_exhaustion_rolls_back_and_retries() {
    let directory = module_directory();
    let mut d = RealDriver::new(&directory);
    assert_eq!(
        d.run("type tree { Empty Leaf i32 Branch (tree, tree) }", 10_000)
            .result,
        Ok(Scalar::Unit)
    );
    let baseline = crate::session::scalar::heap::retained_bytes();
    let live = crate::session::scalar::heap::Root::live_count();
    let limit = RetainedLimitGuard::set(baseline + 180);
    let failed = d.run("let exhausted = (1, 2, 3, 4)", 10_000);
    assert_eq!(failed.outcome, Outcome::Consumed, "{failed:?}");
    assert!(
        matches!(failed.result, Err(EvalError::Storage(_))),
        "{failed:?}"
    );
    assert_eq!(crate::session::scalar::heap::retained_bytes(), baseline);
    assert_eq!(crate::session::scalar::heap::Root::live_count(), live);
    let unresolved = d.run("exhausted", 10_000);
    assert_eq!(unresolved.outcome, Outcome::Rejected, "{unresolved:?}");
    drop(limit);
    assert_eq!(crate::session::scalar::heap::retained_bytes(), baseline);

    let retried = d.run("let exhausted = (1, 2, 3, 4)", 10_000);
    assert_eq!(retried.outcome, Outcome::Consumed, "{retried:?}");
    assert!(
        matches!(retried.result, Ok(Scalar::Composite { .. })),
        "{retried:?}"
    );
    assert!(crate::session::scalar::heap::retained_bytes() > baseline);
    assert_eq!(
        d.run(
            "match exhausted { case (a, b, c, d) -> a + b + c + d }",
            10_000
        )
        .result,
        Ok(Scalar::I32(10))
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn module_storage_exhaustion_reports_module_origin_and_recovers() {
    let directory = module_directory();
    std::fs::write(
        directory.join("Mod.glia"),
        "pub type tree { Empty Leaf i32 Branch (tree, tree) }\npub let make n = Leaf n\n",
    )
    .unwrap();
    let mut d = RealDriver::new(&directory);
    let baseline = crate::session::scalar::heap::retained_bytes();
    let live = crate::session::scalar::heap::Root::live_count();
    let limit = RetainedLimitGuard::set(baseline + 128);
    let failed = d.run("Mod::make 3", 10_000);
    assert_eq!(failed.outcome, Outcome::Consumed, "{failed:?}");
    assert!(
        matches!(
            failed.result,
            Err(EvalError::Module {
                kind: ModuleErrorKind::Storage,
                ..
            })
        ),
        "{failed:?}"
    );
    assert_eq!(crate::session::scalar::heap::retained_bytes(), baseline);
    assert_eq!(crate::session::scalar::heap::Root::live_count(), live);
    drop(limit);
    let retried = d.run("Mod::make 3", 10_000);
    assert_eq!(retried.outcome, Outcome::Consumed, "{retried:?}");
    assert!(
        matches!(retried.result, Ok(Scalar::Composite { .. })),
        "{retried:?}"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn recursive_group_displays_checked_signature_per_member_and_alias() {
    let directory = module_directory();
    let mut d = RealDriver::new(&directory);
    let group = d.run("let rec first n = n + 1 and second n = n == 0", 10_000);
    assert_eq!(group.outcome, Outcome::Consumed, "{group:?}");
    assert_eq!(group.result, Ok(Scalar::Function), "{group:?}");
    let second = Scalar::FunctionWithType {
        ty: "i32 -> bool".into(),
    };
    assert_eq!(d.run("second", 10_000).result, Ok(second.clone()));
    assert_eq!(
        d.run("let alias = second", 10_000).result,
        Ok(second.clone())
    );
    assert_eq!(d.run("alias", 10_000).result, Ok(second));
    assert_eq!(d.run("first 4", 10_000).result, Ok(Scalar::I32(5)));
    assert_eq!(d.run("alias 0", 10_000).result, Ok(Scalar::Bool(true)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn typed_scalar_storage_preserves_bits_and_validates_after_aliasing() {
    use glia_frontend::numeric::{Float, IntegerKind, NumericKind, NumericValue};

    let baseline = super::heap::Root::live_count();
    let retained = super::heap::retained_bytes();
    let mut root = super::heap::Root::reserve().unwrap();
    assert!(root.set_numeric(NumericKind::F64, u64::MAX, true).is_ok());
    let slot = root.numeric().unwrap();
    assert_eq!(slot.kind, NumericKind::F64);
    assert_eq!(slot.bits, u64::MAX);
    assert!(slot.valid);
    assert!(matches!(
        slot.decode(NumericKind::F64),
        Some(NumericValue::Float(Float::F64(bits))) if bits == u64::MAX
    ));
    assert!(slot.decode(NumericKind::F32).is_none());

    drop(root);

    let mut high_root = super::heap::Root::reserve().unwrap();
    assert!(high_root
        .set_numeric(NumericKind::F32, 1 << 40, true)
        .is_ok());
    let high = high_root.numeric().unwrap();
    assert_eq!(high.bits, 1 << 40);
    assert!(high.decode(NumericKind::F32).is_none());
    drop(high_root);

    let mut legacy = super::heap::Root::reserve().unwrap();
    assert!(legacy
        .set_numeric(NumericKind::Integer(IntegerKind::I32), 0xffff_ffff, true)
        .is_ok());
    assert_eq!(legacy.read(), Some(-1));
    assert_eq!(legacy.numeric().unwrap().bits, 0xffff_ffff);
    drop(legacy);

    let mut malformed = super::heap::Root::reserve().unwrap();
    assert!(malformed
        .set_numeric(NumericKind::Integer(IntegerKind::I32), 0x1_0000_0005, true)
        .is_ok());
    assert_eq!(malformed.read(), None);
    assert_eq!(malformed.numeric().unwrap().bits, 0x1_0000_0005);
    drop(malformed);
    assert_eq!(super::heap::Root::live_count(), baseline);
    assert_eq!(super::heap::retained_bytes(), retained);

    let mut parent = super::heap::Root::reserve().unwrap();
    assert!(parent.record([1, 2, 3], 2).is_ok());
    assert!(parent
        .set_numeric_field(0, NumericKind::Integer(IntegerKind::U64), u64::MAX, true)
        .is_ok());
    assert!(parent
        .set_numeric_field(1, NumericKind::F32, 0x8000_0000, false)
        .is_ok());
    assert!(parent.seal().is_ok());
    let field = parent.field_numeric(0).unwrap();
    assert_eq!(field.kind, NumericKind::Integer(IntegerKind::U64));
    assert_eq!(field.bits, u64::MAX);
    assert!(field.valid);
    assert!(field
        .decode(NumericKind::Integer(IntegerKind::U64))
        .is_some());
    assert!(parent.field_i32(0).is_none());
    let invalid = parent.field_numeric(1).unwrap();
    assert_eq!(invalid.kind, NumericKind::F32);
    assert_eq!(invalid.bits, 0x8000_0000);
    assert!(!invalid.valid);
    assert!(invalid.decode(NumericKind::F32).is_none());

    let mut malformed_parent = super::heap::Root::reserve().unwrap();
    assert!(malformed_parent.record([1, 2, 3], 1).is_ok());
    assert!(malformed_parent
        .set_numeric_field(
            0,
            NumericKind::Integer(IntegerKind::I32),
            0x1_0000_0005,
            true
        )
        .is_ok());
    assert!(malformed_parent.seal().is_ok());
    assert!(malformed_parent.field_i32(0).is_none());
    assert_eq!(
        malformed_parent.field_numeric(0).unwrap().bits,
        0x1_0000_0005
    );
    drop(malformed_parent);

    let before_alias = super::heap::retained_bytes();
    let mut scalar_source = super::heap::Root::reserve().unwrap();
    assert!(scalar_source
        .set_numeric(NumericKind::F64, 1 << 63, true)
        .is_ok());
    let mut alias_parent = super::heap::Root::reserve().unwrap();
    assert!(alias_parent.record([9, 9, 9], 1).is_ok());
    assert!(alias_parent.set_alias(0, &scalar_source).is_ok());
    assert!(alias_parent.seal().is_ok());
    assert_eq!(alias_parent.field_numeric(0).unwrap().bits, 1 << 63);
    drop(scalar_source);
    assert_eq!(super::heap::retained_bytes(), before_alias + 152);
    drop(alias_parent);
    assert_eq!(super::heap::retained_bytes(), before_alias);

    let mut child = super::heap::Root::reserve().unwrap();
    assert!(parent.project(0, &mut child));
    assert_eq!(child.numeric().unwrap(), field);
    drop(child);
    drop(parent);
    assert_eq!(super::heap::Root::live_count(), baseline);
    assert_eq!(super::heap::retained_bytes(), retained);
}
