use super::*;

// Synthetic keys exercise both parts of a label, independently of name resolution.
const LABELS: [(&str, Option<&str>); 5] = [
    ("break", Some("a")),
    ("break", Some("b")),
    ("write", None),
    ("suspend", None),
    ("found", None),
];
const BREAK_A: usize = 1;
const BREAK_B: usize = 2;
const FOUND: usize = 16;

fn fixed(tx: &mut Transaction<'_>, set: usize) -> Result<Row, Error> {
    tx.concrete(
        LABELS
            .iter()
            .enumerate()
            .filter(|(i, _)| set & (1 << i) != 0)
            .map(|(_, label)| *label),
        0..1,
    )
}

// Exhaust both sides. Checking just the expected output misses relations
// that also admit extra effects. Only logical conflicts count as rejection.
fn check_relation(
    graph: &mut Graph,
    input: Row,
    output: Row,
    accepts: impl Fn(usize, usize) -> bool,
) -> Result<(), Error> {
    let mut work = 10_000_000;
    for x in 0..1 << LABELS.len() {
        for y in 0..1 << LABELS.len() {
            let mut tx = graph.begin(&mut work)?;
            let given = fixed(&mut tx, x)?;
            let candidate = fixed(&mut tx, y)?;
            tx.equal(input, given, 1..2)?;
            tx.equal(output, candidate, 2..3)?;
            let accepted = match tx.probe() {
                Ok(()) => true,
                Err(Error::Conflict(_)) => false,
                Err(error) => return Err(error),
            };
            assert_eq!(accepted, accepts(x, y), "input={x:05b} output={y:05b}");
        }
    }
    Ok(())
}

#[test]
fn nested_discharge_preserves_late_labels_and_survives_failed_refinement() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let input = tx.unknown()?;
    let empty = fixed(&mut tx, 0)?;
    let identity = tx.discharge(input, empty, 0..1)?;
    let inner = fixed(&mut tx, BREAK_A)?;
    let outer = fixed(&mut tx, FOUND)?;
    let residual = tx.discharge(input, inner, 1..2)?;
    let output = tx.discharge(residual, outer, 2..3)?;
    tx.commit()?;

    // Only the two handled labels existed at commit.
    check_relation(&mut graph, input, identity, |x, y| y == x)?;
    check_relation(&mut graph, input, output, |x, y| {
        y == (x & !(BREAK_A | FOUND))
    })?;
    let mut tx = graph.begin(&mut work)?;
    let other = fixed(&mut tx, BREAK_B)?;
    tx.equal(input, other, 3..4)?;
    tx.pure(output, 4..5)?;
    let Err(Error::Conflict(proof)) = tx.commit() else {
        panic!("unhandled break must violate purity")
    };
    assert_eq!(proof.label.argument(), Some("b"));
    assert_eq!(proof.pin().unwrap().origin, (4..5).into());

    let mut tx = graph.begin(&mut work)?;
    tx.equal(input, inner, 5..6)?;
    tx.pure(output, 6..7)?;
    tx.commit()
}

#[test]
fn arm_can_raise_the_same_effect_for_an_outer_handler() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let input = tx.unknown()?;
    let handled = fixed(&mut tx, BREAK_A)?;
    let body = tx.discharge(input, handled, 1..2)?;
    let arm = fixed(&mut tx, BREAK_A | FOUND)?;
    let joined = tx.union(body, arm, 2..3)?;
    let outer = tx.discharge(joined, handled, 3..4)?;
    tx.commit()?;
    check_relation(&mut graph, input, joined, |x, y| y == (x | BREAK_A | FOUND))?;
    check_relation(&mut graph, input, outer, |x, y| {
        y == ((x & !BREAK_A) | FOUND)
    })
}

#[test]
fn union_equation_alone_allows_a_spurious_handled_effect() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let empty = fixed(&mut tx, 0)?;
    let handled = fixed(&mut tx, BREAK_A)?;
    let loose = tx.unknown()?;
    let left = tx.union(loose, handled, 1..2)?;
    let right = tx.union(empty, handled, 1..2)?;
    tx.equal(left, right, 2..3)?;
    tx.equal(loose, handled, 3..4)?;
    let exact = tx.discharge(empty, handled, 4..5)?;
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    tx.equal(exact, handled, 5..6)?;
    assert!(matches!(tx.commit(), Err(Error::Conflict(_))));
    Ok(())
}

