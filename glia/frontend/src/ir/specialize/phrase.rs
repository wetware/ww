//! Admission for an exclusive checked session phrase. Only the checked input
//! borrows syntax. The resulting operations own their operands and sites.
//! Graph identities belong to the originating session, and become durable only
//! at begin_evaluation. Never publish a plan from an abandoned preparation.
use super::{Action, Budget, Id, Node, Op, Planner, Program, Scalar, Task, ValueKind};
pub use super::{Failure, Limits};
use crate::analysis::{session::Checked, ArithmeticOperator};
use crate::ir::{build::checked_join, Stage};
use crate::types::{BindingId, Graph, InstanceId, JoinOperand, Judgment, Origin, Ty};
mod bindings;
use crate::{Expression, Phrase, Span};
pub use bindings::{Call, Declaration, Dependency, Reference};

#[cfg(test)]
mod tests;

/// Stack operations in execution order. Infix consumes right, then left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    Unit,
    I32(i32),
    Load(Reference),
    Call(Reference),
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
    declaration: Option<Declaration>,
    dependencies: Vec<Dependency>,
    calls: Vec<Call>,
    judgment: Judgment,
    effect: JoinOperand,
    requested: usize,
}

impl Plan {
    pub fn operations(&self) -> &[Operation] {
        &self.operations
    }

    pub fn definition(&self) -> Option<&Declaration> {
        self.declaration.as_ref()
    }

    /// Unique prior bindings, including intermediate aliases and their targets.
    /// This is identity evidence. Retain the values addressed by each
    /// Reference.binding (excluding the formal), not intermediate aliases.
    /// The published handle already owns any transitive captures.
    pub fn dependencies(&self) -> &[Dependency] {
        &self.dependencies
    }

