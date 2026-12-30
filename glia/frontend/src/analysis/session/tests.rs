#![allow(
    clippy::result_large_err,
    reason = "exercise the same inline errors under allocation failure as Session::prepare"
)]

use super::*;
use crate::{
    faults::TRIAL,
    parse_phrase,
    types::{Constructor, JoinSource, Shape, Ty},
    Expression, ShortCircuitOperator,
};

// Values are opaque publication tokens. These tests never execute a phrase.
type State = Session<u32>;
type Result<T> = std::result::Result<T, Rejected<Error>>;

fn submit(s: &mut State, src: &str) -> Result<(Option<BindingId>, Shape)> {
    let n = s.revision.unwrap_or(0) + 1;
    let parsed = parse_phrase(src).unwrap();
    let mut budget = 10000;
    let prepared = s.prepare(&parsed, n, &mut budget, |v, w| {
        assert_eq!(v.effect.row(), v.judgment.evaluation);
        v.graph.resolve(v.judgment.ty, w).map(|(_, shape)| shape)
    })?;
    let (shape, eval) = prepared.begin_evaluation();
    let target = eval.target();
    assert_eq!(eval.publish(n), target.ok_or(n));
    Ok((target, shape))
}

fn bind(s: &mut State, src: &str) -> BindingId {
    submit(s, src).unwrap().0.unwrap()
}

fn prior(s: &State, id: BindingId) -> Ty {
    s.graph.initializer(id).unwrap().0.ty
}

fn reference(v: &Checked<'_, u32>, expr: Expr<'_>) -> BindingId {
    let occurrence = v.fact(expr).unwrap().reference.unwrap();
    let use_site = v.graph.instance(occurrence).unwrap();
    assert_eq!(
        use_site.origin,
        Origin {
            source: v.revision,
            span: expr.span()
        }
    );
    use_site.binding
}

#[test]
fn successive_submissions_share_values_and_preserve_distinct_formals() {
    for planning in [Planning::Guarded, Planning::Full] {
        let mut s = State {
            planning,
            ..State::default()
        };
        let x = bind(&mut s, "let x = 21");
        let double = parse_phrase("let double x = x * 2").unwrap();
        let other = parse_phrase("let double x = x * 2").unwrap();
        let mut budget = 10000;
        let prepared = s
            .prepare(&double, 2, &mut budget, |v, w| {
                let Phrase::Definition(def) = v.parsed.root() else {
                    panic!()
                };
                let Phrase::Definition(foreign) = other.root() else {
                    panic!()
                };
                assert!(v.fact(foreign.body).is_none());
                assert!(v.arithmetic(foreign.body).is_none());
                let Expression::Infix(left, _) = def.body.kind() else {
                    panic!()
                };
                let formal = v.parameters(v.target.unwrap()).unwrap()[0].binding.unwrap();
                assert_ne!(formal, x);
                assert_eq!(reference(v, left), formal);
                assert_eq!(v.binding(formal).unwrap().parent, Some(x));
                let step = v.arithmetic(def.body).unwrap().next().unwrap();
                assert_eq!(step.result, v.fact(def.body).unwrap().judgment);
                let (
                    _,
                    Shape::Arrow {
                        argument,
                        latent,
                        result,
                    },
                ) = v.graph.resolve(v.judgment.ty, w)?
                else {
                    panic!()
                };
                assert_eq!(step.effect.row(), latent);
                assert_eq!(v.graph.resolve(argument, w)?.1, Shape::I32);
                assert_eq!(v.graph.resolve(result, w)?.1, Shape::I32);
                Ok::<_, Error>(formal)
            })
            .unwrap();
        let (formal, eval) = prepared.begin_evaluation();
        let f = eval.publish(2).unwrap();
        for revision in [3, 5] {
            let parsed = parse_phrase("double x").unwrap();
            let prepared = s
                .prepare(&parsed, revision, &mut budget, |v, w| {
                    let Phrase::Expression(expr) = v.parsed.root() else {
                        panic!()
                    };
                    let Expression::Apply(callee, _) = expr.kind() else {
                        panic!()
                    };
                    let (arg, stage) = v.stages(expr).unwrap().next().unwrap();
                    assert_eq!(stage.result, v.judgment);
                    assert_eq!(stage.effect, v.effect);
                    assert_eq!(reference(v, callee), f);
                    assert_eq!(reference(v, arg), x);
                    assert_eq!(v.graph.resolve(v.judgment.ty, w)?.1, Shape::I32);
                    assert_eq!(v.graph.initializer(x)?.1.source, 1);
                    assert_eq!(v.graph.initializer(f)?.1.source, 2);
                    assert_eq!(*v.published(x, w)?.unwrap().value, 1);
                    let old = v.published(f, w)?.unwrap();
                    assert_eq!(old.name, "double");
                    assert_eq!(old.parameters.unwrap()[0].binding, Some(formal));
                    assert!(v.published(formal, w)?.is_none());
                    assert!(v.binding(x).is_none());
                    Ok::<_, Error>(())
                })
                .unwrap();
            drop(prepared.begin_evaluation());
            if revision == 3 {
                assert_eq!(
                    submit(&mut s, "double ()"),
                    Err(Rejected::Check(Failure::Mismatch {
                        site: Origin {
                            source: 4,
                            span: 7..9
                        },
                        expected: Constructor::I32,
                        actual: Constructor::Unit,
                    }))
                );
            }
        }
        let saved = bind(&mut s, "let saved = x");
        bind(&mut s, "let x = ()");
        assert_eq!(s.graph.initializer(saved).unwrap().2, Some(x));
        assert_eq!(submit(&mut s, "double saved").unwrap().1, Shape::I32);
        assert!(submit(&mut s, "double x").is_err());
        assert_eq!(
            submit(&mut s, "let x = saved in double x").unwrap().1,
            Shape::I32
        );
        assert_eq!(submit(&mut s, "x").unwrap().1, Shape::Unit);
        bind(&mut s, "let main = 1");
        assert_eq!(submit(&mut s, "let _ = main").unwrap().0, None);
    }
}

