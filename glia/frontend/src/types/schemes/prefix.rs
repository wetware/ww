//! A repeated child can supply an independent emptiness proof for each
//! actual. Keep the first complete prefix, including all its original pins.
//! Check the physical replay once at freeze. Never expand nested histories.
use super::{charge, push, Error, Graph, Omissions, Plan, Row, Shape, Transaction, MAX_ROWS};
use crate::types::MAX_EQUALITIES;
use std::ops::Range;

#[derive(Clone, Copy, Default)]
struct Fact {
    empty: bool,
    linked: bool,
}

struct Cut {
    row: usize,
    equality: usize,
}

impl Transaction<'_> {
    pub(super) fn try_cover(&mut self, plan: &mut Plan, evaluation: Row) -> Result<(), Error> {
        self.stats.prefix_attempts += 1;
        let before = self.remaining();
        let result = self.cover(plan, evaluation);
        let cost = before - self.remaining();
        self.stats.prefix_work += cost;
        if result? {
            self.stats.prefix_plans += 1;
        } else {
            self.stats.prefix_fallbacks += 1;
            self.stats.prefix_declined_work += cost;
        }
        Ok(())
    }

    fn cover(&mut self, plan: &mut Plan, evaluation: Row) -> Result<bool, Error> {
        self.step()?;
        // After capture discovery, only local, nonconstant rows appear
        // in plan.rows, once each, in reverse allocation order. Equality
        // of lengths rules out even a single late capture or unused slot.
        if plan.nested.len() < 2
            || plan.omit.start != plan.omit.end
            || plan.rows.len() != plan.local_rows.len()
            || !self.row(evaluation)?.fixed()
            || !self.graph.pinned(plan.equalities.start)
        {
            return Ok(false);
        }
        let store = &self.graph.schemes;
        let first = store.uses[plan.nested.start as usize].bases.rows as usize;
        let actuals = plan.local_rows.start..first;
        if actuals.is_empty() {
            return Ok(false);
        }
        // Prepay the type and block passes, both equation passes and
        // both row passes (descend unions, then verify every fact).
        charge(
            self.work,
            plan.types.len() + plan.nested.len() + 2 * plan.equalities.len() + 2 * plan.rows.len(),
        )?;
        let mut facts = self.scratch(plan.rows.len(), Fact::default())?;
        let Some(cut) = self.graph.covering_prefix(plan, actuals, &mut facts) else {
            return Ok(false);
        };
        // The last physical blocks occupy the FIRST saved row slots.
        // Original declarations, use intervals and join roles stay intact.
        let rows = plan.rows.start..plan.rows.start + (plan.local_rows.end - cut.row);
        let equations = cut.equality..plan.equalities.end;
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
        self.stats.prefix_bytes += count as u32 * size_of::<u32>() as u32;
        Ok(true)
    }
}

impl Graph {
    fn covering_prefix(
        &self,
        plan: &Plan,
        actuals: Range<usize>,
        facts: &mut [Fact],
    ) -> Option<Cut> {
        let local = actuals.start;
        if actuals.clone().any(|i| !self.rows[i].unknown()) {
            return None;
        }
        for &(_, shape) in &self.schemes.types[plan.types.clone()] {
            if let Shape::Arrow { latent, .. } = shape {
                if !actuals.contains(&(latent.index as usize)) {
                    return None;
                }
            }
        }
        let anchor = self.constraints[plan.equalities.start].right;
        if self.rows[anchor.index as usize].constant() != Some(0) {
            return None;
        }
        let children = &self.schemes.uses[plan.nested.start as usize..plan.nested.end as usize];
        let declaration = self
            .schemes
            .binding(children[0].instance.binding)
            .ok()?
            .original;
        let child = self.schemes.binding(declaration).ok()?.plan.as_ref()?;
        let mut row = actuals.end;
        let mut eq = plan.equalities.start;
        let mut missing = actuals.len();
        let mut cut = None;
        for (i, usage) in children.iter().enumerate() {
            let end = row + child.retained_rows();
            let links = usage.equalities.end
                ..children
                    .get(i + 1)
                    .map_or(plan.equalities.end, |u| u.equalities.start);
            if self.schemes.binding(usage.instance.binding).ok()?.original != declaration
                || usage.bases.rows as usize != row
                || end > plan.local_rows.end
                || usage.equalities.start != eq
                || usage.equalities.is_empty()
                || links.is_empty()
            {
                return None;
            }
            let block = row..end;
            let rows = &mut facts[row - local..end - local];
            if !self.pure_block(block.clone(), usage.equalities.clone(), anchor, rows) {
                return None;
            }
            // Every port has a single parent. Two distinct actuals cannot
            // become equal via a child. Several ports may use one actual.
            for j in links.clone() {
                let edge = &self.constraints[j];
                let a = edge.left.index as usize;
                let b = edge.right.index as usize;
                if !actuals.contains(&a)
                    || !block.contains(&b)
                    || !self.rows[b].unknown()
                    || self.pinned(j)
                    || facts[b - local].linked
                {
                    return None;
                }
                facts[b - local].linked = true;
                if !facts[a - local].empty {
                    facts[a - local].empty = true;
                    missing -= 1;
                }
            }
            row = end;
            eq = links.end;
            if missing == 0 && cut.is_none() {
                cut = Some(Cut { row, equality: eq });
            }
        }
        // Validate the entire suffix before installing a single omission.
        cut.filter(|c| row == plan.local_rows.end && c.row < row)
    }

    /// All pins watch one fixed row. Its newest-first watchers enqueue
    /// binary results, so the stack drains the earliest proof first. Never
    /// pin an unknown directly here: enqueueing it would itself settle it.
    fn pure_block(
        &self,
        block: Range<usize>,
        equations: Range<usize>,
        anchor: Row,
        facts: &mut [Fact],
    ) -> bool {
        let first = block.start;
        for j in equations.clone() {
            if self.pinned(j) {
                let edge = &self.constraints[j];
                let root = edge.left.index as usize;
                if edge.right != anchor
                    || !block.contains(&root)
                    || self.rows[root].operands().is_none()
                {
                    return false;
                }
                facts[root - first].empty = true;
            }
        }
        // Every union must lie under a pin. No operand may escape the
        // child. Upward propagation needs both operands already absent,
        // so it cannot carry a caller's exclusion to a different unknown.
        for i in block.clone().rev() {
            if let Some(operands) = self.rows[i].operands() {
                if !facts[i - first].empty || self.rows[i].derived() {
                    return false;
                }
                for operand in operands {
                    if !block.contains(&operand) {
                        return false;
                    }
                    facts[operand - first].empty = true;
                }
            }
        }
        // Internal links run from a fresh earlier actual to a later
        // formal. Require a forest and an independent proof at each link.
        for j in equations {
            if self.pinned(j) {
                continue;
            }
            let edge = &self.constraints[j];
            let a = edge.left.index as usize;
            let b = edge.right.index as usize;
            if !block.contains(&a)
                || !block.contains(&b)
                || a >= b
                || !self.rows[a].unknown()
                || !self.rows[b].unknown()
                || facts[b - first].linked
                || !facts[b - first].empty
            {
                return false;
            }
            facts[b - first].linked = true;
            facts[a - first].empty = true;
        }
        facts.iter().all(|fact| fact.empty)
    }
}
