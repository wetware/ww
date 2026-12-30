//! Fail each allocation in a commit, on this test thread only.
use glia_frontend::types::*;

#[path = "fixtures/faults.rs"]
mod faults;
use faults::TRIAL;

// Three solver buffers, one label buffer and the mandatory first step.
const REQUIRED: usize = 5;

fn trial(fail: usize) -> Result<(usize, Result<(), Error>), Error> {
    let mut graph = Graph::default();
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let writer = tx.concrete([("fail", Some("WriteError"))], 1..2)?;
    let mut row = tx.unknown()?;
    tx.pure(row, 2..3)?;
    for _ in 0..MAX_EVIDENCE {
        let next = tx.unknown()?;
        tx.equal(next, row, 3..4)?;
        row = next;
    }
    tx.commit()?;
    let before = graph.constraints().len();
    let mut tx = graph.begin(&mut work)?;
    let wrapper = tx.unknown()?;
    tx.equal(wrapper, writer, 4..5)?;
    tx.equal(row, wrapper, 5..6)?;
    TRIAL.set(Some((0, fail)));
    let result = tx.commit();
    let (count, _) = TRIAL.take().unwrap();
    assert_eq!(graph.constraints().len(), before);
    let mut tx = graph.begin(&mut work)?;
    let fresh = tx.unknown()?;
    tx.equal(row, fresh, 6..7)?;
    tx.pure(fresh, 7..8)?;
    tx.commit()?;
    let mut tx = graph.begin(&mut work)?;
    assert!(matches!(tx.inspect(wrapper), Err(Error::InvalidHandle)));
    assert_eq!(tx.commit(), Err(Error::InvalidHandle));
    Ok((count, result))
}

#[test]
fn admission_and_every_optional_growth_failure() -> Result<(), Error> {
    let (requests, baseline) = trial(0)?;
    let Err(Error::Conflict(full)) = baseline else {
        panic!("expected conflict")
    };
    assert_eq!(full.absence.len(), MAX_EVIDENCE);
    assert_eq!(full.pin().unwrap().origin.span, 2..3);
    assert_eq!(full.label.argument(), Some("WriteError"));
    let mut lengths = vec![];
    for fail in 1..=requests {
        let (count, result) = trial(fail)?;
        assert_eq!(count, fail);
        if fail <= REQUIRED {
            assert_eq!(result, Err(Error::Allocation));
            continue;
        }
        let Err(Error::Conflict(proof)) = result else {
            panic!("allocation {fail} lost conflict: {result:?}")
        };
        assert_eq!(proof.label, full.label);
        assert_eq!(proof.pin(), full.pin());
        assert_eq!(proof.primary.span, 5..6);
        assert_eq!(proof.required.span, 1..2);
        assert!(proof.truncated);
        assert_eq!(proof.absence, full.absence[..proof.absence.len()]);
        lengths.push(proof.absence.len());
    }
    assert_eq!(lengths.first(), Some(&1));
    assert!(lengths.iter().any(|&n| n > 1 && n < MAX_EVIDENCE));
    println!("{requests} requests, retained steps {lengths:?}");
    Ok(())
}

fn factored_trial(graph: &mut Graph, work: &mut u32) -> Result<InstanceId, Error> {
    let mut tx = graph.begin(work)?;
    let start = tx.declaration()?;
    let unit = tx.alloc(Shape::Unit)?;
    let latent = tx.unknown()?;
    tx.pure(latent, 1..2)?;
    for _ in 0..5 {
        let private = tx.unknown()?;
        let repeated = tx.union(private, private, 2..3)?;
        tx.pure(repeated, 3..4)?;
    }
    let ty = tx.alloc(Shape::Arrow {
        argument: unit,
        latent,
        result: unit,
    })?;
    let evaluation = tx.concrete([], 4..5)?;
    let id = tx.freeze(
        start,
        Initializer::Function,
        Judgment { ty, evaluation },
        5..6,
    )?;
    let instance = tx.instantiate(id, 6..7)?;
    assert_eq!(tx.scheme_stats().removed_rows, 10);
    tx.commit()?;
    Ok(instance.id)
}