#[test]
fn sessions_and_revisions_are_independent() {
    let mut lines =
        include_str!("../../../../../tests/glia/conformance/later/session-isolation.glia").lines();
    let mut a = State::default();
    let mut b = State::default();
    let x = bind(&mut a, lines.next().unwrap());
    assert!(matches!(
        submit(&mut b, lines.next().unwrap()),
        Err(Rejected::Check(Failure::Unresolved(_)))
    ));
    assert_eq!(submit(&mut a, lines.next().unwrap()).unwrap().1, Shape::I32);
    let y = bind(&mut b, "let n = ()");
    assert_ne!(x, y);
    let parsed = parse_phrase("n").unwrap();
    let mut work = 1000;
    for revision in [1, 2] {
        assert_eq!(
            b.prepare::<(), ()>(&parsed, revision, &mut work, |_, _| unreachable!())
                .err(),
            Some(Rejected::Check(Failure::InvalidHandle))
        );
    }
    drop(
        b.prepare(&parsed, 3, &mut work, |v, w| {
            assert!(v.published(x, w)?.is_none());
            assert_eq!(v.graph.initializer(x), Err(Error::InvalidHandle));
            assert_eq!(*v.published(y, w)?.unwrap().value, 2);
            Ok::<_, Error>(())
        })
        .unwrap(),
    );
    assert_eq!(submit(&mut b, "n").unwrap().1, Shape::Unit);
}

