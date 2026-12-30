//! A selected prelude supplies signatures only. It grants no runtime authority.
use super::{Analysis, Detail, Problem};
use crate::types::{JoinOperand, Judgment, Origin, Row, Shape, Transaction, Ty};
use crate::{Expr, Name, Operation, Span, Type};

pub(crate) type OperationContract = (
    &'static str,
    bool,
    &'static str,
    bool,
    &'static [(&'static str, Option<&'static str>)],
);

/// Compiler primitive contract selected explicitly for an operation
/// declaration. Recognition is by the resolved declaration identity and this
/// validated contract, never by spelling, signature matching alone or source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationKind {
    ReadByte,
    WriteByte,
    WriteString,
}

/// One caller-selected primitive contract anchored at a prelude declaration site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationDeclaration {
    pub kind: OperationKind,
    pub origin: Origin,
}

/// Use a revision distinct from the command revision to distinguish diagnostic spans.
#[derive(Clone, Copy, Debug)]
pub struct Prelude<'s> {
    pub source: &'s str,
    pub revision: u32,
    pub contracts: &'s [OperationDeclaration],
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
    kinds: Vec<Option<OperationKind>>,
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

    /// The explicit primitive contract for this exact operation declaration
    /// identity, if the caller selected one. No spelling or signature inference
    /// is performed here.
    pub fn operation_kind(&self, id: OperationId) -> Option<OperationKind> {
        let ops = self.tables.operations.as_ref()?;
        if id.birth != ops.birth {
            return None;
        }
        ops.kinds.get(id.index).copied().flatten()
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
        "Byte" | "u8" => Shape::Byte,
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

fn signature_matches(ty: &Type, name: &str, option: bool) -> bool {
    ty.option.is_some() == option
        && (ty.name.value == name || (name == "Byte" && scalar(ty) == Some(Shape::Byte)))
}

fn effects_match(op: &Operation, expected: &[(&str, Option<&str>)]) -> bool {
    if op.effects.value.len() != expected.len() {
        return false;
    }
    expected.iter().all(|&(name, argument)| {
        op.effects
            .value
            .iter()
            .filter(|effect| {
                effect.name.value == name
                    && effect.argument.as_ref().map(|a| a.value.as_str()) == argument
            })
            .count()
            == 1
    })
}

impl OperationKind {
    pub(crate) fn contract(self) -> OperationContract {
        match self {
            Self::ReadByte => (
                "unit",
                false,
                "Byte",
                true,
                &[
                    ("input", None),
                    ("suspend", None),
                    ("fail", Some("ReadError")),
                ],
            ),
            Self::WriteByte => (
                "Byte",
                false,
                "unit",
                false,
                &[
                    ("output", None),
                    ("suspend", None),
                    ("fail", Some("WriteError")),
                ],
            ),
            Self::WriteString => (
                "string",
                false,
                "unit",
                false,
                &[
                    ("output", None),
                    ("suspend", None),
                    ("fail", Some("WriteError")),
                ],
            ),
        }
    }
}

impl Operations {
    pub fn select(
        tx: &mut Transaction<'_>,
        source: u32,
        declarations: Vec<Operation>,
        contracts: &[OperationDeclaration],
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
        let mut kinds = Vec::new();
        kinds
            .try_reserve_exact(declarations.len())
            .map_err(|_| Problem::Solver(crate::types::Error::Allocation))?;
        kinds.resize(declarations.len(), None);
        for (index, contract) in contracts.iter().enumerate() {
            let invalid = || Problem::UnsupportedType(contract.origin.clone());
            tx.charge(2)?;
            if contract.origin.source != source
                || contract.origin.span.start > contract.origin.span.end
                || contracts[..index]
                    .iter()
                    .any(|prior| prior.kind == contract.kind || prior.origin == contract.origin)
            {
                return Err(invalid());
            }
            let declaration = declarations
                .iter()
                .position(|op| name_span(&op.name) == contract.origin.span)
                .ok_or_else(invalid)?;
            if kinds[declaration].is_some() {
                return Err(invalid());
            }
            let op = &declarations[declaration];
            let (input, input_option, output, output_option, effects) = contract.kind.contract();
            if !signature_matches(&op.input, input, input_option)
                || !signature_matches(&op.output, output, output_option)
                || !effects_match(op, effects)
            {
                return Err(invalid());
            }
            kinds[declaration] = Some(contract.kind);
        }
        Ok(Self {
            birth: tx.birth(),
            declarations,
            kinds,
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
