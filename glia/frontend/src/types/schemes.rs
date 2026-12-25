//! Bounded scheme replay. Types can change after freeze, so snapshot their
//! resolved shapes. Rows and equality records are already immutable.
use super::{
    effects::charge, push, Error, Graph, Judgment, Origin, Planning, ReplayPolicy, Row, RowExpr,
    Shape, Transaction, Ty, MAX_NODES, MAX_ROWS,
};
use std::ops::Range;

mod correspondence;
mod endpoint;
mod factoring;
mod joins;
#[cfg(test)]
mod planning_tests;
mod prefix;
mod projection;
use correspondence::Bases;
pub use correspondence::{Correspondence, Mapping, Obligation, Slot};
pub use endpoint::{Endpoint, EndpointOperand};
use factoring::Omissions;
pub use factoring::SchemeStats;
pub use joins::{Identity, Join, JoinOperand, JoinSource};
pub use projection::Derivation;
use projection::Summary;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BindingId {
    pub(crate) index: u32,
    birth: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstanceId {
    index: u32,
    birth: u32,
}

/// Classification by the checker, before looking at any effect solution.
/// Use `alias` for direct references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Initializer {
    /// Explicit arguments or a function literal.
    Function,
    /// A product whose fields are syntactic values, recursively.
    NonexpansiveProduct,
    /// A map literal whose values are syntactic values, recursively.
    NonexpansiveMap,
    /// A constructor value or a component bound by an irrefutable value pattern.
    NonexpansivePattern,
    PartialApplication,
    Effectful,
    Other,
}

/// Single-use, transaction-local boundary. Close nested declarations first.
#[must_use]
pub struct Declaration {
    birth: u32,
    depth: usize,
    trail: usize,
    joins: u32,
    uses: usize,
    types: usize,
    rows: usize,
    equalities: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    pub id: InstanceId,
    pub binding: BindingId,
    pub origin: Origin,
    pub ty: Ty,
}

/// Owned source links. IDs identify occurrences even after a failed trial.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayEvidence {
    /// For an inclusion, original is the newest contributing premise's
    /// anchor. The inclusion itself is not a written equality.
    pub derivation: Option<Derivation>,
    pub original: Origin,
    pub instance: InstanceId,
    pub usage: Origin,
    pub binding: BindingId,
    pub binding_origin: Origin,
    pub declaration: BindingId,
    pub declaration_origin: Origin,
}

struct Binding {
    joins: Range<u32>,
    id: BindingId,
    origin: Origin,
    original: BindingId,
    alias_of: Option<BindingId>,
    judgment: Judgment,
    plan: Option<Plan>,
}

// Only one rewrite can supply replacement rows. A projected plan owns
// at least one entry in the MAX_ROWS-bounded store of frozen rows.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
enum Reduction {
    None,
    Projection(u16),
    Endpoint,
}

#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct Plan {
    types: Range<usize>,
    rows: Range<usize>,
    equalities: Range<usize>,
    root: Ty,
    nested: Range<u32>,
    omit: Omissions,
    reduction: Reduction,
    // The local slot intervals size the dense substitutions.
    local_types: Range<usize>,
    local_rows: Range<usize>,
}

struct Use {
    bases: Bases,
    instance: Instance,
    equalities: Range<usize>,
}

#[derive(Default)]
pub(super) struct Store {
    bindings: Vec<Binding>,
    uses: Vec<Use>,
    types: Vec<(Ty, Shape)>,
    rows: Vec<Row>,
    omitted: Vec<u32>,
    joins: Vec<Join>,
    summaries: Vec<Summary>,
    derived: Vec<(u32, Derivation)>,
}

#[derive(Clone, Copy)]
pub(super) struct Mark {
    omitted: usize,
    summaries: usize,
    derived: usize,
    joins: usize,
    bindings: usize,
    uses: usize,
    types: usize,
    rows: usize,
}

impl Store {
    pub(super) fn mark(&self) -> Mark {
        Mark {
            omitted: self.omitted.len(),
            summaries: self.summaries.len(),
            derived: self.derived.len(),
            joins: self.joins.len(),
            bindings: self.bindings.len(),
            uses: self.uses.len(),
            types: self.types.len(),
            rows: self.rows.len(),
        }
    }

