//! Exercise the real session boundary with opaque publication tokens.
//! Dropping Evaluation models failure after start, without running code.
use super::*;
use crate::{
    faults::{DELTA, PEAK},
    types::{InstanceId, JoinSource, MAX_ROWS},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Retained {
    nodes: usize,
    rows: usize,
    bindings: usize,
    joins: usize,
    equations: usize,
    published: usize,
    names: usize,
}

fn retained(s: &mut State) -> Retained {
    // Look at the graph between submissions without adding storage to it.
    let mut budget = 0;
    let tx = s.graph.begin(&mut budget).unwrap();
    let (nodes, rows, bindings) = (tx.node_count(), tx.row_count(), tx.binding_count());
    drop(tx);
    assert_eq!(s.directory.entries.len(), s.directory.values.len());
    Retained {
        nodes,
        rows,
        bindings,
        joins: s.graph.joins().len(),
        equations: s.graph.constraints().len(),
        published: s.directory.entries.len(),
        names: s.directory.bytes,
    }
}

#[derive(Clone, Copy, Debug)]
struct Tentative {
    target: BindingId,
    parameter: BindingId,
    initializer: Judgment,
    usage: InstanceId,
    join: JoinOperand,
    call: JoinOperand,
}

fn capture(v: &Checked<'_, u32>) -> Tentative {
    let target = v.target.unwrap();
    let Phrase::Definition(def) = v.parsed.root() else {
        panic!()
    };
    let Expression::Apply(callee, _) = def.body.kind() else {
        panic!()
    };
    let usage = v.fact(callee).unwrap().reference.unwrap();
    let join = v.effect(def.body).unwrap();
    let last = v.graph.joins().last().unwrap();
    assert_eq!(last.result, join);
    assert_eq!(last.right.source(), JoinSource::Call(usage));
    Tentative {
        target,
        parameter: v.parameters(target).unwrap()[0].binding.unwrap(),
        initializer: v.judgment,
        usage,
        join,
        call: last.right,
    }
}

fn assert_stale(graph: &Graph, stale: Tentative) {
    for id in [stale.target, stale.parameter] {
        assert_eq!(graph.initializer(id), Err(Error::InvalidHandle));
    }
    assert_eq!(graph.instance(stale.usage), Err(Error::InvalidHandle));
    assert!(matches!(
        graph.correspondence(stale.usage, &mut 64),
        Err(Error::InvalidHandle)
    ));
    assert_eq!(
        graph.resolve(stale.initializer.ty, &mut 64),
        Err(Error::InvalidHandle)
    );
    for row in [stale.initializer.evaluation, stale.join.row()] {
        assert!(matches!(
            graph.inspect(row, &mut 64),
            Err(Error::InvalidHandle)
        ));
    }
}

#[test]
fn rejected_and_abandoned_handles_fail_after_reusing_every_slot() {
    for planning in [Planning::Guarded, Planning::Full] {
        let (mut s, id) = weak_session();
        s.planning = planning;
        let parsed = parse_phrase("let candidate y = id y").unwrap();
        let before = retained(&mut s);
        let mut work = 10000;
        let Err(Rejected::Admission(rejected)) =
            s.prepare(&parsed, 3, &mut work, |v, _| Err::<(), _>(capture(v)))
        else {
            panic!()
        };
        assert_eq!(retained(&mut s), before);
        assert_stale(&s.graph, rejected);
        let mut abandoned = None;
        let guard = s
            .prepare(&parsed, 4, &mut work, |v, _| {
                assert_stale(v.graph, rejected);
                abandoned = Some(capture(v));
                Ok::<_, ()>(())
            })
            .unwrap();
        drop(guard);
        let abandoned = abandoned.unwrap();
        assert_eq!(retained(&mut s), before);
        assert_stale(&s.graph, abandoned);
        let guard = s
            .prepare(&parsed, 5, &mut work, |v, w| {
                let live = capture(v);
                assert_eq!(v.graph.instance(live.usage)?.binding, id);
                for stale in [rejected, abandoned] {
                    assert_eq!(stale.target.index, live.target.index);
                    assert_eq!(stale.parameter.index, live.parameter.index);
                    assert!(v.binding(stale.target).is_none());
                    assert!(v.parameters(stale.target).is_none());
                    assert_stale(v.graph, stale);
                    // The old weak arrow still owns this latent row. Its occurrence
                    // in the aborted phrase must nevertheless be unusable.
                    assert_eq!(stale.call.row(), live.call.row());
                    v.graph.inspect(stale.call.row(), w)?;
                }
                Ok::<_, Error>(live)
            })
            .unwrap();
        let (live, started) = guard.begin_evaluation();
        assert_eq!(started.publish(5), Ok(live.target));
        for stale in [rejected, abandoned] {
            for operand in [stale.call, stale.join] {
                let mut tx = s.graph.begin(&mut work).unwrap();
                assert_eq!(tx.join(operand, live.join, 0..0), Err(Error::InvalidHandle));
                assert_eq!(tx.commit(), Err(Error::InvalidHandle));
            }
        }
        let mut tx = s.graph.begin(&mut work).unwrap();
        tx.join(live.call, live.join, 0..0).unwrap();
        drop(tx);
        let read = parse_phrase("candidate 1").unwrap();
        let guard = s
            .prepare(&read, 6, &mut work, |v, w| {
                for stale in [rejected, abandoned] {
                    assert!(v.published(stale.target, w)?.is_none());
                }
                assert_eq!(*v.published(live.target, w)?.unwrap().value, 5);
                v.graph.resolve(v.judgment.ty, w)
            })
            .unwrap();
        let ((_, shape), _) = guard.begin_evaluation();
        assert_eq!(shape, Shape::I32);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scenario {
    Mismatch,
    Decline,
    Cancel,
    Fail,
    Read,
    Shadow,
    Replace,
    Polymorphic,
}

impl Scenario {
    fn source(self) -> &'static str {
        match self {
            Self::Mismatch => "let x = double ()",
            Self::Decline | Self::Cancel | Self::Fail | Self::Replace => "let x = double x",
            Self::Read => "double x",
            Self::Shadow => "let x = 1",
            Self::Polymorphic => "let same y = y",
        }
    }

    fn attempt(
        self,
        s: &mut State,
        phrase: &ParsedPhrase,
        work: &mut u32,
    ) -> std::result::Result<(), Rejected<()>> {
        let n = s.revision.unwrap() + 1;
        let ready = s.prepare(phrase, n, work, |view, w| {
            view.graph.resolve(view.judgment.ty, w).map_err(|_| ())?;
            if self == Self::Decline {
                return Err(());
            }
            Ok(())
        })?;
        match self {
            Self::Cancel => drop(ready),
            Self::Fail | Self::Read => {
                let (_, started) = ready.begin_evaluation();
                assert_eq!(started.target().is_some(), self == Self::Fail);
                drop(started);
            }
            Self::Shadow | Self::Replace | Self::Polymorphic => {
                ready.begin_evaluation().1.publish(n).unwrap();
            }
            _ => panic!("unexpected admission"),
        }
        Ok(())
    }
}

fn seeded(planning: Planning) -> State {
    let mut s = State {
        planning,
        ..State::default()
    };
    bind(&mut s, "let x = 21");
    bind(&mut s, "let double x = x * 2");
    s
}

#[test]
fn repeated_pre_start_failures_preserve_scope_and_exact_retry_cost() {
    for planning in [Planning::Full, Planning::Guarded] {
        let mut s = seeded(planning);
        let parsed = parse_phrase(Scenario::Replace.source()).unwrap();
        let bad = parse_phrase(Scenario::Mismatch.source()).unwrap();
        let mut allowance = 10000;
        Scenario::Cancel
            .attempt(&mut s, &parsed, &mut allowance)
            .unwrap();
        let cost = 10000 - allowance;
        let before = retained(&mut s);
        for _ in 0..256 {
            assert!(matches!(
                Scenario::Mismatch.attempt(&mut s, &bad, &mut 10000),
                Err(Rejected::Check(Failure::Mismatch { .. }))
            ));
            assert_eq!(
                Scenario::Decline.attempt(&mut s, &parsed, &mut 10000),
                Err(Rejected::Admission(()))
            );
            let mut short = cost - 1;
            assert!(matches!(
                Scenario::Replace.attempt(&mut s, &parsed, &mut short),
                Err(Rejected::Check(Failure::Resource(Error::WorkLimit)) | Rejected::Admission(()))
            ));
            assert_eq!(short, 0);
            let mut exact = cost;
            Scenario::Cancel
                .attempt(&mut s, &parsed, &mut exact)
                .unwrap();
            assert_eq!(exact, 0);
            assert_eq!(retained(&mut s), before);
            assert_eq!(s.directory.values, [1, 2]);
        }
        let revision = s.revision.unwrap() + 1;
        let mut exact = cost;
        Scenario::Replace
            .attempt(&mut s, &parsed, &mut exact)
            .unwrap();
        assert_eq!(exact, 0);
        assert_eq!(s.directory.values, [1, 2, revision]);
        assert_eq!(submit(&mut s, "double x").unwrap().1, Shape::I32);
    }
}

#[test]
fn separate_sessions_keep_independent_weak_choices_through_failed_shadows() {
    for planning in [Planning::Guarded, Planning::Full] {
        let mut states = [seeded(planning), seeded(planning)];
        for s in &mut states {
            bind(s, "let keep ignored y = y");
            bind(s, "let weak = keep ()");
            bind(s, "let saved = weak");
            bind(s, "let poly = keep");
        }
        let [a, b] = &mut states;
        let ids = [a.directory.entries[3].id, b.directory.entries[3].id];
        for (s, foreign, arg, incompatible) in [(a, ids[1], "()", "1"), (b, ids[0], "1", "()")] {
            let parsed = parse_phrase(&format!("let weak = saved {arg}")).unwrap();
            let mut w = 10000;
            let ready = s
                .prepare(&parsed, 7, &mut w, |v, w| {
                    assert!(v.published(foreign, w)?.is_none());
                    assert_eq!(v.graph.initializer(foreign), Err(Error::InvalidHandle));
                    Ok::<_, Error>(v.target.unwrap())
                })
                .unwrap();
            let (hidden, started) = ready.begin_evaluation();
            drop(started);
            assert!(s.graph.initializer(hidden).is_ok());
            assert_eq!(s.directory.values.len(), 6);
            for _ in 0..32 {
                assert!(matches!(
                    submit(s, &format!("weak {incompatible}")),
                    Err(Rejected::Check(Failure::Mismatch { .. }))
                ));
                submit(s, &format!("weak {arg}")).unwrap();
                bind(s, "let keep = ()");
                assert_eq!(submit(s, "poly () 1").unwrap().1, Shape::I32);
                assert_eq!(submit(s, "poly 1 ()").unwrap().1, Shape::Unit);
            }
        }
    }
}

#[test]
fn shadowed_values_survive_late_allocation_failure_and_exact_lookup_retry() {
    let mut s = seeded(Planning::Guarded);
    let first = s.directory.entries[0].id;
    let shadow = parse_phrase(Scenario::Shadow.source()).unwrap();
    for _ in 0..1024 {
        Scenario::Shadow.attempt(&mut s, &shadow, &mut 100).unwrap();
    }
    let latest = s.directory.entries.last().unwrap().id;
    let last_revision = s.revision.unwrap();
    let before = retained(&mut s);
    let phrase = parse_phrase("let answer = double x").unwrap();
    let attempt = |s: &mut State, work: &mut u32| -> Result<()> {
        let n = s.revision.unwrap() + 1;
        let prepared = s.prepare(&phrase, n, work, |v, w| {
            let Phrase::Definition(def) = v.parsed.root() else {
                panic!()
            };
            let (argument, _) = v.stages(def.body).unwrap().next().unwrap();
            assert_eq!(reference(v, argument), latest);
            assert_eq!(*v.published(first, w)?.unwrap().value, 1);
            assert_eq!(*v.published(latest, w)?.unwrap().value, last_revision);
            Ok(())
        })?;
        drop(prepared);
        Ok(())
    };
    // Warm any capacity left by rollback, then fail the last allocation
    // of an otherwise identical preparation on this same session.
    attempt(&mut s, &mut 4096).unwrap();
    let mut work = 4096;
    TRIAL.set(Some((0, 0)));
    let outcome = attempt(&mut s, &mut work);
    let allocations = TRIAL.take().unwrap().0;
    outcome.unwrap();
    let cost = 4096 - work;
    assert!(allocations > 0);
    TRIAL.set(Some((0, allocations)));
    let failure = attempt(&mut s, &mut 4096);
    TRIAL.take();
    assert_eq!(
        failure,
        Err(Rejected::Check(Failure::Resource(Error::Allocation)))
    );
    let mut short = cost - 1;
    assert_eq!(
        attempt(&mut s, &mut short),
        Err(Rejected::Admission(Error::WorkLimit))
    );
    assert_eq!(retained(&mut s), before);
    let mut exact = cost;
    attempt(&mut s, &mut exact).unwrap();
    assert_eq!(exact, 0);
    assert_eq!(retained(&mut s), before);
    assert_eq!(submit(&mut s, "double x").unwrap().1, Shape::I32);
}

#[test]
fn row_exhaustion_preserves_prior_slots_and_allows_a_smaller_phrase() {
    // Drop every evaluation after start. Each application retains its empty
    // row, instantiated latent row and both ordered joins, even on failure.
    let mut s = seeded(Planning::Guarded);
    let parsed = parse_phrase(Scenario::Fail.source()).unwrap();
    let x = s.directory.entries[0].id;
    let base = retained(&mut s);
    let count = (MAX_ROWS - base.rows) / 4;
    for _ in 0..count {
        Scenario::Fail.attempt(&mut s, &parsed, &mut 1000).unwrap();
    }
    let full = retained(&mut s);
    assert_eq!(full.rows, MAX_ROWS - 1);
    assert_eq!(full.bindings, base.bindings + count);
    assert_eq!(full.published, base.published);
    for _ in 0..3 {
        assert_eq!(
            Scenario::Replace.attempt(&mut s, &parsed, &mut 1000),
            Err(Rejected::Check(Failure::Resource(Error::RowLimit)))
        );
        assert_eq!(retained(&mut s), full);
    }
    assert_eq!(submit(&mut s, "x").unwrap().1, Shape::I32);
    assert_eq!(retained(&mut s).rows, MAX_ROWS);
    assert_eq!(
        submit(&mut s, "x"),
        Err(Rejected::Check(Failure::Resource(Error::RowLimit)))
    );
    assert_eq!(s.graph.initializer(x).unwrap().1.source, 1);
    assert_eq!(s.directory.values, [1, 2]);
}

// Parse outside the trial. A new revision resubmits the same immutable syntax.
// Count the graph, directory, opaque u32 tokens and scratch on this thread.
#[test]
#[ignore = "long session allocation and work measurements"]
fn retained_session_growth() {
    println!("\npath,count,work,last,nodes,rows,bindings,joins,equalities,published,names,live,peak,allocations");
    for path in [
        Scenario::Mismatch,
        Scenario::Decline,
        Scenario::Cancel,
        Scenario::Fail,
        Scenario::Read,
        Scenario::Shadow,
        Scenario::Replace,
        Scenario::Polymorphic,
    ] {
        let parsed = parse_phrase(path.source()).unwrap();
        DELTA.set(0);
        PEAK.set(0);
        TRIAL.set(Some((0, 0)));
        let mut s = seeded(Planning::Guarded);
        let base = retained(&mut s);
        let mut cumulative = 0u64;
        for n in 0..=4096 {
            let mut work = 100000;
            if n > 0 {
                let outcome = path.attempt(&mut s, &parsed, &mut work);
                match path {
                    Scenario::Mismatch => assert!(matches!(
                        outcome,
                        Err(Rejected::Check(Failure::Mismatch { .. }))
                    )),
                    Scenario::Decline => {
                        assert_eq!(outcome, Err(Rejected::Admission(())))
                    }
                    _ => outcome.unwrap(),
                }
            }
            let last = 100000 - work;
            cumulative += u64::from(last);
            if matches!(n, 0 | 1 | 16 | 64 | 256 | 512 | 1024 | 2048 | 4096) {
                let r = retained(&mut s);
                if matches!(
                    path,
                    Scenario::Mismatch | Scenario::Decline | Scenario::Cancel
                ) {
                    assert_eq!(base, r);
                }
                let trial = TRIAL.take();
                println!(
                    "{path:?},{n},{cumulative},{last},{},{},{},{},{},{},{},{},{},{}",
                    r.nodes,
                    r.rows,
                    r.bindings,
                    r.joins,
                    r.equations,
                    r.published,
                    r.names,
                    DELTA.get(),
                    PEAK.get(),
                    trial.unwrap().0
                );
                TRIAL.set(trial);
            }
        }
        drop(s);
        TRIAL.take();
        assert_eq!(DELTA.get(), 0);
    }
}

#[test]
fn a_wide_import_retains_only_the_requested_scheme_and_the_published_alias() {
    use crate::{
        lookup::library_sources,
        source::{resolve_phrase, Module},
    };
    let mut session = State::default();
    let mut text = String::new();
    for index in 0..256 {
        text.push_str(&format!("pub let item{index} = {index}\n"));
    }
    let parsed = parse_phrase("let saved = Wide::item255").unwrap();
    let (mut sources, prelude) = library_sources().unwrap();
    let phrase = resolve_phrase(&mut sources, &parsed, |name, _| {
        Ok::<_, ()>(Some(Module::new(name, "Wide.glia", text.clone()).unwrap()))
    })
    .unwrap();
    let base = retained(&mut session);
    let mut work = 1 << 25;
    for revision in 1..=2 {
        let prepared = session
            .prepare_with_imports(
                &sources,
                &phrase,
                prelude.config(revision),
                prelude.contracts(),
                &mut work,
                |view, _| {
                    assert_eq!(view.dependencies()[0].definitions().count(), 256);
                    Ok::<_, ()>(())
                },
            )
            .unwrap();
        if revision == 1 {
            drop(prepared);
            assert_eq!(retained(&mut session), base);
        } else {
            prepared.begin_evaluation().1.publish(1).unwrap();
            let after = retained(&mut session);
            assert_eq!(after.bindings - base.bindings, 2);
            assert_eq!(after.published, 1);
        }
    }
}

#[test]
fn unused_generalized_constraints_do_not_enter_the_session() {
    use crate::{
        lookup::library_sources,
        source::{resolve_phrase, Module},
    };
    let measure = |extra: &str| {
        let mut session = State::default();
        let parsed = parse_phrase("let saved = M::pick").unwrap();
        let (mut sources, prelude) = library_sources().unwrap();
        let phrase = resolve_phrase(&mut sources, &parsed, |n, _| {
            Ok::<_, ()>(Some(
                Module::new(
                    n,
                    "M.glia",
                    format!("pub let pick = 1\npub let id x = x\npub let call f = f ()\n{extra}"),
                )
                .unwrap(),
            ))
        })
        .unwrap();
        let mut work = 1 << 20;
        session
            .prepare_with_imports(
                &sources,
                &phrase,
                prelude.config(1),
                prelude.contracts(),
                &mut work,
                |_, _| Ok::<_, ()>(()),
            )
            .unwrap()
            .begin_evaluation()
            .1
            .publish(1)
            .unwrap();
        retained(&mut session)
    };
    assert_eq!(measure("pub let unused x = call id"), measure(""));
}