#[test]
fn schemes_aliases_and_weak_captures_survive_across_prompts() {
    for planning in [Planning::Guarded, Planning::Full] {
        for graph in [
            Graph::reference(),
            Graph::factoring(),
            Graph::summarizing(),
            Graph::covering(),
            Graph::endpoints(),
        ] {
            let mut s = State {
                planning,
                graph,
                ..State::default()
            };
            bind(&mut s, "let id x = x");
            bind(&mut s, "let same = id");
            assert_eq!(submit(&mut s, "same 1").unwrap().1, Shape::I32);
            assert_eq!(submit(&mut s, "same ()").unwrap().1, Shape::Unit);
            bind(&mut s, "let keep ignored x = x");
            bind(&mut s, "let weak = keep ()");
            bind(&mut s, "let alias = weak");
            bind(&mut s, "let captured x = alias x");
            assert!(matches!(
                submit(&mut s, "let bad = let _ = captured () in weak 7"),
                Err(Rejected::Check(Failure::Mismatch { .. }))
            ));
            assert!(matches!(
                submit(&mut s, "bad"),
                Err(Rejected::Check(Failure::Unresolved(_)))
            ));
            assert!(matches!(
                submit(&mut s, "weak (1, 2)").unwrap().1,
                Shape::Pair(..)
            ));
            assert!(matches!(
                submit(&mut s, "captured ()"),
                Err(Rejected::Check(Failure::Mismatch { .. }))
            ));
            assert!(matches!(
                submit(&mut s, "alias (3, 4)").unwrap().1,
                Shape::Pair(..)
            ));
        }
        let mut s = State {
            planning,
            ..State::default()
        };
        let mut lines =
            include_str!("../../../../../tests/glia/conformance/later/session-partial.glia")
                .lines();
        bind(&mut s, lines.next().unwrap());
        bind(&mut s, lines.next().unwrap());
        assert_eq!(
            submit(&mut s, lines.next().unwrap()).unwrap().1,
            Shape::Unit
        );
        assert!(matches!(
            submit(&mut s, lines.next().unwrap()),
            Err(Rejected::Check(Failure::Mismatch { .. }))
        ));
        assert_eq!(
            submit(&mut s, lines.next().unwrap()).unwrap().1,
            Shape::Unit
        );
    }
}

fn weak_session() -> (State, BindingId) {
    let mut s = State::default();
    bind(&mut s, "let keep ignored x = x");
    let id = bind(&mut s, "let id = keep ()");
    (s, id)
}

#[test]
fn only_start_fixes_the_weak_argument_and_only_success_shadows() {
    let (mut s, id) = weak_session();
    let parsed = parse_phrase("let id = id ()").unwrap();
    let mut w = 10000;
    let mut stale = None;
    let reason = s
        .prepare(&parsed, 3, &mut w, |v, _| {
            stale = v.target;
            Err::<(), _>(v.graph.initializer(v.target.unwrap()).unwrap().1.clone())
        })
        .err()
        .unwrap();
    assert_eq!(
        reason,
        Rejected::Admission(Origin {
            source: 3,
            span: 4..6
        })
    );
    drop(
        s.prepare(&parsed, 4, &mut w, |_, _| Ok::<_, ()>(()))
            .unwrap(),
    );
    let prefix = parse_phrase("let id = id 7").unwrap();
    let prepared = s
        .prepare(&prefix, 5, &mut w, |v, w| {
            assert_eq!(
                v.graph.initializer(stale.unwrap()),
                Err(Error::InvalidHandle)
            );
            assert_eq!(v.graph.resolve(v.judgment.ty, w)?.1, Shape::I32);
            Ok::<_, Error>(v.target.unwrap())
        })
        .unwrap();
    let (hidden, started) = prepared.begin_evaluation();
    drop(started);
    assert!(matches!(
        submit(&mut s, "id ()"),
        Err(Rejected::Check(Failure::Mismatch { .. }))
    ));
    let read = parse_phrase("id 1").unwrap();
    let prepared = s
        .prepare(&read, 7, &mut w, |v, w| {
            assert!(v.published(hidden, w)?.is_none());
            assert_eq!(*v.published(id, w)?.unwrap().value, 2);
            Ok::<_, Error>(())
        })
        .unwrap();
    drop(prepared.begin_evaluation());
    bind(&mut s, "let id = ()");
    assert_eq!(submit(&mut s, "id").unwrap().1, Shape::Unit);
}

#[test]
fn shared_latent_row_and_its_restriction_cross_the_start_boundary() {
    let (mut s, _) = weak_session();
    let weak = bind(&mut s, "let weak = id (func f -> f ())");
    let alias = bind(&mut s, "let alias = weak");
    let ty = prior(&s, weak);
    assert_eq!(prior(&s, alias), ty);
    let Shape::Arrow { latent, .. } = s.graph.resolve(ty, &mut 10).unwrap().1 else {
        panic!()
    };
    let parsed = parse_phrase("let run f !pure = alias f").unwrap();
    let before = s.graph.constraints().len();
    let mut budget = 10000;
    for n in [5, 6] {
        let p = s
            .prepare(&parsed, n, &mut budget, |v, w| {
                assert_eq!(v.graph.initializer(alias)?.2, Some(weak));
                let Phrase::Definition(def) = v.parsed.root() else {
                    panic!()
                };
                assert_eq!(v.stages(def.body).unwrap().next().unwrap().1.latent, latent);
                assert!(v.graph.constraints()[before..]
                    .iter()
                    .any(|eq| eq.origin.source == n && eq.origin.span == (10..15)));
                v.graph.inspect(latent, w)?;
                Ok::<_, Error>(())
            })
            .unwrap();
        if n == 5 {
            drop(p);
            assert_eq!(s.graph.constraints().len(), before);
        } else {
            drop(p.begin_evaluation());
            assert!(s.graph.constraints().len() > before);
        }
    }
    assert!(matches!(
        submit(&mut s, "run"),
        Err(Rejected::Check(Failure::Unresolved(_)))
    ));
    assert_eq!(
        submit(&mut s, "alias (func () -> 1)").unwrap().1,
        Shape::I32
    );
}