#[test]
fn handled_row_must_be_fixed_and_valid_in_this_graph() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let stale = fixed(&mut tx, BREAK_A)?;
    drop(tx);
    let mut tx = graph.begin(&mut work)?;
    let valid = fixed(&mut tx, BREAK_A)?;
    let open = tx.unknown()?;
    tx.commit()?;
    for (input, handled) in [(open, open), (open, stale), (stale, valid)] {
        let mut tx = graph.begin(&mut work)?;
        assert_eq!(
            tx.discharge(input, handled, 1..2),
            Err(Error::InvalidHandle)
        );
        assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    }
    Ok(())
}

const HANDLER: Origin = Origin {
    source: 7,
    span: 2..3,
};
const IMPORT: Origin = Origin {
    source: 9,
    span: 8..9,
};

fn wrapper(tx: &mut Transaction<'_>, kind: Initializer) -> Result<BindingId, Error> {
    let start = tx.declaration()?;
    let unit = tx.alloc(Shape::Unit)?;
    let input = tx.unknown()?;
    let handled = fixed(tx, BREAK_A | FOUND)?;
    let residual = tx.discharge(input, handled, HANDLER)?;
    let output = tx.unknown()?;
    tx.equal(output, residual, 3..4)?;
    let callback = tx.alloc(Shape::Arrow {
        argument: unit,
        latent: input,
        result: unit,
    })?;
    let ty = tx.alloc(Shape::Arrow {
        argument: callback,
        latent: output,
        result: unit,
    })?;
    let evaluation = fixed(tx, 0)?;
    let binding = tx.freeze(start, kind, Judgment { ty, evaluation }, 3..4)?;
    tx.alias(binding, 4..5)
}

fn instantiate(tx: &mut Transaction<'_>, alias: BindingId) -> Result<(Row, Row), Error> {
    let instance = tx.instantiate(alias, 5..6)?;
    let Shape::Arrow {
        argument,
        latent: output,
        ..
    } = tx.resolve(instance.ty)?.1
    else {
        unreachable!()
    };
    let Shape::Arrow { latent: input, .. } = tx.resolve(argument)?.1 else {
        unreachable!()
    };
    Ok((input, output))
}

#[test]
fn aliases_preserve_discharge_across_replay_and_import() -> Result<(), Error> {
    for make_graph in [Graph::reference, Graph::default] {
        for kind in [Initializer::Function, Initializer::Other] {
            let mut source = make_graph();
            let mut work = 100_000;
            let mut tx = source.begin(&mut work)?;
            let alias = wrapper(&mut tx, kind)?;
            tx.commit()?;
            for session in [Some(false), Some(true), None] {
                let mut dest = make_graph();
                let (graph, binding) = if let Some(session) = session {
                    let mut tx = dest.begin(&mut work)?;
                    // Occupy the producer's first slot with an unhandled key.
                    fixed(&mut tx, BREAK_B)?;
                    let id = tx.import_schemes(&source, &[(alias, Some(IMPORT))], session)?[0];
                    tx.commit()?;
                    (&mut dest, id)
                } else {
                    (&mut source, alias)
                };
                let mut tx = graph.begin(&mut work)?;
                let (input, output) = instantiate(&mut tx, binding)?;
                let (other_input, other_output) = instantiate(&mut tx, binding)?;
                if kind == Initializer::Function {
                    let other = fixed(&mut tx, BREAK_B)?;
                    tx.equal(other_input, other, 6..7)?;
                    tx.equal(other_output, other, 6..7)?;
                } else {
                    assert_eq!((input, output), (other_input, other_output));
                }
                tx.commit()?;
                check_relation(graph, input, output, |x, y| y == (x & !(BREAK_A | FOUND)))?;

                let mut tx = graph.begin(&mut work)?;
                let forbidden = fixed(&mut tx, BREAK_A)?;
                tx.equal(output, forbidden, 7..8)?;
                let Err(Error::Conflict(proof)) = tx.commit() else {
                    panic!("handled effect reappeared in output")
                };
                let step = proof
                    .absence
                    .iter()
                    .find(|step| step.reason == Reason::Discharge)
                    .unwrap();
                assert_eq!(
                    step.origin,
                    if session == Some(true) {
                        IMPORT
                    } else {
                        HANDLER
                    }
                );
            }
        }
    }
    Ok(())
}

