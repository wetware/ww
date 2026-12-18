//! Compare ordered purity replay against the original graph. All copies
//! of the leaf pin have the same span, including across distinct instances.
use glia_frontend::types::*;

const WORK: u32 = 1 << 21;
const WRAPPER: &[(usize, usize)] = &[(0, 2), (2, 1), (2, 0), (1, 2), (2, 2)];

fn site(source: u32, at: usize) -> Origin {
    Origin {
        source,
        span: at..at + 1,
    }
}

fn ports(tx: &mut Transaction<'_>, instance: &Instance) -> Result<[Row; 2], Error> {
    let mut ty = instance.ty;
    let mut next = || {
        let Shape::Arrow { latent, result, .. } = tx.resolve(ty)?.1 else {
            panic!("missing port");
        };
        ty = result;
        Ok::<_, Error>(latent)
    };
    Ok([next()?, next()?])
}

#[derive(Clone, Copy)]
enum Target {
    Separate,
    Joint,
    Cross,
    Linked,
    Repin,
    RepinJoint,
}

struct Trial {
    graph: Graph,
    uses: [Instance; 2],
    targets: [Row; 4],
}

fn declare(calls: &[(usize, usize)], depth: u32, covering: bool) -> Result<Trial, Error> {
    let mut graph = if covering {
        Graph::covering()
    } else {
        Graph::reference()
    };
    let mut work = WORK;
    let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
    let unit = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    // Only Read exists while the declaration is checked.
    tx.concrete([("fail", Some("Read"))], site(0, 9))?;
    let mut previous = None;
    for level in 0..=depth {
        let start = tx.declaration()?;
        let a = tx.unknown()?;
        let b = tx.unknown()?;
        if let Some(binding) = previous {
            let actual = [a, b, tx.unknown()?];
            for &(i, j) in calls {
                let child = tx.instantiate(binding, site(level, 1))?;
                let [left, right] = ports(&mut tx, &child)?;
                tx.equal(actual[i], left, site(level, 2))?;
                tx.equal(actual[j], right, site(level, 3))?;
            }
        } else {
            let mut body = a;
            for operand in [b, a, b, a] {
                body = tx.union(body, operand, 4..5)?;
            }
            tx.pure(body, site(0, 5))?;
        }
        let mut ty = unit;
        for latent in [b, a] {
            ty = tx.alloc(Shape::Arrow {
                argument: unit,
                latent,
                result: ty,
            })?;
        }
        previous = Some(tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            site(level, 6),
        )?);
    }
    // When C occurs only as (C,C), factoring already omitted a whole
    // component. The prefix planner must leave that plan alone.
    let connected = calls.iter().any(|&(a, b)| (a == 2) != (b == 2));
    assert_eq!(
        tx.scheme_stats().prefix_plans,
        if covering && connected { depth } else { 0 },
        "calls={calls:?} depth={depth}"
    );
    let binding = previous.unwrap();
    let alias = tx.alias(binding, site(10, 7))?;
    tx.commit()?;

    let mut tx = graph.begin(&mut work)?;
    // Identical usage sites require the oracle to check instance identity.
    let uses = [
        tx.instantiate(binding, site(11, 8))?,
        tx.instantiate(alias, site(11, 8))?,
    ];
    let [a, b] = ports(&mut tx, &uses[0])?;
    let [x, y] = ports(&mut tx, &uses[1])?;
    tx.commit()?;
    Ok(Trial {
        graph,
        uses,
        targets: [a, b, x, y],
    })
}

// Compare every mandatory field. Check graph-local IDs against actual uses
// before replacing each ID with its position in the test.
#[derive(Debug, PartialEq, Eq)]
struct Root {
    label: Label,
    primary: Origin,
    required: Origin,
    first: Origin,
    replay: Option<Source>,
    pin: Option<(Origin, bool, Option<Source>)>,
}

type Source = (usize, Origin);

impl Trial {
    fn root(&self, proof: Conflict) -> Root {
        let identify = |r: &ReplayEvidence| {
            let index = self.uses.iter().position(|u| u.id == r.instance).unwrap();
            let usage = &self.uses[index];
            assert_eq!(r.binding, usage.binding);
            assert_eq!(r.declaration, self.uses[0].binding);
            assert_eq!(r.usage, usage.origin);
            assert_eq!(
                &r.binding_origin,
                self.graph.initializer(r.binding).unwrap().1
            );
            assert_eq!(
                &r.declaration_origin,
                self.graph.initializer(r.declaration).unwrap().1
            );
            assert!(r.derivation.is_none());
            (index, r.original.clone())
        };
        let first = &proof.absence[0];
        assert!(!first.derived);
        assert_eq!(first.reason, Reason::Equality);
        assert_eq!(first.origin.source, 14);
        let replay = first.replay.as_ref().map(identify);
        let pin = proof.pin().map(|p| {
            (
                p.origin.clone(),
                p.multiple,
                p.replay.as_ref().map(identify),
            )
        });
        Root {
            first: first.origin.clone(),
            label: proof.label,
            primary: proof.primary,
            required: proof.required,
            replay,
            pin,
        }
    }

