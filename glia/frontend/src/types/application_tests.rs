use super::*;

const FAMILY: DeclarationId = DeclarationId::new(4, 7);

#[test]
fn recursive_inputs_follow_tuple_and_nominal_arguments() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let outer = tx.alloc(Shape::Variable)?;
    let boundary = tx.node_count();
    let scalar = tx.alloc(Shape::I32)?;
    let outer_row = tx.unknown()?;
    let parameter_row = tx.unknown()?;
    let unrelated = tx.unknown()?;
    let mut wrap = |latent| {
        let callback = tx.alloc(Shape::Arrow {
            argument: scalar,
            latent,
            result: scalar,
        })?;
        let tuple = tx.alloc_tuple(&[scalar, scalar, callback])?;
        tx.alloc_nominal(FAMILY, &[tuple])
    };
    let refined = wrap(outer_row)?;
    let parameter = wrap(parameter_row)?;
    tx.unify(outer, refined, 0..1)?;
    let is_input = tx.recursive_inputs(boundary, 0, [parameter].into_iter())?;
    assert!(is_input(outer_row));
    assert!(is_input(parameter_row));
    assert!(!is_input(unrelated));
    Ok(())
}

#[test]
fn recursive_equality_replays_only_for_uses_after_freeze() -> Result<(), Error> {
    for planning in [Planning::Full, Planning::Guarded] {
        let mut graph = Graph::default();
        let mut work = 100_000;
        let mut tx = graph.begin_with_planning(&mut work, planning)?;
        let start = tx.declaration()?;
        let evaluation = tx.concrete([], 0..1)?;
        let x = tx.alloc(Shape::Variable)?;
        let family = tx.alloc_nominal(FAMILY, &[x])?;
        let tuple = tx.alloc_tuple(&[family; 3])?;
        let ty = tx.alloc(Shape::Arrow {
            argument: tuple,
            latent: evaluation,
            result: tuple,
        })?;
        let id = tx.declare_recursive(ty, evaluation, 0..1)?;
        let early = tx.instantiate(id, 1..2)?;
        let summary = EqualitySummary {
            comparable: true,
            parameters: vec![0],
        };
        tx.require_equality(tuple)?;
        assert!(tx.check_equality(|id, _| Ok((id == FAMILY).then_some(&summary)))?);
        tx.freeze_group(
            start,
            [(
                id,
                Initializer::Function,
                Judgment { ty, evaluation },
                (0..1).into(),
            )],
        )?;
        let late = tx.instantiate(id, 2..3)?;
        tx.commit()?;

        let mut mono = graph.correspondence(early.id, &mut work)?;
        assert_eq!(mono.root(), None);
        assert_eq!(mono.type_slot(x)?, None);
        mono.visit(|_| panic!("recursive use acquired replay slots"))?;
        let Some(Slot::Fresh(fresh)) = graph.correspondence(late.id, &mut work)?.type_slot(x)?
        else {
            unreachable!()
        };
        assert_ne!(fresh, x);
        let mut tx = graph.begin(&mut work)?;
        tx.unify(fresh, ty, 3..4)?;
        assert!(!tx.check_equality(|_, _| Ok(None))?);
    }
    Ok(())
}

#[test]
fn applications_preserve_owner_arity_and_finiteness() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    for other in [DeclarationId::new(4, 8), DeclarationId::new(5, 7), FAMILY] {
        let mut tx = graph.begin(&mut work)?;
        let x = tx.alloc(Shape::Variable)?;
        let a = tx.alloc_nominal(FAMILY, &[x, x])?;
        let args = [x, x];
        let b = tx.alloc_nominal(other, &args[..if other == FAMILY { 1 } else { 2 }])?;
        assert!(matches!(tx.unify(a, b, 0..1), Err(Error::Mismatch { .. })));
    }
    {
        let mut tx = graph.begin(&mut work)?;
        let x = tx.alloc(Shape::Variable)?;
        let triple = tx.alloc_tuple(&[x, x, x])?;
        let pair = tx.alloc_tuple(&[x, x])?;
        let nested = tx.alloc_tuple(&[x, pair])?;
        assert!(matches!(
            tx.unify(triple, nested, 0..1),
            Err(Error::Mismatch { .. })
        ));
    }
    let mut tx = graph.begin(&mut work)?;
    let x = tx.alloc(Shape::Variable)?;
    let triple = tx.alloc_tuple(&[x, x, x])?;
    let t = tx.alloc_nominal(FAMILY, &[triple])?;
    assert_eq!(tx.unify(x, t, 0..1), Err(Error::InfiniteType));
    assert_eq!(tx.commit(), Err(Error::InfiniteType));
    assert!(graph.arguments.is_empty() && graph.argument_sets.is_empty());
    Ok(())
}

