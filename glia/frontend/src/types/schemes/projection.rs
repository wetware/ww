//! Exact existential projection of a small, unpinned declaration.
//! An inclusion P ⊆ Q is the implication absent(Q) => absent(P).
//! Keep the actual premises used for each implication, not a sample site.
use super::{
    charge, push, Error, Graph, InstanceId, Omissions, Plan, Row, RowExpr, Shape, Store,
    Transaction, Visit, MAX_ROWS,
};
use crate::types::MAX_EQUALITIES;

const LOCAL: usize = 24;
const PORTS: usize = 3;
const EQUATIONS: usize = u16::BITS as usize;
const RULES: usize = 2;

/// The use at which projection first introduced an inclusion. Bit i names
/// equality ordinal i of that declaration. Follow nested projections at
/// those ordinals for their own proofs. IDs remain descriptive on rollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Derivation {
    pub instance: InstanceId,
    /// Zero-based index in this instance's projections, even for equal support.
    pub inclusion: u8,
    pub premises: u16,
}

#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct Inclusion {
    target: u8,
    absent: u8,
    premises: u16,
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) struct Summary {
    ports: [Row; PORTS],
    rules: [Inclusion; RULES],
    count: u8,
    pub(super) unions: u8,
}

impl Graph {
    /// Index into constraints(). A derived equality's origin is a premise
    /// anchor. The source program did not write the inclusion.
    pub fn derivation(&self, index: usize) -> Option<Derivation> {
        self.schemes.derivation(index)
    }
}

impl Store {
    pub(super) fn derivation(&self, index: usize) -> Option<Derivation> {
        let i = self
            .derived
            .binary_search_by_key(&u32::try_from(index).ok()?, |&(k, _)| k)
            .ok()?;
        Some(self.derived[i].1)
    }

    pub(super) fn summary(&self, plan: &Plan) -> Option<&Summary> {
        match plan.reduction {
            super::Reduction::Projection(index) => Some(&self.summaries[index as usize]),
            _ => None,
        }
    }

    pub(super) fn emitted(&self, plan: &Plan) -> usize {
        plan.retained_equalities() + self.summary(plan).map_or(0, |s| s.count as usize)
    }
}

// One edge represents z = x ∪ y. An equation z = x uses y = x.
// Zero support denotes a union definition, retained in the original DAG.
#[derive(Clone, Copy, Default)]
struct Edge {
    z: usize,
    x: usize,
    y: usize,
    support: u16,
}

struct Block {
    ports: [Option<Row>; PORTS],
    size: usize,
    first: usize,
    edges: [Edge; LOCAL + EQUATIONS],
    len: usize,
}

impl Block {
    fn expose(&mut self, r: Row) -> Option<usize> {
        if let Some(i) = self.ports.iter().position(|&p| p == Some(r)) {
            return Some(i);
        }
        *self.ports.get_mut(self.size)? = Some(r);
        self.size += 1;
        Some(self.size - 1)
    }

    // Captured expressions are opaque shared operands. Local public
    // unknowns keep their own slots. All other locals are existential.
    fn slot(&mut self, graph: &Graph, visits: &[Visit], row: Row) -> Option<usize> {
        let i = row.index as usize;
        if visits[i] == Visit::Local && !graph.rows[i].fixed() {
            Some(i - self.first)
        } else {
            Some(LOCAL + self.expose(row)?)
        }
    }

    fn edge(
        &mut self,
        graph: &Graph,
        visits: &[Visit],
        rows: [Row; 3],
        support: u16,
    ) -> Option<()> {
        let [z, x, y] = rows.map(|row| self.slot(graph, visits, row));
        self.edges[self.len] = Edge {
            z: z?,
            x: x?,
            y: y?,
            support,
        };
        self.len += 1;
        Some(())
    }

