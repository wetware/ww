//! Fail each allocation in a commit, on this test thread only.
use glia_frontend::types::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static TRIAL: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

#[global_allocator]
static ALLOCATOR: Faults = Faults;

struct Faults;

// SAFETY: The counter uses constant-initialized, non-allocating thread-local
// storage. Only the selected request fails. System owns all live allocations.
unsafe impl GlobalAlloc for Faults {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let refuse = TRIAL.with(|trial| {
            let Some((count, fail)) = trial.get() else {
                return false;
            };
            trial.set(Some((count + 1, fail)));
            count + 1 == fail
        });
        if refuse {
            std::ptr::null_mut()
        } else {
            System.alloc(layout)
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }
}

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
    // Three solver buffers, one label buffer and the mandatory first step.
    const REQUIRED: usize = 5;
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
    assert!(requests > 5);
    for (budget, fail) in [(minimum, 0)]
        .into_iter()
        .chain((6..=requests).map(|i| (cost, i)))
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

#[test]
fn prefix_and_fallback_retry_at_every_allocation_and_work_cutoff() -> Result<(), Error> {
    for malformed in [false, true] {
        let mut graph = Graph::covering();
        let mut work = 4096;
        TRIAL.set(Some((0, 0)));
        let baseline = cover(&mut graph, &mut work, malformed, &mut None);
        let requests = TRIAL.take().unwrap().0;
        baseline?;
        let cost = 4096 - work;
        println!("prefix malformed={malformed}, {requests} allocations, {cost} work");
        let mut stale = 0;
        for (fail, mut budget) in (1..=requests)
            .map(|i| (i, cost))
            .chain((0..cost).map(|n| (0, n)))
        {
            let mut graph = Graph::covering();
            let mut abandoned = None;
            TRIAL.set(Some((0, fail)));
            let result = cover(&mut graph, &mut budget, malformed, &mut abandoned);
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
            let (id, _) = cover(&mut graph, &mut exact, malformed, &mut None)?;
            assert_eq!(exact, 0);
            assert_eq!(graph.constraints().len(), if malformed { 13 } else { 10 });
            assert_eq!(graph.joins().len(), 1);
            let mut omitted = 0;
            graph.correspondence(id, &mut 100)?.visit(|item| {
                if let Mapping::Equality(edge) = item {
                    omitted += usize::from(edge.replayed.is_none());
                }
            })?;
            assert_eq!(omitted, if malformed { 0 } else { 3 });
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
