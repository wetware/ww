//! Keep the use's own binary result and explicit pin. Remove only entire
//! private, pinned child uses. See doc/glia/schemes.md#pinned-endpoints.
use super::{charge, Error, Graph, InstanceId, Plan, Reduction, Row, Shape, Transaction};

/// One ordered input of a rewritten endpoint. A repeated input occurs twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndpointOperand {
    pub original: Row,
    pub replacement: Row,
    /// Follow this declaration-side use through Graph::correspondence.
    pub child: Option<InstanceId>,
}

/// The original pin remains the last obligation in Correspondence::visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub original: Row,
    pub fresh: Row,
    pub operands: [EndpointOperand; 2],
}

impl Transaction<'_> {
    pub(super) fn try_endpoint(&mut self, plan: &mut Plan, evaluation: Row) -> Result<(), Error> {
        self.stats.endpoint_attempts += 1;
        let before = self.remaining();
        let result = self.reduce_endpoint(plan, evaluation);
        let cost = before - self.remaining();
        self.stats.endpoint_work += cost;
        if result? {
            self.stats.endpoint_plans += 1;
        } else {
            self.stats.endpoint_fallbacks += 1;
            self.stats.endpoint_declined_work += cost;
        }
        Ok(())
    }

    fn reduce_endpoint(&mut self, plan: &mut Plan, evaluation: Row) -> Result<bool, Error> {
        self.step()?;
        let n = plan.nested.len();
        // Exactly the child results, one binary root and one fixed anchor.
        // Every nonconstant must have survived capture discovery as local.
        if !(1..=2).contains(&n)
            || plan.omit.start != plan.omit.end
            || plan.local_rows.len() != n + 2
            || plan.rows.len() != n + 1
            || plan.equalities.len() != n + 1
            || self.row(evaluation)?.constant() != Some(0)
        {
            return Ok(false);
        }
        // Prepay types, equalities, local rows and each use with both leaves.
        charge(
            self.work,
            plan.types.len() + plan.equalities.len() + plan.local_rows.len() + 3 * n,
        )?;
        if !self.graph.pinned_endpoint(plan) {
            return Ok(false);
        }
        // Frozen rows run backwards, equations forwards. Keep the first
        // saved row and the last equation. Never invent a replacement pin.
        let rows = plan.rows.start + 1..plan.rows.end;
        let equations = plan.equalities.start..plan.equalities.end - 1;
        if !self.omit_ranges(plan, rows, equations)? {
            return Ok(false);
        }
        plan.reduction = Reduction::Endpoint;
        self.stats.endpoint_bytes += (2 * n * size_of::<u32>()) as u32;
        Ok(true)
    }
}

impl Graph {
    fn pinned_endpoint(&self, plan: &Plan) -> bool {
        let store = &self.schemes;
        let first = plan.local_rows.start;
        let root = plan.local_rows.end - 2;
        let last = plan.equalities.end - 1;
        let pin = &self.constraints[last];
        let Some(inputs) = self.rows[root].operands() else {
            return false;
        };
        // The last local fixed row is the direct pin seed. Replayed
        // equalities share their existing anchors and cannot create it.
        if self.rows[root].derived()
            || !self.pinned(last)
            || pin.left.index as usize != root
            || pin.right.index as usize != root + 1
            || self.rows[root + 1].constant() != Some(0)
            || inputs
                .iter()
                .any(|&i| i < first && self.rows[i].constant() != Some(0))
        {
            return false;
        }
        let mut exposed = false;
        for i in plan.types.clone() {
            if let Shape::Arrow { latent, .. } = store.types[i].1 {
                if latent != pin.left {
                    return false;
                }
                exposed = true;
            }
        }
        if !exposed {
            return false;
        }

        // Match every local child to a whole, single-row replay and its
        // own pin. Thus no other equality or exported arrow can observe it.
        for (i, id) in plan.nested.clone().enumerate() {
            let usage = &store.uses[id as usize];
            let Some(inner) = store.declaration(usage).ok().and_then(|b| b.plan.as_ref()) else {
                return false;
            };
            let child = first + i;
            let index = plan.equalities.start + i;
            let eq = &self.constraints[index];
            let anchor = eq.right.index as usize;
            let Some(leaves) = self.rows[child].operands() else {
                return false;
            };
            if inner.retained_rows() != 1
                || matches!(inner.reduction, Reduction::Projection(_))
                || self.rows[child].derived() != (inner.reduction == Reduction::Endpoint)
                || !inputs.contains(&child)
                || usage.bases.rows as usize != child
                || usage.equalities != (index..index + 1)
                || !self.pinned(index)
                || eq.left.index as usize != child
                || anchor >= first
                || self.rows[anchor].constant() != Some(0)
                || leaves
                    .iter()
                    .any(|&j| j >= anchor || self.rows[j].constant() != Some(0))
            {
                return false;
            }
        }
        true
    }

    // Reconstruct from the immutable, certified declaration. Both operands
    // of a removed child are fixed empty and older than the outer pin seed.
    pub(super) fn endpoint_leaf(&self, row: Row) -> Row {
        match self.rows[row.index as usize].operands() {
            Some([leaf, _]) => self.rows[leaf].handle(leaf),
            None => row,
        }
    }
}