#[test]
fn recursive_discharge_takes_the_least_solution() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let empty = fixed(&mut tx, 0)?;
    let latent = tx.unknown()?;
    let handled = fixed(&mut tx, BREAK_A)?;
    let body = tx.discharge(latent, handled, 1..2)?;
    tx.recursive_effects(
        &[(latent, body, (2..3).into())],
        0,
        0,
        std::iter::empty(),
        empty,
    )?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    let unrelated = fixed(&mut tx, BREAK_B)?;
    tx.equal(latent, unrelated, 3..4)?;
    assert!(matches!(tx.commit(), Err(Error::Conflict(_))));
    Ok(())
}

#[test]
fn import_keeps_a_constraint_on_a_captured_callbacks_residual() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let input = tx.unknown()?;
    let handled = fixed(&mut tx, BREAK_A)?;
    let residual = tx.discharge(input, handled, 1..2)?;
    let empty = fixed(&mut tx, 0)?;
    let joined = tx.union(residual, empty, 1..2)?;
    tx.pure(joined, 2..3)?;
    let start = tx.declaration()?;
    let unit = tx.alloc(Shape::Unit)?;
    let latent = tx.unknown()?;
    tx.equal(latent, input, 2..3)?;
    let ty = tx.alloc(Shape::Arrow {
        argument: unit,
        latent,
        result: unit,
    })?;
    let evaluation = fixed(&mut tx, 0)?;
    let id = tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        0..1,
    )?;
    tx.commit()?;
    let mut traversal = SchemeTraversal::new(&graph, &mut work)?;
    assert!(!traversal.invalid_export(&graph, id, &mut work, |_, _| Ok(true))?);

    let mut dest = Graph::default();
    let mut tx = dest.begin(&mut work)?;
    let imported = tx.import_schemes(&graph, &[(id, Some(IMPORT))], true)?[0];
    let instance = tx.instantiate(imported, 3..4)?;
    let Shape::Arrow { latent, .. } = tx.resolve(instance.ty)?.1 else {
        unreachable!()
    };
    tx.commit()?;
    let mut tx = dest.begin(&mut work)?;
    let unrelated = fixed(&mut tx, BREAK_B)?;
    tx.equal(latent, unrelated, 4..5)?;
    assert!(matches!(tx.commit(), Err(Error::Conflict(_))));
    let mut tx = dest.begin(&mut work)?;
    let handled = fixed(&mut tx, BREAK_A)?;
    tx.equal(latent, handled, 5..6)?;
    tx.commit()
}

#[test]
fn recursion_preserves_an_open_callback_across_differently_masked_paths() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 100_000;
    let mut tx = graph.begin(&mut work)?;
    let empty = fixed(&mut tx, 0)?;
    let latent = tx.unknown()?;
    let callback = tx.unknown()?;
    let recursive = tx.union(latent, callback, 0..1)?;
    let a = fixed(&mut tx, BREAK_A | FOUND)?;
    let b = fixed(&mut tx, BREAK_B | FOUND)?;
    let first = tx.discharge(recursive, a, 1..2)?;
    let second = tx.discharge(recursive, b, 2..3)?;
    let body = tx.union(first, second, 3..4)?;
    tx.recursive_effects(
        &[(latent, body, (4..5).into())],
        0,
        0,
        std::iter::empty(),
        empty,
    )?;
    tx.commit()?;
    check_relation(&mut graph, callback, latent, |x, y| y == x & !FOUND)
}

#[test]
fn exhausted_solve_rolls_back_before_exact_retry() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 1000;
    let mut tx = graph.begin(&mut work)?;
    let input = tx.unknown()?;
    let handled = fixed(&mut tx, BREAK_A)?;
    let output = tx.discharge(input, handled, 0..1)?;
    tx.commit()?;
    let mut check = |budget: &mut u32| {
        let mut tx = graph.begin(budget)?;
        let given = fixed(&mut tx, BREAK_A | BREAK_B)?;
        let expected = fixed(&mut tx, BREAK_B)?;
        tx.equal(input, given, 1..2)?;
        tx.equal(output, expected, 2..3)?;
        tx.probe()
    };
    let before = work;
    check(&mut work)?;
    let cost = before - work;
    assert_eq!(check(&mut (cost - 1)), Err(Error::WorkLimit));
    let mut retry = cost;
    check(&mut retry)?;
    assert_eq!(retry, 0);
    Ok(())
}

fn found_generation() -> crate::source::ModuleGeneration {
    use crate::source::{Module, SourceLimits, SourceTable};

    let mut sources = SourceTable::new(SourceLimits::new(1, 128, 128));
    let module = Module::new("Search", "lib/search.glia", "Found").unwrap();
    let slot = sources.push_module(&module).unwrap();
    sources.generation_of(slot)
}

