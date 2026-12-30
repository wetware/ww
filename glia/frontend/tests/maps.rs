#![allow(
    clippy::result_large_err,
    reason = "test helpers return the existing analysis failure directly"
)]

use glia_frontend::{
    analysis::{
        analyze_with_planning, analyze_with_prelude_and_planning, Analysis, Failure, Prelude,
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
                ("\"a\"", "a", "perform A::left ()"),
                ("\"b\"", "b", "perform B::right ()"),
                ("\"c\"", "c", "3"),
            ]
        );
        let fact = a.fact(map_expr).unwrap();
        let Shape::Map(value_ty) = a.graph().resolve(fact.judgment.ty, &mut 100).unwrap().1 else {
            panic!()
        };
        assert_eq!(a.graph().resolve(value_ty, &mut 100).unwrap().1, Shape::I32);
        let items: Vec<_> = a.map(map_expr).unwrap().collect();
        assert_eq!(items.len(), 3);
        let mut previous = None;
        for (index, item) in items.iter().enumerate() {
            assert_eq!(item.key_text, ["a", "b", "c"][index]);
            assert_eq!(item.judgment, a.fact(item.value).unwrap().judgment);
            assert_eq!(item.effect, a.effect(item.value).unwrap());
            if index == 0 {
                assert_eq!(item.prefix, item.effect);
            } else {
                let join = join(&a, item.prefix);
                assert_eq!(join.left, previous.unwrap());
                assert_eq!(join.right, item.effect);
                let end = if index + 1 == items.len() {
                    map_expr.span().end
                } else {
                    item.value.span().end
                };
                assert_eq!(join.origin.span, map_expr.span().start..end);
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
        assert_eq!(view.get(0).unwrap().key_text.as_bytes(), &[0xc3, 0xa9]);
        assert!(view.get(3).is_none());
        let entries: Vec<_> = view.collect();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].key_text.as_bytes(), &[0xc3, 0xa9]);
        assert_eq!(entries[1].key_text.as_bytes(), &[0x65, 0xcc, 0x81]);
        assert_eq!(entries[2].key_text.as_bytes(), b"\n");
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
        let Shape::Map(value) = a.graph().resolve(fact.judgment.ty, &mut 100).unwrap().1 else {
            panic!()
        };
        assert_eq!(
            a.graph().resolve(value, &mut 100).unwrap().1,
            Shape::Variable
        );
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
fn map_literals_require_string_literal_keys_and_colons() {
    for bad in [
        "{1: 2}",
        "{\"a\" 2}",
        "{\"a\": 1,}",
        "{\"a\": }",
        "{\"a\": 1",
    ] {
        let error = parse_phrase(bad).unwrap_err();
        assert_eq!(error.kind, DiagnosticKind::Syntax, "{bad}");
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
    assert_eq!(entries.get(0).unwrap().key_text, "a");
    assert_eq!(entries.get(1).unwrap().key_text, "b");
    assert!(entries.get(2).is_none());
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
        let Shape::Map(value) = a.graph().resolve(ty, &mut 100).unwrap().1 else {
            panic!()
        };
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