#[test]
fn exact_session_fixtures_reject_tentative_mixed_use() {
    let mut s = State::default();
    let mut lines =
        include_str!("../../../../../tests/glia/conformance/later/session-check-failure.glia")
            .lines();
    bind(&mut s, lines.next().unwrap());
    bind(&mut s, lines.next().unwrap());
    assert!(matches!(
        submit(&mut s, lines.next().unwrap()),
        Err(Rejected::Check(Failure::Mismatch { .. }))
    ));
    assert!(matches!(
        submit(&mut s, lines.next().unwrap()).unwrap().1,
        Shape::Pair(..)
    ));
    assert!(matches!(
        submit(&mut s, lines.next().unwrap()),
        Err(Rejected::Check(Failure::Unresolved(_)))
    ));
}

#[test]
fn retained_names_are_bounded_and_a_failed_reservation_leaves_the_scope_usable() {
    let mut s = State::default();
    let name = "a".repeat(MAX_NAME_BYTES / 16);
    let parsed = parse_phrase(&format!("let {name} = 1")).unwrap();
    for n in 1..=16 {
        let mut budget = 200000;
        let p = s
            .prepare(&parsed, n, &mut budget, |_, _| Ok::<_, ()>(()))
            .unwrap();
        p.begin_evaluation().1.publish(n).unwrap();
    }
    assert_eq!(s.directory.bytes, MAX_NAME_BYTES);
    assert_eq!(
        submit(&mut s, "let extra = 1"),
        Err(Rejected::Check(Failure::Resource(Error::SchemeLimit)))
    );
    let read = parse_phrase(&name).unwrap();
    let mut work = 200000;
    let p = s
        .prepare(&read, 18, &mut work, |v, w| {
            v.graph.resolve(v.judgment.ty, w)
        })
        .unwrap();
    assert_eq!(p.begin_evaluation().0 .1, Shape::I32);
}

#[test]
fn every_allocation_and_work_cutoff_retries_on_the_same_weak_binding() {
    let parsed = parse_phrase("let use_id x = let _ = id () in x").unwrap();
    let attempt = |s: &mut State, n, work: &mut u32| -> Result<BindingId> {
        let ready = s.prepare(&parsed, n, work, |v, w| {
            let target = v.target.unwrap();
            v.graph.resolve(v.judgment.ty, w)?;
            Ok::<_, Error>(target)
        })?;
        let (target, evaluation) = ready.begin_evaluation();
        assert_eq!(evaluation.publish(n), Ok(target));
        Ok(target)
    };
    let (mut s, _) = weak_session();
    let mut budget = 4096;
    TRIAL.set(Some((0, 0)));
    let result = attempt(&mut s, 3, &mut budget);
    let count = TRIAL.take().unwrap().0;
    result.unwrap();
    let cost = 4096 - budget;
    println!("session: {count} allocations, {cost} work");
    for (fail, mut budget) in (1..=count)
        .map(|i| (i, cost))
        .chain((0..cost).map(|n| (0, n)))
    {
        let (mut s, id) = weak_session();
        let Shape::Arrow { argument, .. } = s.graph.resolve(prior(&s, id), &mut 100).unwrap().1
        else {
            panic!()
        };
        TRIAL.set(Some((0, fail)));
        let failure = attempt(&mut s, 3, &mut budget);
        TRIAL.take();
        if fail != 0 {
            assert_eq!(
                failure,
                Err(Rejected::Check(Failure::Resource(Error::Allocation)))
            );
        } else {
            assert!(matches!(
                failure,
                Err(Rejected::Check(Failure::Resource(Error::WorkLimit))
                    | Rejected::Admission(Error::WorkLimit))
            ));
            assert_eq!(budget, 0);
        }
        assert_eq!(s.directory.entries.len(), 2);
        assert_eq!(s.directory.values, [1, 2]);
        assert_eq!(
            s.graph.resolve(argument, &mut 100).unwrap().1,
            Shape::Variable
        );
        let mut exact = cost;
        let target = attempt(&mut s, 4, &mut exact).unwrap();
        assert_eq!(exact, 0);
        assert_eq!(s.graph.resolve(argument, &mut 100).unwrap().1, Shape::Unit);
        assert_eq!(s.directory.entries.last().unwrap().id, target);
        assert_eq!(s.directory.values, [1, 2, 4]);
    }
}

