//! Bounded scheme replay. Types can change after freeze, so snapshot their
//! resolved shapes. Rows and equality records are already immutable.
use super::{
    effects::charge, push, Error, Graph, Judgment, Origin, Planning, ReplayPolicy, Requirement,
    Row, RowExpr, Shape, Transaction, Ty, MAX_NODES, MAX_ROWS,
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

#[derive(Hash, Clone, Copy, Debug, PartialEq, Eq)]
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
    /// A map literal whose keys and values are nonexpansive.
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
    /// Created before the target binding had a replay plan. A recursive
    /// self or sibling use remains monomorphic after the group is generalized.
    monomorphic: bool,
}

#[derive(Default)]
pub(super) struct Store {
    bindings: Vec<Binding>,
    uses: Vec<Use>,
    types: Vec<(Ty, Shape)>,
    requirement: Vec<Requirement>,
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
        self.requirement.truncate(mark.types);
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

/// Reusable bounded traversal over exported schemes. Each resolved type or row
/// node is visited once per export using generation stamps; allocation is
/// fallible and charged once, matching the planning traversal pattern.
pub(crate) struct SchemeTraversal {
    type_marks: Vec<u32>,
    row_marks: Vec<u32>,
    stamp: u32,
    types: Vec<Ty>,
    rows: Vec<Row>,
}

impl SchemeTraversal {
    pub(crate) fn new(graph: &Graph, work: &mut u32) -> Result<Self, Error> {
        Ok(Self {
            type_marks: table(work, graph.type_table_len(), 0u32)?,
            row_marks: table(work, graph.row_table_len(), 0u32)?,
            stamp: 0,
            types: Vec::new(),
            rows: Vec::new(),
        })
    }

    /// Reject private nominal types and shared unresolved variables or
    /// effect rows that cannot be copied into independent consumer graphs.
    pub(crate) fn invalid_export(
        &mut self,
        graph: &Graph,
        id: BindingId,
        work: &mut u32,
        mut visible: impl FnMut(super::DeclarationId, &mut u32) -> Result<bool, Error>,
    ) -> Result<bool, Error> {
        self.stamp = self.stamp.wrapping_add(2);
        if self.stamp == 0 {
            self.type_marks.fill(0);
            self.row_marks.fill(0);
            self.stamp = 2;
        }
        let stamp = self.stamp;
        let binding = graph.schemes.binding(id)?;
        let original = graph.schemes.binding(binding.original)?;
        let judgment = original.judgment;
        // The allocation interval includes captured roots after unification.
        // Only slots actually copied by the frozen plan are quantified.
        // Odd stamps denote quantified slots, even stamps denote visits.
        if let Some(plan) = &original.plan {
            charge(work, plan.types.len())?;
            for &(id, shape) in &graph.schemes.types[plan.types.clone()] {
                if shape == Shape::Variable {
                    self.type_marks[id.index as usize] = stamp - 1;
                }
            }
            charge(work, plan.rows.len())?;
            for row in &graph.schemes.rows[plan.rows.clone()] {
                self.row_marks[row.index as usize] = stamp - 1;
            }
        }
        self.types.clear();
        self.rows.clear();
        push(&mut self.types, judgment.ty)?;
        push(&mut self.rows, judgment.evaluation)?;
        while !self.types.is_empty() || !self.rows.is_empty() {
            if let Some(ty) = self.types.pop() {
                let (root, shape) = graph.resolve(ty, work)?;
                let slot = &mut self.type_marks[root.index as usize];
                if *slot == stamp {
                    continue;
                }
                let quantified = *slot == stamp - 1;
                *slot = stamp;
                match shape {
                    Shape::Variable => {
                        if !quantified {
                            return Ok(true);
                        }
                    }
                    Shape::Option(inner) | Shape::List(inner) => {
                        push(&mut self.types, inner)?;
                    }
                    Shape::Map(left, right) | Shape::Pair(left, right) => {
                        push(&mut self.types, left)?;
                        push(&mut self.types, right)?;
                    }
                    Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
                        if let Shape::Nominal { declaration, .. } = shape {
                            if !visible(declaration, work)? {
                                return Ok(true);
                            }
                        }
                        let slice = graph.args(arguments)?;
                        charge(work, slice.len())?;
                        for &argument in slice {
                            push(&mut self.types, argument)?;
                        }
                    }
                    Shape::Arrow {
                        argument,
                        latent,
                        result,
                    } => {
                        push(&mut self.types, argument)?;
                        push(&mut self.types, result)?;
                        push(&mut self.rows, latent)?;
                    }
                    Shape::Unit
                    | Shape::Integer(_)
                    | Shape::Bool
                    | Shape::String
                    | Shape::Bytes => {}
                }
                continue;
            }
            let row = self.rows.pop().expect("row pending when type stack empty");
            let slot = &mut self.row_marks[row.index as usize];
            if *slot == stamp {
                continue;
            }
            let quantified = *slot == stamp - 1;
            *slot = stamp;
            match graph.inspect(row, work)? {
                RowExpr::Unknown => {
                    if !quantified {
                        return Ok(true);
                    }
                }
                RowExpr::Fixed(..) => {}
                RowExpr::Union(left, right, _) | RowExpr::Difference(left, right, _) => {
                    push(&mut self.rows, left)?;
                    push(&mut self.rows, right)?;
                }
            }
        }
        Ok(false)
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
                    && !matches!(tx.find(rhs.ty)?.1.shape, Shape::Pair(..) | Shape::Tuple(_))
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

