//! Caller-selected bootstrap schemes, independent of operation signatures.
//! The caller supplies and authenticates declaration sites. A kind determines
//! the spelling and type, never the binding identity or runtime authority.
use super::modules::LinkedModule;
use super::pinned::{self, PinnedDeclaration};
use super::{Analysis, Binding, IntegerFunction, Problem, Tables};
use crate::numeric::{BitOp, IntegerKind};
use crate::types::{BindingId, Error, Initializer, Judgment, Origin, Row, Shape, Transaction, Ty};

// The caller selects a bounded subset of the available declarations.
pub(super) const MAX_ORDINARY: usize = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectionField {
    First,
    Second,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeOp {
    StringBytes,
    StringLen,
    BytesLen,
    StringGet,
    BytesGet,
    IsUtf8,
    RuneCount,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrdinaryKind {
    Range(RangeOp),
    Projection(ProjectionField),
    ByteOfI32,
    ByteToI32,
    OptionFold,
    I32Bit(BitOp),
    U32Bit(BitOp),
    Integer(IntegerKind, IntegerFunction),
}

impl OrdinaryKind {
    pub(crate) fn name(self) -> (&'static str, &'static str) {
        match self {
            Self::Projection(ProjectionField::First) => ("Pair", "first"),
            Self::Projection(ProjectionField::Second) => ("Pair", "second"),
            Self::Range(op) => match op {
                RangeOp::StringBytes => ("String", "bytes"),
                RangeOp::StringLen => ("String", "len"),
                RangeOp::BytesLen => ("Bytes", "len"),
                RangeOp::StringGet => ("String", "get"),
                RangeOp::BytesGet => ("Bytes", "get"),
                RangeOp::IsUtf8 => ("Bytes", "is_utf8"),
                RangeOp::RuneCount => ("String", "rune_count"),
            },
            Self::ByteOfI32 => ("Byte", "of_i32"),
            Self::ByteToI32 => ("Byte", "to_i32"),
            Self::OptionFold => ("Option", "fold"),
            Self::I32Bit(op) => ("I32", op.name()),
            Self::U32Bit(op) => ("U32", op.name()),
            Self::Integer(kind, op) => op.name(kind),
        }
    }

    fn signature(self, tx: &mut Transaction<'_>, empty: Row) -> Result<Ty, Error> {
        let (argument, result) = match self {
            Self::Integer(kind, op) => return op.signature(kind, tx, empty),
            Self::Projection(field) => {
                let left = tx.alloc(Shape::Variable)?;
                let right = tx.alloc(Shape::Variable)?;
                let pair = tx.alloc(Shape::Pair(left, right))?;
                (
                    pair,
                    match field {
                        ProjectionField::First => left,
                        ProjectionField::Second => right,
                    },
                )
            }
            Self::Range(op) => {
                use RangeOp::*;
                let input = match op {
                    StringBytes | StringLen | StringGet | RuneCount => Shape::String,
                    BytesLen | BytesGet | IsUtf8 => Shape::Bytes,
                };
                let result = match op {
                    StringBytes => tx.alloc(Shape::Bytes)?,
                    StringLen | BytesLen | RuneCount => tx.alloc(Shape::I32)?,
                    IsUtf8 => tx.alloc(Shape::Bool)?,
                    StringGet | BytesGet => {
                        let argument = tx.alloc(Shape::I32)?;
                        let byte = tx.alloc(Shape::Byte)?;
                        let result = tx.alloc(Shape::Option(byte))?;
                        tx.alloc(Shape::Arrow {
                            argument,
                            latent: empty,
                            result,
                        })?
                    }
                };
                (tx.alloc(input)?, result)
            }
            Self::ByteOfI32 => {
                let byte = tx.alloc(Shape::Byte)?;
                (tx.alloc(Shape::I32)?, tx.alloc(Shape::Option(byte))?)
            }
            Self::ByteToI32 => (tx.alloc(Shape::Byte)?, tx.alloc(Shape::I32)?),
            Self::OptionFold => {
                // b -> (a ->{e} b) -> Option a ->{e} b. Ordinary application
                // accumulates all argument evaluations. Only the last arrow
                // exposes the callback body, even if the option may be absent.
                let a = tx.alloc(Shape::Variable)?;
                let b = tx.alloc(Shape::Variable)?;
                let effects = tx.unknown()?;
                let option = tx.alloc(Shape::Option(a))?;
                let callback = tx.alloc(Shape::Arrow {
                    argument: a,
                    latent: effects,
                    result: b,
                })?;
                let last = tx.alloc(Shape::Arrow {
                    argument: option,
                    latent: effects,
                    result: b,
                })?;
                (
                    b,
                    tx.alloc(Shape::Arrow {
                        argument: callback,
                        latent: empty,
                        result: last,
                    })?,
                )
            }
            Self::I32Bit(op) | Self::U32Bit(op) => {
                let kind = if matches!(self, Self::I32Bit(_)) {
                    IntegerKind::I32
                } else {
                    IntegerKind::U32
                };
                let word = tx.alloc(Shape::Integer(kind))?;
                let count = if kind == IntegerKind::I32
                    || matches!(op, BitOp::And | BitOp::Or | BitOp::Xor)
                {
                    word
                } else {
                    tx.alloc(Shape::I32)?
                };
                match op {
                    BitOp::Popcount => (word, count),
                    BitOp::And | BitOp::Or | BitOp::Xor | BitOp::Shl | BitOp::Shr => {
                        let first = if matches!(op, BitOp::Shl | BitOp::Shr) {
                            count
                        } else {
                            word
                        };
                        (
                            first,
                            tx.alloc(Shape::Arrow {
                                argument: word,
                                latent: empty,
                                result: word,
                            })?,
                        )
                    }
                }
            }
        };
        tx.alloc(Shape::Arrow {
            argument,
            latent: empty,
            result,
        })
    }
}

/// A declaration site supplied by the caller, independent of the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionDeclaration {
    pub field: ProjectionField,
    pub origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrdinaryDeclaration {
    pub kind: OrdinaryKind,
    pub origin: Origin,
}

impl From<&ProjectionDeclaration> for OrdinaryDeclaration {
    fn from(d: &ProjectionDeclaration) -> Self {
        Self {
            kind: OrdinaryKind::Projection(d.field),
            origin: d.origin.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Projection<'a> {
    pub id: BindingId,
    pub field: ProjectionField,
    pub origin: &'a Origin,
}

/// Positive evidence for a registered declaration in this analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ordinary<'a> {
    pub id: BindingId,
    pub kind: OrdinaryKind,
    pub origin: &'a Origin,
}

impl<'a> Ordinary<'a> {
    fn projection(self) -> Option<Projection<'a>> {
        let OrdinaryKind::Projection(field) = self.kind else {
            return None;
        };
        Some(Projection {
            id: self.id,
            field,
            origin: self.origin,
        })
    }
}

pub(super) struct Registered {
    pub(super) id: BindingId,
    declaration: OrdinaryDeclaration,
}

impl Registered {
    pub(super) fn view(&self) -> Ordinary<'_> {
        Ordinary {
            id: self.id,
            kind: self.declaration.kind,
            origin: &self.declaration.origin,
        }
    }
}

impl Analysis<'_> {
    /// Source aliases have their own source facts. Follow the instance's
    /// declaration ID to inspect the registered target.
    pub fn ordinary(&self, id: BindingId) -> Option<Ordinary<'_>> {
        let registered = self.tables.ordinary.get(id.index as usize)?;
        (registered.id == id).then(|| registered.view())
    }

    /// Includes unused declarations, in selection order.
    pub fn ordinaries(&self) -> impl ExactSizeIterator<Item = Ordinary<'_>> {
        self.tables.ordinary.iter().map(Registered::view)
    }

    pub fn projection(&self, id: BindingId) -> Option<Projection<'_>> {
        self.ordinary(id)?.projection()
    }

    /// Filter the bounded prefix without allocating or changing relative order.
    pub fn projections(&self) -> impl ExactSizeIterator<Item = Projection<'_>> {
        let mut items = self.ordinaries().filter_map(Ordinary::projection);
        let count = self.ordinaries().filter_map(Ordinary::projection).count();
        (0..count).map(move |_| items.next().unwrap())
    }
}