#[test]
fn every_factoring_allocation_and_work_cutoff_rolls_back() -> Result<(), Error> {
    let mut work = 4096;
    let mut graph = Graph::factoring();
    TRIAL.set(Some((0, 0)));
    let result = factored_trial(&mut graph, &mut work);
    let requests = TRIAL.take().unwrap().0;
    result?;
    let cost = 4096 - work;
    println!("freeze and replay: {requests} allocations, {cost} work");
    for (fail, mut budget) in (1..=requests)
        .map(|i| (i, cost))
        .chain((0..cost).map(|n| (0, n)))
    {
        let mut graph = Graph::factoring();
        TRIAL.set(Some((0, fail)));
        let result = factored_trial(&mut graph, &mut budget);
        TRIAL.take();
        if fail == 0 {
            assert_eq!(result, Err(Error::WorkLimit));
            assert_eq!(budget, 0);
        } else {
            assert_eq!(result, Err(Error::Allocation));
        }
        assert!(graph.constraints().is_empty());
        let mut exact = cost;
        let id = factored_trial(&mut graph, &mut exact)?;
        assert_eq!(exact, 0);
        assert_eq!(graph.constraints().len(), 7);
        let mut removed = 0;
        graph.correspondence(id, &mut 100)?.visit(|item| {
            if let Mapping::Equality(edge) = item {
                assert!(edge.pin);
                removed += usize::from(edge.replayed.is_none());
            }
        })?;
        assert_eq!(removed, 5);
    }
    Ok(())
}

#[test]
fn failing_to_save_a_join_rewinds_its_binary_row() -> Result<(), Error> {
    for fail in [false, true] {
        let mut graph = Graph::default();
        let mut work = 100;
        let mut tx = graph.begin(&mut work)?;
        let a = tx.unknown()?;
        let b = tx.unknown()?;
        tx.commit()?;
        let mut budget = if fail { 2 } else { 1 };
        let mut tx = graph.begin(&mut budget)?;
        // The row buffer has capacity for a third row. Only the join
        // buffer needs its first allocation.
        if fail {
            TRIAL.set(Some((0, 1)));
        }
        let result = tx.join(a, b, 0..1);
        TRIAL.take();
        let expected = if fail {
            Error::Allocation
        } else {
            Error::WorkLimit
        };
        assert_eq!(result, Err(expected.clone()));
        assert_eq!(tx.commit(), Err(expected));
        assert!(graph.joins().is_empty());
        let mut tx = graph.begin(&mut work)?;
        assert_eq!(tx.row_count(), 2);
        let fresh = tx.join(a, b, 1..2)?;
        assert!(matches!(tx.inspect(fresh.row())?,RowExpr::Union(l,r,_) if l == a && r == b));
        tx.commit()?;
        assert_eq!(graph.joins().len(), 1);
    }
    Ok(())
}

#[path = "fixtures/projected.rs"]
mod projected;

// Both the summary and its instance are new in this transaction. Failure
// at any point must leave neither the sparse proof index nor a binding.
fn project(graph: &mut Graph, work: &mut u32) -> Result<(InstanceId, Row), Error> {
    let mut tx = graph.begin(work)?;
    let (id, _) = projected::leaf(&mut tx)?;
    let call = tx.instantiate(id, 10..11)?;
    let [a, b] = projected::ports(&mut tx, &call)?;
    tx.pure(a, 11..12)?;
    assert_eq!(tx.scheme_stats().summaries, 1);
    tx.commit()?;
    Ok((call.id, b))
}

#[test]
fn summary_storage_and_work_cutoffs_allow_exact_retry() -> Result<(), Error> {
    let mut graph = Graph::summarizing();
    let mut work = 4096;
    TRIAL.set(Some((0, 0)));
    let result = project(&mut graph, &mut work);
    let requests = TRIAL.take().unwrap().0;
    result?;
    let cost = 4096 - work;
    for (fail, mut budget) in (1..=requests)
        .map(|i| (i, cost))
        .chain((0..cost).map(|n| (0, n)))
    {
        let mut graph = Graph::summarizing();
        TRIAL.set(Some((0, fail)));
        let result = project(&mut graph, &mut budget);
        TRIAL.take();
        assert_eq!(
            result,
            Err(if fail == 0 {
                Error::WorkLimit
            } else {
                Error::Allocation
            })
        );
        assert!(graph.constraints().is_empty());
        assert!(graph.joins().is_empty());
        assert!(graph.derivation(2).is_none());
        let mut exact = cost;
        let (instance, _) = project(&mut graph, &mut exact)?;
        assert_eq!(exact, 0);
        for i in [2, 3] {
            assert_eq!(graph.derivation(i).unwrap().instance, instance);
        }
    }
    println!("summary admission: {requests} allocations, {cost} work");
    Ok(())
}

