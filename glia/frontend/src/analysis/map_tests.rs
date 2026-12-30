use super::*;
use crate::{
    faults::TRIAL,
    ir,
    types::{JoinSource, Planning, Shape},
};

#[test]
fn map_observation_is_ordered_allocation_free_and_ir_unsupported() {
    let source = "let table = {\"é\": 1, \"e\u{301}\": 2} let main () = let _ = table in ()";
    let foreign = parse_file(source).unwrap();
    for planner in [Planning::Full, Planning::Guarded] {
        let a = analyze_with_planning(source, 1, &mut (1 << 21), planner).unwrap();
        TRIAL.set(Some((0, 0)));
        for expr in foreign.expressions() {
            assert!(a.map(expr).is_none());
        }
        let mut seen = 0;
        for expr in a.file().expressions() {
            let Expression::Map(entries) = expr.kind() else {
                assert!(a.map(expr).is_none());
                continue;
            };
            seen += 1;
            let fact = a.fact(expr).unwrap();
            let mut items = a.map(expr).unwrap();
            assert_eq!(items.len(), entries.len());
            let mut prefix = None;
            for _ in 0..entries.len() {
                let item = items.next().unwrap();
                assert_eq!(item.key_judgment, a.fact(item.key_expr).unwrap().judgment);
                assert_eq!(item.key_effect, a.effect(item.key_expr).unwrap());
                if let Some(previous) = prefix {
                    let JoinSource::Join { index, .. } = item.key_prefix.source() else {
                        panic!()
                    };
                    let join = &a.graph().joins()[index as usize];
                    assert_eq!(join.left, previous);
                    assert_eq!(join.right, item.key_effect);
                } else {
                    assert_eq!(item.key_prefix, item.key_effect);
                }
                assert_eq!(item.judgment, a.fact(item.value).unwrap().judgment);
                assert_eq!(item.effect, a.effect(item.value).unwrap());
                let JoinSource::Join { index, .. } = item.prefix.source() else {
                    panic!()
                };
                let join = &a.graph().joins()[index as usize];
                assert_eq!(join.left, item.key_prefix);
                assert_eq!(join.right, item.effect);
                prefix = Some(item.prefix);
            }
            assert!(items.next().is_none());
            if entries.is_empty() {
                assert!(prefix.is_none());
            } else {
                assert_eq!(prefix, Some(fact.effect));
            }
        }
        assert!(seen > 0);
        assert_eq!(TRIAL.take().unwrap().0, 0);
        let map = a
            .file()
            .expressions()
            .find(|e| matches!(e.kind(), Expression::Map(..)))
            .unwrap();
        assert!(matches!(
            ir::Program::build(&a, &mut 10000),
            Err(ir::Failure::Unsupported(origin)) if origin.span == map.span()
        ));
        let fact = a.fact(map).unwrap();
        let Shape::Map(..) = a.graph().resolve(fact.judgment.ty, &mut 100).unwrap().1 else {
            panic!()
        };
    }
}

#[test]
fn map_views_support_indexed_access_and_exact_remaining_length() {
    let source = "let main () = let _ = {\"a\": 1, \"b\": 2, \"c\": 3} in let _ = {} in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let a = analyze_with_planning(source, 1, &mut (1 << 21), planner).unwrap();
        TRIAL.set(Some((0, 0)));
        let mut maps = 0;
        for expr in a
            .file()
            .expressions()
            .filter(|e| matches!(e.kind(), Expression::Map(_)))
        {
            maps += 1;
            let Expression::Map(entries) = expr.kind() else {
                unreachable!()
            };
            let mut items = a.map(expr).unwrap();
            let expected: &[&str] = if entries.is_empty() {
                &[]
            } else {
                &["a", "b", "c"]
            };
            assert_eq!(items.len(), entries.len());
            assert_eq!(items.len(), expected.len());
            assert!(items.get(usize::MAX).is_none());
            assert!(entries.get(entries.len()).is_none());
            for (index, &text) in expected.iter().enumerate() {
                let entry = entries.get(index).unwrap();
                let item = items.get(index).unwrap();
                assert_eq!(entry.key, item.key);
                assert_eq!(item.key, item.key_expr.span());
                assert_eq!(entry.key_text, Some(text));
                assert_eq!(item.key_text, Some(text));
                assert_eq!(entry.value.span(), item.value.span());
                assert_eq!(a.fact(item.value).unwrap().judgment, item.judgment);
                assert_eq!(a.effect(item.value), Some(item.effect));
            }
            let mut remaining = expected.len();
            while let Some(item) = items.next() {
                let index = expected.len() - remaining;
                assert_eq!(item.key_text, Some(expected[index]));
                remaining -= 1;
                assert_eq!(items.len(), remaining);
            }
            assert_eq!(remaining, 0);
            assert_eq!(items.len(), 0);
            assert!(items.next().is_none());
            assert!(items.next_back().is_none());
            for (index, &text) in expected.iter().enumerate() {
                assert_eq!(items.get(index).unwrap().key_text, Some(text));
            }
            let mut backward = a.map(expr).unwrap();
            for (offset, &text) in expected.iter().rev().enumerate() {
                let item = backward.next_back().unwrap();
                assert_eq!(item.key_text, Some(text));
                assert_eq!(backward.len(), expected.len() - 1 - offset);
            }
            assert!(backward.next_back().is_none());
            assert_eq!(backward.len(), 0);
        }
        assert_eq!(maps, 2);
        assert_eq!(TRIAL.take().unwrap().0, 0);
    }
}