    pub fn calls(&self) -> &[Call] {
        &self.calls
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
            + self.dependencies.capacity() * size_of::<Dependency>()
            + self.calls.capacity() * size_of::<Call>()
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
    let unsupported = |span| {
        Failure::Unsupported(Origin {
            source: checked.revision,
            span,
        })
    };
    let body = match checked.parsed.root() {
        Phrase::Expression(expr) => expr,
        Phrase::Definition(def) if !def.recursive => def.body,
        Phrase::Definition(def) => return Err(unsupported(def.span)),
        Phrase::Group(group) => return Err(unsupported(group.span())),
        Phrase::Types(types) => return Err(unsupported(types[0].span.clone())),
    };
    let declaration = bindings::declaration(checked, &mut budget)?;
    let parameter = declaration.as_ref().and_then(|d| d.parameter);
    let mut prior = Vec::new();
    let (program, root) = build(checked, &mut budget, body, parameter, &mut prior)?;
    let dependencies = bindings::dependencies(checked, prior, &mut budget)?;
    let mut planner = Planner::new(&program, budget.work, limits);
    planner.budget.usage = budget.usage;
    let mut draft = planner.root_draft()?;
    let mut tasks = Vec::new();
    planner.schedule(&mut tasks, Task::Eval(root, parameter.is_some()))?;
    planner.drain(&mut draft, &mut tasks)?;

    let mut operations = Vec::new();
    let mut calls = Vec::new();
    for action in draft.actions {
        let op = match action {
            // The owned operand stack already preserves the left value.
            Action::BeginRhs(_) => continue,
            Action::Value(node, kind) => {
                let kind = match (node.op, kind) {
                    (Op::Integer(value), ValueKind::Scalar(Scalar::I32)) => Kind::I32(value),
                    (Op::Unit, ValueKind::UNIT) => Kind::Unit,
                    _ => return Err(Failure::InconsistentAnalysis),
                };
                Operation {
                    kind,
                    origin: planner.origin(&node.span),
                    result: node.judgment,
                    arithmetic: None,
                }
            }
            Action::Session { reference, call } => {
                let Op::Session(instance) = reference.op else {
                    return Err(Failure::InconsistentAnalysis);
                };
                let operand = Reference {
                    binding: instance.binding,
                    original: program.graph.original(instance.binding)?,
                    instance: instance.id,
                };
                let node = call.map_or(reference, |(node, _)| node);
                let origin = planner.origin(&node.span);
                let kind = if let Some((call, tail)) = call {
                    let Op::Apply { start, len: 1, .. } = call.op else {
                        return Err(Failure::InconsistentAnalysis);
                    };
                    let stage = program.stage(start).call;
                    let join = checked_join(
                        program.graph,
                        stage.effect,
                        &origin,
                        stage.result.evaluation,
                    )
                    .ok_or(Failure::InconsistentAnalysis)?;
                    if stage.latent != join.right.row() {
                        return Err(Failure::InconsistentAnalysis);
                    }
                    planner.budget.push(
                        &mut calls,
                        Call {
                            operation: operations.len(),
                            tail,
                            reference_origin: instance.origin.clone(),
                            callee: stage.callee,
                            argument: stage.argument,
                            evaluated: join.left,
                            latent: join.right,
                            effect: stage.effect,
                        },
                    )?;
                    Kind::Call(operand)
                } else {
                    Kind::Load(operand)
                };
                Operation {
                    kind,
                    origin,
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
        declaration,
        dependencies,
        calls,
        judgment: checked.judgment,
        effect: checked.effect,
        requested: planner.budget.usage.requested,
    })
}

// Normalize the checked arena once, without an entry declaration or text.
fn build<'a, V>(
    checked: &'a Checked<'_, V>,
    budget: &mut Budget<'_>,
    root: crate::Expr<'a>,
    parameter: Option<BindingId>,
    prior: &mut Vec<bindings::Prior<'a>>,
) -> Result<(Program<'a>, Id), Failure> {
    let revision = checked.revision;
    let unsupported = |span| {
        Failure::Unsupported(Origin {
            source: revision,
            span,
        })
    };
    let mut nodes = Vec::new();
    let mut stages = Vec::new();
    let mut steps = Vec::new();
    for expr in root.arena_expressions() {
        budget.charge(1)?;
        let fact = checked.fact(expr).ok_or(Failure::InconsistentAnalysis)?;
        if fact.constructor.is_some() {
            return Err(unsupported(expr.span()));
        }
        let op = match expr.kind() {
            Expression::Unit => Op::Unit,
            Expression::Integer(value) => Op::Integer(value),
            Expression::Name(name) if name.module.is_none() => {
                let instance = checked
                    .graph
                    .instance(fact.reference.ok_or(Failure::InconsistentAnalysis)?)?;
                if instance.ty != fact.judgment.ty
                    || instance.origin.source != revision
                    || instance.origin.span != expr.span()
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                bindings::reference(checked, instance, parameter, prior, budget)?
            }
            Expression::Apply(callee, args) => {
                if args.iter().len() != 1 {
                    return Err(unsupported(expr.span()));
                }
                let mut observed = checked.stages(expr).ok_or(Failure::InconsistentAnalysis)?;
                let (arg, call) = observed.next().ok_or(Failure::InconsistentAnalysis)?;
                if observed.len() != 0
                    || arg.index() >= expr.index()
                    || callee.index() >= expr.index()
                    || checked.fact(callee).map(|f| f.judgment) != Some(call.callee)
                    || checked.fact(arg).map(|f| f.judgment) != Some(call.argument)
                    || call.result != fact.judgment
                    || checked.effect(expr) != Some(call.effect)
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                let start = u32::try_from(stages.len()).map_err(|_| Failure::StorageLimit)?;
                budget.push(
                    &mut stages,
                    Stage {
                        argument: Id(arg.index()),
                        call,
                    },
                )?;
                Op::Apply {
                    callee: Id(callee.index()),
                    start,
                    len: 1,
                }
            }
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
        owner: 0,
        modules: Vec::new(),
        imports: std::collections::HashMap::new(),
        positions: std::collections::HashMap::new(),
        source: "",
        revision,
        graph: checked.graph,
        entry: None,
        definitions: Vec::new(),
        top_level: 0,
        nodes,
        steps,
        stages,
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
