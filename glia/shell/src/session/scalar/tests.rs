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
    Handle {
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
    assert_ne!(formal, x.id);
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
        assert_eq!(reference.binding, x.id);
        let Kind::Call(reference) = &call_op.kind else {
            panic!()
        };
        assert_eq!(reference.binding, double.id);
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
        assert_eq!(reference.binding, next.id);
        let Kind::Call(reference) = &call.kind else {
            panic!()
        };
        assert_eq!(reference.binding, alias.id);
        assert_eq!(reference.original, f.id);
        assert_eq!(running.plan.calls()[0].reference_origin.span, 1..5);
        drop(running);
        e.finish(input, Outcome::Consumed).unwrap();
    }
    let (captured, _) = s.store.lookup(f).unwrap();
    let Kind::Load(reference) = &captured.plan.operations()[0].kind else {
        panic!()
    };
    assert_eq!(reference.binding, x.id);
    assert_eq!(captured.refs[0], Resolved::Prior(x));
    let (alias_plan, _) = s.store.lookup(alias).unwrap();
    assert_eq!(alias_plan.definition().unwrap().alias, Some(f.id));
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
        .lookup(Handle {
            member: 0,
            index: 1,
            id: abandoned
        })
        .is_none());
    let saved = bind(&mut e, &mut s, "let saved = x");
    let (plan, _) = s.store.lookup(saved).unwrap();
    assert_eq!(plan.definition().unwrap().binding, saved.id);
    let Kind::Load(reference) = &plan.plan.operations()[0].kind else {
        panic!()
    };
    assert_eq!(reference.binding, x.id);
    assert_eq!(plan.refs[0], Resolved::Prior(x));
}

#[test]
fn foreign_owner_stale_ticket_and_mismatched_handle_cannot_access_another_session() {
    let (mut a, mut b) = (editor(), editor());
    let (mut left, mut right) = (Scalars::new(&a), Scalars::new(&b));
    let x = bind(&mut a, &mut left, "let x = 1");
    let y = bind(&mut b, &mut right, "let x = 2");
    assert_eq!(x.index, y.index);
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
    for text in ["let id x = x", "let pair = (1, 2)", "let y = 1 in y"] {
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

#[test]
fn completion_uses_module_library_exports_without_evaluating_initializers() {
    let directory =
        std::env::temp_dir().join(format!("ww-glia-shell-completion-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("Alpha.glia"),
        "pub let answer = 21\npub let double x = x * 2\n",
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