    /// Reserve a monomorphic recursive binding before its body is checked.
    /// The binding keeps this identity and is completed by `freeze_group`.
    pub(crate) fn declare_recursive(
        &mut self,
        ty: Ty,
        evaluation: Row,
        origin: impl Into<Origin>,
    ) -> Result<BindingId, Error> {
        self.attempt(|tx| {
            tx.step()?;
            tx.node(ty)?;
            tx.row(evaluation)?;
            tx.bind(Judgment { ty, evaluation }, origin.into(), None, None, 0..0)
        })
    }

    fn capture_outer_types(
        &mut self,
        count: usize,
        types: &mut Visits,
        rows: &mut Visits,
    ) -> Result<(), Error> {
        // Re-resolve every older node *after* RHS checking. A new root may
        // now represent an exterior variable, with entirely new children.
        let before = self.remaining();
        let result = (0..count).try_for_each(|index| {
            self.stats.planning += 1;
            let outer = Ty {
                index: index as u32,
                birth: self.graph.nodes[index].birth,
            };
            self.walk(outer, Visit::Captured, types, rows)?;
            Ok::<_, Error>(())
        });
        self.stats.older_work += before - self.remaining();
        result
    }

    // Outer and parameter rows stay symbolic even if arrow unification equates
    // them with a recursive call. Reuse capture discovery so nested arrows
    // and shared products follow exactly the ordinary scheme traversal.
    pub(super) fn recursive_inputs(
        &mut self,
        outer_types: usize,
        first_equality: usize,
        parameters: impl Iterator<Item = Ty>,
    ) -> Result<impl Fn(Row) -> bool, Error> {
        let mut types = Visits {
            first: 0,
            slots: self.scratch(self.graph.nodes.len(), Visit::Unseen)?,
        };
        let mut rows = Visits {
            first: 0,
            slots: self.scratch(self.graph.rows.len(), Visit::Unseen)?,
        };
        self.capture_outer_types(outer_types, &mut types, &mut rows)?;
        for ty in parameters {
            self.walk(ty, Visit::Captured, &mut types, &mut rows)?;
        }
        self.operands(0, &mut rows, Visit::Captured)?;
        // A replayed higher-order function can give a callback a fresh
        // latent row. Follow equalities in both directions before replacing
        // recursive aliases. An input equal to a union does not identify
        // the union's individual operands.
        let edges = self.constraints().len() - first_equality;
        loop {
            self.charge(edges)?;
            let mut changed = false;
            for edge in &self.constraints()[first_equality..] {
                for (a, b) in [(edge.left, edge.right), (edge.right, edge.left)] {
                    if rows.slots[a.index as usize] == Visit::Captured && self.row(b)?.unknown() {
                        changed |= rows.mark(b.index, Visit::Captured);
                    }
                }
            }
            if !changed {
                break;
            }
        }
        Ok(move |row: Row| rows.slots[row.index as usize] == Visit::Captured)
    }