#[test]
fn rejection_restores_constrained_variables_and_invalidates_argument_handles() -> Result<(), Error>
{
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let weak = tx.alloc(Shape::Variable)?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let triple = tx.alloc_tuple(&[weak; 3])?;
    let Shape::Tuple(stale) = tx.resolve(triple)?.1 else {
        unreachable!()
    };
    tx.require_equality(triple)?;
    assert!(tx.check_equality(|_, _| Ok(None))?);
    let hidden = tx.alloc_nominal(FAMILY, &[])?;
    tx.unify(weak, hidden, 0..1)?;
    assert!(!tx.check_equality(|_, _| Ok(None))?);
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.find(weak)?.1.requirement, Requirement::None);
    tx.alloc_tuple(&[weak; 3])?;
    assert_eq!(tx.graph().arguments(stale), None);
    tx.commit()
}

#[test]
fn constrained_scheme_survives_import_and_fresh_instantiation() -> Result<(), Error> {
    for planning in [Planning::Full, Planning::Guarded] {
        let mut source = Graph::default();
        let mut work = 100_000;
        let mut tx = source.begin_with_planning(&mut work, planning)?;
        let captured = tx.alloc(Shape::I32)?;
        let start = tx.declaration()?;
        let evaluation = tx.concrete([], 0..1)?;
        let stored = tx.alloc(Shape::Variable)?;
        let marker = tx.alloc(Shape::Variable)?;
        let map = tx.alloc(Shape::Map(captured, stored))?;
        let family = tx.alloc_nominal(FAMILY, &[map, marker, captured])?;
        let summary = EqualitySummary {
            comparable: true,
            parameters: vec![0],
        };
        tx.require_equality(family)?;
        assert!(tx.check_equality(|id, _| Ok((id == FAMILY).then_some(&summary)))?);
        let ty = tx.alloc_tuple(&[family, stored, marker, stored])?;
        let binding = tx.freeze(
            start,
            Initializer::NonexpansiveProduct,
            Judgment { ty, evaluation },
            0..1,
        )?;
        let usage = tx.instantiate(binding, 1..2)?;
        tx.commit()?;
        assert_eq!(
            source
                .correspondence(usage.id, &mut work)?
                .type_slot(captured)?,
            Some(Slot::Captured)
        );
        let mut traversal = SchemeTraversal::new(&source, &mut work)?;
        assert!(traversal.invalid_export(&source, binding, &mut work, |_, _| Ok(false))?);
        assert!(!traversal.invalid_export(
            &source,
            binding,
            &mut work,
            |id, _| Ok(id == FAMILY)
        )?);

        let mut consumer = Graph::default();
        let mut tx = consumer.begin_with_planning(&mut work, planning)?;
        let imported = tx.import_schemes(&source, &[(binding, Some((0..1).into()))], false)?[0];
        let first = tx.instantiate(imported, 0..1)?.ty;
        let second = tx.instantiate(imported, 1..2)?.ty;
        let Shape::Tuple(first) = tx.resolve(first)?.1 else {
            unreachable!()
        };
        let Shape::Tuple(second) = tx.resolve(second)?.1 else {
            unreachable!()
        };
        let &[family, x, y, z] = tx.graph().args(first)? else {
            unreachable!()
        };
        assert_eq!(x, z);
        let other = tx.graph().args(second)?[1];
        assert_ne!(x, other);
        let Shape::Nominal {
            declaration,
            arguments,
        } = tx.resolve(family)?.1
        else {
            unreachable!()
        };
        assert_eq!(declaration, FAMILY);
        assert_eq!(tx.graph().args(arguments)?[1], y);
        let int = tx.alloc(Shape::I32)?;
        let latent = tx.concrete([], 0..1)?;
        let function = tx.alloc(Shape::Arrow {
            argument: int,
            latent,
            result: int,
        })?;
        tx.unify(y, function, 0..1)?;
        tx.unify(x, int, 0..1)?;
        assert!(tx.check_equality(|_, _| Ok(None))?);
        tx.unify(function, other, 0..1)?;
        assert!(!tx.check_equality(|_, _| Ok(None))?);
    }
    Ok(())
}