#[test]
fn no_allocation_between_start_and_atomic_publication() {
    let mut s = State::default();
    let mut budget = 10000;
    let parsed = parse_phrase("let main x = x").unwrap();
    let ready = s
        .prepare(&parsed, 1, &mut budget, |v, _| {
            assert_eq!(v.definition().unwrap().id, v.target.unwrap());
            Ok::<_, ()>(v.target.unwrap())
        })
        .unwrap();
    TRIAL.set(Some((0, 0)));
    let (id, started) = ready.begin_evaluation();
    let published = started.publish(33);
    assert_eq!(TRIAL.take().unwrap().0, 0);
    assert_eq!(published, Ok(id));

    let discard = parse_phrase("let _ = main 1").unwrap();
    let prepared = s
        .prepare(&discard, 2, &mut budget, |v, _| {
            let Phrase::Definition(def) = v.parsed.root() else {
                panic!()
            };
            assert!(v.target.is_none());
            assert_eq!(v.effect(def.body), Some(v.effect));
            assert_eq!(v.definition().unwrap().parent, Some(id));
            Ok::<_, ()>(())
        })
        .unwrap();
    assert_eq!(prepared.begin_evaluation().1.publish(44), Err(44));
    assert_eq!(s.directory.values, [33]);
}

#[test]
fn a_forgotten_guard_cannot_expose_tentative_graph_state() {
    let (mut s, _) = weak_session();
    let parsed = parse_phrase("id ()").unwrap();
    let mut work = 1000;
    let ready = s
        .prepare(&parsed, 3, &mut work, |_, _| Ok::<_, ()>(()))
        .unwrap();
    std::mem::forget(ready);
    assert_eq!(
        submit(&mut s, "id 7"),
        Err(Rejected::Check(Failure::InvalidHandle))
    );
}

mod qualification;

mod completion;
mod names;

#[test]
fn map_literal_phrases_preserve_exact_keys_and_rollback() {
    for planning in [Planning::Guarded, Planning::Full] {
        let source = "{\"é\": 1, \"e\u{301}\": 2}";
        let mut s = State {
            planning,
            ..State::default()
        };
        let parsed = parse_phrase(source).unwrap();
        let other = parse_phrase(source).unwrap();
        let rev = s.revision.unwrap_or(0) + 1;
        let mut budget = 10000;
        let prepared = s
            .prepare(&parsed, rev, &mut budget, |v, w| {
                let Phrase::Expression(expr) = parsed.root() else {
                    panic!()
                };
                let Phrase::Expression(foreign) = other.root() else {
                    panic!()
                };
                assert!(v.fact(foreign).is_none());
                assert!(v.map(foreign).is_none());
                let Expression::Map(entries) = expr.kind() else {
                    panic!()
                };
                let view = v.map(expr).unwrap();
                assert_eq!(view.len(), entries.len());
                assert_eq!(
                    view.get(0).unwrap().key_text.unwrap().as_bytes(),
                    &[0xc3, 0xa9]
                );
                assert_eq!(
                    view.get(1).unwrap().key_text.unwrap().as_bytes(),
                    &[0x65, 0xcc, 0x81]
                );
                assert!(view.get(2).is_none());
                let items: Vec<_> = view.collect();
                assert_eq!(items.len(), entries.len());
                assert_eq!(items[0].key_text.unwrap().as_bytes(), &[0xc3, 0xa9]);
                assert_eq!(items[1].key_text.unwrap().as_bytes(), &[0x65, 0xcc, 0x81]);
                assert!(matches!(
                    v.graph.resolve(v.judgment.ty, w)?.1,
                    Shape::Map(..)
                ));
                Ok::<_, Error>(())
            })
            .unwrap();
        drop(prepared.begin_evaluation());
        assert!(matches!(submit(&mut s, source).unwrap().1, Shape::Map(..)));
        let next = s.revision.unwrap() + 1;
        assert_eq!(
            submit(&mut s, "{\"a\": 1, \"b\": \"x\"}"),
            Err(Rejected::Check(Failure::Mismatch {
                site: Origin {
                    source: next,
                    span: 14..17
                },
                expected: Constructor::I32,
                actual: Constructor::String,
            }))
        );
        assert!(matches!(
            submit(&mut s, "{\"a\": 1}").unwrap().1,
            Shape::Map(..)
        ));
    }
}

