#![allow(
    clippy::result_large_err,
    reason = "test helpers return the existing analysis failure directly"
)]

use glia_frontend::{
    analysis::{
        analyze_with_pinned, analyze_with_planning, analyze_with_prelude_and_planning, Analysis,
        Failure, PinnedDeclaration, PinnedKind, Prelude, Retention,
    },
    parse_phrase,
    types::{Constructor, Join, JoinOperand, JoinSource, Origin, Planning, RowExpr, Shape},
    DiagnosticKind, Expression,
};

const PLANNERS: [Planning; 2] = [Planning::Guarded, Planning::Full];
const OPS: &str = "operation A::left : unit -> i32 !{alpha}
operation B::right : unit -> i32 !{beta}";

fn check(src: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_planning(src, 17, &mut (1 << 21), planner)
}

fn run(src: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_prelude_and_planning(
        src,
        17,
        Prelude {
            source: OPS,
            revision: 23,
            contracts: &[],
        },
        &mut (1 << 21),
        planner,
    )
}

fn join<'a>(a: &'a Analysis<'_>, operand: JoinOperand) -> &'a Join {
    let JoinSource::Join { index, .. } = operand.source() else {
        panic!()
    };
    let join = &a.graph().joins()[index as usize];
    assert_eq!(join.result, operand);
    join
}

fn labels(a: &Analysis<'_>, row: glia_frontend::types::Row) -> Vec<(String, Option<String>)> {
    let mut pending = vec![row];
    let mut labels = Vec::new();
    while let Some(row) = pending.pop() {
        match a.graph().inspect(row, &mut 1000).unwrap() {
            RowExpr::Fixed(set, _) => {
                labels.extend(set.map(|l| (l.name().to_string(), l.argument().map(str::to_string))))
            }
            RowExpr::Union(left, right, _) => pending.extend([right, left]),
            RowExpr::Unknown | RowExpr::Difference(..) => panic!("expected a closed row"),
        }
    }
    labels.sort_unstable();
    labels
}

#[test]
fn map_literals_infer_one_value_type_and_ordered_effect_joins() {
    let source = concat!(
        "let main () = let _ = {\"a\": perform A::left (), ",
        "\"b\": perform B::right (), \"c\": 3} in ()"
    );
    for planner in PLANNERS {
        let a = run(source, planner).unwrap();
        let Expression::Let(local, _) = a.file().definitions().next_back().unwrap().body.kind()
        else {
            panic!()
        };
        let map_expr = local.body;
        let Expression::Map(entries) = map_expr.kind() else {
            panic!()
        };
        assert_eq!(entries.len(), 3);
        let keys: Vec<_> = entries
            .iter()
            .map(|entry| {
                assert_eq!(entry.key_expr.span(), entry.key);
                (
                    &source[entry.key.clone()],
                    entry.key_text,
                    &source[entry.value.span()],
                )
            })
            .collect();
        assert_eq!(
            keys,
            [
                ("\"a\"", Some("a"), "perform A::left ()"),
                ("\"b\"", Some("b"), "perform B::right ()"),
                ("\"c\"", Some("c"), "3"),
            ]
        );
        let fact = a.fact(map_expr).unwrap();
        let Shape::Map(key_ty, value_ty) = a.graph().resolve(fact.judgment.ty, &mut 100).unwrap().1
        else {
            panic!()
        };
        assert_eq!(
            a.graph().resolve(key_ty, &mut 100).unwrap().1,
            Shape::String
        );
        assert_eq!(a.graph().resolve(value_ty, &mut 100).unwrap().1, Shape::I32);
        let items: Vec<_> = a.map(map_expr).unwrap().collect();
        assert_eq!(items.len(), 3);
        let mut previous = None;
        for (index, item) in items.iter().enumerate() {
            assert_eq!(item.key_text, Some(["a", "b", "c"][index]));
            assert_eq!(item.key_judgment, a.fact(item.key_expr).unwrap().judgment);
            assert_eq!(item.key_effect, a.effect(item.key_expr).unwrap());
            assert_eq!(item.judgment, a.fact(item.value).unwrap().judgment);
            assert_eq!(item.effect, a.effect(item.value).unwrap());
            if index == 0 {
                assert_eq!(item.key_prefix, item.key_effect);
            } else {
                let key_join = join(&a, item.key_prefix);
                assert_eq!(key_join.left, previous.unwrap());
                assert_eq!(key_join.right, item.key_effect);
            }
            let value_join = join(&a, item.prefix);
            assert_eq!(value_join.left, item.key_prefix);
            assert_eq!(value_join.right, item.effect);
            if index > 0 {
                let end = if index + 1 == items.len() {
                    map_expr.span().end
                } else {
                    item.value.span().end
                };
                assert_eq!(value_join.origin.span, map_expr.span().start..end);
            }
            previous = Some(item.prefix);
        }
        assert_eq!(previous, Some(a.effect(map_expr).unwrap()));
        assert_eq!(
            labels(&a, items[0].effect.row()),
            [("alpha".to_string(), None)]
        );
        assert_eq!(
            labels(&a, items[1].effect.row()),
            [("beta".to_string(), None)]
        );
        assert!(
            labels(&a, a.effect(map_expr).unwrap().row()).contains(&("alpha".to_string(), None))
        );
        assert!(labels(&a, a.effect(map_expr).unwrap().row()).contains(&("beta".to_string(), None)));
    }
}

