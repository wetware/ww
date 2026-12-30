//! Deterministic acceptance cases for fixed-width integer leaf types.
//! `Shape::Integer(IntegerKind)` and `Constructor::Integer(IntegerKind)` are
//! the new type-level integer leaves; `Shape::I32` and `Constructor::I32` are
//! associated constants aliasing `Integer(IntegerKind::I32)`. Every case runs under both
//! capture planners.

use glia_frontend::{
    analysis::analyze_with_planning,
    numeric::IntegerKind,
    types::{Constructor, DeclarationId, Error, Graph, Initializer, Judgment, Planning, Shape},
};

/// Reports the integer kind of a shape. The `Shape::I32` alias is the
/// 32-bit signed kind itself, so it reports `IntegerKind::I32`.
fn integer_kind(shape: &Shape) -> Option<IntegerKind> {
    match shape {
        Shape::Integer(kind) => Some(*kind),
        _ => None,
    }
}

const PLANNING: [Planning; 2] = [Planning::Full, Planning::Guarded];

#[test]
fn integer_kinds_unify_only_with_the_same_kind() -> Result<(), Error> {
    for planning in PLANNING {
        let mut graph = Graph::default();
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        for kind in [
            IntegerKind::I32,
            IntegerKind::U32,
            IntegerKind::I64,
            IntegerKind::U64,
        ] {
            let leaf = tx.alloc(Shape::Integer(kind))?;
            let same = tx.alloc(Shape::Integer(kind))?;
            tx.unify(leaf, same, 0..1)?;
            assert_eq!(tx.resolve(leaf)?.1, Shape::Integer(kind));
            // A weak variable refined by the leaf carries the exact kind.
            let weak = tx.alloc(Shape::Variable)?;
            tx.unify(weak, leaf, 1..2)?;
            assert_eq!(tx.resolve(weak)?.1, Shape::Integer(kind));
        }
        tx.commit()?;
    }
    Ok(())
}

#[test]
fn integer_mismatches_report_field_constructors() -> Result<(), Error> {
    for planning in PLANNING {
        let mut graph = Graph::default();
        // Same width, different signedness, then same signedness, different
        // width. Each failed unification poisons its own transaction.
        for (left, right) in [
            (IntegerKind::I32, IntegerKind::U32),
            (IntegerKind::I64, IntegerKind::U64),
            (IntegerKind::I32, IntegerKind::I64),
            (IntegerKind::U32, IntegerKind::U64),
        ] {
            let mut work = 1_000;
            let mut tx = graph.begin_with_planning(&mut work, planning)?;
            let a = tx.alloc(Shape::Integer(left))?;
            let b = tx.alloc(Shape::Integer(right))?;
            assert_eq!(
                tx.unify(a, b, 0..1),
                Err(Error::Mismatch {
                    expected: Constructor::Integer(left),
                    actual: Constructor::Integer(right),
                })
            );
        }
    }
    Ok(())
}

#[test]
fn i32_alias_unifies_with_integer_i32() -> Result<(), Error> {
    // The aliases are the 32-bit signed integer kind itself.
    assert_eq!(Shape::I32, Shape::Integer(IntegerKind::I32));
    assert_eq!(Constructor::I32, Constructor::Integer(IntegerKind::I32));
    for planning in PLANNING {
        let mut graph = Graph::default();
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let alias = tx.alloc(Shape::I32)?;
        let integer = tx.alloc(Shape::Integer(IntegerKind::I32))?;
        tx.unify(alias, integer, 0..1)?;
        tx.unify(integer, alias, 1..2)?;
        drop(tx);

        // The alias keeps the signedness rejection with the exact
        // constructors of both operands.
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let alias = tx.alloc(Shape::I32)?;
        let unsigned = tx.alloc(Shape::Integer(IntegerKind::U32))?;
        assert_eq!(
            tx.unify(alias, unsigned, 0..1),
            Err(Error::Mismatch {
                expected: Constructor::Integer(IntegerKind::I32),
                actual: Constructor::Integer(IntegerKind::U32),
            })
        );
    }
    Ok(())
}