#[test]
fn discharge_distinguishes_owners_ordinals_and_ordinary_labels() -> Result<(), Error> {
    let owner = found_generation();
    let found = AbortId(DeclarationId::in_module(owner, 0));
    let sibling = AbortId(DeclarationId::in_module(owner, 1));
    let foreign = AbortId(DeclarationId::in_module(found_generation(), 0));
    assert_eq!(found.0.source(), foreign.0.source());
    assert_ne!(found, foreign);

    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let handled = tx.aborts([(found, "Found"), (found, "Hit")], HANDLER)?;
    let RowExpr::Fixed(mut labels, _) = tx.inspect(handled)? else {
        unreachable!()
    };
    assert_eq!(labels.next().unwrap().abort_id(), Some(found));
    assert_eq!(labels.next(), None);
    let alias = tx.aborts([(found, "Hit")], 3..4)?;
    tx.equal(alias, handled, 4..5)?;
    tx.commit()?;

    for other in [Some(foreign), Some(sibling), None] {
        let mut tx = graph.begin(&mut work)?;
        let unhandled = match other {
            Some(id) => tx.aborts([(id, "Found")], 5..6)?,
            None => tx.concrete([("Found", None)], 5..6)?,
        };
        let both = tx.union(alias, unhandled, 6..7)?;
        let residual = tx.discharge(both, handled, 7..8)?;
        tx.pure(residual, 8..9)?;
        let Err(Error::Conflict(proof)) = tx.commit() else {
            panic!("discharge swallowed a distinct key")
        };
        assert_eq!(proof.label.abort_id(), other);
        assert_eq!(proof.label.name(), "Found");
        assert_eq!(proof.required, (5..6).into());
        assert_eq!(graph.labels.len(), 1);
    }

    // Reuse the rolled-back vocabulary slots with all four keys live.
    let mut tx = graph.begin(&mut work)?;
    let others = tx.aborts([(foreign, "Found"), (sibling, "Found")], 9..10)?;
    let ordinary = tx.concrete([("Found", None)], 10..11)?;
    let expected = tx.union(others, ordinary, 11..12)?;
    let input = tx.union(alias, expected, 12..13)?;
    let residual = tx.discharge(input, handled, 13..14)?;
    tx.equal(residual, expected, 14..15)?;
    tx.commit()?;
    assert_eq!(graph.labels.len(), 4);
    Ok(())
}

fn reexport(source: &Graph, binding: BindingId) -> Result<(Graph, BindingId), Error> {
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let imported = tx.import_schemes(source, &[(binding, Some((1..2).into()))], false)?[0];
    let alias = tx.alias(imported, 2..3)?;
    tx.commit()?;
    Ok((graph, alias))
}

#[test]
fn diamond_import_preserves_abort_identity_across_aliases_and_session_origins() -> Result<(), Error>
{
    let found = AbortId(DeclarationId::in_module(found_generation(), 0));
    let foreign = AbortId(DeclarationId::in_module(found_generation(), 0));
    for kind in [Initializer::Function, Initializer::Other] {
        let mut work = 100_000;
        let mut source = Graph::default();
        let mut tx = source.begin(&mut work)?;
        let start = tx.declaration()?;
        let unit = tx.alloc(Shape::Unit)?;
        let latent = tx.aborts([(found, "Found")], HANDLER)?;
        let ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent,
            result: unit,
        })?;
        let evaluation = tx.concrete([], 0..1)?;
        let binding = tx.freeze(start, kind, Judgment { ty, evaluation }, 0..1)?;
        tx.commit()?;
        let left = reexport(&source, binding)?;
        let right = reexport(&source, binding)?;

        for session in [false, true] {
            let mut dest = Graph::default();
            let mut tx = dest.begin(&mut work)?;
            // Neither the producer's slot nor its spelling identifies this key.
            let wrong = tx.aborts([(foreign, "Found")], 3..4)?;
            tx.concrete([("Found", None)], 4..5)?;
            let mut import = |(graph, alias): &(Graph, BindingId)| {
                let id = tx.import_schemes(graph, &[(*alias, Some(IMPORT))], session)?[0];
                let instance = tx.instantiate(id, 5..6)?;
                let Shape::Arrow { latent, .. } = tx.resolve(instance.ty)?.1 else {
                    unreachable!()
                };
                Ok::<_, Error>(latent)
            };
            let raised = import(&left)?;
            let handled = import(&right)?;
            tx.commit()?;

            let mut tx = dest.begin(&mut work)?;
            let escaped = tx.discharge(raised, wrong, 6..7)?;
            tx.pure(escaped, 7..8)?;
            let Err(Error::Conflict(proof)) = tx.commit() else {
                panic!("a foreign declaration intercepted the imported abort")
            };
            assert_eq!(proof.label.abort_id(), Some(found));
            assert_eq!(proof.required, if session { IMPORT } else { HANDLER });

            let mut tx = dest.begin(&mut work)?;
            let renamed = tx.aborts([(found, "Hit")], 8..9)?;
            tx.equal(handled, renamed, 9..10)?;
            let caught = tx.discharge(raised, handled, 10..11)?;
            tx.pure(caught, 11..12)?;
            tx.commit()?;
        }
    }
    Ok(())
}