#[test]
fn map_keys_preserve_exact_decoded_utf8_bytes_without_normalization() {
    let source = "let main () = let table = {\"é\": 1, \"e\u{301}\": 2, \"\\n\": 3} in ()";
    for planner in PLANNERS {
        let a = check(source, planner).unwrap();
        let Expression::Let(local, _) = a.file().definitions().next_back().unwrap().body.kind()
        else {
            panic!()
        };
        let view = a.map(local.body).unwrap();
        assert_eq!(view.len(), 3);
        assert_eq!(
            view.get(0).unwrap().key_text.unwrap().as_bytes(),
            &[0xc3, 0xa9]
        );
        assert!(view.get(3).is_none());
        let entries: Vec<_> = view.collect();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].key_text.unwrap().as_bytes(), &[0xc3, 0xa9]);
        assert_eq!(entries[1].key_text.unwrap().as_bytes(), &[0x65, 0xcc, 0x81]);
        assert_eq!(entries[2].key_text.unwrap().as_bytes(), b"\n");
        assert_eq!(&source[entries[0].key.clone()], "\"é\"");
        assert_eq!(&source[entries[1].key.clone()], "\"e\u{301}\"");
        assert_eq!(&source[entries[2].key.clone()], "\"\\n\"");
        assert_ne!(entries[0].key_text, entries[1].key_text);
    }
}

#[test]
fn empty_map_has_an_independent_fresh_value_type() {
    for planner in PLANNERS {
        let source = "let main () = let _ = {} in ()";
        let a = check(source, planner).unwrap();
        let Expression::Let(local, _) = a.file().definitions().next_back().unwrap().body.kind()
        else {
            panic!()
        };
        let fact = a.fact(local.body).unwrap();
        let Shape::Map(key, value) = a.graph().resolve(fact.judgment.ty, &mut 100).unwrap().1
        else {
            panic!()
        };
        assert_eq!(a.graph().resolve(key, &mut 100).unwrap().1, Shape::Variable);
        assert_eq!(
            a.graph().resolve(value, &mut 100).unwrap().1,
            Shape::Variable
        );
        assert_ne!(key, value);
        assert_eq!(a.map(local.body).unwrap().len(), 0);
    }
}

#[test]
fn mixed_map_literal_values_report_the_conflicting_value() {
    for planner in PLANNERS {
        let source = "let main () = let _ = {\"a\": 1, \"b\": \"x\"} in ()";
        let start = source.find("\"x\"").unwrap();
        assert_eq!(
            check(source, planner).err(),
            Some(Failure::Mismatch {
                site: Origin {
                    source: 17,
                    span: start..start + 3
                },
                expected: Constructor::I32,
                actual: Constructor::String,
            })
        );
    }
}