#[test]
fn nominal_fields_keep_their_integer_kinds() -> Result<(), Error> {
    for planning in PLANNING {
        let family = DeclarationId::new(3, 1);
        let mut graph = Graph::default();
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let wide = tx.alloc(Shape::Integer(IntegerKind::U64))?;
        let application = tx.alloc_nominal(family, &[wide])?;
        tx.commit()?;
        let (
            _,
            Shape::Nominal {
                declaration,
                arguments,
            },
        ) = graph.resolve(application, &mut work)?
        else {
            panic!()
        };
        assert_eq!(declaration, family);
        let fields = graph.arguments(arguments).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(
            graph.resolve(fields[0], &mut work)?.1,
            Shape::Integer(IntegerKind::U64)
        );

        // The same declaration with the same field kind unifies.
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let left_field = tx.alloc(Shape::Integer(IntegerKind::U64))?;
        let left = tx.alloc_nominal(family, &[left_field])?;
        let right_field = tx.alloc(Shape::Integer(IntegerKind::U64))?;
        let right = tx.alloc_nominal(family, &[right_field])?;
        tx.unify(left, right, 0..1)?;
        drop(tx);

        // Different field kinds reject with the field constructors.
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let left_field = tx.alloc(Shape::Integer(IntegerKind::I32))?;
        let left = tx.alloc_nominal(family, &[left_field])?;
        let right_field = tx.alloc(Shape::Integer(IntegerKind::U32))?;
        let right = tx.alloc_nominal(family, &[right_field])?;
        assert_eq!(
            tx.unify(left, right, 0..1),
            Err(Error::Mismatch {
                expected: Constructor::Integer(IntegerKind::I32),
                actual: Constructor::Integer(IntegerKind::U32),
            })
        );
    }
    Ok(())
}

#[test]
fn frozen_scheme_replay_preserves_every_integer_kind() -> Result<(), Error> {
    for planning in PLANNING {
        let mut graph = Graph::default();
        let mut work = 10_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let start = tx.declaration()?;
        let wide = tx.alloc(Shape::Integer(IntegerKind::U64))?;
        let word = tx.alloc(Shape::Integer(IntegerKind::U32))?;
        let narrow = tx.alloc(Shape::Integer(IntegerKind::I32))?;
        let deep = tx.alloc(Shape::Integer(IntegerKind::I64))?;
        let shallow = tx.alloc(Shape::Pair(wide, word))?;
        let carried = tx.alloc(Shape::Pair(narrow, deep))?;
        let product = tx.alloc(Shape::Pair(shallow, carried))?;
        let evaluation = tx.concrete([], 0..1)?;
        let binding = tx.freeze(
            start,
            Initializer::NonexpansiveProduct,
            Judgment {
                ty: product,
                evaluation,
            },
            0..1,
        )?;
        let instance = tx.instantiate(binding, 1..2)?;
        let (_, Shape::Pair(outer_left, outer_right)) = tx.resolve(instance.ty)? else {
            panic!()
        };
        let (_, Shape::Pair(first, second)) = tx.resolve(outer_left)? else {
            panic!()
        };
        assert_eq!(tx.resolve(first)?.1, Shape::Integer(IntegerKind::U64));
        assert_eq!(tx.resolve(second)?.1, Shape::Integer(IntegerKind::U32));
        let (_, Shape::Pair(third, fourth)) = tx.resolve(outer_right)? else {
            panic!()
        };
        assert_eq!(tx.resolve(third)?.1, Shape::Integer(IntegerKind::I32));
        assert_eq!(tx.resolve(fourth)?.1, Shape::Integer(IntegerKind::I64));
        tx.commit()?;
    }
    Ok(())
}