#[test]
fn pipeline_phrases_observe_stages_and_preserve_rollback() {
    for planning in [Planning::Guarded, Planning::Full] {
        let source = "21 | double";
        let mut s = State {
            planning,
            ..State::default()
        };
        let double = bind(&mut s, "let double x = x * 2");
        let parsed = parse_phrase(source).unwrap();
        let other = parse_phrase(source).unwrap();
        let rev = s.revision.unwrap() + 1;
        let mut budget = 10000;
        let prepared = s
            .prepare(&parsed, rev, &mut budget, |v, w| {
                let Phrase::Expression(expr) = parsed.root() else {
                    panic!()
                };
                let Phrase::Expression(foreign) = other.root() else {
                    panic!()
                };
                assert!(v.fact(foreign).is_none());
                assert!(v.pipe(foreign).is_none());
                let Expression::Pipe(first, links) = expr.kind() else {
                    panic!()
                };
                assert_eq!(links.len(), 1);
                let steps = v.pipe(expr).unwrap();
                let step = steps.get(0).unwrap();
                assert_eq!(step.application.result, v.judgment);
                assert_eq!(step.application.effect, v.effect);
                assert_eq!(&source[step.pipe.clone()], "|");
                assert!(matches!(
                    step.input,
                    crate::analysis::PipeOperand::Expression(input) if input.span() == first.span()
                ));
                assert_eq!(reference(v, step.stage), double);
                assert_eq!(v.graph.resolve(v.judgment.ty, w)?.1, Shape::I32);
                Ok::<_, Error>(())
            })
            .unwrap();
        drop(prepared.begin_evaluation());

        assert_eq!(submit(&mut s, source).unwrap().1, Shape::I32);
        let next = s.revision.unwrap() + 1;
        let rejected = submit(&mut s, "true | double");
        assert_eq!(
            rejected,
            Err(Rejected::Check(Failure::Mismatch {
                site: Origin {
                    source: next,
                    span: 7..13
                },
                expected: Constructor::I32,
                actual: Constructor::Bool,
            }))
        );
        assert_eq!(submit(&mut s, source).unwrap().1, Shape::I32);
    }
}