    pub(super) fn restore(&mut self, mark: Mark) {
        self.bindings.truncate(mark.bindings);
        self.uses.truncate(mark.uses);
        self.omitted.truncate(mark.omitted);
        self.summaries.truncate(mark.summaries);
        self.derived.truncate(mark.derived);
        self.joins.truncate(mark.joins);
        self.types.truncate(mark.types);
        self.rows.truncate(mark.rows);
    }

    fn binding(&self, id: BindingId) -> Result<&Binding, Error> {
        self.bindings
            .get(id.index as usize)
            .filter(|b| b.id == id)
            .ok_or(Error::InvalidHandle)
    }

    // Instantiation only appends. Its intervals are disjoint and ordered,
    // including empty intervals for aliases of weak values. At most 18 probes.
    pub(super) fn replayed(&self, index: u32) -> bool {
        self.usage(index).is_some()
    }

    fn usage(&self, index: u32) -> Option<&Use> {
        let index = index as usize;
        let pos = self.uses.partition_point(|u| u.equalities.end <= index);
        self.uses.get(pos).filter(|u| u.equalities.contains(&index))
    }

    pub(super) fn evidence(&self, index: u32, original: &Origin) -> Option<ReplayEvidence> {
        let usage = self.usage(index)?;
        let instance = &usage.instance;
        let binding = &self.bindings[instance.binding.index as usize];
        let declaration = &self.bindings[binding.original.index as usize];
        Some(ReplayEvidence {
            derivation: self.derivation(index as usize),
            original: original.clone(),
            instance: instance.id,
            usage: instance.origin.clone(),
            binding: binding.id,
            binding_origin: binding.origin.clone(),
            declaration: declaration.id,
            declaration_origin: declaration.origin.clone(),
        })
    }
}

impl Graph {
    /// The initializer was checked once. A use never reruns its evaluation.
    pub fn initializer(
        &self,
        id: BindingId,
    ) -> Result<(Judgment, &Origin, Option<BindingId>), Error> {
        let binding = self.schemes.binding(id)?;
        Ok((binding.judgment, &binding.origin, binding.alias_of))
    }

    /// Terminal declaration for a source binding or alias chain. The binding
    /// table stores the root identity directly when an alias is created.
    pub(crate) fn original(&self, id: BindingId) -> Result<BindingId, Error> {
        Ok(self.schemes.binding(id)?.original)
    }

    pub fn instance(&self, id: InstanceId) -> Result<&Instance, Error> {
        Ok(&self.checked_use(id)?.instance)
    }

    fn checked_use(&self, id: InstanceId) -> Result<&Use, Error> {
        self.schemes
            .uses
            .get(id.index as usize)
            .filter(|u| u.instance.id == id)
            .ok_or(Error::InvalidHandle)
    }
}

// Reserve and debit dense scratch before initialization. All lengths are
// bounded by the type or row table, including on 32-bit guests.
fn table<T: Copy>(work: &mut u32, n: usize, value: T) -> Result<Vec<T>, Error> {
    charge(work, n)?;
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(n)
        .map_err(|_| Error::Allocation)?;
    entries.resize(n, value);
    Ok(entries)
}

#[derive(Clone, Copy, PartialEq)]
enum Visit {
    Unseen,
    Captured,
    Local,
}