#[test]
fn map_literals_return_unsupported_at_their_full_brace_span_everywhere() {
    for source in [
        "let main () = let _ = {} in ()",
        "let main () = let _ = {(1, true): 2} in ()",
        "let main () = let _ = {\"a\": 1, \"b\": 2} in ()",
        "let unused = {\"a\": 1} let main () = ()",
        "let unused () = {} let main () = ()",
    ] {
        for planner in [Planning::Full, Planning::Guarded] {
            let a = analyze_with_planning(source, 1, &mut (1 << 21), planner).unwrap();
            let map = a
                .file()
                .expressions()
                .find(|e| matches!(e.kind(), Expression::Map(_)))
                .unwrap();
            let span = map.span();
            assert!(source[span.clone()].starts_with('{'));
            assert!(source[span.clone()].ends_with('}'));
            assert_eq!(
                ir::Program::build(&a, &mut 10000).err(),
                Some(ir::Failure::Unsupported(crate::types::Origin {
                    source: 1,
                    span,
                }))
            );
        }
    }
}

#[test]
fn map_observation_retains_repeated_keys_and_equal_row_joins() {
    let source = "let main () !pure = let _ = {\"a\": true, \"a\": false} in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let a = analyze_with_planning(source, 1, &mut (1 << 21), planner).unwrap();
        let map = a
            .file()
            .expressions()
            .find(|e| matches!(e.kind(), Expression::Map(_)))
            .unwrap();
        let fact = a.fact(map).unwrap();
        let view = a.map(map).unwrap();
        assert_eq!(view.len(), 2);
        let first = view.get(0).unwrap();
        let second = view.get(1).unwrap();
        assert_eq!((first.key_text, second.key_text), (Some("a"), Some("a")));
        assert_ne!(first.key.start, second.key.start);
        assert_eq!(&source[first.key.clone()], "\"a\"");
        assert_eq!(&source[second.key.clone()], "\"a\"");
        assert_eq!(first.effect.row(), second.effect.row());
        let JoinSource::Join { index, .. } = second.key_prefix.source() else {
            panic!()
        };
        let key_join = &a.graph().joins()[index as usize];
        assert_eq!(key_join.left, first.prefix);
        assert_eq!(key_join.right, second.key_effect);
        let JoinSource::Join { index, .. } = second.prefix.source() else {
            panic!()
        };
        let join = &a.graph().joins()[index as usize];
        assert_eq!(join.left, second.key_prefix);
        assert_eq!(join.right, second.effect);
        assert_eq!(join.origin.span, map.span());
        assert_eq!(second.prefix, fact.effect);
        let entries: Vec<_> = a.map(map).unwrap().collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].prefix, fact.effect);
    }
}

#[test]
fn shell_plan_rejects_generic_maps_before_publication() {
    use crate::ir::specialize::phrase;
    use session::{Rejected, Session};

    let mut session = Session::<()>::default();
    for (revision, text) in (17..).zip(["{}", "{1: true}", "{(1, true): 2}"]) {
        let parsed = crate::parse_phrase(text).unwrap();
        let mut budget = 100_000;
        let result = session.prepare(&parsed, revision, &mut budget, |checked, work| {
            phrase::plan_algebraic(checked, work, phrase::Limits::default())
        });
        assert!(matches!(
            result,
            Err(Rejected::Admission(phrase::Rejection::Submission(
                phrase::Failure::Unsupported(Origin { source, span })
            ))) if source == revision && span == (0..text.len())
        ));
    }
}

#[test]
fn deferred_key_rejection_points_to_the_refining_operand() {
    for expression in [
        "if true then need else call",
        "[need, call]",
        "match true { case true -> need case false -> call }",
    ] {
        let source = format!(
            "let need k = let _ = {{k: 1}} in ()
             let call f = f ()
             let main () = let _ = {expression} in ()"
        );
        for planner in [Planning::Guarded, Planning::Full] {
            let error = analyze_with_planning(&source, 1, &mut (1 << 21), planner).err();
            let Some(Failure::Unsupported(site)) = error else {
                panic!("{expression}: {error:?}");
            };
            assert_eq!(&source[site.span], "call", "{expression}");
        }
    }
}

#[test]
fn comparing_maps_attributes_ineligible_values_to_the_operator_in_either_order() {
    for expression in ["{} == {1: id}", "{1: id} == {}"] {
        let source = format!("let id x = x let main () = let _ = {expression} in ()");
        for planner in [Planning::Guarded, Planning::Full] {
            let error = analyze_with_planning(&source, 1, &mut (1 << 21), planner).err();
            let Some(Failure::Unsupported(site)) = error else {
                panic!("{expression}: {error:?}");
            };
            assert_eq!(&source[site.span], "==");
        }
    }
}
