//! Checked inspection of ordered replay with explicit omissions. No live representative
//! is used to infer which handle was allocated for a frozen slot.
use super::{
    charge, Binding, BindingId, Error, Graph, Instance, InstanceId, Plan, Row, Shape, Store, Ty,
    Use,
};
use crate::types::RowEquality;

#[cfg(test)]
mod tests;

/// A slot at the boundary of the frozen plan. Captures and constants retain
/// the caller's original handle. Unreferenced handles have no slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot<T> {
    Fresh(T),
    Captured,
    Fixed,
    Removed,
}

/// One replay edge, from the original declaration to a particular use.
/// The instance retains the binding actually used, including direct aliases.
#[derive(Debug)]
pub struct Obligation<'g> {
    pub instance: &'g Instance,
    pub declaration: BindingId,
    /// Zero-based position in this declaration, even for identical equations.
    pub ordinal: usize,
    pub original: &'g RowEquality,
    /// When present, this original is a nested derived inclusion.
    pub derivation: Option<super::Derivation>,
    pub replayed: Option<&'g RowEquality>,
    pub pin: bool,
}

#[derive(Debug)]
pub enum Mapping<'g> {
    Type {
        original: Ty,
        fresh: Ty,
        frozen: Shape,
    },
    Row {
        original: Row,
        fresh: Row,
    },
    RemovedRow {
        original: Row,
    },
    Equality(Obligation<'g>),
}

// The graph caps bound both bases and their sums with plan ordinals.
// Physical ordinals count only retained slots.
#[derive(Clone, Copy)]
pub(super) struct Bases {
    types: u32,
    pub(super) rows: u32,
}

impl Bases {
    pub(super) fn new(graph: &Graph) -> Self {
        Self {
            types: graph.nodes.len() as u32,
            rows: graph.rows.len() as u32,
        }
    }

    pub(super) fn complete(self, graph: &Graph, plan: &Plan) -> bool {
        self.types as usize + plan.types.len() == graph.nodes.len()
            && self.rows as usize
                + plan.retained_rows()
                + graph.schemes.summary(plan).map_or(0, |s| s.unions as usize)
                == graph.rows.len()
    }

    fn slots<'g>(
        self,
        store: &'g Store,
        plan: &Plan,
        birth: u32,
    ) -> impl Iterator<Item = Mapping<'g>> + 'g {
        let types = store.types[plan.types.clone()].iter().enumerate().map(
            move |(i, &(original, frozen))| Mapping::Type {
                original,
                frozen,
                fresh: Ty {
                    index: self.types + i as u32,
                    birth,
                },
            },
        );
        let mut next = self.rows;
        let omit = plan.omit.clone();
        let rows = plan.rows.clone().rev().map(move |index| {
            let original = store.rows[index];
            if omit.row(store, index) {
                Mapping::RemovedRow { original }
            } else {
                let fresh = Row { index: next, birth };
                next += 1;
                Mapping::Row { original, fresh }
            }
        });
        types.chain(rows)
    }

    // Inspect the substitutions actually used to build shapes and equations
    // before replay drops them. Integration tests alone cannot see these tables.
    #[cfg(test)]
    pub(super) fn check_substitutions(
        self,
        tx: &super::Transaction<'_>,
        plan: &Plan,
        types: &[Option<Ty>],
        rows: &[Option<Row>],
    ) {
        assert_eq!(types.iter().flatten().count(), plan.types.len());
        assert_eq!(rows.iter().flatten().count(), plan.retained_rows());
        let graph = &tx.graph;
        let start = graph.constraints.len() - graph.schemes.emitted(plan);
        let substitute = |r: Row| {
            (r.index as usize)
                .checked_sub(plan.local_rows.start)
                .and_then(|i| rows[i])
                .unwrap_or(r)
        };
        let mut i = 0;
        for original in plan.equalities.clone() {
            if plan.omit.equality(&graph.schemes, original) {
                continue;
            }
            let from = &graph.constraints[original];
            let to = &graph.constraints[start + i];
            assert_eq!(substitute(from.left), to.left);
            assert_eq!(substitute(from.right), to.right);
            assert_eq!(from.origin, to.origin);
            assert_eq!(graph.pinned(original), graph.pinned(start + i));
            i += 1;
        }
        let mut emitted = 0;
        for item in self.slots(&graph.schemes, plan, tx.birth) {
            emitted += 1;
            match item {
                Mapping::Type {
                    original, fresh, ..
                } => assert_eq!(
                    types[original.index as usize - plan.local_types.start],
                    Some(fresh)
                ),
                Mapping::Row { original, fresh } => assert_eq!(
                    rows[original.index as usize - plan.local_rows.start],
                    Some(fresh)
                ),
                Mapping::RemovedRow { original } => {
                    assert_eq!(rows[original.index as usize - plan.local_rows.start], None)
                }
                Mapping::Equality(_) => unreachable!(),
            }
        }
        assert_eq!(emitted, plan.types.len() + plan.rows.len());
    }
}

