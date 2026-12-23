//! A selected prelude supplies signatures only. It grants no runtime authority.
use super::{Analysis, Detail, Problem};
use crate::types::{JoinOperand, Judgment, Origin, Row, Shape, Transaction, Ty};
use crate::{Expr, Name, Operation, Span, Type};

/// Use a revision distinct from the command revision to distinguish diagnostic spans.
#[derive(Clone, Copy, Debug)]
pub struct Prelude<'s> {
    pub source: &'s str,
    pub revision: u32,
}

/// A declaration in a single committed analysis, independent of spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OperationId {
    index: usize,
    birth: u32,
}

/// One source occurrence. The ordered join retains both operands even when
/// its physical result is identical to one of them.
#[derive(Debug)]
pub struct OperationUse {
    pub declaration: OperationId,
    pub span: Span,
    pub argument: Judgment,
    pub result: Judgment,
    /// Only the signature labels, anchored at this perform occurrence.
    pub declared: Row,
    /// Argument evaluation followed by the declared effects.
    pub effect: JoinOperand,
}

pub(super) struct Operations {
    birth: u32,
    declarations: Vec<Operation>,
    pub uses: Vec<OperationUse>,
}

impl<'s> Analysis<'s> {
    pub fn prelude(&self) -> Option<Prelude<'s>> {
        self.prelude
    }

    /// Declarations in prelude order, including unused signatures.
    pub fn operations(&self) -> impl Iterator<Item = (OperationId, &Operation)> {
        self.tables.operations.iter().flat_map(|ops| {
            ops.declarations.iter().enumerate().map(|(index, op)| {
                (
                    OperationId {
                        index,
                        birth: ops.birth,
                    },
                    op,
                )
            })
        })
    }

    pub fn operation(&self, id: OperationId) -> Option<&Operation> {
        let ops = self.tables.operations.as_ref()?;
        if id.birth != ops.birth {
            return None;
        }
        ops.declarations.get(id.index)
    }

    /// The caller can inspect the name and argument spans on the same Expr.
    pub fn performed(&self, expr: Expr<'_>) -> Option<&OperationUse> {
        let Detail::Perform(index) = self.fact(expr)?.detail else {
            return None;
        };
        self.tables.operations.as_ref()?.uses.get(index)
    }
}

fn name_span(name: &Name) -> Span {
    name.module.as_ref().unwrap_or(&name.member).span.start..name.member.span.end
}

fn find(
    tx: &mut Transaction<'_>,
    ops: &[Operation],
    name: &Name,
) -> Result<Option<usize>, Problem> {
    let parts = |n: &Name| {
        (
            n.module.as_ref().map_or(0, |m| m.value.len()),
            n.member.value.len(),
        )
    };
    let lengths = parts(name);
    for (index, op) in ops.iter().enumerate() {
        tx.charge(1)?;
        if parts(&op.name) == lengths {
            tx.charge(lengths.0 + lengths.1)?;
            if op.name.member.value == name.member.value
                && op.name.module.as_ref().map(|m| &m.value)
                    == name.module.as_ref().map(|m| &m.value)
            {
                return Ok(Some(index));
            }
        }
    }
    Ok(None)
}

fn scalar(ty: &Type) -> Option<Shape> {
    Some(match ty.name.value.as_str() {
        "unit" => Shape::Unit,
        "i32" => Shape::I32,
        "bool" => Shape::Bool,
        "Byte" => Shape::Byte,
        "string" => Shape::String,
        _ => return None,
    })
}

pub(super) fn signature_type(tx: &mut Transaction<'_>, ty: &Type) -> Result<Ty, Problem> {
    let inner = tx.alloc(scalar(ty).expect("validated signature"))?;
    Ok(if ty.option.is_some() {
        tx.alloc(Shape::Option(inner))?
    } else {
        inner
    })
}

impl Operations {
    pub fn select(
        tx: &mut Transaction<'_>,
        source: u32,
        declarations: Vec<Operation>,
    ) -> Result<Self, Problem> {
        for (i, op) in declarations.iter().enumerate() {
            tx.charge(1)?;
            if find(tx, &declarations[..i], &op.name)?.is_some() {
                return Err(Problem::DuplicateOperation(Origin {
                    source,
                    span: name_span(&op.name),
                }));
            }
            for ty in [&op.input, &op.output] {
                if scalar(ty).is_none() {
                    return Err(Problem::UnsupportedType(Origin {
                        source,
                        span: ty.name.span.clone(),
                    }));
                }
            }
        }
        Ok(Self {
            birth: tx.birth(),
            declarations,
            uses: Vec::new(),
        })
    }

    pub fn lookup(
        &self,
        tx: &mut Transaction<'_>,
        name: &Name,
        span: &mut Span,
    ) -> Result<OperationId, Problem> {
        *span = name_span(name);
        let index = find(tx, &self.declarations, name)?.ok_or(Problem::Unresolved)?;
        Ok(OperationId {
            index,
            birth: self.birth,
        })
    }

    pub fn get(&self, id: OperationId) -> &Operation {
        &self.declarations[id.index]
    }
}