    /// Complete one recursive group against a shared declaration boundary.
    /// Every member retains its reserved identity and receives its own frozen
    /// plan from the same group-local type and row variables.
    pub(crate) fn freeze_group(
        &mut self,
        start: Declaration,
        entries: impl IntoIterator<Item = (BindingId, Initializer, Judgment, Origin)>,
    ) -> Result<(), Error> {
        self.attempt(|tx| {
            tx.step()?;
            if start.birth != tx.birth || start.depth != tx.depth {
                return Err(Error::InvalidHandle);
            }
            tx.depth -= 1;
            for (id, kind, rhs, origin) in entries {
                if !matches!(kind, Initializer::Function) {
                    return Err(Error::InvalidHandle);
                }
                tx.node(rhs.ty)?;
                tx.row(rhs.evaluation)?;
                let joins = start.joins..tx.graph.schemes.joins.len() as u32;
                let plan = tx.plan(&start, rhs)?;
                let binding = tx
                    .graph
                    .schemes
                    .bindings
                    .get_mut(id.index as usize)
                    .filter(|binding| binding.id == id)
                    .ok_or(Error::InvalidHandle)?;
                if binding.alias_of.is_some() || binding.original != id {
                    return Err(Error::InvalidHandle);
                }
                binding.joins = joins;
                binding.judgment = rhs;
                binding.origin = origin;
                binding.plan = Some(plan);
            }
            Ok(())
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
        // A pending constraint can apply to a quantified component. Freeze
        // only after the checker has applied the site's visibility policy.
        if !self.pending.is_empty() {
            return Err(Error::InvalidHandle);
        }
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
        let (mut plan, rows, has_difference) = result?;
        // The reduction proofs assume positive unions. Replay differences
        // verbatim until each classifier can prove preservation.
        if has_difference {
            return Ok(plan);
        }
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
    ) -> Result<(Plan, Visits, bool), Error> {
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
            self.capture_outer_types(start.types, &mut types, &mut rows)?;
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
        let has_difference = self.operands(start.rows, &mut rows, Visit::Local)?;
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
        Ok((plan, rows, has_difference))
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
                let requirement = node.requirement;
                let shape = match node.shape {
                    Shape::Pair(left, right) => {
                        Shape::Pair(self.find(left)?.0, self.find(right)?.0)
                    }
                    Shape::Option(t) => Shape::Option(self.find(t)?.0),
                    Shape::Map(key, value) => Shape::Map(self.find(key)?.0, self.find(value)?.0),
                    Shape::List(t) => Shape::List(self.find(t)?.0),
                    Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => node
                        .shape
                        .with_arguments(self.snapshot_arguments(arguments)?)?,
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
                push(&mut self.graph.schemes.requirement, requirement)?;
                continue;
            }
            if !types.mark(id.index, mode) {
                continue;
            }
            if mode == Visit::Local {
                push(&mut self.visits, (id, true))?;
            }
            match node.shape {
                Shape::Option(t) | Shape::List(t) => push(&mut self.visits, (t, false))?,
                Shape::Map(left, right) | Shape::Pair(left, right) => {
                    push(&mut self.visits, (right, false))?;
                    push(&mut self.visits, (left, false))?;
                }
                Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
                    let args = self.graph.args(arguments)?;
                    charge(self.work, args.len())?;
                    for &child in args.iter().rev() {
                        push(&mut self.visits, (child, false))?;
                    }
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
    fn operands(&mut self, first: usize, rows: &mut Visits, mode: Visit) -> Result<bool, Error> {
        let mut has_difference = false;
        for index in (first..self.graph.rows.len()).rev() {
            self.step()?;
            self.stats.planning += 1;
            if rows.slots[index - rows.first] != mode {
                continue;
            }
            let row = self.graph.rows[index].handle(index);
            match self.inspect(row)? {
                RowExpr::Fixed(..) => continue,
                RowExpr::Difference(input, handled, _) => {
                    has_difference = true;
                    rows.mark(input.index, mode);
                    rows.mark(handled.index, mode);
                }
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
        Ok(has_difference)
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
            let monomorphic = original.plan.is_none();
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
                    monomorphic,
                },
            )?;
            tx.stats.uses += 1;
            Ok(instance)
        })
    }

    fn snapshot_arguments(
        &mut self,
        arguments: super::ArgumentSetId,
    ) -> Result<super::ArgumentSetId, Error> {
        let args = self.graph.args(arguments)?;
        charge(self.work, args.len())?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(args.len())
            .map_err(|_| Error::Allocation)?;
        for &argument in args {
            roots.push(self.graph.find(argument, self.work)?.0);
        }
        if roots == args {
            return Ok(arguments);
        }
        self.push_arguments(&roots)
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
                RowExpr::Difference(input, handled, site) => {
                    let site = site.clone();
                    self.discharge(
                        mapped(&rows, plan.local_rows.start, input.index, input),
                        handled,
                        site,
                    )?
                }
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
            let requirement = self.graph.schemes.requirement[index];
            let ty = |t: Ty| mapped(&types, plan.local_types.start, t.index, t);
            let fresh = match shape {
                Shape::Pair(left, right) => Shape::Pair(ty(left), ty(right)),
                Shape::Option(t) => Shape::Option(ty(t)),
                Shape::Map(key, value) => Shape::Map(ty(key), ty(value)),
                Shape::List(t) => Shape::List(ty(t)),
                Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
                    let args = self.graph.args(arguments)?;
                    charge(self.work, args.len())?;
                    let mut mapped = Vec::new();
                    mapped
                        .try_reserve_exact(args.len())
                        .map_err(|_| Error::Allocation)?;
                    mapped.extend(args.iter().copied().map(ty));
                    shape.with_arguments(self.push_arguments(&mapped)?)?
                }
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
            };
            let fresh = self.alloc_validated(fresh)?;
            self.graph.nodes[fresh.index as usize].requirement = requirement;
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

/// Bounded structural transfer of validated module-interface schemes into a
/// consumer analysis. Each module link shares one captured/weak mapping across
/// its exports and copies transitive shared equalities once; local generalized
/// declaration nodes are rebuilt under a fresh declaration mark.
const MAX_IMPORT_DEPTH: usize = 256;

struct ImportMaps {
    // A session owns revision numbers, not producer source slots. All evidence
    // copied into a session must remain meaningful after the producer drops.
    site: Option<Origin>,
    types: Vec<Option<(u32, Ty)>>,
    rows: Vec<Option<(u32, Row)>>,
    seen_types: Vec<bool>,
    seen_rows: Vec<bool>,
}

impl ImportMaps {
    fn origin(&self, source: &Origin) -> Origin {
        self.site.as_ref().unwrap_or(source).clone()
    }

    fn new(
        tx: &mut Transaction<'_>,
        type_count: usize,
        row_count: usize,
        with_seen: bool,
    ) -> Result<Self, Error> {
        let factor = if with_seen { 2usize } else { 1usize };
        tx.charge(factor.saturating_mul(type_count.saturating_add(row_count)))?;
        let mut types = Vec::new();
        types
            .try_reserve_exact(type_count)
            .map_err(|_| Error::Allocation)?;
        types.resize(type_count, None);
        let mut rows = Vec::new();
        rows.try_reserve_exact(row_count)
            .map_err(|_| Error::Allocation)?;
        rows.resize(row_count, None);
        let (mut seen_types, mut seen_rows) = (Vec::new(), Vec::new());
        if with_seen {
            seen_types
                .try_reserve_exact(type_count)
                .map_err(|_| Error::Allocation)?;
            seen_types.resize(type_count, false);
            seen_rows
                .try_reserve_exact(row_count)
                .map_err(|_| Error::Allocation)?;
            seen_rows.resize(row_count, false);
        }
        Ok(Self {
            site: None,
            types,
            rows,
            seen_types,
            seen_rows,
        })
    }

    fn get_type(&self, ty: Ty) -> Option<Ty> {
        let slot = self.types.get(ty.index as usize)?;
        match slot {
            Some((birth, dst)) if *birth == ty.birth => Some(*dst),
            _ => None,
        }
    }

    fn put_type(&mut self, src: Ty, dst: Ty) {
        self.types[src.index as usize] = Some((src.birth, dst));
    }

    fn get_row(&self, row: Row) -> Option<Row> {
        let slot = self.rows.get(row.index as usize)?;
        match slot {
            Some((birth, dst)) if *birth == row.birth => Some(*dst),
            _ => None,
        }
    }

    fn put_row(&mut self, src: Row, dst: Row) {
        self.rows[src.index as usize] = Some((src.birth, dst));
    }
}

struct ImportRequestMeta {
    origin: Option<Origin>,
    judgment: Judgment,
    generalized: bool,
    local_types: Range<usize>,
    local_rows: Range<usize>,
    equalities: Range<usize>,
}

fn check_depth(depth: usize) -> Result<(), Error> {
    if depth > MAX_IMPORT_DEPTH {
        return Err(Error::NodeLimit);
    }
    Ok(())
}

fn source_shape(
    tx: &mut Transaction<'_>,
    source: &Graph,
    ty: Ty,
    depth: usize,
) -> Result<(Ty, Shape), Error> {
    check_depth(depth)?;
    let (root, shape, hops) = source.shape_root_steps(ty)?;
    tx.charge(hops.max(1))?;
    Ok((root, shape))
}

fn precopy_ty(
    tx: &mut Transaction<'_>,
    source: &Graph,
    shared: &mut ImportMaps,
    local_types: &Range<usize>,
    local_rows: &Range<usize>,
    ty: Ty,
    depth: usize,
) -> Result<(), Error> {
    let (root, shape) = source_shape(tx, source, ty, depth)?;
    if !local_types.contains(&(root.index as usize)) {
        import_shared_ty(tx, source, shared, root, depth)?;
        return Ok(());
    }
    if shared.seen_types[root.index as usize] {
        return Ok(());
    }
    shared.seen_types[root.index as usize] = true;
    tx.charge(1)?;
    match shape {
        Shape::Option(t) | Shape::List(t) => {
            precopy_ty(tx, source, shared, local_types, local_rows, t, depth + 1)?
        }
        Shape::Map(left, right) | Shape::Pair(left, right) => {
            precopy_ty(tx, source, shared, local_types, local_rows, left, depth + 1)?;
            precopy_ty(
                tx,
                source,
                shared,
                local_types,
                local_rows,
                right,
                depth + 1,
            )?;
        }
        Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
            let slice = source.args(arguments)?;
            for &argument in slice {
                precopy_ty(
                    tx,
                    source,
                    shared,
                    local_types,
                    local_rows,
                    argument,
                    depth + 1,
                )?;
            }
        }
        Shape::Arrow {
            argument,
            latent,
            result,
        } => {
            precopy_ty(
                tx,
                source,
                shared,
                local_types,
                local_rows,
                argument,
                depth + 1,
            )?;
            precopy_row(tx, source, shared, local_rows, latent, depth + 1)?;
            precopy_ty(
                tx,
                source,
                shared,
                local_types,
                local_rows,
                result,
                depth + 1,
            )?;
        }
        Shape::Variable
        | Shape::Unit
        | Shape::Integer(_)
        | Shape::Bool
        | Shape::String
        | Shape::Bytes => {}
    }
    Ok(())
}

fn precopy_row(
    tx: &mut Transaction<'_>,
    source: &Graph,
    shared: &mut ImportMaps,
    local_rows: &Range<usize>,
    row: Row,
    depth: usize,
) -> Result<(), Error> {
    check_depth(depth)?;
    if !local_rows.contains(&(row.index as usize)) {
        import_shared_row(tx, source, shared, row, depth)?;
        return Ok(());
    }
    if shared.seen_rows[row.index as usize] {
        return Ok(());
    }
    shared.seen_rows[row.index as usize] = true;
    tx.charge(1)?;
    match source.row_expression(row)? {
        RowExpr::Unknown | RowExpr::Fixed(..) => {}
        RowExpr::Union(left, right, _) | RowExpr::Difference(left, right, _) => {
            precopy_row(tx, source, shared, local_rows, left, depth + 1)?;
            precopy_row(tx, source, shared, local_rows, right, depth + 1)?;
        }
    }
    Ok(())
}

fn import_shared_ty(
    tx: &mut Transaction<'_>,
    source: &Graph,
    shared: &mut ImportMaps,
    ty: Ty,
    depth: usize,
) -> Result<Ty, Error> {
    let (root, shape) = source_shape(tx, source, ty, depth)?;
    if let Some(dst) = shared.get_type(root) {
        return Ok(dst);
    }
    tx.charge(1)?;
    let shape = match shape {
        Shape::Variable => Shape::Variable,
        Shape::Unit => Shape::Unit,
        Shape::Integer(kind) => Shape::Integer(kind),
        Shape::Bool => Shape::Bool,
        Shape::String => Shape::String,
        Shape::Bytes => Shape::Bytes,
        Shape::Option(t) => Shape::Option(import_shared_ty(tx, source, shared, t, depth + 1)?),
        Shape::Map(key, value) => Shape::Map(
            import_shared_ty(tx, source, shared, key, depth + 1)?,
            import_shared_ty(tx, source, shared, value, depth + 1)?,
        ),
        Shape::List(t) => Shape::List(import_shared_ty(tx, source, shared, t, depth + 1)?),
        Shape::Pair(left, right) => Shape::Pair(
            import_shared_ty(tx, source, shared, left, depth + 1)?,
            import_shared_ty(tx, source, shared, right, depth + 1)?,
        ),
        Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
            let slice = source.args(arguments)?;
            tx.charge(slice.len())?;
            let mut args = Vec::new();
            args.try_reserve_exact(slice.len())
                .map_err(|_| Error::Allocation)?;
            for &argument in slice {
                args.push(import_shared_ty(tx, source, shared, argument, depth + 1)?);
            }
            shape.with_arguments(tx.push_arguments(&args)?)?
        }
        Shape::Arrow {
            argument,
            latent,
            result,
        } => {
            let argument = import_shared_ty(tx, source, shared, argument, depth + 1)?;
            let latent = import_shared_row(tx, source, shared, latent, depth + 1)?;
            let result = import_shared_ty(tx, source, shared, result, depth + 1)?;
            Shape::Arrow {
                argument,
                latent,
                result,
            }
        }
    };
    let dst = tx.alloc_validated(shape)?;
    tx.graph.nodes[dst.index as usize].requirement = source.node(root)?.requirement;
    shared.put_type(root, dst);
    Ok(dst)
}

fn import_shared_row(
    tx: &mut Transaction<'_>,
    source: &Graph,
    shared: &mut ImportMaps,
    row: Row,
    depth: usize,
) -> Result<Row, Error> {
    check_depth(depth)?;
    if let Some(dst) = shared.get_row(row) {
        return Ok(dst);
    }
    let expression = source.row_expression(row)?;
    tx.charge(1)?;
    let dst = match expression {
        RowExpr::Unknown => tx.unknown()?,
        RowExpr::Fixed(labels, origin) => {
            let origin = shared.origin(origin);
            tx.import_fixed(labels, origin)?
        }
        RowExpr::Difference(input, handled, site) => {
            let input = import_shared_row(tx, source, shared, input, depth + 1)?;
            let handled = import_shared_row(tx, source, shared, handled, depth + 1)?;
            tx.discharge(input, handled, shared.origin(site))?
        }
        RowExpr::Union(left, right, origin) => {
            let origin = shared.origin(origin);
            let left = import_shared_row(tx, source, shared, left, depth + 1)?;
            let right = import_shared_row(tx, source, shared, right, depth + 1)?;
            let derived = source.row_derived_flag(row);
            tx.union_derived(left, right, origin, derived)?
        }
    };
    shared.put_row(row, dst);
    Ok(dst)
}

#[allow(clippy::too_many_arguments)]
fn import_local_ty(
    tx: &mut Transaction<'_>,
    source: &Graph,
    shared: &ImportMaps,
    local: &mut ImportMaps,
    local_types: &Range<usize>,
    local_rows: &Range<usize>,
    ty: Ty,
    depth: usize,
) -> Result<Ty, Error> {
    let (root, shape) = source_shape(tx, source, ty, depth)?;
    if !local_types.contains(&(root.index as usize)) {
        return shared.get_type(root).ok_or(Error::InvalidHandle);
    }
    if let Some(dst) = local.get_type(root) {
        return Ok(dst);
    }
    tx.charge(1)?;
    let shape = match shape {
        Shape::Variable => Shape::Variable,
        Shape::Unit => Shape::Unit,
        Shape::Integer(kind) => Shape::Integer(kind),
        Shape::Bool => Shape::Bool,
        Shape::String => Shape::String,
        Shape::Bytes => Shape::Bytes,
        Shape::Option(t) => Shape::Option(import_local_ty(
            tx,
            source,
            shared,
            local,
            local_types,
            local_rows,
            t,
            depth + 1,
        )?),
        Shape::Map(key, value) => Shape::Map(
            import_local_ty(
                tx,
                source,
                shared,
                local,
                local_types,
                local_rows,
                key,
                depth + 1,
            )?,
            import_local_ty(
                tx,
                source,
                shared,
                local,
                local_types,
                local_rows,
                value,
                depth + 1,
            )?,
        ),
        Shape::List(t) => Shape::List(import_local_ty(
            tx,
            source,
            shared,
            local,
            local_types,
            local_rows,
            t,
            depth + 1,
        )?),
        Shape::Pair(left, right) => Shape::Pair(
            import_local_ty(
                tx,
                source,
                shared,
                local,
                local_types,
                local_rows,
                left,
                depth + 1,
            )?,
            import_local_ty(
                tx,
                source,
                shared,
                local,
                local_types,
                local_rows,
                right,
                depth + 1,
            )?,
        ),
        Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
            let slice = source.args(arguments)?;
            tx.charge(slice.len())?;
            let mut args = Vec::new();
            args.try_reserve_exact(slice.len())
                .map_err(|_| Error::Allocation)?;
            for &argument in slice {
                args.push(import_local_ty(
                    tx,
                    source,
                    shared,
                    local,
                    local_types,
                    local_rows,
                    argument,
                    depth + 1,
                )?);
            }
            shape.with_arguments(tx.push_arguments(&args)?)?
        }
        Shape::Arrow {
            argument,
            latent,
            result,
        } => {
            let argument = import_local_ty(
                tx,
                source,
                shared,
                local,
                local_types,
                local_rows,
                argument,
                depth + 1,
            )?;
            let latent =
                import_local_row(tx, source, shared, local, local_rows, latent, depth + 1)?;
            let result = import_local_ty(
                tx,
                source,
                shared,
                local,
                local_types,
                local_rows,
                result,
                depth + 1,
            )?;
            Shape::Arrow {
                argument,
                latent,
                result,
            }
        }
    };
    let dst = tx.alloc_validated(shape)?;
    tx.graph.nodes[dst.index as usize].requirement = source.node(root)?.requirement;
    local.put_type(root, dst);
    Ok(dst)
}

#[allow(clippy::too_many_arguments)]
fn import_local_row(
    tx: &mut Transaction<'_>,
    source: &Graph,
    shared: &ImportMaps,
    local: &mut ImportMaps,
    local_rows: &Range<usize>,
    row: Row,
    depth: usize,
) -> Result<Row, Error> {
    check_depth(depth)?;
    if !local_rows.contains(&(row.index as usize)) {
        return shared.get_row(row).ok_or(Error::InvalidHandle);
    }
    if let Some(dst) = local.get_row(row) {
        return Ok(dst);
    }
    let expression = source.row_expression(row)?;
    tx.charge(1)?;
    let dst = match expression {
        RowExpr::Unknown => tx.unknown()?,
        RowExpr::Fixed(labels, origin) => {
            let origin = shared.origin(origin);
            tx.import_fixed(labels, origin)?
        }
        RowExpr::Difference(input, handled, site) => {
            let input = import_local_row(tx, source, shared, local, local_rows, input, depth + 1)?;
            let handled =
                import_local_row(tx, source, shared, local, local_rows, handled, depth + 1)?;
            tx.discharge(input, handled, shared.origin(site))?
        }
        RowExpr::Union(left, right, origin) => {
            let origin = shared.origin(origin);
            let left = import_local_row(tx, source, shared, local, local_rows, left, depth + 1)?;
            let right = import_local_row(tx, source, shared, local, local_rows, right, depth + 1)?;
            let derived = source.row_derived_flag(row);
            tx.union_derived(left, right, origin, derived)?
        }
    };
    local.put_row(row, dst);
    Ok(dst)
}

fn import_export_row(
    tx: &mut Transaction<'_>,
    source: &Graph,
    shared: &ImportMaps,
    local: &mut ImportMaps,
    meta: &ImportRequestMeta,
    row: Row,
    depth: usize,
) -> Result<Row, Error> {
    if meta.local_rows.contains(&(row.index as usize)) {
        import_local_row(tx, source, shared, local, &meta.local_rows, row, depth)
    } else {
        shared.get_row(row).ok_or(Error::InvalidHandle)
    }
}

impl Transaction<'_> {
    /// Transfer selected exports of one validated producer module into this graph
    /// under the supplied origins. An absent origin skips the scheme but
    /// keeps its local constraints out of the shared equality closure.
    /// Shared weak/captured nodes and transitive
    /// equalities are copied once; generalized declarations rebuild local plans.
    pub(crate) fn import_schemes(
        &mut self,
        source: &Graph,
        requests: &[(BindingId, Option<Origin>)],
        session: bool,
    ) -> Result<Vec<BindingId>, Error> {
        self.attempt(|tx| {
            tx.charge(requests.len())?;
            let Some(first) = requests.iter().find_map(|(_, site)| site.as_ref()) else {
                return Ok(Vec::new());
            };
            let mut metas = Vec::new();
            metas
                .try_reserve_exact(requests.len())
                .map_err(|_| Error::Allocation)?;
            for (binding, origin) in requests {
                let source_binding = source.schemes.binding(*binding)?;
                let original = source.schemes.binding(source_binding.original)?;
                let plan = original.plan.as_ref();
                metas.push(ImportRequestMeta {
                    origin: origin.clone(),
                    judgment: original.judgment,
                    generalized: plan.is_some(),
                    local_types: plan.map_or(0..0, |p| p.local_types.clone()),
                    local_rows: plan.map_or(0..0, |p| p.local_rows.clone()),
                    equalities: plan.map_or(0..0, |p| p.equalities.clone()),
                });
            }
            let type_count = source.type_table_len();
            let row_count = source.row_table_len();
            let mut shared = ImportMaps::new(tx, type_count, row_count, true)?;
            for meta in &metas {
                let Some(origin) = &meta.origin else { continue };
                shared.site = session.then(|| origin.clone());
                if meta.generalized {
                    precopy_ty(
                        tx,
                        source,
                        &mut shared,
                        &meta.local_types,
                        &meta.local_rows,
                        meta.judgment.ty,
                        0,
                    )?;
                    precopy_row(
                        tx,
                        source,
                        &mut shared,
                        &meta.local_rows,
                        meta.judgment.evaluation,
                        0,
                    )?;
                    for index in meta.equalities.clone() {
                        let equality = source
                            .constraints()
                            .get(index)
                            .ok_or(Error::InvalidHandle)?;
                        precopy_row(tx, source, &mut shared, &meta.local_rows, equality.left, 0)?;
                        precopy_row(tx, source, &mut shared, &meta.local_rows, equality.right, 0)?;
                    }
                } else {
                    import_shared_ty(tx, source, &mut shared, meta.judgment.ty, 0)?;
                    import_shared_row(tx, source, &mut shared, meta.judgment.evaluation, 0)?;
                }
            }

            // Close shared equalities over every transferred shared row. Local
            // generalized declaration constraints are copied under their mark.
            // Evidence shared by multiple requests has no unique member.
            shared.site = session.then(|| first.clone());
            let constraint_count = source.constraints().len();
            tx.charge(constraint_count)?;
            let mut included = Vec::new();
            included
                .try_reserve_exact(constraint_count)
                .map_err(|_| Error::Allocation)?;
            included.resize(constraint_count, false);
            loop {
                tx.charge(constraint_count.saturating_mul(metas.len().max(1)))?;
                // An equality can restrict a shared variable through an
                // expression that the exported type never names. Reuse the
                // precopy scratch in allocation order (operands precede uses).
                // Fixed sets cannot transmit constraints to other expressions.
                if constraint_count != 0 {
                    tx.charge(row_count)?;
                    for (i, row) in source.rows.iter().enumerate() {
                        shared.seen_rows[i] = !row.fixed()
                            && (shared.rows[i].is_some()
                                || row.dependencies().is_some_and(|[a, b]| {
                                    shared.seen_rows[a] || shared.seen_rows[b]
                                }));
                    }
                }
                let mut changed = false;
                for (index, already) in included.iter_mut().enumerate() {
                    if *already {
                        continue;
                    }
                    let equality = &source.constraints()[index];
                    if metas.iter().any(|meta| {
                        meta.generalized
                            && (meta.equalities.contains(&index)
                                || meta.local_rows.contains(&(equality.left.index as usize))
                                || meta.local_rows.contains(&(equality.right.index as usize)))
                    }) {
                        continue;
                    }
                    let left_mapped = shared.get_row(equality.left).is_some();
                    let right_mapped = shared.get_row(equality.right).is_some();
                    if !left_mapped
                        && !right_mapped
                        && !shared.seen_rows[equality.left.index as usize]
                        && !shared.seen_rows[equality.right.index as usize]
                    {
                        continue;
                    }
                    if !left_mapped {
                        import_shared_row(tx, source, &mut shared, equality.left, 0)?;
                    }
                    if !right_mapped {
                        import_shared_row(tx, source, &mut shared, equality.right, 0)?;
                    }
                    *already = true;
                    changed = true;
                }
                if !changed {
                    break;
                }
            }
            for (index, include) in included.iter().copied().enumerate() {
                if !include {
                    continue;
                }
                let equality = &source.constraints()[index];
                let left = shared.get_row(equality.left).ok_or(Error::InvalidHandle)?;
                let right = shared.get_row(equality.right).ok_or(Error::InvalidHandle)?;
                tx.record_equality(
                    left,
                    right,
                    shared.origin(&equality.origin),
                    source.pinned_equality(index),
                )?;
            }

            let mut results = Vec::new();
            results
                .try_reserve_exact(metas.len())
                .map_err(|_| Error::Allocation)?;
            for meta in &metas {
                let Some(origin) = &meta.origin else { continue };
                shared.site = session.then(|| origin.clone());
                if meta.generalized {
                    let mut local = ImportMaps::new(tx, type_count, row_count, false)?;
                    let mark = tx.declaration()?;
                    let ty = import_local_ty(
                        tx,
                        source,
                        &shared,
                        &mut local,
                        &meta.local_types,
                        &meta.local_rows,
                        meta.judgment.ty,
                        0,
                    )?;
                    let evaluation = import_local_row(
                        tx,
                        source,
                        &shared,
                        &mut local,
                        &meta.local_rows,
                        meta.judgment.evaluation,
                        0,
                    )?;
                    for index in meta.equalities.clone() {
                        let equality = source
                            .constraints()
                            .get(index)
                            .ok_or(Error::InvalidHandle)?;
                        let left = import_export_row(
                            tx,
                            source,
                            &shared,
                            &mut local,
                            meta,
                            equality.left,
                            0,
                        )?;
                        let right = import_export_row(
                            tx,
                            source,
                            &shared,
                            &mut local,
                            meta,
                            equality.right,
                            0,
                        )?;
                        tx.record_equality(
                            left,
                            right,
                            shared.origin(&equality.origin),
                            source.pinned_equality(index),
                        )?;
                    }
                    let id = tx.freeze(
                        mark,
                        Initializer::Function,
                        Judgment { ty, evaluation },
                        origin.clone(),
                    )?;
                    results.push(id);
                } else {
                    let mark = tx.declaration()?;
                    let ty = import_shared_ty(tx, source, &mut shared, meta.judgment.ty, 0)?;
                    let evaluation = shared
                        .get_row(meta.judgment.evaluation)
                        .ok_or(Error::InvalidHandle)?;
                    let id = tx.freeze(
                        mark,
                        Initializer::Other,
                        Judgment { ty, evaluation },
                        origin.clone(),
                    )?;
                    results.push(id);
                }
            }
            Ok(results)
        })
    }
}