#[test]
fn adt_integer_type_names_keep_their_kinds() -> Result<(), Error> {
    for planning in PLANNING {
        let source = "type leaves { Leaf (i32, u32, i64, u64) } let main () = ()";
        let declaration = {
            let mut work = 1_000_000;
            let analysis = analyze_with_planning(source, 42, &mut work, planning)
                .expect("integer ADT type names must resolve");
            analysis
                .type_declarations()
                .iter()
                .find(|item| item.name == "leaves")
                .cloned()
                .expect("the leaves declaration")
        };
        let mut graph = Graph::default();
        let mut work = 10_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let leaf = declaration.constructor("Leaf").unwrap().id;
        let (_, payload) = declaration.instantiate(&mut tx, leaf)?;
        tx.commit()?;
        let (_, Shape::Tuple(fields)) = graph.resolve(payload.unwrap(), &mut work)? else {
            panic!()
        };
        let kinds: Vec<Option<IntegerKind>> = graph
            .arguments(fields)
            .unwrap()
            .iter()
            .map(|&field| integer_kind(&graph.resolve(field, &mut work).unwrap().1))
            .collect();
        assert_eq!(
            kinds,
            [
                Some(IntegerKind::I32),
                Some(IntegerKind::U32),
                Some(IntegerKind::I64),
                Some(IntegerKind::U64),
            ]
        );
    }
    Ok(())
}

#[test]
fn recursive_adt_fields_keep_their_integer_kinds() -> Result<(), Error> {
    for planning in PLANNING {
        let source = "type chain { End Next (u64, chain) } let main () = ()";
        let declaration = {
            let mut work = 1_000_000;
            let analysis = analyze_with_planning(source, 42, &mut work, planning)
                .expect("a recursive integer ADT must resolve");
            analysis
                .type_declarations()
                .iter()
                .find(|item| item.name == "chain")
                .cloned()
                .expect("the chain declaration")
        };
        let mut graph = Graph::default();
        let mut work = 10_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let next = declaration.constructor("Next").unwrap().id;
        let (_, payload) = declaration.instantiate(&mut tx, next)?;
        let (_, Shape::Pair(field, tail)) = tx.resolve(payload.unwrap())? else {
            panic!()
        };
        assert_eq!(tx.resolve(field)?.1, Shape::Integer(IntegerKind::U64));
        let (
            _,
            Shape::Nominal {
                declaration: tail_declaration,
                ..
            },
        ) = tx.resolve(tail)?
        else {
            panic!()
        };
        assert_eq!(tail_declaration, declaration.id);
        tx.commit()?;
    }
    Ok(())
}

#[test]
fn failed_integer_batch_rolls_back_and_a_retry_commits() -> Result<(), Error> {
    for planning in PLANNING {
        let mut graph = Graph::default();
        // A committed refinement survives later failures.
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let weak = tx.alloc(Shape::Variable)?;
        let wide = tx.alloc(Shape::Integer(IntegerKind::U64))?;
        tx.unify(weak, wide, 0..1)?;
        tx.commit()?;

        // A mismatch poisons the batch. Commit reports the recorded error and
        // rollback discards every refinement of the batch.
        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let temp = tx.alloc(Shape::Variable)?;
        let narrow = tx.alloc(Shape::Integer(IntegerKind::I32))?;
        tx.unify(temp, narrow, 1..2)?;
        let wrong = tx.alloc(Shape::Integer(IntegerKind::U32))?;
        let error = Error::Mismatch {
            expected: Constructor::Integer(IntegerKind::I32),
            actual: Constructor::Integer(IntegerKind::U32),
        };
        assert_eq!(tx.unify(temp, wrong, 2..3), Err(error.clone()));
        assert_eq!(tx.commit(), Err(error));

        // Handles of the failed batch are invalid; the committed refinement
        // remains. The retry commits the intended refinement.
        let mut work = 1_000;
        assert_eq!(graph.resolve(temp, &mut work), Err(Error::InvalidHandle));
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        assert_eq!(tx.resolve(weak)?.1, Shape::Integer(IntegerKind::U64));

        let retry = tx.alloc(Shape::Variable)?;
        let right = tx.alloc(Shape::Integer(IntegerKind::I32))?;
        tx.unify(retry, right, 3..4)?;
        tx.commit()?;

        let mut work = 1_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        assert_eq!(tx.resolve(retry)?.1, Shape::Integer(IntegerKind::I32));
        tx.commit()?;
    }
    Ok(())
}

