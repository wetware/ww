//! Two caller-selected ordinary declarations. The field determines the
//! bootstrap name and signature, never the binding identity or authority.
use super::{Analysis, Binding, Problem, Tables};
use crate::types::{BindingId, Error, Initializer, Judgment, Origin, Row, Shape, Transaction};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectionField {
    First,
    Second,
}

impl ProjectionField {
    fn member(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Second => "second",
        }
    }
}

/// A declaration site supplied by the caller, independent of the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionDeclaration {
    pub field: ProjectionField,
    pub origin: Origin,
}

/// Positive evidence for a registered declaration in this analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Projection<'a> {
    pub id: BindingId,
    pub field: ProjectionField,
    pub origin: &'a Origin,
}

pub(super) struct Registered {
    id: BindingId,
    declaration: ProjectionDeclaration,
}

impl Registered {
    fn view(&self) -> Projection<'_> {
        Projection {
            id: self.id,
            field: self.declaration.field,
            origin: &self.declaration.origin,
        }
    }
}

impl Analysis<'_> {
    /// Return the original external only. For a reference through a source
    /// alias, inspect its instance correspondence to get the declaration ID.
    pub fn projection(&self, id: BindingId) -> Option<Projection<'_>> {
        let registered = self.tables.projections.get(id.index as usize)?;
        (registered.id == id).then(|| registered.view())
    }

    /// Includes unused declarations, in selection order.
    pub fn projections(&self) -> impl ExactSizeIterator<Item = Projection<'_>> {
        self.tables.projections.iter().map(Registered::view)
    }
}

impl Tables {
    // The graph prefix is not part of the source scope. An index locates a
    // candidate only. Always check the full handle, including its birth.
    pub(super) fn binding(&self, id: BindingId) -> Option<&Binding> {
        let index = (id.index as usize).checked_sub(self.projections.len())?;
        self.bindings.get(index).filter(|b| b.id == id)
    }

    pub(super) fn qualified(
        &self,
        tx: &mut Transaction<'_>,
        module: &str,
        member: &str,
    ) -> Result<BindingId, Problem> {
        tx.charge(1)?;
        if module.len() == "Pair".len() {
            tx.charge(module.len())?;
            if module == "Pair" {
                for registered in &self.projections {
                    tx.charge(1)?;
                    let candidate = registered.declaration.field.member();
                    if candidate.len() == member.len() {
                        tx.charge(member.len())?;
                        if candidate == member {
                            return Ok(registered.id);
                        }
                    }
                }
            }
        }
        Err(Problem::Unsupported)
    }
}

pub(super) fn install(
    tx: &mut Transaction<'_>,
    empty: Row,
    selected: &[ProjectionDeclaration],
) -> Result<Vec<Registered>, Error> {
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    tx.charge(1)?;
    if selected.len() > 2 {
        return Err(Error::InvalidHandle);
    }
    // Prepay validation, the single possible comparison and registry slots.
    tx.charge(2 * selected.len() + usize::from(selected.len() == 2))?;
    if selected
        .iter()
        .any(|d| d.origin.span.start > d.origin.span.end)
        || matches!(selected, [a,b] if a.field == b.field || a.origin == b.origin)
    {
        return Err(Error::InvalidHandle);
    }
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(selected.len())
        .map_err(|_| Error::Allocation)?;
    for declaration in selected {
        let mark = tx.declaration()?;
        let left = tx.alloc(Shape::Variable)?;
        let right = tx.alloc(Shape::Variable)?;
        let argument = tx.alloc(Shape::Pair(left, right))?;
        let result = match declaration.field {
            ProjectionField::First => left,
            ProjectionField::Second => right,
        };
        let ty = tx.alloc(Shape::Arrow {
            argument,
            latent: empty,
            result,
        })?;
        let id = tx.freeze(
            mark,
            Initializer::Function,
            Judgment {
                ty,
                evaluation: empty,
            },
            declaration.origin.clone(),
        )?;
        if id.index as usize != entries.len() {
            return Err(Error::InvalidHandle);
        }
        entries.push(Registered {
            id,
            declaration: declaration.clone(),
        });
    }
    Ok(entries)
}
