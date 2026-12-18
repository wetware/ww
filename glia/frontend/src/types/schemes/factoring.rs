//! Choose whole components only after the reference capture and shape walks.
use super::{
    charge, push, table, Error, Graph, Plan, Row, RowExpr, Shape, Store, Transaction, Visit,
};
use crate::types::{MAX_EQUALITIES, MAX_ROWS};

/// Transaction-local counters. Removed counts are direct replay skips, not
/// the transitive expansion of nested uses.
#[derive(Clone, Copy, Debug, Default)]
pub struct SchemeStats {
    /// Charged replay of all frozen plans, including skips and failed uses.
    pub replay_work: u32,
    pub endpoint_attempts: u32,
    pub endpoint_fallbacks: u32,
    pub endpoint_plans: u32,
    pub endpoint_work: u32,
    pub endpoint_declined_work: u32,
    /// Live omission entries. The fixed-size reduction tag replaces the summary ID.
    pub endpoint_bytes: u32,
    pub endpoint_replay: u32,
    pub prefix_attempts: u32,
    pub prefix_fallbacks: u32,
    pub prefix_plans: u32,
    pub prefix_work: u32,
    pub prefix_declined_work: u32,
    /// Live u32 omission entries installed by covering, excluding spare capacity.
    pub prefix_bytes: u32,
    pub summaries: u32,
    /// Maximum number of exposed operands in an installed summary.
    pub summary_interface: u32,
    pub summary_work: u32,
    pub summary_replay: u32,
    pub summary_fallbacks: u32,
    pub uses: u32,
    pub unknowns: u32,
    pub omitted_unknowns: u32,
    pub physical_unions: u32,
    pub empty_left: u32,
    pub empty_right: u32,
    pub identical: u32,
    pub planning: u32,
    /// Initialized type and row visit slots, also counted in scratch.
    pub planning_types: u32,
    pub planning_rows: u32,
    /// Work resolving older type handles and traversing their shapes.
    pub older_work: u32,
    pub guard_attempts: u32,
    pub guard_fallbacks: u32,
    /// All guard charges, including the subset that declined.
    pub guard_work: u32,
    pub guard_declined_work: u32,
    /// Full discovery after a decline, excluding guard and classification.
    pub fallback_work: u32,
    pub classification: u32,
    pub scratch: u32,
    pub removed_rows: u32,
    pub removed_equalities: u32,
}

// Sorted original indices, shared by every use of a plan. At most 18 probes.
#[derive(Clone, Default)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) struct Omissions {
    pub(super) start: u32,
    pub(super) split: u32,
    pub(super) end: u32,
}

impl Omissions {
    pub(super) fn row(&self, store: &Store, index: usize) -> bool {
        store.omitted[self.start as usize..self.split as usize]
            .binary_search(&(index as u32))
            .is_ok()
    }
    pub(super) fn equalities<'a>(&self, store: &'a Store) -> &'a [u32] {
        &store.omitted[self.split as usize..self.end as usize]
    }

    pub(super) fn equality(&self, store: &Store, index: usize) -> bool {
        self.equalities(store)
            .binary_search(&(index as u32))
            .is_ok()
    }
}

impl Plan {
    pub(super) fn retained_rows(&self) -> usize {
        self.rows.len() - (self.omit.split - self.omit.start) as usize
    }
    pub(super) fn retained_equalities(&self) -> usize {
        self.equalities.len() - (self.omit.end - self.omit.split) as usize
    }
}

// Union by size without recursion. Each non-root points into the same local
// table. A component with one fixed set has a certificate: assign that set
// to every unknown. Incompatible certificates mean retain, never reject.
#[derive(Clone, Copy, Default)]
struct Component {
    parent: Option<u32>,
    size: u32,
    exposed: bool,
    constant: Option<u32>,
}

impl Component {
    fn require(&mut self, set: u32) {
        self.exposed |= self.constant.replace(set).is_some_and(|old| old != set);
    }
}

struct Partition {
    first: usize,
    parts: Vec<Component>,
}

impl Partition {
    // At most log2(MAX_ROWS) parent hops, included in the endpoint visit.
    fn root(&self, row: Row) -> usize {
        let mut i = row.index as usize - self.first;
        while let Some(parent) = self.parts[i].parent {
            i = parent as usize;
        }
        i
    }

