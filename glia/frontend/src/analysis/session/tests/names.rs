use super::*;

// Independent oracle over the complete publication history. Local and failed
// definitions leave gaps in the graph IDs but never in the directory.
fn check_history(s: &mut State, names: &[String]) {
    let history = s.directory.history();
    let mut budget = 1_000_000;
    let mut tx = s.graph.begin(&mut budget).unwrap();
    let head = history.head().unwrap();
    for name in names {
        let expected = history.entries.iter().rev().find(|e| e.name == *name);
        assert_eq!(
            history.lookup(&mut tx, head, name).unwrap(),
            expected.map(|e| e.id),
            "{name}"
        );
    }
    tx.probe().unwrap();
}

#[test]
fn first_64_spellings_keep_their_latest_full_ids_after_saturation() {
    for planning in [Planning::Guarded, Planning::Full] {
        let mut s = State {
            planning,
            ..State::default()
        };
        let names: Vec<_> = (0..70).map(|i| format!("name{}", (i * 37) % 70)).collect();
        let mut original = Vec::new();
        for (i, name) in names.iter().enumerate() {
            original.push(bind(&mut s, &format!("let {name} y = y")));
            assert_eq!(s.directory.history().slots.len(), (i + 1).min(64));
            if (62..=64).contains(&i) {
                check_history(&mut s, &names);
            }
        }
        let newest = bind(&mut s, "let other = 1");
        // Shadow both sides of the cutoff. The latest entry shortcut must
        // not hide a stale index entry or a failed fallback.
        for i in [0, 63, 64, 69, 63, 64, 0] {
            bind(&mut s, &format!("let {} = ()", names[i]));
            bind(&mut s, "let other = 2");
            check_history(&mut s, &names);
            let indexed = s
                .directory
                .history()
                .slots
                .iter()
                .any(|&slot| s.directory.entries[slot as usize].name == names[i]);
            assert_eq!(indexed, i < 64);
            assert_eq!(submit(&mut s, &names[i]).unwrap().1, Shape::Unit);
            assert!(s.graph.initializer(original[i]).is_ok());
        }
        let mut w = 100;
        let mut tx = s.graph.begin(&mut w).unwrap();
        assert_eq!(
            s.directory.history().lookup(&mut tx, newest, &names[0]),
            Err(Error::InvalidHandle)
        );
    }
}

#[test]
fn captures_aliases_and_locals_do_not_follow_current_spellings() {
    let mut s = State::default();
    let old = bind(&mut s, "let x = 21");
    let alias = bind(&mut s, "let saved = x");
    let parsed = parse_phrase("let add y = x + y").unwrap();
    let mut w = 10000;
    let guard = s
        .prepare(&parsed, 3, &mut w, |v, _| {
            let Phrase::Definition(def) = v.parsed.root() else {
                panic!()
            };
            let Expression::Infix(left, _) = def.body.kind() else {
                panic!()
            };
            Ok::<_, ()>(v.fact(left).unwrap().reference.unwrap())
        })
        .unwrap();
    let (capture, started) = guard.begin_evaluation();
    started.publish(3).unwrap();
    for i in 0..65 {
        bind(&mut s, &format!("let extra{i} = 0"));
    }
    bind(&mut s, "let x = ()");
    bind(&mut s, "let extra64 = ()");
    assert_eq!(s.graph.instance(capture).unwrap().binding, old);
    assert_eq!(s.graph.initializer(alias).unwrap().2, Some(old));
    assert_eq!(submit(&mut s, "add saved").unwrap().1, Shape::I32);
    assert_eq!(
        submit(&mut s, "let x = saved in add x").unwrap().1,
        Shape::I32
    );
    assert!(matches!(
        submit(&mut s, "add x"),
        Err(Rejected::Check(Failure::Mismatch { .. }))
    ));
    assert_eq!(submit(&mut s, "x").unwrap().1, Shape::Unit);
}