#[test]
fn map_literals_accept_expression_keys_and_reject_malformed_entries() {
    for bad in ["{\"a\" 2}", "{\"a\": 1,}", "{\"a\": }", "{\"a\": 1"] {
        let error = parse_phrase(bad).unwrap_err();
        assert_eq!(error.kind, DiagnosticKind::Syntax, "{bad}");
    }
    for key in [
        "1 + 2",
        "if true then 1 else 2",
        "let x = 1 in x",
        "{1: 2}",
        "(1, 2)",
        "Data::Item 1",
    ] {
        let input = format!("{{{key}: 3}}");
        let phrase = parse_phrase(&input).unwrap();
        let glia_frontend::Phrase::Expression(expr) = phrase.root() else {
            panic!()
        };
        let Expression::Map(entries) = expr.kind() else {
            panic!()
        };
        let entry = entries.get(0).unwrap();
        assert_eq!(&input[entry.key.clone()], key);
        assert_eq!(entry.key, entry.key_expr.span());
        assert_eq!(entry.key_text, None);
    }
    assert!(parse_phrase("{}").is_ok());
    assert!(parse_phrase("{\"a\": 1, \"b\": 2}").is_ok());
    let parsed = parse_phrase("{\"a\": 1, \"b\": 2}").unwrap();
    let glia_frontend::Phrase::Expression(expr) = parsed.root() else {
        panic!()
    };
    let Expression::Map(entries) = expr.kind() else {
        panic!()
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries.get(0).unwrap().key_text, Some("a"));
    assert_eq!(entries.get(1).unwrap().key_text, Some("b"));
    assert!(entries.get(2).is_none());
    for planner in PLANNERS {
        let source = "let main () = let _ = {1: 2} in ()";
        let a = check(source, planner).unwrap();
        let Expression::Let(local, _) = a.file().definitions().next_back().unwrap().body.kind()
        else {
            panic!()
        };
        let Expression::Map(entries) = local.body.kind() else {
            panic!()
        };
        let entry = entries.get(0).unwrap();
        assert_eq!(entry.key_text, None);
        assert!(matches!(entry.key_expr.kind(), Expression::Integer(1)));
        assert_eq!(&source[entry.key.clone()], "1");
        let fact = a.fact(local.body).unwrap();
        let Shape::Map(key, value) = a.graph().resolve(fact.judgment.ty, &mut 100).unwrap().1
        else {
            panic!()
        };
        assert_eq!(a.graph().resolve(key, &mut 100).unwrap().1, Shape::I32);
        assert_eq!(a.graph().resolve(value, &mut 100).unwrap().1, Shape::I32);
    }
}

#[test]
fn mixed_map_literal_keys_report_the_conflicting_key() {
    for (source, key, expected, actual) in [
        (
            "let main () = let _ = {\"a\": 1, 2: 3} in ()",
            "2",
            Constructor::String,
            Constructor::I32,
        ),
        (
            "let main () = let _ = {1: 2, \"a\": 3} in ()",
            "\"a\"",
            Constructor::I32,
            Constructor::String,
        ),
    ] {
        for planner in PLANNERS {
            let start = source.find(key).unwrap();
            assert_eq!(
                check(source, planner).err(),
                Some(Failure::Mismatch {
                    site: Origin {
                        source: 17,
                        span: start..start + key.len()
                    },
                    expected,
                    actual,
                })
            );
        }
    }
}

#[test]
fn map_literal_initializers_generalize_nonexpansive_values() {
    for planner in PLANNERS {
        let source = "let id x = x let table = {\"f\": id} let main () = let _ = table in ()";
        let a = check(source, planner).unwrap();
        let table = a
            .definitions()
            .find(|(d, _)| d.binder.value.as_deref() == Some("table"))
            .unwrap()
            .1
            .id;
        let ty = a.graph().initializer(table).unwrap().0.ty;
        let Shape::Map(key, value) = a.graph().resolve(ty, &mut 100).unwrap().1 else {
            panic!()
        };
        assert_eq!(a.graph().resolve(key, &mut 100).unwrap().1, Shape::String);
        let value = a.graph().resolve(value, &mut 100).unwrap().1;
        let Shape::Arrow {
            argument, result, ..
        } = value
        else {
            panic!()
        };
        assert_eq!(
            a.graph().resolve(argument, &mut 100).unwrap().0,
            a.graph().resolve(result, &mut 100).unwrap().0
        );
        assert_eq!(
            a.graph().resolve(argument, &mut 100).unwrap().1,
            Shape::Variable
        );
    }
}

#[test]
fn effectful_keys_precede_their_values_and_follow_prior_entries() {
    let source = "let main () = let _ = {perform A::left (): 1, perform B::right (): 2} in ()";
    for planner in PLANNERS {
        let a = run(source, planner).unwrap();
        let Expression::Let(local, _) = a.file().definitions().next_back().unwrap().body.kind()
        else {
            panic!()
        };
        let map = local.body;
        let mut entries = a.map(map).unwrap();
        let first = entries.next().unwrap();
        let second = entries.next().unwrap();
        assert_eq!(first.key_prefix, first.key_effect);
        assert_eq!(labels(&a, first.key_prefix.row()), [("alpha".into(), None)]);
        assert_eq!(join(&a, first.prefix).left, first.key_effect);
        assert_eq!(join(&a, first.prefix).right, first.effect);
        let before_second_value = join(&a, second.key_prefix);
        assert_eq!(before_second_value.left, first.prefix);
        assert_eq!(before_second_value.right, second.key_effect);
        assert_eq!(join(&a, second.prefix).left, second.key_prefix);
        assert_eq!(join(&a, second.prefix).right, second.effect);
        assert_eq!(a.effect(map), Some(second.prefix));
        assert_eq!(
            labels(&a, second.prefix.row()),
            [("alpha".into(), None), ("beta".into(), None)]
        );
    }
}

