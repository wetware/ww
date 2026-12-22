use super::*;
use crate::faults::TRIAL;

fn site(source: u32) -> Origin {
    Origin { source, span: 2..4 }
}

#[derive(Clone, Copy)]
struct Weak {
    id: BindingId,
    argument: Ty,
    latent: Row,
}

fn prior(graph: &mut Graph) -> Result<Weak, Error> {
    let mut budget = 1000;
    let mut tx = graph.begin(&mut budget)?;
    let mark = tx.declaration()?;
    let argument = tx.alloc(Shape::Variable)?;
    let latent = tx.unknown()?;
    let ty = tx.alloc(Shape::Arrow {
        argument,
        latent,
        result: argument,
    })?;
    let evaluation = tx.concrete([], site(1))?;
    let id = tx.freeze(
        mark,
        Initializer::PartialApplication,
        Judgment { ty, evaluation },
        site(1),
    )?;
    tx.commit()?;
    Ok(Weak {
        id,
        argument,
        latent,
    })
}

fn unchanged(graph: &Graph, weak: Weak) {
    assert_eq!(graph.initializer(weak.id).unwrap().1, &site(1));
    assert_eq!(
        graph.resolve(weak.argument, &mut 10),
        Ok((weak.argument, Shape::Variable))
    );
    assert!(matches!(
        graph.inspect(weak.latent, &mut 10),
        Ok(RowExpr::Unknown)
    ));
    assert!(graph.constraints().is_empty());
    assert!(graph.labels.is_empty());
}

#[derive(Debug)]
struct Trial {
    alias: BindingId,
    instance: InstanceId,
    integer: Ty,
    writer: Row,
}

fn refine(tx: &mut Transaction<'_>, weak: Weak) -> Result<Trial, Error> {
    let alias = tx.alias(weak.id, site(2))?;
    let instance = tx.instantiate(alias, site(3))?.id;
    let integer = tx.alloc(Shape::I32)?;
    tx.unify(weak.argument, integer, site(4))?;
    tx.pure(weak.latent, site(5))?;
    // Force validation of the restriction against a concrete label.
    let writer = tx.concrete([("write", None)], site(6))?;
    Ok(Trial {
        alias,
        instance,
        integer,
        writer,
    })
}

impl Trial {
    fn inspect(&self, graph: &Graph, work: &mut u32, weak: Weak) -> Result<(), Error> {
        let (rhs, origin, parent) = graph.initializer(self.alias)?;
        assert_eq!((origin, parent), (&site(2), Some(weak.id)));
        let instance = graph.instance(self.instance)?;
        assert_eq!(instance.origin, site(3));
        assert_eq!(instance.binding, self.alias);
        assert_eq!(instance.ty, rhs.ty);
        assert_eq!(graph.resolve(weak.argument, work)?.1, Shape::I32);
        assert_eq!(
            graph.resolve(self.integer, work)?,
            graph.resolve(weak.argument, work)?
        );
        assert!(matches!(
            graph.inspect(self.writer, work)?,
            RowExpr::Fixed(_, _)
        ));
        assert_eq!(graph.constraints()[0].origin, site(5));
        Ok(())
    }

    fn stale(&self, graph: &Graph) {
        assert_eq!(graph.initializer(self.alias), Err(Error::InvalidHandle));
        assert_eq!(graph.instance(self.instance), Err(Error::InvalidHandle));
        assert_eq!(
            graph.resolve(self.integer, &mut 10),
            Err(Error::InvalidHandle)
        );
        assert!(matches!(
            graph.inspect(self.writer, &mut 10),
            Err(Error::InvalidHandle)
        ));
    }
}

#[derive(Debug, PartialEq)]
enum Rejection {
    Checking(Error),
    Unsupported(Origin),
}

impl From<Error> for Rejection {
    fn from(error: Error) -> Self {
        Self::Checking(error)
    }
}

#[test]
fn rejected_and_abandoned_admission_restore_shared_state() -> Result<(), Error> {
    let mut graph = Graph::default();
    let weak = prior(&mut graph)?;
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    let denied = refine(&mut tx, weak)?;
    let before = tx.remaining();
    let reason = tx
        .prepare(|g, w| {
            denied.inspect(g, w, weak)?;
            Err::<(), _>(Rejection::Unsupported(
                g.instance(denied.instance)?.origin.clone(),
            ))
        })
        .err()
        .unwrap();
    assert_eq!(reason, Rejection::Unsupported(site(3)));
    assert!(work < before);
    unchanged(&graph, weak);

    let mut tx = graph.begin(&mut work)?;
    let cancelled = refine(&mut tx, weak)?;
    let prepared = tx.prepare(|g, w| cancelled.inspect(g, w, weak))?;
    drop(prepared);
    unchanged(&graph, weak);

    // Reuse every slot. A stale ID must still fail after the next start.
    let mut tx = graph.begin(&mut work)?;
    let active = refine(&mut tx, weak)?;
    let prepared = tx.prepare(|g, w| {
        active.inspect(g, w, weak)?;
        Ok::<_, Error>(active)
    })?;
    TRIAL.set(Some((0, 0)));
    let active = prepared.begin_evaluation();
    assert_eq!(TRIAL.take().unwrap().0, 0);
    denied.stale(&graph);
    cancelled.stale(&graph);
    active.inspect(&graph, &mut work, weak)?;

    // Even if evaluation never publishes a value, a later check must see
    // both refinements. A conflicting trial cannot undo them.
    let mut tx = graph.begin(&mut work)?;
    tx.equal(weak.latent, active.writer, site(7))?;
    let Err(Error::Conflict(proof)) = tx.prepare::<(), Error>(|_, _| unreachable!()) else {
        panic!("invalid graph reached admission")
    };
    assert_eq!(proof.pin().unwrap().origin, site(5));
    assert_eq!(proof.required, site(6));
    assert_eq!(proof.primary, site(7));
    active.inspect(&graph, &mut work, weak)
}