    fn constrain(
        &mut self,
        work: &mut u32,
        variant: Target,
        masks: [usize; 2],
    ) -> Result<(), Error> {
        let [a, b, x, y] = self.targets;
        let mut tx = self.graph.begin(work)?;
        let targets = match variant {
            Target::Separate => [a, b],
            Target::Joint => [tx.union(a, b, 11..12)?, tx.union(x, y, 12..13)?],
            Target::Cross => [tx.union(a, y, 11..12)?, tx.union(b, x, 12..13)?],
            Target::Linked => {
                tx.equal(b, x, site(12, 13))?;
                [x, b]
            }
            Target::Repin => {
                // A competing pin at the exact same site as the leaf.
                tx.pure(a, site(0, 5))?;
                [tx.union(a, y, 11..12)?, a]
            }
            Target::RepinJoint => {
                let both = tx.union(a, b, 11..12)?;
                tx.pure(both, site(12, 14))?;
                [b, both]
            }
        };
        for (i, (row, mask)) in targets.into_iter().zip(masks).enumerate() {
            let labels = ["Read", "Write"]
                .into_iter()
                .enumerate()
                .filter_map(|(bit, name)| (mask & (1 << bit) != 0).then_some(("fail", Some(name))));
            let required = tx.concrete(labels, site(13, 20 + i))?;
            tx.equal(row, required, site(14, 30 + i))?;
        }
        tx.probe()
    }

    fn decisions(&mut self) -> Result<Vec<Root>, Error> {
        let mut roots = vec![];
        for variant in [
            Target::Separate,
            Target::Joint,
            Target::Cross,
            Target::Linked,
            Target::Repin,
            Target::RepinJoint,
        ] {
            for a in 0..4 {
                for b in 0..4 {
                    let mut work = WORK;
                    // Every port is forced empty. Each pair of sets must
                    // admit a joint extension exactly when both are empty.
                    let proof = match self.constrain(&mut work, variant, [a, b]) {
                        Ok(()) => {
                            assert_eq!((a, b), (0, 0));
                            continue;
                        }
                        Err(Error::Conflict(c)) => c,
                        Err(e) => return Err(e),
                    };
                    assert_ne!((a, b), (0, 0));
                    let expected = if (a | b) & 1 != 0 { "Read" } else { "Write" };
                    assert_eq!(
                        (proof.label.name(), proof.label.argument()),
                        ("fail", Some(expected))
                    );
                    assert_eq!(proof.primary.source, 14);
                    assert_eq!(proof.required.source, 13);
                    // The initial pop prepays one step. The first decisive
                    // allowance must reproduce the root without optional detail.
                    let mut cutoff = WORK - work - (proof.absence.len() - 1) as u32;
                    let root = self.root(proof);
                    let Err(Error::Conflict(short)) = self.constrain(&mut cutoff, variant, [a, b])
                    else {
                        panic!("missing mandatory conflict");
                    };
                    assert_eq!(cutoff, 0);
                    assert!(short.truncated);
                    assert_eq!(short.absence.len(), 1);
                    assert_eq!(self.root(short), root);
                    roots.push(root);
                }
            }
        }
        Ok(roots)
    }

    fn write(&mut self, variant: Target) -> Root {
        let mut work = WORK;
        let Err(Error::Conflict(c)) = self.constrain(&mut work, variant, [2, 0]) else {
            panic!("a late Write was accepted");
        };
        self.root(c)
    }
}

#[test]
fn equivalent_cover_changes_the_selected_replay() -> Result<(), Error> {
    let mut original = declare(WRAPPER, 1, false)?;
    let mut ordered = declare(WRAPPER, 1, true)?;
    // Calls 2 and 3 still force A, B and C empty. A now occurs on
    // the right of a call, changing its mandatory replay evidence.
    let mut other = declare(&WRAPPER[1..3], 1, false)?;
    let a = original.write(Target::Separate);
    assert_eq!(ordered.write(Target::Separate), a);
    let alternative = other.write(Target::Separate);
    assert_eq!(a.replay, Some((0, site(1, 2))));
    assert_eq!(alternative.replay, Some((0, site(1, 3))));
    assert_eq!(a.pin, alternative.pin);
    assert_ne!(original.decisions()?, other.decisions()?);
    Ok(())
}