    fn join(&mut self, graph: &Graph, a: Row, b: Row) {
        let mut left = self.root(a);
        if let Some(set) = graph.rows[b.index as usize].constant() {
            self.parts[left].require(set);
        } else if (b.index as usize) < self.first {
            self.parts[left].exposed = true;
        } else {
            let mut right = self.root(b);
            if left == right {
                return;
            }
            if self.parts[left].size < self.parts[right].size {
                std::mem::swap(&mut left, &mut right);
            }
            let child = self.parts[right];
            self.parts[right].parent = Some(left as u32);
            let root = &mut self.parts[left];
            root.size += child.size;
            root.exposed |= child.exposed;
            if let Some(set) = child.constant {
                root.require(set);
            }
        }
    }

    fn local(&self, graph: &Graph, row: Row) -> bool {
        row.index as usize >= self.first && !graph.rows[row.index as usize].fixed()
    }

    fn removed(&self, graph: &Graph, row: Row) -> bool {
        self.local(graph, row) && !self.parts[self.root(row)].exposed
    }
}

impl Transaction<'_> {
    pub fn row_count(&self) -> usize {
        self.graph.rows.len()
    }

    pub fn scheme_stats(&self) -> SchemeStats {
        self.stats
    }

    pub(super) fn scratch<T: Copy>(&mut self, n: usize, value: T) -> Result<Vec<T>, Error> {
        let entries = table(self.work, n, value)?;
        self.stats.scratch += n as u32;
        Ok(entries)
    }

    pub(super) fn factor(
        &mut self,
        plan: &Plan,
        visits: &[Visit],
        evaluation: Row,
    ) -> Result<Omissions, Error> {
        let first = plan.local_rows.start;
        let mut partition = Partition {
            first,
            parts: self.scratch(
                plan.local_rows.len(),
                Component {
                    size: 1,
                    ..Component::default()
                },
            )?,
        };
        for index in plan.local_rows.clone() {
            self.step()?;
            let row = self.graph.rows[index].handle(index);
            if visits[index] == Visit::Captured || row == evaluation {
                let root = partition.root(row);
                partition.parts[root].exposed = true;
            }
            if self.graph.rows[index].fixed() {
                continue;
            }
            if let RowExpr::Union(a, b, _) = self.inspect(row)? {
                partition.join(self.graph, row, a);
                partition.join(self.graph, row, b);
            }
        }
        for index in plan.types.clone() {
            self.step()?;
            if let Shape::Arrow { latent, .. } = self.graph.schemes.types[index].1 {
                if partition.local(self.graph, latent) {
                    let root = partition.root(latent);
                    partition.parts[root].exposed = true;
                }
            }
        }
        for index in plan.equalities.clone() {
            self.step()?;
            let eq = &self.graph.constraints[index];
            if partition.local(self.graph, eq.left) {
                partition.join(self.graph, eq.left, eq.right);
            } else if partition.local(self.graph, eq.right) {
                partition.join(self.graph, eq.right, eq.left);
            }
        }

        // Nested plans can overlap. Decline the rewrite if its worst-case
        // map would exceed the aggregate representation bound.
        let start = self.graph.schemes.omitted.len();
        if start + plan.rows.len() + plan.equalities.len() > MAX_ROWS + MAX_EQUALITIES {
            return Ok(Omissions::default());
        }
        for index in plan.rows.clone() {
            self.step()?;
            if partition.removed(self.graph, self.graph.schemes.rows[index]) {
                super::push(&mut self.graph.schemes.omitted, index as u32)?;
            }
        }
        let split = self.graph.schemes.omitted.len();
        if split != start {
            for index in plan.equalities.clone() {
                self.step()?;
                let eq = &self.graph.constraints[index];
                if partition.removed(self.graph, eq.left) || partition.removed(self.graph, eq.right)
                {
                    super::push(&mut self.graph.schemes.omitted, index as u32)?;
                }
            }
        }
        Ok(Omissions {
            start: start as u32,
            split: split as u32,
            end: self.graph.schemes.omitted.len() as u32,
        })
    }

    // Prefix and endpoint plans both remove one contiguous range per table.
    pub(super) fn omit_ranges(
        &mut self,
        plan: &mut Plan,
        rows: std::ops::Range<usize>,
        equations: std::ops::Range<usize>,
    ) -> Result<bool, Error> {
        let count = rows.len() + equations.len();
        let omitted = &mut self.graph.schemes.omitted;
        if omitted.len() + count > MAX_ROWS + MAX_EQUALITIES {
            return Ok(false);
        }
        charge(self.work, count)?;
        let start = omitted.len() as u32;
        for i in rows {
            push(omitted, i as u32)?;
        }
        let split = omitted.len() as u32;
        for i in equations {
            push(omitted, i as u32)?;
        }
        plan.omit = Omissions {
            start,
            split,
            end: omitted.len() as u32,
        };
        Ok(true)
    }
}