fn mandatory_conflict(
    graph: &mut Graph,
    row: Row,
    labels: &[(&str, Option<&str>)],
) -> Result<Conflict, Error> {
    let mut attempt = |budget: u32, fail: usize| -> Result<_, Error> {
        let mut work = budget;
        let mut tx = graph.begin(&mut work)?;
        let fixed = tx.concrete(labels.iter().copied(), 12..13)?;
        tx.equal(row, fixed, 13..14)?;
        TRIAL.set(Some((0, fail)));
        let result = tx.commit();
        let requests = TRIAL.take().unwrap().0;
        Ok((result, requests, budget - work))
    };
    let (Err(Error::Conflict(proof)), requests, cost) = attempt(4096, 0)? else {
        panic!()
    };
    let minimum = cost - (proof.absence.len() - 1) as u32;
    assert_eq!(attempt(minimum - 1, 0)?.0, Err(Error::WorkLimit));
    assert!(requests > REQUIRED);
    for fail in 1..=REQUIRED {
        assert_eq!(attempt(cost, fail)?.0, Err(Error::Allocation));
    }
    for (budget, fail) in [(minimum, 0)]
        .into_iter()
        .chain((REQUIRED + 1..=requests).map(|i| (cost, i)))
    {
        let (Err(Error::Conflict(partial)), _, _) = attempt(budget, fail)? else {
            panic!()
        };
        assert!(partial.truncated);
        assert_eq!(partial.label, proof.label);
        assert_eq!(partial.primary, proof.primary);
        assert_eq!(partial.required, proof.required);
        assert_eq!(partial.absence[0], proof.absence[0]);
    }
    Ok(proof)
}

#[test]
fn projected_conflict_precedes_optional_work_and_allocation() -> Result<(), Error> {
    let mut graph = Graph::summarizing();
    let (instance, b) = project(&mut graph, &mut 4096)?;
    let proof = mandatory_conflict(&mut graph, b, &[])?;
    assert_eq!(proof.label.argument(), Some("Write"));
    assert_eq!(proof.required.span, 1..2);
    assert_eq!(proof.primary.span, 13..14);
    assert_eq!(proof.pin().unwrap().origin.span, 11..12);
    let root = &proof.absence[0];
    let replay = root.replay.as_ref().unwrap();
    assert_eq!(replay.instance, instance);
    assert_eq!(replay.original.span, 5..6);
    let derived = replay.derivation.unwrap();
    assert_eq!((derived.instance, derived.premises), (instance, 3));
    assert!(proof.absence.iter().any(|s| s.derived));
    assert_eq!(graph.constraints().len(), 5);
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let writer = tx.concrete([("fail", Some("Write"))], 14..15)?;
    tx.equal(b, writer, 15..16)?;
    tx.commit()
}