#[test]
fn public_constructor_instantiation_commits_fresh_key_parameters() {
    let source = "type table<'k> { Empty Full map<'k, i32> } let main () = ()";
    for planner in PLANNERS {
        let analysis = check(source, planner).unwrap();
        let table = &analysis.type_declarations()[0];
        let mut graph = glia_frontend::types::Graph::default();
        let mut work = 10_000;
        let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
        let (ty, _) = table
            .instantiate(&mut tx, table.constructor("Empty").unwrap().id)
            .unwrap();
        tx.commit().unwrap();
        let Shape::Nominal { arguments, .. } = graph.resolve(ty, &mut work).unwrap().1 else {
            panic!()
        };
        let key = graph.arguments(arguments).unwrap()[0];
        let mut tx = graph.begin_with_planning(&mut work, planner).unwrap();
        let integer = tx.alloc(Shape::I32).unwrap();
        tx.unify(key, integer, 0..1).unwrap();
        assert!(tx.check_equality(|_, _| Ok(None)).unwrap());
        tx.commit().unwrap();
    }
}

#[test]
fn byte_u8_keys_in_both_directions() {
    let get = PinnedDeclaration {
        kind: PinnedKind::MapGet,
        origin: Origin {
            source: 3,
            span: 0..8,
        },
    };
    for planner in PLANNERS {
        let run = |program: &str| {
            analyze_with_pinned(
                program,
                1,
                Some(Prelude {
                    source: "operation a : unit -> Byte !{input} operation b : unit -> u8 !{input} operation w : unit -> i32 !{input}",
                    revision: 2,
                    contracts: &[],
                }),
                std::slice::from_ref(&get),
                &mut 1_000_000,
                planner,
                Retention::Conservative,
            )
            .map(|_| ())
        };
        for (x, y) in [("a", "b"), ("b", "a")] {
            let program = format!(
                "type box<'a> {{ Box 'a }}
                type table<'k> {{ Table map<'k, i32> }}
                type both {{ Both (table<box<byte>>, table<box<u8>>) }}
                let store k = {{k: 1}}
                let main () = let x = perform {x} () in let y = perform {y} () in
                let _ = Map::get x (store y) in
                let _ = Map::get (Box x, y) (store (Box y, x)) in
                let _ = Both (Table (store (Box y)), Table (store (Box x))) in
                let _ = store x == store y in ()"
            );
            run(&program).unwrap();
        }
        // A bare literal now adopts the key kind under contextual numeric
        // inference, so rejection needs an explicit i32 against the Byte key.
        let err = run("let main () = let _ = Map::get (perform w ()) {perform b (): true} in ()")
            .unwrap_err();
        assert!(
            matches!(
                err,
                Failure::Mismatch {
                    expected: Constructor::I32,
                    actual: Constructor::Byte,
                    ..
                }
            ),
            "{err:?}"
        );
    }
}

#[test]
fn deeply_nested_literal_keys_check_each_level_once() {
    let source = format!(
        "let main () = let _ = {}1{} in ()",
        "{".repeat(2048),
        ":1}".repeat(2048)
    );
    for planner in PLANNERS {
        let mut work = 1 << 17;
        analyze_with_planning(&source, 17, &mut work, planner).unwrap();
        let mut short = (1 << 17) - work - 1;
        assert!(matches!(
            analyze_with_planning(&source, 17, &mut short, planner),
            Err(Failure::Resource(glia_frontend::types::Error::WorkLimit))
        ));
    }
}

#[test]
fn immutable_bytes_are_structural_keys_distinct_from_strings() {
    let source = r#"
        type key { Key (bytes, i32) }
        type table { Table map<bytes, bool> }
        let store k = {k: true}
        let main () =
          let _ = Table (store b"\x00\xff") in
          let _ = store (Key (b"\x00", 1)) == store (Key (b"x", 2)) in
          let _ = {store b"k": 1} in ()
    "#;
    for planner in PLANNERS {
        check(source, planner).unwrap();
        let mixed = r#"let main () = let _ = {b"k": true, "k": false} in ()"#;
        let Some(Failure::Mismatch {
            site,
            expected: Constructor::Bytes,
            actual: Constructor::String,
        }) = check(mixed, planner).err()
        else {
            panic!("bytes and string keys must remain distinct")
        };
        assert_eq!(&mixed[site.span], r#""k""#);
    }
}
