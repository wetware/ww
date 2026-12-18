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
    let mut graph = Graph::default();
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
        let mut graph = Graph::default();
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