#[test]
fn label_equality_ignores_only_nominal_display_names() -> Result<(), Error> {
    let found = AbortId(DeclarationId::in_module(found_generation(), 0));
    let mut work = 1000;
    let mut label = |name| {
        let mut graph = Graph::default();
        let mut tx = graph.begin(&mut work)?;
        tx.aborts([(found, name)], 0..1)?;
        tx.commit()?;
        Ok::<_, Error>(graph.labels.pop().unwrap())
    };
    assert_eq!(label("Found")?, label("Hit")?);
    let mut graph = Graph::default();
    let mut tx = graph.begin(&mut work)?;
    tx.concrete([("Found", None), ("Found", Some("")), ("Hit", None)], 0..1)?;
    tx.commit()?;
    assert_ne!(graph.labels[0], graph.labels[1]);
    assert_ne!(graph.labels[0], graph.labels[2]);
    Ok(())
}

// Model the library's indexed callback type directly. The first call can
// perform an operation before it returns the function for the second call.
#[test]
fn selective_failure_discharge_preserves_overflow_and_user_aborts() -> Result<(), Error> {
    use crate::numeric::NumericFailure::{DivisionByZero, Overflow};
    let zero = FailureId::Numeric(DivisionByZero);
    let overflow = FailureId::Numeric(Overflow);
    let stop = AbortId(DeclarationId::new(1, 0));
    let mut work = 100_000;
    let mut producer = Graph::default();
    let mut tx = producer.begin(&mut work)?;
    let mark = tx.declaration()?;
    let unit = tx.alloc(Shape::Unit)?;
    let failures = tx.failures([zero, overflow], 1..2)?;
    let handled = tx.failures([zero], HANDLER)?;
    let latent = tx.discharge(failures, handled, HANDLER)?;
    let ty = tx.alloc(Shape::Arrow {
        argument: unit,
        result: unit,
        latent,
    })?;
    let evaluation = tx.concrete([], 0..1)?;
    let binding = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        0..1,
    )?;
    tx.commit()?;
    for session in [false, true] {
        let mut dest = Graph::default();
        let mut tx = dest.begin(&mut work)?;
        let textual = tx.concrete([("fail", Some("Overflow"))], 2..3)?;
        let user = tx.aborts([(stop, "Overflow")], 3..4)?;
        let id = tx.import_schemes(&producer, &[(binding, Some(IMPORT))], session)?[0];
        let instance = tx.instantiate(id, 4..5)?;
        let Shape::Arrow { latent, .. } = tx.resolve(instance.ty)?.1 else {
            unreachable!()
        };
        let expected = tx.failures([overflow], 5..6)?;
        tx.equal(latent, expected, 6..7)?;
        let both = tx.union(latent, user, 7..8)?;
        let residual = tx.discharge(both, expected, HANDLER)?;
        tx.equal(residual, user, 8..9)?;
        tx.commit()?;
        let mut tx = dest.begin(&mut work)?;
        let wrong = tx.discharge(latent, textual, HANDLER)?;
        tx.pure(wrong, 10..11)?;
        let Err(Error::Conflict(proof)) = tx.commit() else {
            panic!("textual label discharged a numeric failure")
        };
        assert_eq!(proof.label.failure_id(), Some(overflow));
        assert_eq!(proof.label.argument(), Some("Overflow"));
        assert_eq!(proof.label.abort_id(), None);
    }
    Ok(())
}