#[test]
fn cancelled_insertions_and_failed_replacements_never_change_slots() {
    for count in [0, 63, 64, 65] {
        let mut s = State::default();
        for i in 0..count {
            bind(&mut s, &format!("let z{i} = 1"));
        }
        for src in ["let a = ()", "let z0 = ()", "let z64 = ()"] {
            let parsed = parse_phrase(src).unwrap();
            let before = s.directory.history().slots.to_owned();
            let n = s.revision.unwrap_or(0) + 1;
            let mut work = 10000;
            let mut discarded = None;
            let rejection = s
                .prepare(&parsed, n, &mut work, |v, _| {
                    discarded = v.target;
                    Err::<(), _>(())
                })
                .err();
            assert_eq!(rejection, Some(Rejected::Admission(())));
            let cost = 10000 - work;
            assert_eq!(s.directory.history().slots, before);
            let mut short = cost - 1;
            assert_eq!(
                s.prepare::<(), ()>(&parsed, n + 1, &mut short, |_, _| unreachable!())
                    .err(),
                Some(Rejected::Check(Failure::Resource(Error::WorkLimit)))
            );
            assert_eq!(short, 0);
            let mut exact = cost;
            drop(
                s.prepare(&parsed, n + 2, &mut exact, |_, _| Ok::<_, ()>(()))
                    .unwrap(),
            );
            assert_eq!(exact, 0);
            assert_eq!(s.directory.history().slots, before);
            let guard = s
                .prepare(&parsed, n + 3, &mut work, |v, _| {
                    assert_eq!(
                        v.graph.initializer(discarded.unwrap()),
                        Err(Error::InvalidHandle)
                    );
                    Ok::<_, ()>(())
                })
                .unwrap();
            drop(guard.begin_evaluation());
            assert_eq!(s.directory.history().slots, before);
            assert_eq!(s.directory.entries.len(), count);
        }
        let parsed = parse_phrase("let a = ()").unwrap();
        let mut work = 10000;
        let n = s.revision.unwrap() + 1;
        let ready = s
            .prepare(&parsed, n, &mut work, |_, _| Ok::<_, ()>(()))
            .unwrap();
        TRIAL.set(Some((0, 0)));
        let published = ready.begin_evaluation().1.publish(n);
        assert_eq!(TRIAL.take().unwrap().0, 0);
        assert_eq!(published.unwrap(), s.directory.history().head().unwrap());
        check_history(&mut s, &["a".into(), "z0".into(), "z64".into()]);
    }
}

#[test]
fn repeated_older_references_fit_the_original_shell_test_budget() {
    let mut s = State::default();
    bind(&mut s, "let x = 21");
    bind(&mut s, "let double x = x * 2");
    for _ in 0..2045 {
        bind(&mut s, "let y = 1");
    }
    let parsed = parse_phrase(
        &std::iter::repeat_n("x", 256)
            .collect::<Vec<_>>()
            .join(" + "),
    )
    .unwrap();
    let mut work = 1_000_000;
    let guard = s
        .prepare(&parsed, 2048, &mut work, |v, w| {
            v.graph.resolve(v.judgment.ty, w)
        })
        .unwrap();
    let ((_, shape), evaluation) = guard.begin_evaluation();
    assert_eq!(shape, Shape::I32);
    drop(evaluation);
    assert!(work > 990_000);
    assert_eq!(submit(&mut s, "double x").unwrap().1, Shape::I32);
}