// Both calls use the same actuals. In the negative control the last link
// names the first formal again. Replay must keep the entire second block.
fn cover(
    graph: &mut Graph,
    work: &mut u32,
    malformed: bool,
    pending: &mut Option<(BindingId, InstanceId)>,
) -> Result<(InstanceId, Row), Error> {
    let mut tx = graph.begin(work)?;
    let unit = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let freeze = |tx: &mut Transaction<'_>, mark, a, b| {
        let mut ty = unit;
        for latent in [b, a] {
            ty = tx.alloc(Shape::Arrow {
                argument: unit,
                latent,
                result: ty,
            })?;
        }
        tx.freeze(
            mark,
            Initializer::Function,
            Judgment { ty, evaluation },
            1..2,
        )
    };
    let mark = tx.declaration()?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let body = tx.join_constraint(a, b, 2..3)?;
    tx.pure(body.row(), 3..4)?;
    let leaf = freeze(&mut tx, mark, a, b)?;

    let mark = tx.declaration()?;
    let a = tx.unknown()?;
    let b = tx.unknown()?;
    let before = tx.scheme_stats();
    for i in 0..2 {
        let child = tx.instantiate(leaf, 4..5)?;
        let [x, y] = projected::ports(&mut tx, &child)?;
        tx.equal(a, x, 5..6)?;
        tx.equal(b, if malformed && i == 1 { x } else { y }, 6..7)?;
    }
    let wrapper = freeze(&mut tx, mark, a, b)?;
    let prior_replay = tx.scheme_stats().replay_work;
    let call = tx.instantiate(wrapper, 7..8)?;
    *pending = Some((wrapper, call.id));
    let [a, _] = projected::ports(&mut tx, &call)?;
    let stats = tx.scheme_stats();
    assert!(stats.replay_work > prior_replay);
    assert_eq!(stats.prefix_attempts - before.prefix_attempts, 1);
    let work = stats.prefix_work - before.prefix_work;
    assert!(work > 1);
    assert_eq!(
        stats.prefix_declined_work - before.prefix_declined_work,
        if malformed { work } else { 0 }
    );
    assert_eq!(stats.prefix_plans, u32::from(!malformed));
    if malformed {
        assert_eq!(stats.prefix_fallbacks - before.prefix_fallbacks, 1);
        assert_eq!(stats.prefix_bytes, 0);
        assert_eq!(stats.removed_equalities, 0);
    } else {
        // Each omission stores one u32 ordinal.
        assert_eq!(stats.prefix_bytes, 6 * size_of::<u32>() as u32);
        assert_eq!((stats.removed_rows, stats.removed_equalities), (3, 3));
    }
    // Force solver admission after replay, before commit publishes the use.
    tx.concrete([("read", None)], 8..9)?;
    tx.commit()?;
    Ok((call.id, a))
}

// Only the wrapper endpoint escapes. The negative control also exposes a
// child through the result type, so the planner must keep both child pins.
fn endpoint(
    graph: &mut Graph,
    work: &mut u32,
    exposed: bool,
    pending: &mut Option<(BindingId, InstanceId)>,
) -> Result<(InstanceId, Row), Error> {
    let mut tx = graph.begin(work)?;
    let unit = tx.alloc(Shape::Unit)?;
    let evaluation = tx.concrete([], 0..1)?;
    let arrow = |latent, result| Shape::Arrow {
        argument: unit,
        latent,
        result,
    };
    let mark = tx.declaration()?;
    let body = tx.join_constraint(evaluation, evaluation, 1..2)?.row();
    tx.pure(body, 2..3)?;
    let ty = tx.alloc(arrow(body, unit))?;
    let leaf = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        3..4,
    )?;

    let before = tx.scheme_stats();
    let mark = tx.declaration()?;
    let first = tx.instantiate(leaf, 4..5)?;
    let left = tx.call_effect(first.id)?;
    let second = tx.instantiate(leaf, 5..6)?;
    let right = tx.call_effect(second.id)?;
    let root = tx.join_constraint(left, right, 6..7)?.row();
    tx.pure(root, 7..8)?;
    let result = if exposed {
        tx.alloc(arrow(right.row(), unit))?
    } else {
        unit
    };
    let ty = tx.alloc(arrow(root, result))?;
    let wrapper = tx.freeze(
        mark,
        Initializer::Function,
        Judgment { ty, evaluation },
        8..9,
    )?;
    let call = tx.instantiate(wrapper, 9..10)?;
    *pending = Some((wrapper, call.id));
    let actual = tx.call_effect(call.id)?.row();
    assert_ne!(actual, root);
    assert_eq!(tx.derived_union(actual)?, !exposed);
    assert!(matches!(tx.inspect(actual)?, RowExpr::Union(_, _, origin) if origin.span == (6..7)));
    let stats = tx.scheme_stats();
    assert_eq!(stats.endpoint_attempts - before.endpoint_attempts, 1);
    let work = stats.endpoint_work - before.endpoint_work;
    // One guard, frozen arrows, three equalities, four local rows and
    // two child uses with two leaves each. Success writes four omissions.
    assert_eq!(work, if exposed { 16 } else { 19 });
    assert_eq!(
        stats.endpoint_declined_work - before.endpoint_declined_work,
        if exposed { work } else { 0 }
    );
    assert_eq!(stats.endpoint_plans, u32::from(!exposed));
    assert_eq!(
        stats.endpoint_fallbacks - before.endpoint_fallbacks,
        u32::from(exposed)
    );
    // Two omitted row ordinals and two omitted pin ordinals.
    let bytes = 4 * size_of::<u32>() as u32;
    assert_eq!(stats.endpoint_bytes, if exposed { 0 } else { bytes });
    assert_eq!(stats.endpoint_replay > 0, !exposed);
    assert_eq!(
        (stats.removed_rows, stats.removed_equalities),
        if exposed { (0, 0) } else { (2, 2) }
    );
    tx.concrete([("read", None)], 10..11)?;
    tx.commit()?;
    Ok((call.id, actual))
}

