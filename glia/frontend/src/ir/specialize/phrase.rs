//! Admission for an exclusive checked session phrase. Only the checked input
//! borrows syntax. The resulting operations own their operands and sites.
//! Graph identities belong to the originating session, and become durable only
//! at begin_evaluation. Never publish a plan from an abandoned preparation.
use super::{Action, Budget, Id, Node, Op, Planner, Program, Scalar, Task, ValueKind};
pub use super::{Failure, Limits};
use crate::analysis::{session::Checked, ArithmeticOperator};
use crate::types::{JoinOperand, Judgment, Origin};
use crate::{Expression, Phrase, Span};

#[cfg(test)]
mod tests;

/// Stack operations in execution order. Infix consumes right, then left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    I32(i32),
    Arithmetic(ArithmeticOperator),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Operation {
    pub kind: Kind,
    pub origin: Origin,
    pub result: Judgment,
    /// Exact checker occurrence and token span for an arithmetic step.
    pub arithmetic: Option<(JoinOperand, Span)>,
}

#[derive(Debug)]
pub struct Plan {
    operations: Vec<Operation>,
    judgment: Judgment,
    effect: JoinOperand,
    requested: usize,
}

impl Plan {
    pub fn operations(&self) -> &[Operation] {
        &self.operations
    }

    pub fn judgment(&self) -> Judgment {
        self.judgment
    }

    pub fn effect(&self) -> JoinOperand {
        self.effect
    }

    /// Heap capacity held by this plan, excluding the inline Plan and the
    /// session graph. The caller accounts for the containing storage.
    pub fn retained_bytes(&self) -> usize {
        self.operations.capacity() * size_of::<Operation>()
    }

    /// Cumulative bytes requested during admission, including scratch space.
    pub fn requested_bytes(&self) -> usize {
        self.requested
    }
}

/// Pass the allowance lent by Session::prepare. Admission never starts
/// evaluation and never reads the caller's opaque runtime values.
pub fn plan<V>(checked: &Checked<'_, V>, work: &mut u32, limits: Limits) -> Result<Plan, Failure> {
    let mut budget = Budget::new(work, limits);
    let (program, root) = build(checked, &mut budget)?;
    let mut planner = Planner::new(&program, budget.work, limits);
    planner.budget.usage = budget.usage;
    let mut draft = planner.root_draft()?;
    let mut tasks = Vec::new();
    planner.schedule(&mut tasks, Task::Eval(root, false))?;
    planner.drain(&mut draft, &mut tasks)?;

    let mut operations = Vec::new();
    for action in draft.actions {
        let op = match action {
            // The owned operand stack already preserves the left value.
            Action::BeginRhs(_) => continue,
            Action::Value(node, ValueKind::Scalar(Scalar::I32)) => {
                let Op::Integer(value) = node.op else {
                    return Err(Failure::InconsistentAnalysis);
                };
                Operation {
                    kind: Kind::I32(value),
                    origin: planner.origin(&node.span),
                    result: node.judgment,
                    arithmetic: None,
                }
            }
            Action::Arithmetic(step) => Operation {
                kind: Kind::Arithmetic(step.operator),
                origin: planner.origin(&step.span),
                result: step.result,
                arithmetic: Some((step.effect, step.operator_span.clone())),
            },
            _ => return Err(Failure::InconsistentAnalysis),
        };
        planner.budget.push(&mut operations, op)?;
    }
    Ok(Plan {
        operations,
        judgment: checked.judgment,
        effect: checked.effect,
        requested: planner.budget.usage.requested,
    })
}

// Normalize the checked arena once, without an entry declaration or text.
fn build<'a, V>(
    checked: &'a Checked<'_, V>,
    budget: &mut Budget<'_>,
) -> Result<(Program<'a>, Id), Failure> {
    let revision = checked.revision;
    let unsupported = |span| {
        Failure::Unsupported(Origin {
            source: revision,
            span,
        })
    };
    let root = match checked.parsed.root() {
        Phrase::Expression(expr) => expr,
        Phrase::Definition(def) => return Err(unsupported(def.span)),
        Phrase::Group(group) => return Err(unsupported(group.span())),
        Phrase::Types(types) => return Err(unsupported(types[0].span.clone())),
    };
    let mut nodes = Vec::new();
    let mut steps = Vec::new();
    for expr in root.arena_expressions() {
        budget.charge(1)?;
        let fact = checked.fact(expr).ok_or(Failure::InconsistentAnalysis)?;
        let op = match expr.kind() {
            Expression::Integer(value) => Op::Integer(value),
            Expression::Group(child) if child.index() < expr.index() => {
                Op::Group(Id(child.index()))
            }
            Expression::Negate(_, first) | Expression::Infix(first, _) => {
                let observed = checked
                    .arithmetic(expr)
                    .ok_or(Failure::InconsistentAnalysis)?;
                let start = u32::try_from(steps.len()).map_err(|_| Failure::StorageLimit)?;
                if observed.len() == 0 {
                    return Err(Failure::InconsistentAnalysis);
                }
                for step in
                    crate::ir::build::checked_steps(expr, first, fact.judgment, observed, |x| {
                        checked.parsed.owns(x)
                    })
                {
                    budget.push(&mut steps, step.ok_or(Failure::InconsistentAnalysis)?)?;
                }
                Op::Arithmetic {
                    first: Id(first.index()),
                    start,
                    end: u32::try_from(steps.len()).map_err(|_| Failure::StorageLimit)?,
                }
            }
            _ => return Err(unsupported(expr.span())),
        };
        budget.push(
            &mut nodes,
            Node {
                span: expr.span(),
                scope: fact.scope,
                judgment: fact.judgment,
                op,
            },
        )?;
    }
    let program = Program {
        source: "",
        revision,
        graph: checked.graph,
        entry: None,
        definitions: Vec::new(),
        top_level: 0,
        nodes,
        steps,
        stages: Vec::new(),
        pipes: Vec::new(),
        parameters: Vec::new(),
        callbacks: Vec::new(),
        patterns: Vec::new(),
        match_arms: Vec::new(),
        list_items: Vec::new(),
        collections: Vec::new(),
        ordinary_bindings: Vec::new(),
        pinned_bindings: Vec::new(),
    };
    Ok((program, Id(root.index())))
}