    fn close(
        &self,
        work: &mut u32,
        slots: &[usize],
        seed: u8,
    ) -> Result<[Option<u16>; LOCAL + PORTS], Error> {
        let mut absent = [None; LOCAL + PORTS];
        for (i, &slot) in slots.iter().enumerate() {
            if seed & (1 << i) != 0 {
                absent[slot] = Some(0);
            }
        }
        // Every changing pass proves at least one new absence. Each proof
        // depends only on earlier facts, so cycles need no recursive walk.
        loop {
            charge(work, self.len)?;
            let mut changed = false;
            for &Edge { z, x, y, support } in &self.edges[..self.len] {
                if let Some(reason) = absent[z] {
                    for i in [x, y] {
                        if absent[i].is_none() {
                            absent[i] = Some(reason | support);
                            changed = true;
                        }
                    }
                } else if let (Some(a), Some(b)) = (absent[x], absent[y]) {
                    absent[z] = Some(a | b | support);
                    changed = true;
                }
            }
            if !changed {
                return Ok(absent);
            }
        }
    }

    fn project(
        &mut self,
        graph: &Graph,
        visits: &[Visit],
        work: &mut u32,
        scratch: &mut u32,
    ) -> Result<Option<Summary>, Error> {
        if self.size < 2 {
            return Ok(None);
        }
        let ports = self.ports.map(|p| p.unwrap_or(self.ports[0].unwrap()));
        let slots = ports.map(|r| self.slot(graph, visits, r).unwrap());
        let mut result = Summary {
            ports,
            rules: [Inclusion::default(); RULES],
            count: 0,
            unions: 0,
        };
        // Empty and full seeds cannot force an additional port. Proper
        // subsets come first, so a smaller premise subsumes its supersets.
        for seed in 1u8..(1 << self.size) - 1 {
            charge(work, LOCAL + PORTS + self.size)?;
            *scratch += (LOCAL + PORTS) as u32;
            let absent = self.close(work, &slots[..self.size], seed)?;
            for (i, &slot) in slots[..self.size].iter().enumerate() {
                let Some(premises) = absent[slot] else {
                    continue;
                };
                let target = i as u8;
                if seed & (1 << i) != 0
                    || result.rules[..result.count as usize]
                        .iter()
                        .any(|r| r.target == target && r.absent & seed == r.absent)
                {
                    continue;
                }
                if result.count as usize == RULES || premises == 0 {
                    return Ok(None);
                }
                result.rules[result.count as usize] = Inclusion {
                    target,
                    absent: seed,
                    premises,
                };
                result.count += 1;
                result.unions += seed.count_ones() as u8;
            }
        }
        Ok((result.count != 0).then_some(result))
    }
}

