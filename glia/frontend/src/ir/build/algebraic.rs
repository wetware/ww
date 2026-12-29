//! Normalize nominal and tuple facts. Constructor identity comes from the
//! checker, including for a local declaration named Some or None.
use super::{checked_join, push, Builder, Failure, Id, Op};
use crate::ir::{ConstructorUse, TupleField};
use crate::types::{ConstructorId, Error, Origin, Shape, Ty};
use crate::{Arguments, Expr, Span};

fn invalid(source: u32, span: &Span) -> Failure {
    Failure::InconsistentAnalysis(Origin {
        source,
        span: span.clone(),
    })
}

fn failure(error: Error, source: u32, span: &Span) -> Failure {
    match error {
        Error::WorkLimit => Failure::WorkLimit,
        Error::Allocation => Failure::Allocation,
        _ => invalid(source, span),
    }
}

impl<'a, 's: 'a> Builder<'a, 's, '_> {
    /// A named constructor can be the head of an ordinary application.
    /// A pattern or direct Some expression already supplies its payload shape.
    pub(super) fn constructor(
        &mut self,
        id: ConstructorId,
        ty: Ty,
        applied: Option<bool>,
        span: &Span,
    ) -> Result<u32, Failure> {
        let a = self.analysis;
        let source = self.revision;
        let bad = || invalid(source, span);
        self.charge(1)?;
        let owner = id.declaration();
        let declaration = if let Some(local) = a
            .type_declarations()
            .get(owner.ordinal() as usize)
            .filter(|d| d.id == owner)
        {
            local
        } else {
            let links = a
                .meta
                .as_ref()
                .and_then(|m| m.linked.as_deref())
                .ok_or_else(bad)?;
            crate::analysis::linked_declaration(links, owner, self.work)
                .map_err(|e| failure(e, source, span))?
                .ok_or_else(bad)?
        };
        let constructor = declaration.constructor_by_id(id).ok_or_else(bad)?;
        let shape = |ty, work: &mut u32| {
            a.graph()
                .resolve(ty, work)
                .map(|(_, s)| s)
                .map_err(|e| failure(e, source, span))
        };
        let (result, payload) = match (shape(ty, self.work)?, applied) {
            (Shape::Arrow { result, .. }, None) => (shape(result, self.work)?, true),
            (shape, applied) => (shape, applied.unwrap_or(false)),
        };
        let Shape::Nominal {
            declaration: actual,
            arguments,
        } = result
        else {
            return Err(bad());
        };
        if actual != owner
            || constructor.payload.is_some() != payload
            || a.graph().arguments(arguments).map(<[_]>::len) != Some(declaration.parameters.len())
        {
            return Err(bad());
        }
        let site = self.algebraic.constructors.len() as u32;
        push(
            self.work,
            &mut self.algebraic.constructors,
            ConstructorUse { id, arguments },
        )?;
        Ok(site)
    }

    pub(super) fn tuple(
        &mut self,
        expr: Expr<'a>,
        fields: Arguments<'a>,
    ) -> Result<Op<'a>, Failure> {
        let a = self.analysis;
        let source = self.revision;
        let span = expr.span();
        let bad = || invalid(source, &span);
        let ty = a.fact(expr).ok_or_else(bad)?.judgment.ty;
        let (_, Shape::Tuple(args)) = a
            .graph()
            .resolve(ty, self.work)
            .map_err(|e| failure(e, source, &span))?
        else {
            return Err(bad());
        };
        let count = fields.iter().len();
        if count < 3 || a.graph().arguments(args).map(<[_]>::len) != Some(count) {
            return Err(bad());
        }
        // Follow the left spine by exact join identity. No span search, even
        // when all components evaluate with the same empty row.
        let mut prefix = a.effect(expr).ok_or_else(bad)?;
        let start = self.algebraic.fields.len();
        self.charge(count)?;
        for (i, field) in fields.iter().enumerate().rev() {
            let effect = a.effect(field).ok_or_else(bad)?;
            if field.index() >= expr.index() {
                return Err(bad());
            }
            push(
                self.work,
                &mut self.algebraic.fields,
                TupleField {
                    expr: Id(field.index()),
                    prefix,
                },
            )?;
            if i == 0 {
                if prefix != effect {
                    return Err(bad());
                }
            } else {
                let origin = Origin {
                    source,
                    span: span.start..field.span().end,
                };
                let join =
                    checked_join(a.graph(), prefix, &origin, prefix.row()).ok_or_else(bad)?;
                if join.right != effect {
                    return Err(bad());
                }
                prefix = join.left;
            }
        }
        self.algebraic.fields[start..].reverse();
        Ok(Op::Tuple {
            start: start as u32,
            len: count as u32,
        })
    }
}