#[test]
fn prefix_and_fallback_retry_at_every_allocation_and_work_cutoff() -> Result<(), Error> {
    exact_retries(Graph::covering, cover, 1, 13, 3)
}

#[test]
fn endpoint_and_fallback_retry_at_every_allocation_and_work_cutoff() -> Result<(), Error> {
    exact_retries(Graph::endpoints, endpoint, 2, 7, 2)
}

fn plan_wrapper(
    graph: &mut Graph,
    work: &mut u32,
    late: bool,
    pending: &mut Option<(BindingId, InstanceId)>,
    planning: Planning,
) -> Result<(InstanceId, Row), Error> {
    let mut tx = graph.begin_with_planning(work, planning)?;
    let result = (|| {
        let unit = tx.alloc(Shape::Unit)?;
        let evaluation = tx.concrete([], 0..1)?;
        let arrow = |latent| Shape::Arrow {
            argument: unit,
            latent,
            result: unit,
        };
        let mark = tx.declaration()?;
        let effect = tx.unknown()?;
        tx.pure(effect, 1..2)?;
        let ty = tx.alloc(arrow(effect))?;
        let source = tx.freeze(
            mark,
            Initializer::Function,
            Judgment { ty, evaluation },
            2..3,
        )?;
        let prior = tx.instantiate(source, 3..4)?;
        *pending = Some((source, prior.id));
        let pinned = tx.call_effect(prior.id)?;

        // The guard must ignore this older variable winner before the mark.
        let alias = tx.alloc(Shape::Variable)?;
        tx.unify(alias, unit, 4..5)?;
        let weak = tx.alloc(Shape::Variable)?;
        let mark = tx.declaration()?;
        for _ in 0..3 {
            let local = tx.alloc(Shape::Variable)?;
            tx.unify(unit, local, 5..6)?;
        }
        let body = tx.join_constraint(pinned, evaluation, 6..7)?.row();
        let ty = tx.alloc(arrow(body))?;
        if late {
            // Only the last merge makes the local arrow and its union escape.
            tx.unify(weak, ty, 7..8)?;
        }
        let wrapper = tx.freeze(
            mark,
            Initializer::Function,
            Judgment { ty, evaluation },
            8..9,
        )?;
        if planning == Planning::Guarded {
            let stats = tx.scheme_stats();
            // Source equality declines immediately. The wrapper checks every
            // merge after its mark, including the disqualifying last entry.
            assert_eq!(stats.guard_attempts, 2);
            assert_eq!(stats.guard_fallbacks, 1 + u32::from(late));
            assert_eq!(stats.guard_work, 5 + u32::from(late));
            assert_eq!(stats.guard_declined_work, if late { 6 } else { 1 });
        }
        let call = tx.instantiate(wrapper, 9..10)?;
        *pending = Some((wrapper, call.id));
        let actual = tx.call_effect(call.id)?.row();
        assert_eq!(actual == body, late);
        tx.concrete([("read", None)], 10..11)?;
        Ok((prior.id, actual))
    })();
    let committed = tx.commit();
    if let Err(error) = &result {
        assert_eq!(committed.as_ref(), Err(error));
    }
    committed?;
    result
}

#[test]
fn guarded_plan_and_late_fallback_retry_at_every_allocation_and_work_cutoff() -> Result<(), Error> {
    exact_retries(
        Graph::default,
        |graph, work, late, pending| plan_wrapper(graph, work, late, pending, Planning::Guarded),
        1,
        2,
        0,
    )
}

