//! Read checked forward application in evaluation order. The syntax owns
//! pipe and stage spans. Applications retain the ordered joins and call
//! operands for each stage.
use super::{Application, Detail, Fact, Tables};
use crate::{Expr, Expression, Span};

#[derive(Clone, Copy)]
pub enum PipeOperand<'a> {
    /// The original input expression of the pipeline.
    Expression(Expr<'a>),
    /// The result of the preceding zero-based stage.
    Previous(usize),
}

/// One input-first forward stage. `application.argument` is the input value
/// and `application.callee` is the stage transformation. `span` covers the
/// pipe input through this stage, matching the stage join origins.
pub struct PipeStep<'a> {
    pub pipe: Span,
    pub span: Span,
    pub stage: Expr<'a>,
    pub input: PipeOperand<'a>,
    pub application: &'a Application,
}

pub struct PipeSteps<'a> {
    expr: Expr<'a>,
    first: Expr<'a>,
    links: crate::syntax::PipeStages<'a>,
    indices: &'a [u32],
    applications: &'a [Application],
    remaining: std::ops::Range<usize>,
}

impl Tables {
    pub(super) fn pipe<'a>(&'a self, expr: Expr<'a>, fact: &'a Fact) -> Option<PipeSteps<'a>> {
        let (Expression::Pipe(first, links), Detail::Pipe(start)) = (expr.kind(), fact.detail)
        else {
            return None;
        };
        let count = links.len();
        let indices = self.pipes.get(start..start.checked_add(count)?)?;
        Some(PipeSteps {
            expr,
            first,
            links,
            indices,
            applications: &self.stages,
            remaining: 0..count,
        })
    }
}

impl<'a> PipeSteps<'a> {
    /// Constant-time access by absolute stage index, independent of iteration.
    pub fn get(&self, index: usize) -> Option<PipeStep<'a>> {
        if index >= self.indices.len() {
            return None;
        }
        let (pipe, stage) = self.links.get(index)?;
        let application = self.applications.get(*self.indices.get(index)? as usize)?;
        Some(PipeStep {
            pipe,
            span: self.expr.span().start..stage.span().end,
            stage,
            input: if index == 0 {
                PipeOperand::Expression(self.first)
            } else {
                PipeOperand::Previous(index - 1)
            },
            application,
        })
    }
}

impl<'a> Iterator for PipeSteps<'a> {
    type Item = PipeStep<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth(n)?;
        self.get(index)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.remaining.size_hint()
    }
}

impl DoubleEndedIterator for PipeSteps<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.remaining.nth_back(n)?;
        self.get(index)
    }
}

impl ExactSizeIterator for PipeSteps<'_> {}
