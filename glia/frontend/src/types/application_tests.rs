use super::*;

const FAMILY: DeclarationId = DeclarationId::new(4, 7);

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
    assert!(!tx.find(weak)?.1.requires_equality);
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
        let map = tx.alloc(Shape::Map(stored))?;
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
        let imported = tx.import_schemes(&source, &[(binding, (0..1).into())])?[0];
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
