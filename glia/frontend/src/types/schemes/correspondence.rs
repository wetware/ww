//! Checked inspection of the reference replay layout. No live representative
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
    pub replayed: &'g RowEquality,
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
    Equality(Obligation<'g>),
}

// The graph caps bound both bases and their sums with plan ordinals.
// Reordering, omitting or interleaving allocations requires a new layout.
#[derive(Clone, Copy)]
pub(super) struct Bases {
    types: u32,
    rows: u32,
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
            && self.rows as usize + plan.rows.len() == graph.rows.len()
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
        let rows =
            store.rows[plan.rows.clone()]
                .iter()
                .rev()
                .enumerate()
                .map(move |(i, &original)| Mapping::Row {
                    original,
                    fresh: Row {
                        index: self.rows + i as u32,
                        birth,
                    },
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
        assert_eq!(rows.iter().flatten().count(), plan.rows.len());
        let graph = &tx.graph;
        let start = graph.constraints.len() - plan.equalities.len();
        let substitute = |r: Row| {
            (r.index as usize)
                .checked_sub(plan.local_rows.start)
                .and_then(|i| rows[i])
                .unwrap_or(r)
        };
        for (i, original) in plan.equalities.clone().enumerate() {
            let from = &graph.constraints[original];
            let to = &graph.constraints[start + i];
            assert_eq!(substitute(from.left), to.left);
            assert_eq!(substitute(from.right), to.right);
            assert_eq!(from.origin, to.origin);
            assert_eq!(graph.pinned(original), graph.pinned(start + i));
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
                Mapping::Equality(_) => unreachable!(),
            }
        }
        assert_eq!(emitted, plan.types.len() + plan.rows.len());
    }
}

/// A read-only view over a committed instance and its cumulative work counter.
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
        replayed: usize,
    ) -> Obligation<'g> {
        Obligation {
            instance: &usage.instance,
            declaration,
            ordinal: replayed - usage.equalities.start,
            original: &self.constraints[original],
            replayed: &self.constraints[replayed],
            pin: self.pinned(original),
        }
    }
}

impl Store {
    fn declaration(&self, usage: &Use) -> Result<&Binding, Error> {
        let binding = self.binding(self.binding(usage.instance.binding)?.original)?;
        let count = binding.plan.as_ref().map_or(0, |p| p.equalities.len());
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

    /// The resolved root at freeze time. Weak bindings have no frozen plan.
    pub fn root(&self) -> Option<Ty> {
        self.declaration.plan.as_ref().map(|plan| plan.root)
    }

    /// Prepay the entire visit before emitting types, rows and obligations,
    /// each in its own allocation order. Weak bindings emit nothing.
    pub fn visit(&mut self, mut emit: impl FnMut(Mapping<'g>)) -> Result<(), Error> {
        let Some(plan) = &self.declaration.plan else {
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
            emit(slot);
        }
        for (original, replayed) in plan.equalities.clone().zip(usage.equalities.clone()) {
            emit(Mapping::Equality(self.graph.obligation(
                usage,
                self.declaration.id,
                original,
                replayed,
            )));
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
        let mut referenced = self.root() == Some(ty);
        let mut fresh = None;
        self.visit(|item| {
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
                    Shape::Option(t) | Shape::Pair(t) => t == ty,
                    Shape::Arrow {
                        argument, result, ..
                    } => argument == ty || result == ty,
                    _ => false,
                };
            }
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
            Mapping::Equality(edge) => {
                referenced |= edge.original.left == row || edge.original.right == row
            }
            _ => {}
        })?;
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
        if ordinal >= self.usage.equalities.len() {
            return Ok(false);
        }
        let start = self.usage.equalities.start + ordinal;
        for deliver in [false, true] {
            let mut index = start;
            loop {
                if !deliver {
                    charge(self.work, 2)?;
                }
                let store = &self.graph.schemes;
                let Some(usage) = store.usage(index as u32) else {
                    break;
                };
                let declaration = store.declaration(usage)?;
                let plan = declaration.plan.as_ref().ok_or(Error::InvalidHandle)?;
                let original = plan.equalities.start + (index - usage.equalities.start);
                if original >= index {
                    return Err(Error::InvalidHandle);
                }
                if deliver {
                    emit(
                        self.graph
                            .obligation(usage, declaration.id, original, index),
                    );
                }
                index = original;
            }
        }
        Ok(true)
    }
}