#[test]
fn repeated_pins_match_joint_decisions_and_mandatory_conflicts() -> Result<(), Error> {
    for calls in [
        WRAPPER,
        &[(0, 2), (0, 0), (2, 1), (1, 0)],
        &[(0, 1), (2, 0), (1, 0)],
    ] {
        for depth in 0..=3 {
            let mut reference = declare(calls, depth, false)?;
            let mut prefix = declare(calls, depth, true)?;
            assert_eq!(reference.decisions()?, prefix.decisions()?);
            // The first two layouts need two different pins for A ∪ B.
            // The last covers both ports with a single leaf occurrence.
            let (_, multiple, replay) = prefix.write(Target::Joint).pin.unwrap();
            assert_eq!(multiple, depth > 0 && calls[0] != (0, 1));
            assert_eq!(replay, Some((0, site(0, 5))));
            assert!(prefix.write(Target::Cross).pin.unwrap().1);
        }
    }
    Ok(())
}

#[test]
fn every_three_call_layout_covered_by_its_first_two_calls() -> Result<(), Error> {
    // All four ordered port positions must cover A, B and C. The third
    // call can repeat either actual, reverse a pair or use different ports.
    let pair = |i: usize| (i / 3, i % 3);
    let mut count = 0;
    for first in (0..9).map(pair) {
        for second in (0..9).map(pair) {
            let inputs = [first.0, first.1, second.0, second.1];
            if !(0..3).all(|i| inputs.contains(&i)) {
                continue;
            }
            for third in (0..9).map(pair) {
                let calls = [first, second, third];
                let mut reference = declare(&calls, 1, false)?;
                let mut prefix = declare(&calls, 1, true)?;
                for target in [Target::Separate, Target::Joint, Target::Linked] {
                    assert_eq!(reference.write(target), prefix.write(target), "{calls:?}");
                }
                count += 1;
            }
        }
    }
    assert_eq!(count, 324);
    Ok(())
}