#[test]
fn key_requirement_is_ordered_shared_and_rollback_safe() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let weak = tx.alloc(Shape::Variable)?;
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    tx.require_equality(weak)?;
    assert!(tx.check_equality(|_, _| Ok(None))?);
    assert_eq!(tx.find(weak)?.1.requirement, Requirement::Equality);
    tx.require_key(weak)?;
    assert!(tx.check_equality(|_, _| Ok(None))?);
    assert_eq!(tx.find(weak)?.1.requirement, Requirement::Key);
    tx.require_equality(weak)?;
    assert!(tx.check_equality(|_, _| Ok(None))?);
    assert_eq!(tx.find(weak)?.1.requirement, Requirement::Key);
    drop(tx);
    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.find(weak)?.1.requirement, Requirement::None);

    let key = tx.alloc(Shape::Variable)?;
    let value = tx.alloc(Shape::Variable)?;
    let map = tx.alloc(Shape::Map(key, value))?;
    tx.require_key(map)?;
    tx.require_equality(map)?;
    assert_eq!(tx.find(key)?.1.requirement, Requirement::None);
    assert!(tx.check_equality(|_, _| Ok(None))?);
    assert_eq!(tx.find(key)?.1.requirement, Requirement::Key);
    assert_eq!(tx.find(value)?.1.requirement, Requirement::Key);
    tx.commit()
}

#[test]
fn key_requirement_refinement_guard_rolls_back() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let weak = tx.alloc(Shape::Variable)?;
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    let key = tx.alloc(Shape::Variable)?;
    let value = tx.alloc(Shape::I32)?;
    let map = tx.alloc(Shape::Map(key, value))?;
    assert_eq!(tx.find(key)?.1.requirement, Requirement::None);
    tx.require_key(weak)?;
    assert!(tx.check_equality(|_, _| Ok(None))?);
    assert_eq!(tx.find(weak)?.1.requirement, Requirement::Key);
    tx.unify(weak, map, 0..1)?;
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));

    let mut tx = graph.begin(&mut work)?;
    assert_eq!(tx.find(weak)?.1.requirement, Requirement::None);
    assert_eq!(tx.resolve(weak)?.1, Shape::Variable);
    tx.commit()
}

#[test]
fn map_unification_checks_keys_before_values() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let integer = tx.alloc(Shape::I32)?;
    let boolean = tx.alloc(Shape::Bool)?;
    let string = tx.alloc(Shape::String)?;
    let unit = tx.alloc(Shape::Unit)?;
    let left = tx.alloc(Shape::Map(integer, string))?;
    let right = tx.alloc(Shape::Map(boolean, unit))?;
    assert_eq!(
        tx.unify(left, right, 0..1),
        Err(Error::Mismatch {
            expected: Constructor::I32,
            actual: Constructor::Bool,
        })
    );
    Ok(())
}

#[test]
fn map_occurs_checks_keys_and_values() -> Result<(), Error> {
    for key_cycle in [true, false] {
        let mut graph = Graph::default();
        let mut work = 10_000;
        let mut tx = graph.begin(&mut work)?;
        let x = tx.alloc(Shape::Variable)?;
        tx.commit()?;
        let mut tx = graph.begin(&mut work)?;
        let integer = tx.alloc(Shape::I32)?;
        let map = if key_cycle {
            tx.alloc(Shape::Map(x, integer))?
        } else {
            tx.alloc(Shape::Map(integer, x))?
        };
        assert_eq!(tx.unify(x, map, 0..1), Err(Error::InfiniteType));
        assert_eq!(tx.commit(), Err(Error::InfiniteType));

        let mut tx = graph.begin(&mut work)?;
        assert_eq!(tx.resolve(x)?.1, Shape::Variable);
        tx.commit()?;
    }
    Ok(())
}