#[test]
fn guarded_plan_keeps_declined_work_and_mandatory_conflict_evidence() -> Result<(), Error> {
    let mut full = 4096;
    plan_wrapper(
        &mut Graph::default(),
        &mut full,
        true,
        &mut None,
        Planning::Full,
    )?;
    for late in [false, true] {
        let mut graph = Graph::default();
        let mut work = 4096;
        let (instance, row) =
            plan_wrapper(&mut graph, &mut work, late, &mut None, Planning::Guarded)?;
        if late {
            assert_eq!(full - work, 6);
        }
        let proof = mandatory_conflict(&mut graph, row, &[("fail", Some("Write"))])?;
        assert_eq!(proof.label.argument(), Some("Write"));
        assert_eq!(proof.required.span, 12..13);
        assert_eq!(proof.primary.span, 13..14);
        let pin = proof.pin().unwrap();
        assert_eq!(pin.origin.span, 1..2);
        assert!(!pin.multiple);
        assert_eq!(pin.replay.as_ref().unwrap().instance, instance);
        assert_eq!(proof.absence[0].replay, pin.replay);
        assert_eq!(graph.constraints().len(), 2);
    }
    Ok(())
}

type ReplayTrial = fn(
    &mut Graph,
    &mut u32,
    bool,
    &mut Option<(BindingId, InstanceId)>,
) -> Result<(InstanceId, Row), Error>;

fn exact_retries(
    policy: fn() -> Graph,
    replay: ReplayTrial,
    joins: usize,
    full_equalities: usize,
    skips: usize,
) -> Result<(), Error> {
    for malformed in [false, true] {
        let mut graph = policy();
        let mut work = 4096;
        TRIAL.set(Some((0, 0)));
        let baseline = replay(&mut graph, &mut work, malformed, &mut None);
        let requests = TRIAL.take().unwrap().0;
        baseline?;
        let cost = 4096 - work;
        println!("joins={joins}, malformed={malformed}, {requests} allocations, {cost} work");
        let mut stale = 0;
        for (fail, mut budget) in (1..=requests)
            .map(|i| (i, cost))
            .chain((0..cost).map(|n| (0, n)))
        {
            let mut graph = policy();
            let mut abandoned = None;
            TRIAL.set(Some((0, fail)));
            let result = replay(&mut graph, &mut budget, malformed, &mut abandoned);
            let attempts = TRIAL.take().unwrap().0;
            if fail == 0 {
                assert_eq!(result, Err(Error::WorkLimit));
                assert_eq!(budget, 0);
            } else {
                assert_eq!(result, Err(Error::Allocation));
                assert_eq!(attempts, fail);
            }
            assert!(graph.constraints().is_empty());
            assert!(graph.joins().is_empty());
            let mut exact = cost;
            let (id, _) = replay(&mut graph, &mut exact, malformed, &mut None)?;
            assert_eq!(exact, 0);
            let expected = if malformed { 0 } else { skips };
            assert_eq!(graph.constraints().len(), full_equalities - expected);
            assert_eq!(graph.joins().len(), joins);
            let mut omitted = 0;
            graph.correspondence(id, &mut 100)?.visit(|item| {
                if let Mapping::Equality(edge) = item {
                    omitted += usize::from(edge.replayed.is_none());
                }
            })?;
            assert_eq!(omitted, expected);
            if let Some((binding, call)) = abandoned {
                stale += 1;
                assert_eq!(graph.initializer(binding), Err(Error::InvalidHandle));
                assert_eq!(graph.instance(call), Err(Error::InvalidHandle));
                assert!(matches!(
                    graph.correspondence(call, &mut 100),
                    Err(Error::InvalidHandle)
                ));
            }
        }
        assert!(stale > 0);
    }
    Ok(())
}

#[test]
fn covered_pin_and_replay_survive_optional_proof_failures() -> Result<(), Error> {
    let mut graph = Graph::covering();
    let (instance, a) = cover(&mut graph, &mut 4096, false, &mut None)?;
    let proof = mandatory_conflict(&mut graph, a, &[("fail", Some("Write"))])?;
    assert_eq!(proof.label.name(), "fail");
    assert_eq!(proof.label.argument(), Some("Write"));
    assert_eq!(proof.required.span, 12..13);
    assert_eq!(proof.primary.span, 13..14);
    let pin = proof.pin().unwrap();
    assert_eq!(pin.origin.span, 3..4);
    assert!(!pin.multiple);
    assert_eq!(pin.replay.as_ref().unwrap().instance, instance);
    let replay = proof.absence[0].replay.as_ref().unwrap();
    assert_eq!(replay.instance, instance);
    assert_eq!(replay.original.span, 5..6);
    assert_eq!(graph.constraints().len(), 10);
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let empty = tx.concrete([], 14..15)?;
    tx.equal(a, empty, 15..16)?;
    tx.commit()
}