/// A read-only view over an instance and its cumulative work counter.
pub struct Correspondence<'g, 'w> {
    graph: &'g Graph,
    usage: &'g Use,
    declaration: &'g Binding,
    work: &'w mut u32,
}

impl Graph {
    pub fn correspondence<'g, 'w>(
        &'g self,
        id: InstanceId,
        work: &'w mut u32,
    ) -> Result<Correspondence<'g, 'w>, Error> {
        charge(work, 1)?;
        let usage = self.checked_use(id)?;
        let declaration = self.schemes.declaration(usage)?;
        Ok(Correspondence {
            graph: self,
            usage,
            declaration,
            work,
        })
    }

    fn obligation<'g>(
        &'g self,
        usage: &'g Use,
        declaration: BindingId,
        original: usize,
        ordinal: usize,
        replayed: Option<usize>,
    ) -> Obligation<'g> {
        Obligation {
            instance: &usage.instance,
            declaration,
            ordinal,
            original: &self.constraints[original],
            derivation: self.derivation(original),
            replayed: replayed.map(|i| &self.constraints[i]),
            pin: self.pinned(original),
        }
    }
}

impl Store {
    pub(super) fn declaration(&self, usage: &Use) -> Result<&Binding, Error> {
        let binding = self.binding(self.binding(usage.instance.binding)?.original)?;
        if usage.monomorphic {
            return Ok(binding);
        }
        let count = binding.plan.as_ref().map_or(0, |p| self.emitted(p));
        if count != usage.equalities.len() {
            return Err(Error::InvalidHandle);
        }
        Ok(binding)
    }
}

