//! Compare explicit pins with full replay, including the selected proof when
//! a caller supplies a competing reason for absence.
use glia_frontend::types::*;

const WORK: u32 = 8_000_000;

fn site(source: u32, at: usize) -> Origin {
    Origin {
        source,
        span: at..at + 1,
    }
}

struct Trial {
    graph: Graph,
    uses: [Instance; 3],
    rows: [Row; 3],
    plans: u32,
}

fn declare(mut graph: Graph, depth: u32, fold: bool) -> Result<Trial, Error> {
    let mut work = WORK;
    let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
    let unit = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    // Read exists at declaration time. Introduce Write after all uses.
    tx.concrete([("fail", Some("Read"))], site(0, 9))?;
    let mut previous = None;
    let mut predecessor = None;
    for level in 0..=depth {
        let start = tx.declaration()?;
        let latent = if let Some(binding) = previous {
            let mut operand = || {
                let call = tx.instantiate(binding, site(level, 1))?;
                tx.call_effect(call.id)
            };
            let (left, right) = (operand()?, operand()?);
            let result = if fold {
                tx.join(left, right, site(level, 2))?
            } else {
                tx.join_constraint(left, right, site(level, 2))?
            };
            tx.pure(result.row(), site(level, 3))?;
            result.row()
        } else {
            evaluation
        };
        let ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent,
            result: unit,
        })?;
        predecessor = previous;
        previous = Some(tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            site(level, 4),
        )?);
    }
    let plans = tx.scheme_stats().endpoint_plans;
    let binding = previous.unwrap();
    let alias = tx.alias(binding, site(20, 5))?;
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    // Same pin anchor and same use site, but distinct replayed equations.
    let uses = [
        tx.instantiate(binding, site(21, 6))?,
        tx.instantiate(alias, site(21, 6))?,
        // The preceding declaration owns another anchor at the same span.
        tx.instantiate(predecessor.unwrap(), site(21, 6))?,
    ];
    let rows = [
        tx.call_effect(uses[0].id)?.row(),
        tx.call_effect(uses[1].id)?.row(),
        tx.call_effect(uses[2].id)?.row(),
    ];
    tx.commit()?;
    Ok(Trial {
        graph,
        uses,
        rows,
        plans,
    })
}

#[derive(Clone, Copy, Debug)]
enum Target {
    Separate,
    Joint,
    Distinct,
    Repeated,
    Linked,
    Repin,
    PinJoint,
    Inferred,
}

impl Trial {
    fn probe(&mut self, work: &mut u32, target: Target, masks: [usize; 2]) -> Result<(), Error> {
        let [a, b, c] = self.rows;
        let mut tx = self.graph.begin(work)?;
        let rows = match target {
            Target::Separate => [a, b],
            Target::Joint => [tx.union(a, b, 7..8)?, tx.union(b, a, 8..9)?],
            Target::Distinct => [tx.union(a, c, 7..8)?, tx.union(b, c, 8..9)?],
            Target::Repeated => [tx.union(a, a, 7..8)?, tx.union(b, b, 8..9)?],
            Target::Linked => {
                tx.equal(a, b, site(22, 7))?;
                [a, b]
            }
            Target::Repin => {
                tx.pure(a, site(22, 7))?;
                [a, tx.union(a, b, 8..9)?]
            }
            Target::PinJoint => {
                let both = tx.union(a, b, 7..8)?;
                tx.pure(both, site(22, 8))?;
                [a, both]
            }
            Target::Inferred => {
                let empty = tx.concrete([], site(22, 7))?;
                tx.equal(b, empty, site(22, 8))?;
                [a, b]
            }
        };
        for (i, (row, mask)) in rows.into_iter().zip(masks).enumerate() {
            let labels = ["Read", "Write"]
                .into_iter()
                .enumerate()
                .filter_map(|(bit, name)| (mask & (1 << bit) != 0).then_some(("fail", Some(name))));
            let required = tx.concrete(labels, site(23, i))?;
            tx.equal(row, required, site(24, i))?;
        }
        tx.probe()
    }

