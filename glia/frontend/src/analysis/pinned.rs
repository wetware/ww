//! Caller-selected pinned collection schemes, independent of the five ordinary
//! bootstrap entries. The caller supplies and authenticates declaration sites.
//! A kind determines the spelling and type, never the binding identity or
//! runtime authority.
use super::Analysis;
use crate::types::{BindingId, Error, Initializer, Judgment, Origin, Row, Shape, Transaction, Ty};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinnedKind {
    ListMap,
    ListFold,
    MapGet,
    MapUpdate,
}

fn arrow(tx: &mut Transaction<'_>, argument: Ty, latent: Row, result: Ty) -> Result<Ty, Error> {
    tx.alloc(Shape::Arrow {
        argument,
        latent,
        result,
    })
}

impl PinnedKind {
    pub(super) fn name(self) -> (&'static str, &'static str) {
        match self {
            Self::ListMap => ("List", "map"),
            Self::ListFold => ("List", "fold"),
            Self::MapGet => ("Map", "get"),
            Self::MapUpdate => ("Map", "update"),
        }
    }

    fn signature(self, tx: &mut Transaction<'_>, empty: Row) -> Result<Ty, Error> {
        match self {
            Self::ListMap => {
                let a = tx.alloc(Shape::Variable)?;
                let b = tx.alloc(Shape::Variable)?;
                let effects = tx.unknown()?;
                let callback = arrow(tx, a, effects, b)?;
                let list_a = tx.alloc(Shape::List(a))?;
                let list_b = tx.alloc(Shape::List(b))?;
                let apply = arrow(tx, list_a, effects, list_b)?;
                arrow(tx, callback, empty, apply)
            }
            Self::ListFold => {
                let s = tx.alloc(Shape::Variable)?;
                let a = tx.alloc(Shape::Variable)?;
                let effects = tx.unknown()?;
                let step_body = arrow(tx, a, effects, s)?;
                let step = arrow(tx, s, empty, step_body)?;
                let list_a = tx.alloc(Shape::List(a))?;
                let apply = arrow(tx, list_a, effects, s)?;
                let seed = arrow(tx, s, empty, apply)?;
                arrow(tx, step, empty, seed)
            }
            Self::MapGet => {
                let v = tx.alloc(Shape::Variable)?;
                let string = tx.alloc(Shape::String)?;
                let map = tx.alloc(Shape::Map(v))?;
                let option = tx.alloc(Shape::Option(v))?;
                let lookup = arrow(tx, map, empty, option)?;
                arrow(tx, string, empty, lookup)
            }
            Self::MapUpdate => {
                let v = tx.alloc(Shape::Variable)?;
                let effects = tx.unknown()?;
                let string = tx.alloc(Shape::String)?;
                let option = tx.alloc(Shape::Option(v))?;
                let callback = arrow(tx, option, effects, option)?;
                let map = tx.alloc(Shape::Map(v))?;
                let apply = arrow(tx, map, effects, map)?;
                let with_callback = arrow(tx, callback, empty, apply)?;
                arrow(tx, string, empty, with_callback)
            }
        }
    }
}

/// A declaration site supplied by the caller, independent of the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedDeclaration {
    pub kind: PinnedKind,
    pub origin: Origin,
}

/// Positive evidence for a pinned declaration in this analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pinned<'a> {
    pub id: BindingId,
    pub kind: PinnedKind,
    pub origin: &'a Origin,
}

pub(super) struct Registered {
    pub(super) id: BindingId,
    pub(super) declaration: PinnedDeclaration,
}

impl Registered {
    fn view(&self) -> Pinned<'_> {
        Pinned {
            id: self.id,
            kind: self.declaration.kind,
            origin: &self.declaration.origin,
        }
    }
}

impl Analysis<'_> {
    /// Source aliases have their own source facts. Follow the instance's
    /// declaration ID to inspect the pinned target.
    pub fn pinned(&self, id: BindingId) -> Option<Pinned<'_>> {
        let registered = self.tables.pinned.get(id.index as usize)?;
        (registered.id == id).then(|| registered.view())
    }

    /// Includes unused declarations, in selection order.
    pub fn pinneds(&self) -> impl ExactSizeIterator<Item = Pinned<'_>> {
        self.tables.pinned.iter().map(Registered::view)
    }
}

pub(super) fn install(
    tx: &mut Transaction<'_>,
    empty: Row,
    declarations: &[PinnedDeclaration],
) -> Result<Vec<Registered>, Error> {
    let len = declarations.len();
    if len == 0 {
        return Ok(Vec::new());
    }
    tx.charge(1)?;
    if len > 4 {
        return Err(Error::InvalidHandle);
    }
    // Prepay validation, every pair comparison and all registry slots
    // before any allocation or installation, including invalid profiles.
    tx.charge(2 * len + len * (len - 1) / 2)?;
    for i in 0..len {
        let d = &declarations[i];
        if d.origin.span.start > d.origin.span.end
            || declarations[..i]
                .iter()
                .any(|prior| prior.kind == d.kind || prior.origin == d.origin)
        {
            return Err(Error::InvalidHandle);
        }
    }
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(len)
        .map_err(|_| Error::Allocation)?;
    for declaration in declarations {
        let mark = tx.declaration()?;
        let ty = declaration.kind.signature(tx, empty)?;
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