#[test]
fn current_writer_replay_and_prior_alias_pin_survive_truncation() -> Result<(), Error> {
    for covering in [false, true] {
        let Trial {
            mut graph,
            uses,
            targets,
        } = declare(WRAPPER, 2, covering)?;
        let mut work = WORK;
        let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
        let unit = tx.alloc(Shape::Unit)?;
        let evaluation = tx.concrete([], 0..1)?;
        let start = tx.declaration()?;
        let latent = tx.unknown()?;
        let write = tx.concrete([("fail", Some("Write"))], site(20, 1))?;
        tx.equal(latent, write, site(20, 2))?;
        let ty = tx.alloc(Shape::Arrow {
            argument: unit,
            latent,
            result: unit,
        })?;
        let writer = tx.freeze(
            start,
            Initializer::Function,
            Judgment { ty, evaluation },
            site(20, 3),
        )?;
        tx.commit()?;

        let mut tx = graph.begin(&mut work)?;
        let call = tx.instantiate(writer, site(21, 4))?;
        let mut row = tx.call_effect(call.id)?.row();
        for _ in 0..MAX_EVIDENCE {
            let next = tx.unknown()?;
            tx.equal(row, next, site(21, 5))?;
            row = next;
        }
        tx.equal(row, targets[2], site(21, 6))?;
        let Err(Error::Conflict(proof)) = tx.commit() else {
            panic!("missing writer conflict");
        };
        assert!(proof.truncated);
        assert_eq!(proof.primary, site(21, 6));
        assert_eq!(proof.required, site(20, 1));
        assert_eq!(proof.label.argument(), Some("Write"));
        let latest = proof.absence[0].replay.as_ref().unwrap();
        assert_eq!(latest.instance, call.id);
        assert_eq!(latest.original, site(20, 2));
        let pin = proof.pin().unwrap();
        assert_eq!(pin.origin, site(0, 5));
        assert!(!pin.multiple);
        let prior = pin.replay.as_ref().unwrap();
        assert_eq!(prior.instance, uses[1].id);
        assert_eq!(prior.binding, uses[1].binding);
        assert_eq!(prior.declaration, uses[0].binding);
        assert_eq!(graph.instance(call.id), Err(Error::InvalidHandle));
        assert_eq!(graph.instance(prior.instance)?, &uses[1]);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Boundary {
    Alias,
    LateCapture,
    ExposedChild,
    SeparateAnchors,
    DirectPin,
    UnusedContradiction,
}

// One formal and a binary repeated operand. Both child calls have the
// same span. A late capture can happen after the prospective cut.
fn boundary(
    mut graph: Graph,
    case: Boundary,
    covering: bool,
) -> Result<(Origin, Origin, Origin, Origin), Error> {
    let mut work = WORK;
    let mut tx = graph.begin_with_planning(&mut work, Planning::Full)?;
    let older = tx.alloc(Shape::Variable)?;
    let unit = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let arrow = |latent| Shape::Arrow {
        argument: unit,
        latent,
        result: unit,
    };
    let mark = tx.declaration()?;
    let x = tx.unknown()?;
    let root = if case == Boundary::DirectPin {
        x
    } else {
        tx.union(x, x, 1..2)?
    };
    tx.pure(root, site(1, 2))?;
    if case == Boundary::SeparateAnchors {
        tx.pure(root, site(1, 2))?;
    }
    let ty = tx.alloc(arrow(x))?;
    let leaf = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        3..4,
    )?;
    let alias = tx.alias(leaf, 4..5)?;
    let mark = tx.declaration()?;
    let actual = tx.unknown()?;
    let first = tx.instantiate(leaf, 5..6)?;
    let left = tx.call_effect(first.id)?.row();
    tx.equal(actual, left, 6..7)?;
    let second = tx.instantiate(alias, 5..6)?;
    let right = tx.call_effect(second.id)?.row();
    tx.equal(actual, right, 7..8)?;
    if case == Boundary::LateCapture {
        tx.unify(older, second.ty, 8..9)?;
    }
    let write = |tx: &mut Transaction<'_>, row| {
        let op = tx.concrete([("fail", Some("Write"))], site(2, 9))?;
        tx.equal(row, op, site(2, 10))
    };
    if case == Boundary::UnusedContradiction {
        write(&mut tx, right)?;
    }
    let ty = tx.alloc(arrow(if case == Boundary::ExposedChild {
        right
    } else {
        actual
    }))?;
    let wrapper = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        11..12,
    )?;
    let stats = tx.scheme_stats();
    assert_eq!(
        stats.prefix_plans,
        u32::from(covering && case == Boundary::Alias),
        "{case:?}"
    );
    let outcome = if case == Boundary::UnusedContradiction {
        // Freeze cannot hide an inconsistent suffix, even if nobody calls it.
        tx.commit()
    } else {
        let call = tx.instantiate(wrapper, 12..13)?;
        let port = tx.call_effect(call.id)?.row();
        tx.commit()?;
        let mut view = graph.correspondence(call.id, &mut work)?;
        if case == Boundary::LateCapture {
            assert_eq!(view.row_slot(right)?, Some(Slot::Captured));
        } else if case == Boundary::Alias && covering {
            assert_eq!(view.row_slot(right)?, Some(Slot::Removed));
            let mut ids = Vec::new();
            assert!(view.trace(2, |o| ids.push(o.instance.binding))?);
            assert_eq!(ids, [wrapper, alias]);
        }
        let mut tx = graph.begin(&mut work)?;
        write(&mut tx, port)?;
        tx.commit()
    };
    let Err(Error::Conflict(c)) = outcome else {
        panic!("missing conflict for {case:?}")
    };
    assert_eq!(c.label.argument(), Some("Write"));
    assert_eq!(c.required, site(2, 9));
    assert_eq!(c.primary, site(2, 10));
    let pin = c.pin().unwrap();
    assert_eq!(pin.origin, site(1, 2));
    assert!(!pin.multiple);
    let prior = pin.replay.as_ref().unwrap();
    Ok((
        prior.usage.clone(),
        prior.binding_origin.clone(),
        prior.declaration_origin.clone(),
        c.absence[0].replay.as_ref().unwrap().original.clone(),
    ))
}

#[test]
fn only_closed_repeated_blocks_can_be_omitted() -> Result<(), Error> {
    use Boundary::*;
    for case in [
        Alias,
        LateCapture,
        ExposedChild,
        SeparateAnchors,
        DirectPin,
        UnusedContradiction,
    ] {
        assert_eq!(
            boundary(Graph::reference(), case, false)?,
            boundary(Graph::covering(), case, true)?,
            "{case:?}"
        );
    }
    Ok(())
}