impl Transaction<'_> {
    pub(crate) fn binding_count(&self) -> usize {
        self.graph.schemes.bindings.len()
    }

    /// Start before allocating any RHS-local variables. All earlier handles
    /// are exterior, including ambient roots and older equation operands.
    pub fn declaration(&mut self) -> Result<Declaration, Error> {
        self.attempt(|tx| {
            tx.step()?;
            if tx.depth == MAX_NODES {
                return Err(Error::SchemeLimit);
            }
            tx.depth += 1;
            Ok(Declaration {
                birth: tx.birth,
                depth: tx.depth,
                trail: tx.trail.len(),
                joins: tx.graph.schemes.joins.len() as u32,
                uses: tx.graph.schemes.uses.len(),
                types: tx.graph.nodes.len(),
                rows: tx.graph.rows.len(),
                equalities: tx.graph.constraints.len(),
            })
        })
    }

    /// Keep the checked RHS and every obligation, even for an unused binding.
    /// The enclosing commit checks satisfiability before publishing the scheme.
    pub fn freeze(
        &mut self,
        start: Declaration,
        kind: Initializer,
        rhs: Judgment,
        origin: impl Into<Origin>,
    ) -> Result<BindingId, Error> {
        self.attempt(|tx| {
            tx.step()?;
            if start.birth != tx.birth || start.depth != tx.depth {
                return Err(Error::InvalidHandle);
            }
            tx.depth -= 1;
            tx.node(rhs.ty)?;
            tx.row(rhs.evaluation)?;
            let joins = start.joins..tx.graph.schemes.joins.len() as u32;
            let plan = if matches!(
                kind,
                Initializer::Function
                    | Initializer::NonexpansiveProduct
                    | Initializer::NonexpansiveMap
                    | Initializer::NonexpansivePattern
            ) {
                if kind == Initializer::NonexpansiveProduct
                    && !matches!(tx.find(rhs.ty)?.1.shape, Shape::Pair(..))
                {
                    return Err(Error::InvalidHandle);
                }
                if kind == Initializer::NonexpansiveMap
                    && !matches!(tx.find(rhs.ty)?.1.shape, Shape::Map(..))
                {
                    return Err(Error::InvalidHandle);
                }
                Some(tx.plan(&start, rhs)?)
            } else {
                None
            };
            tx.bind(rhs, origin.into(), plan, None, joins)
        })
    }

    /// A direct reference inherits the original plan or shared weak type.
    pub fn alias(
        &mut self,
        target: BindingId,
        origin: impl Into<Origin>,
    ) -> Result<BindingId, Error> {
        self.attempt(|tx| {
            tx.step()?;
            let ty = tx.graph.schemes.binding(target)?.judgment.ty;
            let origin = origin.into();
            let evaluation = tx.concrete([], origin.clone())?;
            tx.bind(
                Judgment { ty, evaluation },
                origin,
                None,
                Some(target),
                0..0,
            )
        })
    }

    fn bind(
        &mut self,
        judgment: Judgment,
        origin: Origin,
        plan: Option<Plan>,
        alias_of: Option<BindingId>,
        joins: Range<u32>,
    ) -> Result<BindingId, Error> {
        let store = &mut self.graph.schemes;
        if store.bindings.len() == MAX_NODES {
            return Err(Error::SchemeLimit);
        }
        let id = BindingId {
            index: store.bindings.len() as u32,
            birth: self.birth,
        };
        let original = match alias_of {
            Some(target) => store.binding(target)?.original,
            None => id,
        };
        push(
            &mut store.bindings,
            Binding {
                joins,
                id,
                origin,
                original,
                alias_of,
                judgment,
                plan,
            },
        )?;
        Ok(id)
    }

    // No earlier handle can reach a local representative or latent row if
    // old parents and shapes stayed intact. See doc/glia/schemes.md#guarded-planning.
    fn can_plan_locally(&mut self, start: &Declaration) -> Result<bool, Error> {
        self.step()?;
        if self.graph.constraints.len() != start.equalities {
            return Ok(false);
        }
        for undo in &self.trail[start.trail..] {
            charge(self.work, 1)?;
            if (undo.child.index as usize) < start.types
                || ((undo.root.index as usize) < start.types && undo.shape == Shape::Variable)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn plan(&mut self, start: &Declaration, rhs: Judgment) -> Result<Plan, Error> {
        let local = if self.planning == Planning::Guarded {
            self.stats.guard_attempts += 1;
            let before = self.remaining();
            let result = self.can_plan_locally(start);
            let cost = before - self.remaining();
            self.stats.guard_work += cost;
            let eligible = result?;
            if !eligible {
                self.stats.guard_fallbacks += 1;
                self.stats.guard_declined_work += cost;
            }
            eligible
        } else {
            false
        };
        let before = self.remaining();
        let result = self.discover(start, rhs, local);
        if !local && self.planning == Planning::Guarded {
            self.stats.fallback_work += before - self.remaining();
        }
        let (mut plan, rows) = result?;
        if self.graph.replay != ReplayPolicy::Full
            && !plan.equalities.is_empty()
            && !plan.rows.is_empty()
        {
            // Classifiers index the complete table by absolute row handle.
            debug_assert_eq!(rows.first, 0);
            let before = self.remaining();
            let result = self.factor(&plan, &rows.slots, rhs.evaluation);
            self.stats.classification += before - self.remaining();
            plan.omit = result?;
            if matches!(
                self.graph.replay,
                ReplayPolicy::Projection | ReplayPolicy::Covering | ReplayPolicy::Endpoints
            ) {
                let before = self.remaining();
                let result = self.project(&mut plan, &rows.slots, rhs.evaluation);
                self.stats.summary_work += before - self.remaining();
                if !result? {
                    self.stats.summary_fallbacks += 1;
                    if self.graph.replay != ReplayPolicy::Projection {
                        let covered = self.try_cover(&mut plan, rhs.evaluation)?;
                        if !covered && self.graph.replay == ReplayPolicy::Endpoints {
                            self.try_endpoint(&mut plan, rhs.evaluation)?;
                        }
                    }
                }
            }
        }
        Ok(plan)
    }

    fn discover(
        &mut self,
        start: &Declaration,
        rhs: Judgment,
        local: bool,
    ) -> Result<(Plan, Visits), Error> {
        let type_base = if local { start.types } else { 0 };
        let row_base = if local { start.rows } else { 0 };
        let mut types = Visits {
            first: type_base,
            slots: self.scratch(self.graph.nodes.len() - type_base, Visit::Unseen)?,
        };
        self.stats.planning_types += types.slots.len() as u32;
        let mut rows = Visits {
            first: row_base,
            slots: self.scratch(self.graph.rows.len() - row_base, Visit::Unseen)?,
        };
        self.stats.planning_rows += rows.slots.len() as u32;
        if !local {
            // Re-resolve every older node *after* RHS checking. A new root may
            // now represent an exterior variable, with entirely new children.
            let before = self.remaining();
            let result = (0..start.types).try_for_each(|index| {
                self.stats.planning += 1;
                let outer = Ty {
                    index: index as u32,
                    birth: self.graph.nodes[index].birth,
                };
                self.walk(outer, Visit::Captured, &mut types, &mut rows)?;
                Ok::<_, Error>(())
            });
            self.stats.older_work += before - self.remaining();
            result?;
            // Old rows reference only old operands. Follow additional
            // captures under refined arrows before marking local roots.
            rows.slots[..start.rows].fill(Visit::Captured);
            self.operands(start.rows, &mut rows, Visit::Captured)?;
        }

        let mark = self.graph.schemes.mark();
        let root = self.walk(rhs.ty, Visit::Local, &mut types, &mut rows)?;
        let equalities = start.equalities..self.graph.constraints.len();
        for index in equalities.clone() {
            self.step()?;
            self.stats.planning += 1;
            let eq = &self.graph.constraints[index];
            for endpoint in [eq.left, eq.right] {
                rows.mark(endpoint.index, Visit::Local);
            }
        }
        self.operands(start.rows, &mut rows, Visit::Local)?;
        let plan = Plan {
            nested: start.uses as u32..self.graph.schemes.uses.len() as u32,
            omit: Omissions::default(),
            reduction: Reduction::None,
            types: mark.types..self.graph.schemes.types.len(),
            rows: mark.rows..self.graph.schemes.rows.len(),
            equalities,
            root,
            local_types: start.types..self.graph.nodes.len(),
            local_rows: start.rows..self.graph.rows.len(),
        };
        Ok((plan, rows))
    }

    // The unifier rejects cycles before returning. Finish each distinct
    // resolved node once, so a shared arrow never expands into a tree.
    fn walk(
        &mut self,
        ty: Ty,
        mode: Visit,
        types: &mut Visits,
        rows: &mut Visits,
    ) -> Result<Ty, Error> {
        let root = self.find(ty)?.0;
        push(&mut self.visits, (root, false))?;
        while let Some((id, exit)) = self.visits.pop() {
            let (id, node) = self.find(id)?;
            self.stats.planning += 1;
            if exit {
                let shape = match node.shape {
                    Shape::Pair(left, right) => {
                        Shape::Pair(self.find(left)?.0, self.find(right)?.0)
                    }
                    Shape::Option(t) => Shape::Option(self.find(t)?.0),
                    Shape::Map(t) => Shape::Map(self.find(t)?.0),
                    Shape::List(t) => Shape::List(self.find(t)?.0),
                    Shape::Arrow {
                        argument,
                        latent,
                        result,
                    } => Shape::Arrow {
                        argument: self.find(argument)?.0,
                        latent,
                        result: self.find(result)?.0,
                    },
                    leaf => leaf,
                };
                let plan = &mut self.graph.schemes.types;
                if plan.len() == MAX_NODES {
                    return Err(Error::SchemeLimit);
                }
                push(plan, (id, shape))?;
                continue;
            }
            if !types.mark(id.index, mode) {
                continue;
            }
            if mode == Visit::Local {
                push(&mut self.visits, (id, true))?;
            }
            match node.shape {
                Shape::Option(t) | Shape::Map(t) | Shape::List(t) => {
                    push(&mut self.visits, (t, false))?
                }
                Shape::Pair(left, right) => {
                    push(&mut self.visits, (right, false))?;
                    push(&mut self.visits, (left, false))?;
                }
                Shape::Arrow {
                    argument,
                    latent,
                    result,
                } => {
                    rows.mark(latent.index, mode);
                    push(&mut self.visits, (result, false))?;
                    push(&mut self.visits, (argument, false))?;
                }
                _ => {}
            }
        }
        Ok(root)
    }

    // Unions point strictly backwards. Descending order discovers the
    // complete closure. Reversing the local list gives a replay order.
    fn operands(&mut self, first: usize, rows: &mut Visits, mode: Visit) -> Result<(), Error> {
        for index in (first..self.graph.rows.len()).rev() {
            self.step()?;
            self.stats.planning += 1;
            if rows.slots[index - rows.first] != mode {
                continue;
            }
            let row = self.graph.rows[index].handle(index);
            match self.inspect(row)? {
                RowExpr::Fixed(..) => continue,
                RowExpr::Union(a, b, _) => {
                    for operand in [a, b] {
                        rows.mark(operand.index, mode);
                    }
                }
                RowExpr::Unknown => {}
            }
            if mode == Visit::Local {
                let plan = &mut self.graph.schemes.rows;
                if plan.len() == MAX_ROWS {
                    return Err(Error::SchemeLimit);
                }
                push(plan, row)?;
            }
        }
        Ok(())
    }

    pub(crate) fn instance_binding(&self, id: InstanceId) -> Result<BindingId, Error> {
        Ok(self.graph.instance(id)?.binding)
    }

    pub fn instantiate(
        &mut self,
        binding: BindingId,
        origin: impl Into<Origin>,
    ) -> Result<Instance, Error> {
        self.attempt(|tx| {
            tx.step()?;
            let store = &tx.graph.schemes;
            if store.uses.len() == MAX_NODES {
                return Err(Error::SchemeLimit);
            }
            let id = InstanceId {
                index: store.uses.len() as u32,
                birth: tx.birth,
            };
            let original = store.binding(store.binding(binding)?.original)?;
            let eq = tx.graph.constraints.len();
            let bases = Bases::new(tx.graph);
            let ty = match original.plan.clone() {
                Some(plan) => {
                    let before = tx.remaining();
                    let result = tx.replay(&plan, bases, id);
                    tx.stats.replay_work += before - tx.remaining();
                    match plan.reduction {
                        Reduction::Projection(_) => {
                            tx.stats.summary_replay += before - tx.remaining()
                        }
                        Reduction::Endpoint => tx.stats.endpoint_replay += before - tx.remaining(),
                        Reduction::None => {}
                    }
                    result?
                }
                None => original.judgment.ty,
            };
            let instance = Instance {
                id,
                binding,
                origin: origin.into(),
                ty,
            };
            push(
                &mut tx.graph.schemes.uses,
                Use {
                    bases,
                    instance: instance.clone(),
                    equalities: eq..tx.graph.constraints.len(),
                },
            )?;
            tx.stats.uses += 1;
            Ok(instance)
        })
    }

    fn replay(&mut self, plan: &Plan, bases: Bases, id: InstanceId) -> Result<Ty, Error> {
        let start = self.graph.constraints.len();
        let mut rows = self.scratch(plan.local_rows.len(), None)?;
        let mut types = self.scratch(plan.local_types.len(), None)?;
        for index in plan.rows.clone().rev() {
            if plan.omit.row(&self.graph.schemes, index) {
                self.step()?;
                self.stats.removed_rows += 1;
                let original = self.graph.schemes.rows[index];
                self.stats.omitted_unknowns += u32::from(self.row(original)?.unknown());
                continue;
            }
            let row = self.graph.schemes.rows[index];
            let fresh = match self.inspect(row)? {
                RowExpr::Unknown => self.unknown()?,
                RowExpr::Union(a, b, origin) => {
                    let origin = origin.clone();
                    if plan.reduction == Reduction::Endpoint {
                        charge(self.work, 2)?;
                        let [a, b] = [a, b].map(|r| self.graph.endpoint_leaf(r));
                        self.binary(a, b, origin, true)?
                    } else {
                        self.binary(
                            mapped(&rows, plan.local_rows.start, a.index, a),
                            mapped(&rows, plan.local_rows.start, b.index, b),
                            origin,
                            self.row(row)?.derived(),
                        )?
                    }
                }
                RowExpr::Fixed(..) => unreachable!("fixed rows are shared"),
            };
            rows[row.index as usize - plan.local_rows.start] = Some(fresh);
        }
        let row = |r: Row| mapped(&rows, plan.local_rows.start, r.index, r);
        for index in plan.equalities.clone() {
            if plan.omit.equality(&self.graph.schemes, index) {
                self.step()?;
                self.stats.removed_equalities += 1;
                continue;
            }
            let eq = &self.graph.constraints[index];
            let derived = self.graph.schemes.derivation(index);
            self.record_equality(
                row(eq.left),
                row(eq.right),
                eq.origin.clone(),
                self.graph.pinned(index),
            )?;
            if let Some(proof) = derived {
                self.save_derivation(proof)?;
            }
        }
        if let Some(summary) = self.graph.schemes.summary(plan).copied() {
            self.emit_summary(plan, id, summary, row)?;
        }
        for index in plan.types.clone() {
            let (id, shape) = self.graph.schemes.types[index];
            let ty = |t: Ty| mapped(&types, plan.local_types.start, t.index, t);
            let fresh = self.alloc(match shape {
                Shape::Pair(left, right) => Shape::Pair(ty(left), ty(right)),
                Shape::Option(t) => Shape::Option(ty(t)),
                Shape::Map(t) => Shape::Map(ty(t)),
                Shape::List(t) => Shape::List(ty(t)),
                Shape::Arrow {
                    argument,
                    latent,
                    result,
                } => Shape::Arrow {
                    argument: ty(argument),
                    latent: row(latent),
                    result: ty(result),
                },
                leaf => leaf,
            })?;
            types[id.index as usize - plan.local_types.start] = Some(fresh);
        }
        // Only retained entries advance a physical allocation ordinal.
        if !bases.complete(self.graph, plan)
            || self.graph.constraints.len() - start != self.graph.schemes.emitted(plan)
        {
            return Err(Error::InvalidHandle);
        }
        #[cfg(test)]
        bases.check_substitutions(self, plan, &types, &rows);
        Ok(mapped(
            &types,
            plan.local_types.start,
            plan.root.index,
            plan.root,
        ))
    }
}

// Handles below first are implicitly captured. Only the scratch index
// is relative. Frozen plans and substitution intervals stay absolute.
struct Visits {
    first: usize,
    slots: Vec<Visit>,
}

impl Visits {
    fn mark(&mut self, index: u32, mode: Visit) -> bool {
        let Some(offset) = (index as usize).checked_sub(self.first) else {
            return false;
        };
        let slot = &mut self.slots[offset];
        if *slot != Visit::Unseen {
            return false;
        }
        *slot = mode;
        true
    }
}

// Only fresh slots have entries. Older handles, late captures and fixed
// sets retain their identities. The plan visits children before parents.
fn mapped<T: Copy>(map: &[Option<T>], first: usize, index: u32, original: T) -> T {
    (index as usize)
        .checked_sub(first)
        .and_then(|i| map[i])
        .unwrap_or(original)
}