    // Normalize only graph-local handles. All origins, proof kinds and
    // selected occurrence identities must agree even at minimum work.
    fn decision(
        &mut self,
        target: Target,
        masks: [usize; 2],
        reference: &[Instance; 3],
    ) -> Result<Option<Conflict>, Error> {
        let mut work = WORK;
        let proof = match self.probe(&mut work, target, masks) {
            Ok(()) => {
                assert_eq!(masks, [0, 0]);
                return Ok(None);
            }
            Err(Error::Conflict(c)) => c,
            Err(e) => return Err(e),
        };
        assert_ne!(masks, [0, 0]);
        let arg = if (masks[0] | masks[1]) & 1 != 0 {
            "Read"
        } else {
            "Write"
        };
        assert_eq!(
            (proof.label.name(), proof.label.argument()),
            ("fail", Some(arg))
        );
        assert_eq!(proof.primary.source, 24);
        assert_eq!(proof.required.source, 23);
        let mut cutoff = WORK - work - (proof.absence.len() - 1) as u32;
        let Err(Error::Conflict(mut short)) = self.probe(&mut cutoff, target, masks) else {
            panic!("missing mandatory conflict")
        };
        assert_eq!(cutoff, 0);
        assert!(short.truncated);
        assert_eq!(short.absence, proof.absence[..1]);
        assert_eq!(short.primary, proof.primary);
        assert_eq!(short.required, proof.required);
        assert_eq!(short.label, proof.label);

        let root = &mut short.absence[0];
        for link in root
            .replay
            .iter_mut()
            .chain(root.pin.iter_mut().filter_map(|p| p.replay.as_mut()))
        {
            let i = self
                .uses
                .iter()
                .position(|u| u.id == link.instance)
                .unwrap();
            assert_eq!(link.usage, self.uses[i].origin);
            assert_eq!(link.binding, self.uses[i].binding);
            let declaration = if i == 1 { 0 } else { i };
            assert_eq!(link.declaration, self.uses[declaration].binding);
            assert_eq!(
                &link.binding_origin,
                self.graph.initializer(link.binding)?.1
            );
            assert_eq!(
                &link.declaration_origin,
                self.graph.initializer(link.declaration)?.1
            );
            link.instance = reference[i].id;
            link.binding = reference[i].binding;
            link.declaration = reference[declaration].binding;
        }
        Ok(Some(short))
    }
}