impl Tables {
    // Skip the complete ordinary prefix or every older session slot.
    // Always check the full handle, including its birth.
    pub(super) fn binding(&self, id: BindingId) -> Option<&Binding> {
        let index = (id.index as usize).checked_sub(self.first_binding)?;
        self.bindings.get(index).filter(|b| b.id == id)
    }

    pub(super) fn qualified(
        &self,
        tx: &mut Transaction<'_>,
        module: &str,
        member: &str,
        linked: Option<&[LinkedModule]>,
        ordinary: &[Registered],
    ) -> Result<BindingId, Problem> {
        // A resolved source module owns its namespace. Its missing members do
        // not fall back to a compiler primitive with a familiar spelling.
        if let Some(linked_modules) = linked {
            for linked in linked_modules.iter() {
                tx.charge(1)?;
                if linked.module.len() != module.len() {
                    continue;
                }
                tx.charge(module.len())?;
                if linked.module != module {
                    continue;
                }
                for export in &linked.exports {
                    tx.charge(1)?;
                    if export.name.len() == member.len() {
                        tx.charge(member.len())?;
                        if export.name == member {
                            return Ok(export.binding);
                        }
                    }
                }
                return Err(Problem::Unsupported);
            }
        }
        // Compare each module name once, including on misses. The Pair path
        // keeps the original module check followed by one check per member.
        // Preserve the work of unselected List and Map calls. Only matching
        // integer or range namespaces need an additional registry lookup.
        let extra = match module {
            "I64" | "U64" | "U8" | "String" | "Bytes" if !ordinary.is_empty() => Some(module),
            _ => None,
        };
        for namespace in ["Pair", "Byte", "Option", "I32", "U32"]
            .into_iter()
            .chain(extra)
        {
            tx.charge(1)?;
            if namespace.len() != module.len() {
                continue;
            }
            tx.charge(module.len())?;
            if namespace != module {
                continue;
            }
            for registered in ordinary {
                tx.charge(1)?;
                let (owner, candidate) = registered.declaration.kind.name();
                if owner == namespace && candidate.len() == member.len() {
                    tx.charge(member.len())?;
                    if candidate == member {
                        return Ok(registered.id);
                    }
                }
            }
            break;
        }
        if !self.pinned.is_empty() {
            for namespace in ["List", "Map"] {
                tx.charge(1)?;
                if namespace.len() != module.len() {
                    continue;
                }
                tx.charge(module.len())?;
                if namespace != module {
                    continue;
                }
                for registered in &self.pinned {
                    tx.charge(1)?;
                    let (owner, candidate) = registered.declaration.kind.name();
                    if owner == namespace && candidate.len() == member.len() {
                        tx.charge(member.len())?;
                        if candidate == member {
                            return Ok(registered.id);
                        }
                    }
                }
                break;
            }
        }
        Err(Problem::Unsupported)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) enum Selection<'a> {
    #[default]
    Empty,
    Projections(&'a [ProjectionDeclaration]),
    Ordinary(&'a [OrdinaryDeclaration]),
    Pinned(&'a [PinnedDeclaration]),
}

pub(super) struct Installed {
    pub ordinary: Vec<Registered>,
    pub pinned: Vec<pinned::Registered>,
}

impl Selection<'_> {
    pub(super) fn install(self, tx: &mut Transaction<'_>, empty: Row) -> Result<Installed, Error> {
        if let Self::Pinned(declarations) = self {
            return Ok(Installed {
                ordinary: Vec::new(),
                pinned: pinned::install(tx, empty, declarations)?,
            });
        }
        let len = match self {
            Self::Empty => {
                return Ok(Installed {
                    ordinary: Vec::new(),
                    pinned: Vec::new(),
                })
            }
            Self::Projections(p) => p.len(),
            Self::Ordinary(d) => d.len(),
            Self::Pinned(_) => unreachable!(),
        };
        if len == 0 {
            return Ok(Installed {
                ordinary: Vec::new(),
                pinned: Vec::new(),
            });
        }
        tx.charge(1)?;
        if len > MAX_ORDINARY || (matches!(self, Self::Projections(_)) && len > 2) {
            return Err(Error::InvalidHandle);
        }
        // Prepay validation, every pair comparison and all registry slots
        // before any allocation or installation, including invalid profiles.
        tx.charge(2 * len + len * (len - 1) / 2)?;
        let get = |i: usize| match self {
            Self::Projections(p) => OrdinaryDeclaration::from(&p[i]),
            Self::Ordinary(d) => d[i].clone(),
            Self::Empty | Self::Pinned(_) => unreachable!(),
        };
        for i in 0..len {
            let d = get(i);
            if d.origin.span.start > d.origin.span.end
                || (0..i).any(|j| {
                    let prior = get(j);
                    prior.kind == d.kind || prior.origin == d.origin
                })
            {
                return Err(Error::InvalidHandle);
            }
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(len)
            .map_err(|_| Error::Allocation)?;
        for i in 0..len {
            let declaration = get(i);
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
            entries.push(Registered { id, declaration });
        }
        Ok(Installed {
            ordinary: entries,
            pinned: Vec::new(),
        })
    }
}