#[test]
fn endpoint_pin_and_replay_survive_optional_proof_failures() -> Result<(), Error> {
    let mut graph = Graph::endpoints();
    let (instance, row) = endpoint(&mut graph, &mut 4096, false, &mut None)?;
    let proof = mandatory_conflict(&mut graph, row, &[("fail", Some("Write"))])?;
    assert_eq!(proof.label.name(), "fail");
    assert_eq!(proof.label.argument(), Some("Write"));
    assert_eq!(proof.required.span, 12..13);
    assert_eq!(proof.primary.span, 13..14);
    let pin = proof.pin().unwrap();
    assert_eq!(pin.origin.span, 7..8);
    assert!(!pin.multiple);
    let replay = pin.replay.as_ref().unwrap();
    assert_eq!(replay.instance, instance);
    assert_eq!(replay.original, pin.origin);
    assert_eq!(replay.usage.span, 9..10);
    assert_eq!(proof.absence[0].replay, pin.replay);
    assert_eq!(graph.constraints().len(), 5);
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let empty = tx.concrete([], 14..15)?;
    tx.equal(row, empty, 15..16)?;
    tx.commit()
}

#[test]
fn source_analysis_retries_every_post_parse_allocation_and_work_cutoff() {
    for source in [
        include_str!("fixtures/identity.glia"),
        include_str!("fixtures/apply.glia"),
        "let pass f = let call x = f x in call () let main () = ()",
    ] {
        sweep_source(source, None);
    }
    let source = "let send x = perform store (perform load x) let main () = send ()";
    let prelude = "operation load : unit -> Option Byte !{input,fail(E)}
                   operation store : Option Byte -> unit !{output}";
    for planner in [Planning::Guarded, Planning::Full] {
        sweep_source(source, Some((prelude, planner)));
        sweep_source(
            "let p () f !pure = f () let a = p let q = a () let main () = q (func () -> ())",
            Some((prelude, planner)),
        );
    }
}

fn sweep_source(source: &str, profile: Option<(&str, Planning)>) {
    use glia_frontend::analysis::{analyze, analyze_with_prelude_and_planning, Failure, Prelude};
    let check = |revision, work: &mut u32| {
        match profile {
            None => analyze(source, revision, work),
            Some((declarations, planner)) => analyze_with_prelude_and_planning(
                source,
                revision,
                Prelude {
                    source: declarations,
                    revision: 3,
                    contracts: &[],
                },
                work,
                planner,
            ),
        }
        .map_err(|failure| match failure {
            Failure::Resource(error) => error,
            other => panic!("expected inference resource failure, got {other:?}"),
        })
    };
    // Count both production parses before targeting inference buffers.
    TRIAL.set(Some((0, 0)));
    let file = glia_frontend::parse_file(source).unwrap();
    let ops = profile.map(|(p, _)| glia_frontend::parse_prelude(p).unwrap());
    let parse = TRIAL.take().unwrap().0;
    drop((file, ops));
    let mut work = 4096;
    TRIAL.set(Some((0, 0)));
    let original = check(1, &mut work).unwrap();
    let total = TRIAL.take().unwrap().0;
    let cost = 4096 - work;
    assert!(total > parse);
    println!(
        "source inference: {} allocations, {cost} work",
        total - parse
    );
    for (fail, mut budget) in (parse + 1..=total)
        .map(|i| (i, cost))
        .chain((0..cost).map(|w| (0, w)))
    {
        TRIAL.set(Some((0, fail)));
        let result = check(2, &mut budget);
        TRIAL.take();
        let failure = result.err().expect("failed analysis published a result");
        if fail == 0 {
            assert_eq!(failure, Error::WorkLimit);
            assert_eq!(budget, 0);
        } else {
            assert_eq!(failure, Error::Allocation);
        }
        let mut exact = cost;
        let retry = check(2, &mut exact).unwrap();
        assert_eq!(exact, 0);
        assert!(retry.binding(original.entry()).is_none());
        assert!(original.binding(original.entry()).is_some());
        if let Some((id, _)) = original.operations().next() {
            assert!(retry.operation(id).is_none());
            assert_eq!(retry.operations().count(), 2);
            assert_eq!(retry.graph().joins().len(), original.graph().joins().len());
        }
    }
}