#[test]
fn exact_cost_includes_initialization_shifts_and_failed_searches() {
    fn plan_cost(s: &State, name: &str) -> u32 {
        let history = s.directory.history();
        let mut work = 1000;
        history.plan(name, &mut work).unwrap();
        let cost = 1000 - work;
        for mut short in 0..cost {
            assert!(matches!(
                history.plan(name, &mut short),
                Err(Error::WorkLimit)
            ));
            assert_eq!(short, 0);
        }
        let mut exact = cost;
        history.plan(name, &mut exact).unwrap();
        assert_eq!(exact, 0);
        cost
    }

    let mut s = State::default();
    assert_eq!(plan_cost(&s, "a"), 1 + 64 + 1);
    // All keys are longer than "a". Six length comparisons precede the
    // maximum shift, and the 64th spelling still has space.
    for i in 0..63 {
        bind(&mut s, &format!("let item{i} = 1"));
    }
    assert_eq!(plan_cost(&s, "a"), 1 + 6 + 63 + 1);
    bind(&mut s, "let a = 1");
    assert_eq!(plan_cost(&s, "a"), 1 + 7 + 1 + 1);
    assert_eq!(plan_cost(&s, "b"), 1 + 7 + 1);

    // A full miss pays for every historical link, including the newest
    // exactly once, plus its separate binary search and equal-length bytes.
    let history = s.directory.history();
    let head = history.head().unwrap();
    let cost = 64 + 1 + plan_cost(&s, "b");
    for mut work in 0..=cost {
        let enough = work == cost;
        let mut tx = s.graph.begin(&mut work).unwrap();
        let result = history.lookup(&mut tx, head, "b");
        if enough {
            assert_eq!(result, Ok(None));
            tx.probe().unwrap();
        } else {
            assert_eq!(result, Err(Error::WorkLimit));
            assert_eq!(tx.probe(), Err(Error::WorkLimit));
        }
        assert_eq!(work, 0);
    }
}

#[test]
fn displaced_identity_uses_the_prepublication_directory_even_after_saturation() {
    let mut state = State::default();
    let ids: Vec<_> = (0..70)
        .map(|n| bind(&mut state, &format!("let item{n} = 1")))
        .collect();
    for (n, index) in [0, 65, 65].into_iter().enumerate() {
        let parsed = parse_phrase(&format!("let item{index} = 2")).unwrap();
        let mut work = 10000;
        let prepared = state
            .prepare(&parsed, 71 + n as u32, &mut work, |view, work| {
                assert_eq!(view.shadowed(0, &mut 0), Err(Error::WorkLimit));
                assert_eq!(view.shadowed(0, work)?, Some(ids[index]));
                Ok::<_, Error>(())
            })
            .unwrap();
        // Abandonment must leave the previous publication current.
        drop(prepared.begin_evaluation());
    }
}

#[test]
fn recursive_group_stages_all_names_and_publishes_without_allocation() {
    for count in [0, 62, 63, 64, 65] {
        let mut s = State::default();
        bind(&mut s, "let az = 42");
        for i in 0..count {
            bind(&mut s, &format!("let item{i} = 1"));
        }
        let parsed = parse_phrase("let rec aa x = az x and az x = ab x and ab x = x + 1").unwrap();
        let before = s.directory.history().slots.to_owned();
        let revision = s.revision.unwrap() + 1;
        let mut work = 100_000;
        let guard = s
            .prepare(&parsed, revision, &mut work, |view, _| {
                assert_eq!(view.target, view.target_at(0));
                for i in 0..3 {
                    assert_eq!(view.target_position(view.target_at(i).unwrap()), Some(i));
                }
                assert_eq!(view.target_at(3), None);
                Ok::<_, ()>(())
            })
            .unwrap();
        // A legacy caller cannot accidentally publish a partial group.
        assert_eq!(guard.begin_evaluation().1.publish(1), Err(1));
        assert_eq!(s.directory.history().slots, before);
        assert_eq!(s.directory.entries.len(), count + 1);
        let guard = s
            .prepare(&parsed, revision + 1, &mut work, |view, _| {
                Ok::<_, ()>(view.target.unwrap())
            })
            .unwrap();
        let rest = vec![2, 3];
        TRIAL.set(Some((0, 0)));
        let (first, started) = guard.begin_evaluation();
        let result = started.publish_group(1, rest);
        assert_eq!(TRIAL.take().unwrap().0, 0);
        assert_eq!(result, Ok(first));
        check_history(&mut s, &["aa".into(), "az".into(), "ab".into()]);
        let answer = s.completion("a", 1, CompletionLimits::default(), None);
        assert_eq!(answer.candidates.len(), 3);
        assert!(answer.candidates.iter().all(|c| c.function && c.arity == 1));
    }
}