#[test]
fn joint_assignments_and_competing_proofs_match_full_replay() -> Result<(), Error> {
    use Target::*;
    for depth in [2, 3, 5, 8] {
        let mut full = declare(Graph::reference(), depth, false)?;
        let mut reduced = declare(Graph::endpoints(), depth, false)?;
        assert_eq!(full.plans, 0);
        assert_eq!(reduced.plans, depth - 1);
        assert_ne!(reduced.rows[0], reduced.rows[1]);
        let uses = full.uses.clone();
        for target in [
            Separate, Joint, Distinct, Repeated, Linked, Repin, PinJoint, Inferred,
        ] {
            for masks in (0..16).map(|bits| [bits & 3, bits >> 2]) {
                let expected = full.decision(target, masks, &uses)?;
                let actual = reduced.decision(target, masks, &uses)?;
                assert_eq!(actual, expected, "{depth} {target:?} {masks:?}");
                if masks == [2, 2] {
                    let proof = actual.unwrap();
                    match target {
                        Joint | Distinct => assert!(proof.pin().unwrap().multiple),
                        Repeated => assert!(!proof.pin().unwrap().multiple),
                        Repin | PinJoint => assert!(proof.pin().unwrap().replay.is_none()),
                        Inferred => assert!(proof.pin().is_none()),
                        Separate | Linked => {
                            assert_eq!(proof.pin().unwrap().origin, site(depth, 3))
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn folding_three_definitions_loses_the_selected_pin_and_instance() -> Result<(), Error> {
    for (graph, fold) in [
        (Graph::reference(), false),
        (Graph::endpoints(), false),
        (Graph::reference(), true),
    ] {
        let Trial {
            mut graph,
            uses,
            rows,
            ..
        } = declare(graph, 2, fold)?;
        let mut work = WORK;
        let mut tx = graph.begin(&mut work)?;
        let input = tx.concrete([("input", None)], site(30, 1))?;
        tx.equal(rows[1], input, site(30, 2))?;
        let Err(Error::Conflict(c)) = tx.commit() else {
            panic!("missing input conflict");
        };
        assert_eq!(c.label.name(), "input");
        assert_eq!(c.required, site(30, 1));
        assert_eq!(c.primary, site(30, 2));
        if fold {
            assert_eq!(c.pin(), None);
            assert_eq!(c.absence[0].replay, None);
        } else {
            let pin = c.pin().unwrap();
            assert_eq!(pin.origin, site(2, 3));
            assert!(!pin.multiple);
            assert_eq!(c.absence[0].replay, pin.replay);
            let prior = pin.replay.as_ref().unwrap();
            assert_eq!(prior.instance, uses[1].id);
            assert_eq!(prior.binding, uses[1].binding);
            assert_eq!(prior.declaration, uses[0].binding);
            assert_eq!(prior.original, pin.origin);
        }
    }
    Ok(())
}

#[test]
fn prior_and_current_replays_survive_truncation() -> Result<(), Error> {
    for graph in [Graph::reference(), Graph::endpoints()] {
        let Trial {
            mut graph,
            uses,
            rows,
            ..
        } = declare(graph, 13, false)?;
        let mut work = WORK;
        let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
        let unit = tx.alloc(Shape::Unit)?;
        let evaluation = tx.concrete([], 0..1)?;
        let start = tx.declaration()?;
        let latent = tx.unknown()?;
        let operation = tx.concrete([("fail", Some("Write"))], site(31, 1))?;
        tx.equal(latent, operation, site(31, 2))?;
        let ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent,
            result: unit,
        })?;
        let writer = tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            site(31, 3),
        )?;
        tx.commit()?;

        let mut tx = graph.begin(&mut work)?;
        let call = tx.instantiate(writer, site(32, 4))?;
        let mut row = tx.call_effect(call.id)?.row();
        for _ in 0..MAX_EVIDENCE {
            let next = tx.unknown()?;
            tx.equal(row, next, site(32, 5))?;
            row = next;
        }
        tx.equal(row, rows[1], site(32, 6))?;
        let Err(Error::Conflict(c)) = tx.commit() else {
            panic!("missing writer conflict");
        };
        assert!(c.truncated);
        assert_eq!(c.primary, site(32, 6));
        assert_eq!(c.required, site(31, 1));
        assert_eq!(
            (c.label.name(), c.label.argument()),
            ("fail", Some("Write"))
        );
        let latest = c.absence[0].replay.as_ref().unwrap();
        assert_eq!(latest.instance, call.id);
        assert_eq!(latest.original, site(31, 2));
        let pin = c.pin().unwrap();
        assert_eq!(pin.origin, site(13, 3));
        assert!(!pin.multiple);
        let prior = pin.replay.as_ref().unwrap();
        assert_eq!(prior.instance, uses[1].id);
        assert_eq!(prior.binding, uses[1].binding);
        assert_eq!(prior.declaration, uses[0].binding);
        assert_eq!(graph.instance(latest.instance), Err(Error::InvalidHandle));
        assert_eq!(graph.instance(prior.instance)?, &uses[1]);

        // Reverse the transaction boundary. Now the newest replay and
        // the selected pin both belong to the rolled-back endpoint.
        let mut tx = graph.begin(&mut work)?;
        let prior_writer = tx.instantiate(writer, site(32, 4))?;
        let source = tx.call_effect(prior_writer.id)?.row();
        tx.commit()?;
        let mut tx = graph.begin(&mut work)?;
        let fresh = tx.instantiate(uses[1].binding, uses[1].origin.clone())?;
        let endpoint = tx.call_effect(fresh.id)?.row();
        tx.equal(endpoint, source, site(33, 7))?;
        let Err(Error::Conflict(c)) = tx.commit() else {
            panic!("missing endpoint conflict");
        };
        assert_eq!(c.primary, site(33, 7));
        assert_eq!(c.required, site(31, 1));
        assert_eq!(c.label.argument(), Some("Write"));
        let selected = c.pin().unwrap();
        assert_eq!(selected.origin, site(13, 3));
        assert_eq!(selected.replay, c.absence[0].replay);
        let replay = selected.replay.as_ref().unwrap();
        assert_eq!(replay.instance, fresh.id);
        assert_eq!(replay.binding, uses[1].binding);
        assert_eq!(replay.declaration, uses[0].binding);
        assert_eq!(graph.instance(replay.instance), Err(Error::InvalidHandle));
        assert_eq!(graph.instance(prior_writer.id)?, &prior_writer);
    }
    Ok(())
}

// Compare every flattened full-replay pin with the path through the compact
// declaration graph. Siblings deliberately have identical origins.
#[test]
fn pin_ordinals_recover_the_same_ordered_use_paths() -> Result<(), Error> {
    let full = declare(Graph::reference(), 8, false)?;
    let compact = declare(Graph::endpoints(), 8, false)?;
    let mut work = WORK;
    let mut reference = full.graph.correspondence(full.uses[1].id, &mut work)?;
    for ordinal in 0..255 {
        let mut path = Vec::new();
        assert!(reference.trace(ordinal, |edge| {
            assert!(edge.pin && edge.replayed.is_some());
            path.push((edge.instance, edge.ordinal, edge.original));
        })?);
        let mut id = compact.uses[1].id;
        let mut budget = WORK;
        for (i, (source, rank, pin)) in path.iter().enumerate() {
            let level = 8 - i;
            let width = (1 << (level - 1)) - 1;
            let mut view = compact.graph.correspondence(id, &mut budget)?;
            assert_eq!(source.origin, compact.graph.instance(id)?.origin);
            assert_eq!(pin.origin, site((9 - path.len()) as u32, 3));
            if *rank == 2 * width {
                assert_eq!(i + 1, path.len());
                let own = if level == 1 { 0 } else { 2 };
                assert!(view.trace(own, |edge| {
                    assert!(edge.pin);
                    assert_eq!(edge.instance.id, id);
                    assert_eq!(edge.replayed.unwrap().origin, pin.origin);
                })?);
                break;
            }
            let role = usize::from(*rank >= width);
            let mut siblings = Vec::new();
            full.graph
                .correspondence(source.id, &mut 100)?
                .nested(|child, range| {
                    siblings.push((child.id, range));
                })?;
            assert_eq!(siblings[role].0, path[i + 1].0.id);
            assert!(siblings[role].1.contains(rank));
            let endpoint = view.endpoint()?.unwrap();
            let operand = endpoint.operands[role];
            assert_eq!(view.row_slot(operand.original)?, Some(Slot::Removed));
            let mut children = Vec::new();
            view.nested(|child, range| children.push((child.id, range)))?;
            assert_eq!(children[role], (operand.child.unwrap(), role..role + 1));
            id = children[role].0;
        }
    }
    assert!(!reference.trace(255, |_| unreachable!())?);
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum ShapeCase {
    Repeated,
    FixedLeft,
    LateCapture,
    UnknownLeaf,
    Inferred,
    ExtraPin,
    UnusedContradiction,
}

fn boundary(
    mut graph: Graph,
    case: ShapeCase,
    opt_in: bool,
) -> Result<(Origin, Origin, Option<Origin>), Error> {
    use ShapeCase::*;
    let mut work = WORK;
    let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
    let older = tx.alloc(Shape::Variable)?;
    let unit = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let leaf_input = if case == UnknownLeaf {
        tx.unknown()?
    } else {
        evaluation
    };
    let arrow = |latent| Shape::Arrow {
        argument: unit,
        latent,
        result: unit,
    };
    let mark = tx.declaration()?;
    let leaf = tx.union(leaf_input, evaluation, 1..2)?;
    tx.pure(leaf, 2..3)?;
    let ty = tx.alloc(arrow(leaf))?;
    let binding = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        3..4,
    )?;
    let alias = tx.alias(binding, 4..5)?;
    let mark = tx.declaration()?;
    let child = tx.instantiate(alias, 5..6)?;
    let operand = tx.call_effect(child.id)?;
    let left = if case == FixedLeft {
        evaluation.into()
    } else {
        operand
    };
    let root = tx.join_constraint(left, operand, 6..7)?.row();
    if case == Inferred {
        let anchor = tx.concrete([], 7..8)?;
        tx.equal(root, anchor, 7..8)?;
    } else {
        tx.pure(root, 7..8)?;
    }
    match case {
        LateCapture => tx.unify(older, child.ty, 8..9)?,
        ExtraPin => tx.pure(root, 8..9)?,
        UnusedContradiction => {
            let input = tx.concrete([("input", None)], 8..9)?;
            tx.equal(operand.row(), input, 9..10)?;
        }
        _ => {}
    }
    let ty = tx.alloc(arrow(root))?;
    let wrapper = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        10..11,
    )?;
    let eligible = opt_in && matches!(case, Repeated | FixedLeft);
    assert_eq!(
        tx.scheme_stats().endpoint_plans,
        u32::from(eligible),
        "{case:?}"
    );
    let outcome = if case == UnusedContradiction {
        tx.commit()
    } else {
        let call = tx.instantiate(wrapper, 11..12)?;
        let result = tx.call_effect(call.id)?.row();
        tx.commit()?;
        let mut view = graph.correspondence(call.id, &mut work)?;
        let proof = view.endpoint()?;
        assert_eq!(proof.is_some(), eligible);
        if let Some(proof) = proof {
            assert_eq!(proof.operands[1].child, Some(child.id));
            assert_eq!(
                proof.operands[0].child,
                (case == Repeated).then_some(child.id)
            );
            assert_eq!(proof.operands.map(|op| op.replacement), [evaluation; 2]);
            assert_eq!(view.row_slot(operand.row())?, Some(Slot::Removed));
        } else if case == LateCapture {
            assert_eq!(view.row_slot(operand.row())?, Some(Slot::Captured));
        } else {
            assert!(matches!(
                view.row_slot(operand.row())?,
                Some(Slot::Fresh(_))
            ));
        }
        let mut tx = graph.begin(&mut work)?;
        let input = tx.concrete([("input", None)], 12..13)?;
        tx.equal(result, input, 13..14)?;
        tx.commit()
    };
    let Err(Error::Conflict(c)) = outcome else {
        panic!("missing rejection for {case:?}")
    };
    assert_eq!(c.label.name(), "input");
    Ok((
        c.primary,
        c.required,
        c.absence[0].pin.as_ref().map(|p| p.origin.clone()),
    ))
}

#[test]
fn only_private_closed_descendants_are_removed() -> Result<(), Error> {
    use ShapeCase::*;
    for case in [
        Repeated,
        FixedLeft,
        LateCapture,
        UnknownLeaf,
        Inferred,
        ExtraPin,
        UnusedContradiction,
    ] {
        assert_eq!(
            boundary(Graph::reference(), case, false)?,
            boundary(Graph::endpoints(), case, true)?,
            "{case:?}"
        );
    }
    Ok(())
}

#[test]
fn ordinary_wrapper_copies_the_derived_row_and_preserves_its_source() -> Result<(), Error> {
    let Trial {
        mut graph, uses, ..
    } = declare(Graph::endpoints(), 3, false)?;
    let mut work = WORK;
    let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
    let evaluation = tx.concrete([], 0..1)?;
    let start = tx.declaration()?;
    let child = tx.instantiate(uses[1].binding, site(40, 1))?;
    let original = tx.call_effect(child.id)?.row();
    let wrapper = tx.freeze(
        start,
        Initializer::Function,
        Judgment {
            ty: child.ty,
            evaluation,
        },
        site(40, 2),
    )?;
    let call = tx.instantiate(wrapper, site(40, 3))?;
    let fresh = tx.call_effect(call.id)?.row();
    assert!(tx.derived_union(fresh)?);
    assert_ne!(original, fresh);
    tx.commit()?;
    let mut view = graph.correspondence(call.id, &mut work)?;
    assert!(view.endpoint()?.is_none());
    assert_eq!(view.row_slot(original)?, Some(Slot::Fresh(fresh)));
    let mut path = Vec::new();
    assert!(view.trace(0, |edge| path.push((edge.instance.id, edge.ordinal)))?);
    assert_eq!(path, [(call.id, 0), (child.id, 2)]);
    let mut short = 3;
    assert_eq!(
        graph.correspondence(child.id, &mut short)?.endpoint(),
        Err(Error::WorkLimit)
    );
    let source = graph.correspondence(child.id, &mut 4)?.endpoint()?.unwrap();
    assert_eq!(source.fresh, original);
    Ok(())
}