#[test]
fn numeric_keys_survive_deduplication_without_parsing_diagnostic_text() -> Result<(), Error> {
    use crate::numeric::NumericFailure::*;
    let all = [
        Overflow,
        DivisionByZero,
        PrecisionLoss,
        InvalidInteger,
        InvalidBounds,
    ]
    .map(FailureId::Numeric);
    let mut graph = Graph::default();
    let mut work = 10_000;
    let mut tx = graph.begin(&mut work)?;
    let row = tx.failures(all.into_iter().chain(all), 1..2)?;
    let RowExpr::Fixed(mut labels, _) = tx.inspect(row)? else {
        unreachable!()
    };
    for id in all {
        let label = labels.next().unwrap();
        assert_eq!(label.exit_id(), Some(ExitId::Failure(id)));
        assert_eq!(label.name(), "fail");
        assert_eq!(label.argument(), Some(id.name()));
    }
    assert_eq!(labels.next(), None);
    tx.commit()
}

#[test]
fn imported_handler_protects_both_invocation_stages_only() -> Result<(), Error> {
    let owner = found_generation();
    let stop = AbortId(DeclarationId::in_module(owner, 0));
    let skip = AbortId(DeclarationId::in_module(owner, 1));
    let foreign = AbortId(DeclarationId::in_module(found_generation(), 0));
    let mut work = 100_000;
    let mut source = Graph::default();
    let mut tx = source.begin(&mut work)?;
    let start = tx.declaration()?;
    let unit = tx.alloc(Shape::Unit)?;
    let index = tx.alloc(Shape::I32)?;
    let first = tx.unknown()?;
    let second = tx.unknown()?;
    let element = tx.alloc(Shape::Variable)?;
    let stage = tx.alloc(Shape::Arrow {
        argument: element,
        latent: second,
        result: unit,
    })?;
    let callback = tx.alloc(Shape::Arrow {
        argument: index,
        latent: first,
        result: stage,
    })?;
    let invocation = tx.join(first, second, 0..1)?;
    let controls = tx.aborts([(stop, "break"), (skip, "continue")], 1..2)?;
    let latent = tx.discharge(invocation.row(), controls, HANDLER)?;
    let ty = tx.alloc(Shape::Arrow {
        argument: callback,
        latent,
        result: unit,
    })?;
    let evaluation = tx.concrete([], 2..3)?;
    let id = tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        3..4,
    )?;
    tx.commit()?;

    let mut dest = Graph::default();
    let mut tx = dest.begin(&mut work)?;
    let unrelated = tx.aborts([(foreign, "break")], 0..1)?;
    let imported = tx.import_schemes(&source, &[(id, Some(IMPORT))], true)?[0];
    let a = tx.aborts([(stop, "stop")], 4..5)?;
    let b = tx.aborts([(skip, "skip")], 5..6)?;
    let external = tx.concrete(
        [
            ("write", None),
            ("suspend", None),
            ("fail", Some("ReadError")),
        ],
        6..7,
    )?;
    let expected = tx.union(unrelated, external, 7..8)?;
    let empty = tx.concrete([], 8..9)?;
    let unit = tx.alloc(Shape::Unit)?;
    let index = tx.alloc(Shape::I32)?;
    let first = tx.union(a, unrelated, 9..10)?;
    let second = tx.union(b, external, 10..11)?;
    for (element, x, y, want) in [(unit, a, b, empty), (index, first, second, expected)] {
        let instance = tx.instantiate(imported, 11..12)?;
        let Shape::Arrow {
            argument, latent, ..
        } = tx.resolve(instance.ty)?.1
        else {
            unreachable!()
        };
        let stage = tx.alloc(Shape::Arrow {
            argument: element,
            latent: y,
            result: unit,
        })?;
        let actual = tx.alloc(Shape::Arrow {
            argument: index,
            latent: x,
            result: stage,
        })?;
        tx.unify(argument, actual, 12..13)?;
        tx.equal(latent, want, 13..14)?;
        // Construction, source pull and cleanup occur outside the handler.
        let pull = tx.concrete([("input", None)], 14..15)?;
        let cleanup = tx.concrete([("cleanup", None)], 15..16)?;
        let call = tx.call_effect(instance.id)?;
        let start = tx.join(a, pull, 16..17)?;
        let body = tx.join(start, call, 17..18)?;
        let all = tx.join(body, cleanup, 18..19)?;
        let outside = tx.union(a, pull, 19..20)?;
        let outside = tx.union(outside, cleanup, 20..21)?;
        let full = tx.union(want, outside, 21..22)?;
        tx.equal(all.row(), full, 22..23)?;
    }
    tx.commit()
}