impl<'g> Correspondence<'g, '_> {
    pub fn declaration(&self) -> BindingId {
        self.declaration.id
    }

    // A group member can acquire a plan after this use. Only instances
    // created by replay may inspect the plan's fresh slots and children.
    fn plan(&self) -> Option<&'g super::Plan> {
        self.declaration
            .plan
            .as_ref()
            .filter(|_| !self.usage.monomorphic)
    }

    /// The resolved root at freeze time. Weak and pre-plan uses have none.
    pub fn root(&self) -> Option<Ty> {
        self.plan().map(|plan| plan.root)
    }

    /// Prepay the entire visit before emitting types, rows and obligations,
    /// each in its own allocation order. Weak bindings emit nothing.
    pub fn visit(&mut self, mut emit: impl FnMut(Mapping<'g>)) -> Result<(), Error> {
        self.try_visit(|item, _| {
            emit(item);
            Ok(())
        })
    }

    fn try_visit(
        &mut self,
        mut emit: impl FnMut(Mapping<'g>, &mut u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let Some(plan) = self.plan() else {
            return Ok(());
        };
        charge(
            self.work,
            plan.types.len() + plan.rows.len() + plan.equalities.len(),
        )?;
        let usage = self.usage;
        let slots = usage
            .bases
            .slots(&self.graph.schemes, plan, usage.instance.id.birth);
        for slot in slots {
            emit(slot, self.work)?;
        }
        let mut targets = usage.equalities.clone();
        for (ordinal, original) in plan.equalities.clone().enumerate() {
            let replayed = if plan.omit.equality(&self.graph.schemes, original) {
                None
            } else {
                targets.next()
            };
            emit(
                Mapping::Equality(self.graph.obligation(
                    usage,
                    self.declaration.id,
                    original,
                    ordinal,
                    replayed,
                )),
                self.work,
            )?;
        }
        Ok(())
    }

    /// Recover both operand roles without expanding any child history.
    pub fn endpoint(&mut self) -> Result<Option<super::Endpoint>, Error> {
        let Some(plan) = self.plan() else {
            return Ok(None);
        };
        if plan.reduction != super::Reduction::Endpoint {
            return Ok(None);
        }
        charge(self.work, 3)?;
        let store = &self.graph.schemes;
        let original = store.rows[plan.rows.start];
        let fresh = self.usage.bases.rows as usize;
        let inputs = self.graph.rows[original.index as usize]
            .operands()
            .ok_or(Error::InvalidHandle)?;
        Ok(Some(super::Endpoint {
            original,
            fresh: self.graph.rows[fresh].handle(fresh),
            operands: inputs.map(|i| {
                let original = self.graph.rows[i].handle(i);
                super::EndpointOperand {
                    original,
                    replacement: self.graph.endpoint_leaf(original),
                    child: plan.local_rows.contains(&i).then(|| {
                        store.uses[plan.nested.start as usize + (i - plan.local_rows.start)]
                            .instance
                            .id
                    }),
                }
            }),
        }))
    }

    /// Visit the physical inclusions replacing this plan's obligations.
    /// Each premise bit indexes the original order in visit() and trace().
    pub fn projections(
        &mut self,
        mut emit: impl FnMut(&'g RowEquality, super::Derivation),
    ) -> Result<(), Error> {
        if self
            .plan()
            .is_some_and(|p| matches!(p.reduction, super::Reduction::Projection(_)))
        {
            charge(self.work, self.usage.equalities.len())?;
            for i in self.usage.equalities.clone() {
                emit(
                    &self.graph.constraints[i],
                    self.graph.derivation(i).ok_or(Error::InvalidHandle)?,
                );
            }
        }
        Ok(())
    }

    /// In declaration order, identify nested calls and the exact range of
    /// declaration ordinals they produced. Empty ranges keep their position.
    /// Follow the child view to recover its removed rows and obligations.
    pub fn nested(
        &mut self,
        mut emit: impl FnMut(&'g Instance, std::ops::Range<usize>),
    ) -> Result<(), Error> {
        if let Some(plan) = self.plan() {
            charge(self.work, plan.nested.len())?;
            let base = plan.equalities.start;
            for i in plan.nested.clone() {
                let child = &self.graph.schemes.uses[i as usize];
                emit(
                    &child.instance,
                    child.equalities.start - base..child.equalities.end - base,
                );
            }
        }
        Ok(())
    }

    /// Direct joins in construction order. The counts before each join are
    /// relative to this declaration's nested uses and equation ordinals.
    pub fn joins(
        &mut self,
        mut emit: impl FnMut(&'g super::Join, usize, usize),
    ) -> Result<(), Error> {
        if let Some(plan) = self.plan() {
            charge(self.work, self.declaration.joins.len())?;
            for i in self.declaration.joins.clone() {
                let join = &self.graph.joins()[i as usize];
                emit(
                    join,
                    (join.uses - plan.nested.start) as usize,
                    join.equations as usize - plan.equalities.start,
                );
            }
        }
        Ok(())
    }

    /// Query an exact frozen handle, not a current union-find representative.
    /// A valid but unreferenced handle returns None.
    pub fn type_slot(&mut self, ty: Ty) -> Result<Option<Slot<Ty>>, Error> {
        charge(self.work, 1)?;
        if self
            .graph
            .nodes
            .get(ty.index as usize)
            .is_none_or(|node| node.birth != ty.birth)
        {
            return Err(Error::InvalidHandle);
        }
        let graph = self.graph;
        let mut referenced = self.root() == Some(ty);
        let mut fresh = None;
        self.try_visit(|item, work| {
            if let Mapping::Type {
                original,
                fresh: target,
                frozen,
            } = item
            {
                if original == ty {
                    fresh = Some(target);
                }
                referenced |= match frozen {
                    Shape::Option(t) | Shape::List(t) => t == ty,
                    Shape::Map(key, value) => key == ty || value == ty,
                    Shape::Tuple(id) | Shape::Nominal { arguments: id, .. } => {
                        let args = graph.args(id)?;
                        charge(work, args.len())?;
                        args.contains(&ty)
                    }
                    Shape::Pair(left, right)
                    | Shape::Arrow {
                        argument: left,
                        result: right,
                        ..
                    } => left == ty || right == ty,
                    _ => false,
                };
            }
            Ok(())
        })?;
        Ok(fresh
            .map(Slot::Fresh)
            .or(referenced.then_some(Slot::Captured)))
    }

    /// Only actual occurrences in frozen arrows, unions and equations can
    /// establish a shared endpoint. A missing fresh entry alone cannot.
    pub fn row_slot(&mut self, row: Row) -> Result<Option<Slot<Row>>, Error> {
        charge(self.work, 1)?;
        let graph = self.graph;
        let index = row.index as usize;
        let source = graph
            .rows
            .get(index)
            .filter(|r| r.handle(index) == row)
            .ok_or(Error::InvalidHandle)?;
        let mut fresh = None;
        let mut removed = false;
        let mut referenced = false;
        self.visit(|item| match item {
            Mapping::Type {
                frozen: Shape::Arrow { latent, .. },
                ..
            } => referenced |= latent == row,
            Mapping::Row {
                original,
                fresh: target,
            } => {
                if original == row {
                    fresh = Some(target);
                }
                referenced |= graph.rows[original.index as usize].references(row);
            }
            Mapping::RemovedRow { original } => {
                removed |= original == row;
                referenced |= graph.rows[original.index as usize].references(row);
            }
            Mapping::Equality(edge) => {
                referenced |= edge.original.left == row || edge.original.right == row
            }
            _ => {}
        })?;
        if removed {
            return Ok(Some(Slot::Removed));
        }
        let shared = if source.fixed() {
            Slot::Fixed
        } else {
            Slot::Captured
        };
        Ok(fresh.map(Slot::Fresh).or(referenced.then_some(shared)))
    }

    /// Follow a zero-based equality ordinal back through earlier instances.
    /// An absent ordinal returns false. Preflight the immutable path so no
    /// callback sees a partial chain on budget exhaustion.
    pub fn trace(
        &mut self,
        ordinal: usize,
        mut emit: impl FnMut(Obligation<'g>),
    ) -> Result<bool, Error> {
        charge(self.work, 1)?;
        let Some(plan) = self.plan() else {
            return Ok(false);
        };
        if ordinal >= plan.equalities.len() {
            return Ok(false);
        }
        let store = &self.graph.schemes;
        for deliver in [false, true] {
            let mut usage = self.usage;
            let mut binding = self.declaration;
            let mut ordinal = ordinal;
            loop {
                if !deliver {
                    charge(self.work, 2)?;
                }
                let plan = binding.plan.as_ref().ok_or(Error::InvalidHandle)?;
                let original = plan.equalities.start + ordinal;
                let holes = plan.omit.equalities(store);
                let replayed = match holes.binary_search(&(original as u32)) {
                    Ok(_) => None,
                    Err(before) => Some(usage.equalities.start + ordinal - before),
                };
                if deliver {
                    emit(
                        self.graph
                            .obligation(usage, binding.id, original, ordinal, replayed),
                    );
                }
                let Some(child) = store.usage(original as u32) else {
                    if !deliver {
                        charge(self.work, 2)?;
                    }
                    break;
                };
                binding = store.declaration(child)?;
                let inner = binding.plan.as_ref().ok_or(Error::InvalidHandle)?;
                // A summary is many-to-many. The emitted obligation names
                // the child use and exact premises. Never invert its rank.
                if matches!(inner.reduction, super::Reduction::Projection(_)) {
                    break;
                }
                if inner.equalities.end > child.equalities.start {
                    return Err(Error::InvalidHandle);
                }
                // A hole at source ordinal h with k earlier holes precedes
                // physical rank r exactly when h - k <= r.
                let rank = original - child.equalities.start;
                let holes = inner.omit.equalities(store);
                let mut low = 0;
                let mut high = holes.len();
                while low < high {
                    let mid = (low + high) / 2;
                    if holes[mid] as usize - inner.equalities.start - mid <= rank {
                        low = mid + 1;
                    } else {
                        high = mid;
                    }
                }
                ordinal = rank + low;
                usage = child;
            }
        }
        Ok(true)
    }
}