#[test]
fn byte_and_u8_share_identity_through_generic_products_and_replay() -> Result<(), Error> {
    let source = "type box<'a> { Box 'a } type pair { Pair (box<Byte>,box<u8>) } let main () = ()";
    for planning in PLANNING {
        let a = analyze_with_planning(source, 1, &mut 1_000_000, planning).unwrap();
        let pair = a
            .type_declarations()
            .iter()
            .find(|d| d.name == "pair")
            .unwrap();
        let mut graph = Graph::default();
        let mut work = 100_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let mark = tx.declaration()?;
        let (_, payload) = pair.instantiate(&mut tx, pair.constructor("Pair").unwrap().id)?;
        let ty = payload.unwrap();
        let evaluation = tx.concrete([], 0..1)?;
        let id = tx.freeze(
            mark,
            Initializer::NonexpansiveProduct,
            Judgment { ty, evaluation },
            0..1,
        )?;
        let instance = tx.instantiate(id, 1..2)?;
        let (_, Shape::Pair(left, right)) = tx.resolve(instance.ty)? else {
            panic!()
        };
        tx.unify(left, right, 1..2)?;
        let (_, Shape::Nominal { arguments, .. }) = tx.resolve(left)? else {
            panic!()
        };
        tx.commit()?;
        let inner = graph.arguments(arguments).unwrap()[0];
        let resolved = graph.resolve(inner, &mut work)?.1;
        assert_eq!(resolved, Shape::Byte);
        assert_eq!(resolved, Shape::Integer(IntegerKind::U8));
        assert_eq!(Constructor::Byte, Constructor::Integer(IntegerKind::U8));
    }
    Ok(())
}

#[test]
fn prelude_byte_and_u8_unify_and_compare() {
    use glia_frontend::analysis::{analyze_with_ordinary, Prelude, Retention};
    let src = "let main () = let _ = perform a () == perform b () in ()";
    for planner in PLANNING {
        analyze_with_ordinary(
            src,
            1,
            Some(Prelude {
                source: "operation a : unit -> Byte !{input} operation b : unit -> u8 !{input}",
                revision: 2,
                contracts: &[],
            }),
            &[],
            &mut 1_000_000,
            planner,
            Retention::Conservative,
        )
        .unwrap();
    }
}

#[test]
fn byte_as_a_type_preserves_existing_constructor_syntax() {
    for planner in PLANNING {
        for source in [
            "type t { X Byte } let x = Byte let y = X == x let main () = ()",
            "type t { X (Byte) } let x = X 255 let main () = ()",
            "type t { X (Byte,byte,u8) } let x = X (1,2,3) let main () = ()",
        ] {
            analyze_with_planning(source, 1, &mut 1_000_000, planner).unwrap();
        }
        assert!(glia_frontend::parse_file("type t { X (Unknown) }").is_err());
        // The parser accepts both spellings. Explicit arrow fields remain unsupported.
        for source in [
            "type t { F (Byte -> u8) } let main () = ()",
            "type t { F (u8 -> Byte) } let main () = ()",
        ] {
            assert!(matches!(
                analyze_with_planning(source, 1, &mut 1_000_000, planner),
                Err(glia_frontend::analysis::Failure::Unsupported(_))
            ));
        }
    }
}
