//! Deferred integer constraints, scoped defaulting and literal validation.
use super::*;
use crate::numeric::{Integer, IntegerKind};

struct Literal {
    negative: bool,
    magnitude: Option<u64>,
}

enum Requirement {
    Integer,
    Literal(Literal),
    Negation,
}

struct Constraint {
    ty: Ty,
    span: Span,
    requirement: Requirement,
}

pub(super) struct Constraints {
    entries: Vec<Constraint>,
}

impl Constraints {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(super) fn mark(&self) -> usize {
        self.entries.len()
    }
}

impl<'f> Checker<'_, 'f, '_> {
    fn deferred(&mut self, span: Span, requirement: Requirement) -> Result<Ty> {
        self.tx.charge(1)?;
        let ty = self.tx.integer_variable()?;
        push(
            &mut self.numbers.entries,
            Constraint {
                ty,
                span,
                requirement,
            },
        )?;
        Ok(ty)
    }

    pub(super) fn integer(&mut self, span: Span) -> Result<Ty> {
        self.deferred(span, Requirement::Integer)
    }

    pub(super) fn literal(
        &mut self,
        span: Span,
        negative: bool,
        magnitude: Option<u64>,
    ) -> Result<Ty> {
        self.deferred(
            span,
            Requirement::Literal(Literal {
                negative,
                magnitude,
            }),
        )
    }

    pub(super) fn negated(&mut self, span: Span) -> Result<Ty> {
        self.deferred(span, Requirement::Negation)
    }

    pub(super) fn finish_numbers(&mut self, mark: usize) -> Result<()> {
        if mark == self.numbers.entries.len() {
            return Ok(());
        }
        let old = self.span.clone();
        for constraint in self.numbers.entries.drain(mark..) {
            self.tx.charge(1)?;
            *self.span = constraint.span.clone();
            let kind = self.tx.finish_integer(constraint.ty)?;
            match constraint.requirement {
                Requirement::Integer => {}
                Requirement::Literal(literal) => {
                    if literal
                        .magnitude
                        .and_then(|m| Integer::from_magnitude(kind, literal.negative, m))
                        .is_none()
                    {
                        return Err(Problem::IntegerRange(kind));
                    }
                }
                Requirement::Negation => {
                    if matches!(kind, IntegerKind::U8 | IntegerKind::U32 | IntegerKind::U64) {
                        return Err(Problem::UnsignedNegation(kind));
                    }
                }
            }
        }
        *self.span = old;
        Ok(())
    }
}