#[test]
fn purity_conflicts_survive_optional_failures_and_exact_retry() {
    use glia_frontend::analysis::{analyze_with_prelude_and_planning, Failure, Prelude};
    let src="let p () f !pure = f () let a = p let q = a () let writer () = perform emit 7 let main () = q writer";
    let prelude = Prelude {
        source: "operation emit : i32 -> unit !{output}",
        revision: 2,
        contracts: &[],
    };
    TRIAL.set(Some((0, 0)));
    let file = glia_frontend::parse_file(src).unwrap();
    let ops = glia_frontend::parse_prelude(prelude.source).unwrap();
    let parse = TRIAL.take().unwrap().0;
    drop((file, ops));
    for planner in [Planning::Guarded, Planning::Full] {
        let trial = |fail, budget| {
            let mut work = budget;
            TRIAL.set(Some((0, fail)));
            let result = analyze_with_prelude_and_planning(src, 1, prelude, &mut work, planner);
            let total = TRIAL.take().unwrap().0;
            let failure = result.err().expect("failed analysis published a result");
            (total, budget - work, failure)
        };
        let check = |c: &Conflict| {
            assert_eq!(c.label.name(), "output");
            assert_eq!(&src[c.required.span.clone()], "perform emit 7");
            assert_eq!(&src[c.primary.span.clone()], "writer");
            let pin = c.pin().unwrap();
            assert_eq!(&src[pin.origin.span.clone()], "!pure");
            let prior = pin.replay.as_ref().unwrap();
            assert_eq!(&src[prior.usage.span.clone()], "a");
            assert_eq!(&src[prior.declaration_origin.span.clone()], "p");
            assert!(!pin.multiple);
        };
        let (total, cost, Failure::Conflict(full)) = trial(0, 4096) else {
            panic!()
        };
        check(&full);
        let mut optional = 0;
        for (fail, budget) in (parse + 1..=total)
            .map(|i| (i, cost))
            .chain((0..cost).map(|w| (0, w)))
        {
            let (_, spent, failure) = trial(fail, budget);
            match failure {
                Failure::Resource(Error::Allocation) if fail != 0 => (),
                Failure::Resource(Error::WorkLimit) if fail == 0 => assert_eq!(spent, budget),
                Failure::Conflict(c) => {
                    assert!(c.truncated);
                    check(&c);
                    assert_eq!(c.absence[0].reason, full.absence[0].reason);
                    optional += 1;
                }
                other => panic!("{other:?}"),
            }
            let (_, spent, Failure::Conflict(retry)) = trial(0, cost) else {
                panic!()
            };
            assert_eq!(spent, cost);
            check(&retry);
            assert_eq!(full.absence.len(), retry.absence.len());
        }
        assert!(optional > 0);
        println!(
            "purity rejection {planner:?} allocations={} work={cost} optional={optional}",
            total - parse
        );
    }
}

#[test]
fn nominal_conflict_reserves_identity_before_propagation() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = 100_000;
    let id = AbortId(DeclarationId::new(1, 0));
    let mut tx = graph.begin(&mut work)?;
    let row = tx.aborts([(id, "Found")], 1..2)?;
    tx.commit()?;
    // The nominal key adds one mandatory allocation. The second proof
    // step remains optional and may fail without losing the key.
    let mandatory = REQUIRED + 1;
    for fail in (1..=mandatory + 1).chain([0]) {
        let mut tx = graph.begin(&mut work)?;
        tx.pure(row, 2..3)?;
        TRIAL.set(Some((0, fail)));
        let result = tx.commit();
        let (count, _) = TRIAL.take().unwrap();
        if (1..=mandatory).contains(&fail) {
            assert_eq!(count, fail);
            assert_eq!(result, Err(Error::Allocation));
        } else {
            let Err(Error::Conflict(proof)) = result else {
                panic!("expected conflict")
            };
            assert_eq!(proof.label.abort_id(), Some(id));
            assert_eq!(proof.label.name(), "Found");
            assert_eq!(count, mandatory + 1);
            assert_eq!(proof.truncated, fail != 0);
        }
    }
    Ok(())
}