impl Transaction<'_> {
    /// Index relative to this transaction's constraints() slice.
    pub fn derivation(&self, index: usize) -> Option<Derivation> {
        self.graph.derivation(self.equalities.checked_add(index)?)
    }

    /// True for generated inclusion unions and rebuilt pinned endpoints.
    /// Inspect the source operands through the corresponding declaration.
    pub fn derived_union(&mut self, row: Row) -> Result<bool, Error> {
        self.attempt(|tx| {
            tx.step()?;
            Ok(tx.row(row)?.derived())
        })
    }

    pub(super) fn project(
        &mut self,
        plan: &mut Plan,
        visits: &[Visit],
        evaluation: Row,
    ) -> Result<bool, Error> {
        self.step()?;
        let first = plan.local_rows.start;
        let start = self.graph.schemes.omitted.len();
        if plan.local_rows.len() > LOCAL
            || plan.equalities.len() > EQUATIONS
            || plan.types.len() > LOCAL
            || plan.retained_rows() != plan.rows.len()
            || start + plan.rows.len() + plan.equalities.len() > MAX_ROWS + MAX_EQUALITIES
            || !self.row(evaluation)?.fixed()
        {
            return Ok(false);
        }
        charge(
            self.work,
            LOCAL + EQUATIONS + plan.types.len() + plan.equalities.len(),
        )?;
        if plan.equalities.clone().any(|i| self.graph.pinned(i)) {
            return Ok(false);
        }
        self.stats.scratch += (LOCAL + EQUATIONS) as u32;
        let mut block = Block {
            first,
            ports: [None; PORTS],
            size: 0,
            edges: [Edge::default(); LOCAL + EQUATIONS],
            len: 0,
        };
        let mut public = 0u32;
        for i in plan.types.clone() {
            if let Shape::Arrow { latent, .. } = self.graph.schemes.types[i].1 {
                let index = latent.index as usize;
                if visits[index] == Visit::Local && !self.row(latent)?.fixed() {
                    if !self.row(latent)?.unknown() || block.expose(latent).is_none() {
                        return Ok(false);
                    }
                    public |= 1 << (index - first);
                }
            }
        }
        let keep = |row: Row| public & (1 << (row.index as usize - first)) != 0;
        let mut hidden = false;
        for i in plan.rows.clone() {
            let r = self.graph.schemes.rows[i];
            match self.inspect(r)? {
                RowExpr::Difference(..) => return Ok(false),
                RowExpr::Unknown => hidden |= !keep(r),
                RowExpr::Union(a, b, _) => {
                    if block.edge(self.graph, visits, [r, a, b], 0).is_none() {
                        return Ok(false);
                    }
                }
                RowExpr::Fixed(..) => unreachable!(),
            }
        }
        if !hidden {
            return Ok(false);
        }
        for (i, index) in plan.equalities.clone().enumerate() {
            let eq = &self.graph.constraints[index];
            if block
                .edge(self.graph, visits, [eq.left, eq.right, eq.right], 1 << i)
                .is_none()
            {
                return Ok(false);
            }
        }
        let Some(summary) =
            block.project(self.graph, visits, self.work, &mut self.stats.scratch)?
        else {
            return Ok(false);
        };
        // Do not exchange an unknown for a larger graph.
        if summary.count as usize > plan.equalities.len()
            || summary.unions as usize + public.count_ones() as usize > plan.rows.len()
        {
            return Ok(false);
        }
        charge(self.work, plan.rows.len() + plan.equalities.len() + 1)?;
        let store = &mut self.graph.schemes;
        for i in plan.rows.clone() {
            if !keep(store.rows[i]) {
                push(&mut store.omitted, i as u32)?;
            }
        }
        let split = store.omitted.len() as u32;
        for i in plan.equalities.clone() {
            push(&mut store.omitted, i as u32)?;
        }
        plan.omit = Omissions {
            start: start as u32,
            split,
            end: store.omitted.len() as u32,
        };
        const { assert!(MAX_ROWS <= u16::MAX as usize + 1) };
        let index = u16::try_from(store.summaries.len()).map_err(|_| Error::SchemeLimit)?;
        push(&mut store.summaries, summary)?;
        plan.reduction = super::Reduction::Projection(index);
        self.stats.summaries += 1;
        self.stats.summary_interface = self.stats.summary_interface.max(block.size as u32);
        Ok(true)
    }

    pub(super) fn save_derivation(&mut self, proof: Derivation) -> Result<(), Error> {
        self.step()?;
        let index = self.graph.constraints.len() - 1;
        push(&mut self.graph.schemes.derived, (index as u32, proof))
    }

    pub(super) fn emit_summary(
        &mut self,
        plan: &Plan,
        instance: InstanceId,
        summary: Summary,
        map: impl Fn(Row) -> Row,
    ) -> Result<(), Error> {
        let ports = summary.ports.map(map);
        for (i, rule) in summary.rules[..summary.count as usize].iter().enumerate() {
            let last = EQUATIONS - 1 - rule.premises.leading_zeros() as usize;
            let anchor = self.graph.constraints[plan.equalities.start + last]
                .origin
                .clone();
            let mut rhs = ports[rule.absent.trailing_zeros() as usize];
            if rule.absent.count_ones() == 2 {
                let other = ports[(u8::BITS - 1 - rule.absent.leading_zeros()) as usize];
                rhs = self.binary(rhs, other, anchor.clone(), true)?;
            }
            let lhs = self.binary(ports[rule.target as usize], rhs, anchor.clone(), true)?;
            self.record_equality(lhs, rhs, anchor, false)?;
            self.save_derivation(Derivation {
                instance,
                inclusion: i as u8,
                premises: rule.premises,
            })?;
        }
        Ok(())
    }
}