#[test]
fn validation_cost_is_paid_once_even_when_abandoned() -> Result<(), Error> {
    let mut graph = Graph::default();
    let weak = prior(&mut graph)?;
    let mut work = 4096;
    let mut tx = graph.begin(&mut work)?;
    refine(&mut tx, weak)?;
    let before = tx.remaining();
    tx.validate()?;
    assert!(tx.remaining() < before);
    drop(tx);
    let cost = 4096 - work;

    let mut exact = cost;
    let mut tx = graph.begin(&mut exact)?;
    refine(&mut tx, weak)?;
    tx.probe()?;
    assert_eq!(exact, 0);
    unchanged(&graph, weak);

    exact = cost;
    let mut tx = graph.begin(&mut exact)?;
    refine(&mut tx, weak)?;
    drop(tx.prepare(|_, w| {
        assert_eq!(*w, 0);
        Ok::<_, Error>(())
    })?);
    assert_eq!(exact, 0);
    unchanged(&graph, weak);

    exact = cost;
    let mut tx = graph.begin(&mut exact)?;
    refine(&mut tx, weak)?;
    tx.commit()?;
    assert_eq!(exact, 0);
    Ok(())
}

#[test]
fn ignored_error_and_open_declaration_cannot_reach_admission() -> Result<(), Error> {
    let mut graph = Graph::default();
    let weak = prior(&mut graph)?;
    let mut work = 4096;
    for poison in [true, false] {
        let mut tx = graph.begin(&mut work)?;
        let trial = refine(&mut tx, weak)?;
        let expected = if poison {
            let unit = tx.alloc(Shape::Unit)?;
            tx.unify(trial.integer, unit, site(7)).unwrap_err()
        } else {
            let _open = tx.declaration()?;
            Error::InvalidHandle
        };
        assert_eq!(
            tx.prepare::<(), Error>(|_, _| unreachable!()).err(),
            Some(expected)
        );
        unchanged(&graph, weak);
    }
    Ok(())
}

fn attempt(graph: &mut Graph, work: &mut u32, weak: Weak) -> Result<Trial, Error> {
    let mut tx = graph.begin(work)?;
    let trial = refine(&mut tx, weak)?;
    let prepared = tx.prepare(|g, w| {
        trial.inspect(g, w, weak)?;
        // Last fallible reservation belongs to admission.
        let mut slots = Vec::<BindingId>::new();
        slots.try_reserve_exact(1).map_err(|_| Error::Allocation)?;
        Ok::<_, Error>((trial, slots))
    })?;
    let (trial, mut slots) = prepared.begin_evaluation();
    slots.push(trial.alias);
    Ok(trial)
}

#[test]
fn every_allocation_and_work_cutoff_allows_exact_retry() -> Result<(), Error> {
    let mut graph = Graph::default();
    let weak = prior(&mut graph)?;
    let mut work = 4096;
    TRIAL.set(Some((0, 0)));
    let baseline = attempt(&mut graph, &mut work, weak);
    let requests = TRIAL.take().unwrap().0;
    baseline?;
    let cost = 4096 - work;
    println!("preparation and admission: {requests} allocations, {cost} work");
    for (fail, mut budget) in (1..=requests)
        .map(|i| (i, cost))
        .chain((0..cost).map(|n| (0, n)))
    {
        let mut graph = Graph::default();
        let weak = prior(&mut graph)?;
        TRIAL.set(Some((0, fail)));
        let result = attempt(&mut graph, &mut budget, weak);
        TRIAL.take();
        if fail == 0 {
            assert_eq!(result.unwrap_err(), Error::WorkLimit);
            assert_eq!(budget, 0);
        } else {
            assert_eq!(result.unwrap_err(), Error::Allocation);
        }
        unchanged(&graph, weak);
        let mut exact = cost;
        let active = attempt(&mut graph, &mut exact, weak)?;
        assert_eq!(exact, 0);
        active.inspect(&graph, &mut 100, weak)?;
    }
    Ok(())
}