#[test]
fn branching_across_submissions_preserves_captures_and_tentative_refinements() {
    for planning in [Planning::Guarded, Planning::Full] {
        let mut s = State {
            planning,
            ..State::default()
        };
        let home = bind(&mut s, r#"let home = "/""#);
        let parsed = parse_phrase("let links p = if p == home then 5 else 0").unwrap();
        let mut work = 10000;
        let ready = s
            .prepare(&parsed, 2, &mut work, |v, w| {
                let Phrase::Definition(def) = v.parsed.root() else {
                    panic!()
                };
                let Expression::If(test, _, _) = def.body.kind() else {
                    panic!()
                };
                let Expression::Compare(_, _, path) = test.kind() else {
                    panic!()
                };
                assert_eq!(reference(v, path), home);
                assert_eq!(v.published(home, w)?.unwrap().value, &1);
                assert_eq!(
                    v.graph.resolve(v.fact(test).unwrap().judgment.ty, w)?.1,
                    Shape::Bool
                );
                assert_eq!(
                    v.effect(test).unwrap().row(),
                    v.fact(test).unwrap().judgment.evaluation
                );
                Ok::<_, Error>(v.fact(path).unwrap().reference.unwrap())
            })
            .unwrap();
        let (captured, started) = ready.begin_evaluation();
        started.publish(2).unwrap();
        bind(&mut s, "let home = true");
        assert_eq!(s.graph.instance(captured).unwrap().binding, home);
        assert_eq!(
            submit(&mut s, "links home"),
            Err(Rejected::Check(Failure::Mismatch {
                site: Origin {
                    source: 4,
                    span: 6..10
                },
                expected: Constructor::String,
                actual: Constructor::Bool,
            }))
        );
        assert_eq!(submit(&mut s, r#"links "/" > 0"#).unwrap().1, Shape::Bool);

        bind(&mut s, "let keep ignored x = x");
        bind(&mut s, "let id = keep ()");
        assert!(matches!(
            submit(&mut s, "if id true then 1 else ()"),
            Err(Rejected::Check(Failure::Mismatch { .. }))
        ));
        let p = parse_phrase("if id true then 1 else 0").unwrap();
        drop(s.prepare(&p, 9, &mut work, |_, _| Ok::<_, ()>(())).unwrap());
        assert_eq!(submit(&mut s, "id 3").unwrap().1, Shape::I32);
        assert!(matches!(
            submit(&mut s, "id false"),
            Err(Rejected::Check(Failure::Mismatch { .. }))
        ));
    }
}

#[test]
fn match_and_pair_scopes_are_tentative_and_never_publish_their_leaves() {
    for planning in [Planning::Guarded, Planning::Full] {
        let mut s = State {
            planning,
            ..State::default()
        };
        let n = bind(&mut s, "let n = 21");
        bind(
            &mut s,
            "let bump prev = match prev {case None -> Some 1 case Some n -> Some (n+1)}",
        );
        bind(&mut s, "let repeated entry = let (_, n) = entry in n > 1");
        for text in ["bump None", "bump (Some 1)"] {
            assert!(matches!(submit(&mut s, text), Ok((None, Shape::Option(_)))));
        }
        for text in [r#"repeated ("/docs", 2)"#, "repeated (true,1)"] {
            assert_eq!(submit(&mut s, text).unwrap(), (None, Shape::Bool));
        }
        bind(&mut s, "let weak = (func x -> x) None");
        let text = "match weak {case Some x -> x + 1 case None -> 0}";
        let parsed = parse_phrase(text).unwrap();
        let other = parse_phrase(text).unwrap();
        let rev = s.revision.unwrap() + 1;
        let mut stale = None;
        let mut budget = 10000;
        let result = s.prepare(&parsed, rev, &mut budget, |v, _| {
            let Phrase::Expression(expr) = parsed.root() else {
                panic!()
            };
            let Phrase::Expression(foreign) = other.root() else {
                panic!()
            };
            let Expression::Match(_, arms) = expr.kind() else {
                panic!()
            };
            let Expression::Match(_, other) = foreign.kind() else {
                panic!()
            };
            let (root, _) = arms.iter().next().unwrap();
            assert!(v.pattern(other.iter().next().unwrap().0).is_none());
            let crate::PatternKind::Some(payload) = root.kind() else {
                panic!()
            };
            stale = v.pattern(payload).unwrap().binding;
            Err::<(), _>(())
        });
        assert!(matches!(result, Err(Rejected::Admission(()))));
        drop(result);
        assert!(matches!(
            submit(&mut s, "match weak {case Some x -> x + 1}"),
            Err(Rejected::Check(Failure::NonExhaustive(_)))
        ));
        assert_eq!(
            submit(
                &mut s,
                "match weak {case Some x -> if x then true else false case None -> false}"
            )
            .unwrap(),
            (None, Shape::Bool)
        );
        assert!(s.graph.initializer(stale.unwrap()).is_err());
        assert_eq!(
            submit(&mut s, "let (n, _) = (true, n) in n").unwrap(),
            (None, Shape::Bool)
        );
        assert_eq!(submit(&mut s, "n").unwrap(), (None, Shape::I32));
        assert!(s.graph.initializer(n).is_ok());
    }
}

#[test]
fn lists_share_only_weak_refinements_across_submissions() {
    for planning in [Planning::Guarded, Planning::Full] {
        let mut s = State {
            planning,
            ..State::default()
        };
        bind(
            &mut s,
            "let first xs = match xs {case [] -> None case [x, .._] -> Some x}",
        );
        bind(&mut s, "let prepend x xs = [x, ..xs]");
        bind(&mut s, "let empty = []");
        for text in [
            "first (prepend 1 empty)",
            r#"first (prepend "/docs" empty)"#,
        ] {
            assert!(matches!(submit(&mut s, text), Ok((None, Shape::Option(_)))));
        }
        let weak = bind(&mut s, "let weak = (func x -> x) []");
        let text = "[1, ..weak]";
        let parsed = parse_phrase(text).unwrap();
        let other = parse_phrase(text).unwrap();
        let rev = s.revision.unwrap() + 1;
        let mut budget = 10000;
        let mut stale = None;
        let attempt = s.prepare(&parsed, rev, &mut budget, |v, _| {
            let Phrase::Expression(expr) = parsed.root() else {
                panic!()
            };
            let Phrase::Expression(foreign) = other.root() else {
                panic!()
            };
            assert!(v.list(foreign).is_none());
            let mut list = v.list(expr).unwrap();
            assert_eq!(list.len(), 2);
            let tail = list.next_back().unwrap();
            assert!(tail.is_tail);
            assert_eq!(tail.prefix, v.effect);
            assert_eq!(reference(v, tail.expression), weak);
            stale = Some(v.judgment.ty);
            Err::<(), _>(())
        });
        assert!(matches!(attempt, Err(Rejected::Admission(()))));
        drop(attempt);
        assert!(matches!(
            submit(&mut s, "([1, ..weak], [1,true])"),
            Err(Rejected::Check(Failure::Mismatch { .. }))
        ));
        assert!(matches!(
            submit(&mut s, "[true, ..weak]"),
            Ok((None, Shape::List(_)))
        ));
        assert_eq!(
            s.graph.resolve(stale.unwrap(), &mut 1000),
            Err(Error::InvalidHandle)
        );
        assert!(matches!(
            submit(&mut s, text),
            Err(Rejected::Check(Failure::Mismatch { .. }))
        ));
        assert!(submit(&mut s, "first [false, ..weak]").is_ok());
    }
}

#[test]
fn short_circuit_phrases_expose_ordered_observation_and_reject_foreign() {
    for planning in [Planning::Guarded, Planning::Full] {
        let mut s = State {
            planning,
            ..State::default()
        };
        let source = "true || false";
        let parsed = parse_phrase(source).unwrap();
        let other = parse_phrase("true && false").unwrap();
        let mut budget = 10000;
        let prepared = s
            .prepare(&parsed, 1, &mut budget, |v, w| {
                let Phrase::Expression(expr) = v.parsed.root() else {
                    panic!()
                };
                let Phrase::Expression(foreign) = other.root() else {
                    panic!()
                };
                assert!(v.short_circuit(foreign).is_none());
                let view = v.short_circuit(expr).unwrap();
                assert_eq!(view.len(), 1);
                let step = view.get(0).unwrap();
                assert_eq!(step.kind, ShortCircuitOperator::Or);
                assert_eq!(step.operator_span, 5..7);
                assert_eq!(&source[step.operator_span.clone()], "||");
                assert_eq!(step.span, expr.span());
                assert_eq!(step.result, v.judgment);
                assert_eq!(step.prefix, v.effect);
                assert_eq!(v.graph.resolve(step.result.ty, w)?.1, Shape::Bool);
                let Expression::ShortCircuit(left, op, right) = expr.kind() else {
                    panic!()
                };
                assert_eq!(step.left.span(), left.span());
                assert_eq!(step.right.span(), right.span());
                assert_eq!(step.operator_span, op.span);
                assert_eq!(step.left_judgment, v.fact(left).unwrap().judgment);
                assert_eq!(step.right_judgment, v.fact(right).unwrap().judgment);
                assert_eq!(step.left_effect, v.effect(left).unwrap());
                assert_eq!(step.right_effect, v.effect(right).unwrap());
                let JoinSource::Join { index, .. } = v.effect(expr).unwrap().source() else {
                    panic!()
                };
                assert!(std::ptr::eq(step.join, &v.graph.joins()[index as usize]));
                Ok::<_, Error>(())
            })
            .unwrap();
        drop(prepared.begin_evaluation());
        assert!(matches!(
            submit(&mut s, "true || 1"),
            Err(Rejected::Check(Failure::Mismatch { .. }))
        ));
    }
}
