//! Admission for an exclusive checked session phrase. Only the checked input
//! borrows syntax. The resulting operations own their operands and sites.
//! Graph identities belong to the originating session, and become durable only
//! at begin_evaluation. Never publish a plan from an abandoned preparation.
use super::{Action, Budget, Id, IfAction, Node, Op, Planner, Program, Scalar, Task, ValueKind};
pub use super::{Failure, Limits};
use crate::analysis::{session::Checked, ArithmeticOperator};
pub use crate::ir::value::{SequenceId, TypeId, TypeKey, TypeTable};
use crate::ir::{build::checked_join, Stage};
use crate::types::{BindingId, Graph, InstanceId, JoinOperand, Judgment, Origin, Ty};
mod algebraic;
pub mod equality;
pub use algebraic::{Pattern, Test};
mod bindings;
pub mod descriptors;
mod imports;
mod numeric;
pub use numeric::{NumericOp, NumericResult};
mod input;
use crate::{Comparison, Expression, Phrase, Span};
pub(super) use bindings::function as check_function;
pub use bindings::{Call, Declaration, Dependency, Reference};
pub use imports::{Block, Producer};
use imports::{Input, Queue};
use std::ops::Range;

#[cfg(test)]
mod tests;

/// Stack operations in execution order. Infix consumes right, then left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    Unit,
    I32(i32),
    /// Saturated, registered I32 primitive. The reference is checker evidence,
    /// not a persistent value handle. Shifts consume count then data.
    I32Bit {
        op: crate::numeric::BitOp,
        reference: Reference,
    },
    Bool(bool),
    /// Pop fields last to first and preserve source order.
    Tuple(u32),
    /// Pop one payload iff payload is true. The result owns the type arguments.
    Construct {
        id: crate::types::ConstructorId,
        payload: bool,
    },
    /// Compare both evaluated values exactly, in the operand's graph type.
    Equal {
        operand: TypeId,
        comparison: Comparison,
    },
    /// Read a successful pattern binding from the current frame.
    Local(Reference),
    /// Inspect the top operand using this block's pattern range. On success
    /// consume the subject and commit bindings. On failure keep the subject,
    /// discard tentative bindings and jump. A missing target means that
    /// failure contradicts the checked exhaustive or irrefutable pattern.
    Try {
        start: usize,
        end: usize,
        otherwise: Option<usize>,
    },
    Load(Reference),
    Call(Reference),
    /// Pop the argument, then the selected unary function handle.
    /// The corresponding Call determines whether to transfer the tail frame.
    Apply,
    Arithmetic(ArithmeticOperator),
    /// Calls a member in this group without looking up a published value.
    PeerCall {
        reference: Reference,
        member: usize,
    },
    /// Reference belongs to the consumer graph. Producer indexes Plan::producers().
    ImportLoad {
        reference: Reference,
        producer: usize,
    },
    ImportCall {
        reference: Reference,
        producer: usize,
    },
    Compare(Comparison),
    /// Pop a Boolean. Both destinations are absolute operation offsets.
    BranchFalse(usize),
    Jump(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Operation {
    pub kind: Kind,
    pub origin: Origin,
    pub result: Judgment,
    /// Exact checker occurrence and operator span for arithmetic. A registered
    /// bit call records the final application and full qualified callee span.
    pub arithmetic: Option<(JoinOperand, Span)>,
}

/// One deferred recursive body. Both ranges index the enclosing plan.
/// The exclusive operation end is also a valid branch destination.
#[derive(Debug)]
pub struct Member {
    pub declaration: Declaration,
    pub operations: Range<usize>,
    pub calls: Range<usize>,
    root: Id,
}

/// Checker evidence for comparisons and branching, in operation order.
#[derive(Debug, PartialEq, Eq)]
pub struct Control {
    pub operation: usize,
    pub effect: JoinOperand,
    pub prefix: Option<JoinOperand>,
    pub operator: Option<Span>,
}

#[derive(Debug)]
pub struct Plan {
    types: TypeTable,
    results: Vec<Option<TypeId>>,
    patterns: Vec<Pattern>,
    producers: Vec<Producer>,
    producer_bytes: usize,
    initializers: Vec<usize>,
    members: Vec<Member>,
    controls: Vec<Control>,
    operations: Vec<Operation>,
    declaration: Option<Declaration>,
    dependencies: Vec<Dependency>,
    calls: Vec<Call>,
    judgment: Judgment,
    effect: JoinOperand,
    requested: usize,
}

impl Plan {
    /// Logical types for this submission. Producer IDs index their own block.
    pub fn types(&self) -> &TypeTable {
        &self.types
    }

    /// Indexed by operation in algebraic plans. Callable handles have no
    /// ground data type. Scalar-only plans omit this table.
    pub fn results(&self) -> &[Option<TypeId>] {
        &self.results
    }

    /// One reachable declaration per producer binding, shared across the diamond.
    pub fn producers(&self) -> &[Producer] {
        &self.producers
    }

    /// Indices into producers(), in dependency and source order. Run each once
    /// before the submission. Callable bodies never appear in this list.
    pub fn initializers(&self) -> &[usize] {
        &self.initializers
    }

    /// Ordered tests and projections for this submission only.
    pub fn patterns(&self) -> &[Pattern] {
        &self.patterns
    }

    pub fn operations(&self) -> &[Operation] {
        &self.operations
    }

    /// All recursive declarations, including singleton groups, in publication order.
    /// No group body runs at declaration time. Publish the entire group together.
    pub fn members(&self) -> &[Member] {
        &self.members
    }
    pub fn controls(&self) -> &[Control] {
        &self.controls
    }

    /// Only a nonrecursive declaration. Check members() before executing.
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
        self.types.retained_bytes()
            + self.results.capacity() * size_of::<Option<TypeId>>()
            + self.patterns.capacity() * size_of::<Pattern>()
            + self.producers.capacity() * size_of::<Producer>()
            + self.initializers.capacity() * size_of::<usize>()
            + self.producer_bytes
            + self.operations.capacity() * size_of::<Operation>()
            + self.members.capacity() * size_of::<Member>()
            + self.controls.capacity() * size_of::<Control>()
            + self.dependencies.capacity() * size_of::<Dependency>()
            + self.calls.capacity() * size_of::<Call>()
    }

    /// Cumulative bytes requested during admission, including scratch space.
    pub fn requested_bytes(&self) -> usize {
        self.requested
    }
}

/// A producer rejection uses the source table slot in origin.source. All
/// other origins belong to the submitting session, even on a numeric collision.
#[derive(Debug, PartialEq, Eq)]
pub enum Rejection {
    Submission(Failure),
    UnsupportedProducer { table: u64, origin: Origin },
}

impl From<Failure> for Rejection {
    fn from(error: Failure) -> Self {
        Self::Submission(error)
    }
}

/// Pass the allowance lent by Session::prepare. Admission never starts
/// evaluation and never reads the caller's opaque runtime values.
pub fn plan<V>(checked: &Checked<'_, V>, work: &mut u32, limits: Limits) -> Result<Plan, Failure> {
    plan_with_imports(checked, work, limits).map_err(|error| match error {
        Rejection::Submission(error) => error,
        // A producer span cannot be rendered against the submission text.
        Rejection::UnsupportedProducer { .. } => Failure::Unsupported(Origin {
            source: checked.revision,
            span: match checked.parsed.root() {
                Phrase::Expression(e) => e.span(),
                Phrase::Definition(d) => d.span,
                Phrase::Group(g) => g.span(),
                Phrase::Types(t) => t[0].span.clone(),
            },
        }),
    })
}

/// The same planner with separate producer diagnostics for callers that
/// hold the source table during admission.
pub fn plan_with_imports<V>(
    checked: &Checked<'_, V>,
    work: &mut u32,
    limits: Limits,
) -> Result<Plan, Rejection> {
    admit(checked, work, limits, false)
}

/// Opt in to owned algebraic operations. Scalar consumers keep their current
/// admission boundary until they implement every additional operation.
/// Unary functions accept and return ground unit, Boolean, i32, tuple and
/// nominal types. Unresolved parameters and higher-order signatures are
/// unsupported, including inside ordered type arguments.
pub fn plan_algebraic<V>(
    checked: &Checked<'_, V>,
    work: &mut u32,
    limits: Limits,
) -> Result<Plan, Rejection> {
    admit(checked, work, limits, true)
}

fn admit<V>(
    checked: &Checked<'_, V>,
    work: &mut u32,
    limits: Limits,
    algebraic: bool,
) -> Result<Plan, Rejection> {
    let mut budget = Budget::new(work, limits);
    budget.algebraic = algebraic;
    let unsupported = |span| {
        Failure::Unsupported(Origin {
            source: checked.revision,
            span,
        })
    };
    let mut members = Vec::new();
    let body = match checked.parsed.root() {
        Phrase::Expression(expr) => expr,
        Phrase::Definition(def) => {
            let body = def.body;
            if def.recursive {
                bindings::member(checked, def, &mut members, &mut budget)?;
            }
            body
        }
        Phrase::Group(group) => {
            let mut last = None;
            for def in group.definitions() {
                last = Some(def.body);
                bindings::member(checked, def, &mut members, &mut budget)?;
            }
            last.ok_or(Failure::InconsistentAnalysis)?
        }
        Phrase::Types(types) => return Err(unsupported(types[0].span.clone()).into()),
    };
    let declaration = if members.is_empty() {
        bindings::declaration(checked, &mut budget)?
    } else {
        None
    };
    let parameter = declaration.as_ref().and_then(|d| d.parameter);
    let mut prior = Vec::new();
    let input = Input::session(checked);
    budget.limits.bodies = budget
        .limits
        .bodies
        .checked_sub(members.len() + usize::from(parameter.is_some()))
        .ok_or(Failure::BodyLimit)?;
    let mut queue = Queue::new(checked, &mut budget)?;
    let (program, root) = build(
        &input,
        &mut budget,
        body,
        parameter,
        &members,
        &mut prior,
        &mut queue,
    )?;
    let dependencies = bindings::dependencies(checked, prior, &mut budget)?;
    let output = lower(&input, &program, root, parameter, &mut members, &mut budget)?;
    let (producers, initializers) = queue.finish(checked, &mut budget).map_err(|error| {
        if let Failure::Unsupported(origin) = error {
            if let Some(table) = checked.dependencies().first().and_then(|a| a.sources()) {
                return Rejection::UnsupportedProducer {
                    table: table.identity(),
                    origin,
                };
            }
            return Failure::InconsistentAnalysis.into();
        }
        error.into()
    })?;
    budget.charge(producers.len())?;
    let producer_bytes = producers
        .iter()
        .map(|p| {
            p.body.types.retained_bytes()
                + p.body.results.capacity() * size_of::<Option<TypeId>>()
                + p.body.patterns.capacity() * size_of::<Pattern>()
                + p.body.operations.capacity() * size_of::<Operation>()
                + p.body.calls.capacity() * size_of::<Call>()
                + p.body.controls.capacity() * size_of::<Control>()
        })
        .sum();
    Ok(Plan {
        types: output.types,
        results: output.results,
        patterns: output.patterns,
        members,
        producers,
        producer_bytes,
        initializers,
        controls: output.controls,
        operations: output.operations,
        declaration,
        dependencies,
        calls: output.calls,
        judgment: checked.judgment,
        effect: checked.effect,
        requested: budget.usage.requested,
    })
}

fn lower<V>(
    input: &Input<'_, V>,
    program: &Program<'_>,
    root: Id,
    parameter: Option<BindingId>,
    members: &mut [Member],
    budget: &mut Budget<'_>,
) -> Result<Block, Failure> {
    let mut planner = Planner::new(program, budget.work, budget.limits);
    planner.budget.algebraic = budget.algebraic;
    planner.budget.phrase_bits = true;
    planner.budget.usage = std::mem::take(&mut budget.usage);
    let mut draft = planner.root_draft()?;
    let mut tasks = Vec::new();
    let mut output = Output::default();
    for index in 0..members.len().max(1) {
        let member = members.get_mut(index);
        let start = output.operations.len();
        let calls = output.calls.len();
        let body = member.as_ref().map_or(root, |m| m.root);
        planner.schedule(
            &mut tasks,
            Task::Eval(body, member.is_some() || parameter.is_some()),
        )?;
        planner.drain(&mut draft, &mut tasks)?;
        for action in draft.actions.drain(..) {
            output.append(input, &mut planner, action)?;
        }
        if !output.pending.is_empty() || !output.matches.is_empty() {
            return Err(Failure::InconsistentAnalysis);
        }
        if let Some(m) = member {
            m.operations = start..output.operations.len();
            m.calls = calls..output.calls.len();
        }
    }
    // Comparisons may drive control flow. This profile does not publish
    // persistent Boolean values, even through parenthesized expressions.
    if !budget.algebraic
        && !output.controls.is_empty()
        && matches!(
            program
                .graph
                .resolve(program.node(root).judgment.ty, planner.budget.work)?
                .1,
            crate::types::Shape::Bool
        )
    {
        return Err(planner.unsupported(&program.node(root).span));
    }
    let mut results = Vec::new();
    if budget.algebraic {
        for op in &output.operations {
            let ty = op.result.ty;
            let id = if matches!(
                program.graph.resolve(ty, planner.budget.work)?.1,
                crate::types::Shape::Arrow { .. }
            ) {
                None
            } else {
                Some(planner.type_id(ty, &[], &op.origin.span)?)
            };
            planner.budget.push(&mut results, id)?;
        }
    }
    budget.usage = planner.budget.usage;
    budget.limits = planner.budget.limits;
    budget.limits.operations -= planner.action_count;
    Ok(Block {
        types: planner.types,
        results,
        patterns: output.patterns,
        operations: output.operations,
        calls: output.calls,
        controls: output.controls,
    })
}

#[derive(Default)]
struct Output {
    patterns: Vec<Pattern>,
    matches: Vec<algebraic::Arms>,
    operations: Vec<Operation>,
    calls: Vec<Call>,
    controls: Vec<Control>,
    pending: Vec<usize>,
}

impl Output {
    fn append<'p, V>(
        &mut self,
        checked: &Input<'_, V>,
        planner: &mut Planner<'p, '_>,
        action: Action<'p>,
    ) -> Result<(), Failure> {
        let program = planner.program;
        if matches!(
            action,
            Action::Tuple(..)
                | Action::Constructor(..)
                | Action::FinishPair(..)
                | Action::SaveLeft(_)
                | Action::MatchStart { .. }
                | Action::MatchArmStart { .. }
                | Action::MatchArmEnd { .. }
                | Action::MatchEnd { .. }
                | Action::TempStore(_)
                | Action::PatternBind { .. }
        ) {
            return self.algebraic(planner, action);
        }
        let operations = &mut self.operations;
        let pc = operations.len();
        let op = match action {
            // The owned operand stack already preserves the left value.
            Action::BeginRhs(_) | Action::CompareLeft(..) => return Ok(()),
            Action::Compare(node, kind) => {
                if !planner.budget.algebraic && kind != ValueKind::Scalar(Scalar::I32) {
                    return Err(planner.unsupported(&node.span));
                }
                let Op::Compare {
                    comparison,
                    left,
                    operator_start,
                    operator_end,
                    join,
                    ..
                } = node.op
                else {
                    return Err(Failure::InconsistentAnalysis);
                };
                planner.budget.push(
                    &mut self.controls,
                    Control {
                        operation: pc,
                        effect: join.result,
                        prefix: None,
                        operator: Some(operator_start..operator_end),
                    },
                )?;
                Operation {
                    kind: if kind == ValueKind::Scalar(Scalar::I32) {
                        Kind::Compare(comparison)
                    } else {
                        Kind::Equal {
                            operand: planner.type_id(
                                program.node(left).judgment.ty,
                                &[],
                                &node.span,
                            )?,
                            comparison,
                        }
                    },
                    origin: planner.origin(&node.span),
                    result: node.judgment,
                    arithmetic: None,
                }
            }
            Action::If(action) => {
                let (node, kind) = match action {
                    IfAction::Begin(node, _) => {
                        let Op::If { prefix, join, .. } = node.op else {
                            return Err(Failure::InconsistentAnalysis);
                        };
                        planner.budget.push(
                            &mut self.controls,
                            Control {
                                operation: pc,
                                effect: join.result,
                                prefix: Some(prefix.result),
                                operator: None,
                            },
                        )?;
                        planner.budget.pending(0, self.pending.len())?;
                        planner.budget.push(&mut self.pending, pc)?;
                        (node, Kind::BranchFalse(0))
                    }
                    IfAction::Else(node, _) => {
                        let at = self
                            .pending
                            .last_mut()
                            .ok_or(Failure::InconsistentAnalysis)?;
                        operations[*at].kind = Kind::BranchFalse(pc + 1);
                        *at = pc;
                        (node, Kind::Jump(0))
                    }
                    IfAction::End(..) => {
                        let at = self.pending.pop().ok_or(Failure::InconsistentAnalysis)?;
                        operations[at].kind = Kind::Jump(pc);
                        return Ok(());
                    }
                };
                Operation {
                    kind,
                    origin: planner.origin(&node.span),
                    result: node.judgment,
                    arithmetic: None,
                }
            }
            Action::Value(node, kind) => {
                let kind = match (node.op, kind) {
                    (Op::Integer(value), ValueKind::Scalar(Scalar::I32)) => Kind::I32(value),
                    (Op::Bool(b), ValueKind::Scalar(Scalar::Bool)) if planner.budget.algebraic => {
                        Kind::Bool(b)
                    }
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
            Action::Session {
                reference,
                call: Some((node, false)),
            } if matches!(reference.op, Op::Ordinary { .. }) => {
                let Op::Ordinary {
                    instance,
                    declaration,
                    kind: crate::analysis::OrdinaryKind::I32Bit(op),
                } = reference.op
                else {
                    return Err(Failure::InconsistentAnalysis);
                };
                let Op::Apply { start, len, .. } = node.op else {
                    return Err(Failure::InconsistentAnalysis);
                };
                let stage = program.stage(start + len - 1).call;
                Operation {
                    kind: Kind::I32Bit {
                        op,
                        reference: Reference {
                            binding: declaration,
                            original: declaration,
                            instance: instance.id,
                        },
                    },
                    origin: planner.origin(&node.span),
                    result: node.judgment,
                    arithmetic: Some((stage.effect, instance.origin.span.clone())),
                }
            }
            Action::Session { reference, call } => {
                let operand = |instance: &crate::types::Instance| -> Result<Reference, Failure> {
                    Ok(Reference {
                        binding: instance.binding,
                        original: program.graph.original(instance.binding)?,
                        instance: instance.id,
                    })
                };
                let (kind, reference_origin) = match reference.op {
                    Op::If { .. } | Op::StoredFunction(_) if call.is_some() => {
                        (Kind::Apply, planner.origin(&reference.span))
                    }
                    Op::StoredFunction(instance) => {
                        (Kind::Load(operand(instance)?), instance.origin.clone())
                    }
                    Op::Session(instance, producer) => {
                        let operand = operand(instance)?;
                        let kind = match (call.is_some(), producer) {
                            (true, Some(producer)) => Kind::ImportCall {
                                reference: operand,
                                producer,
                            },
                            (false, Some(producer)) => Kind::ImportLoad {
                                reference: operand,
                                producer,
                            },
                            (true, None) => match checked.peer(instance.binding) {
                                Some(member) => Kind::PeerCall {
                                    reference: operand,
                                    member,
                                },
                                None => Kind::Call(operand),
                            },
                            (false, None)
                                if planner.budget.algebraic
                                    && checked.is_local(operand.binding) =>
                            {
                                Kind::Local(operand)
                            }
                            (false, None) => Kind::Load(operand),
                        };
                        (kind, instance.origin.clone())
                    }
                    _ => return Err(Failure::InconsistentAnalysis),
                };
                let node = call.map_or(reference, |(node, _)| node);
                let origin = planner.origin(&node.span);
                if let Some((call, tail)) = call {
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
                        &mut self.calls,
                        Call {
                            operation: operations.len(),
                            tail,
                            reference_origin,
                            callee: stage.callee,
                            argument: stage.argument,
                            evaluated: join.left,
                            latent: join.right,
                            effect: stage.effect,
                        },
                    )?;
                }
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
        planner.budget.push(operations, op)
    }
}

// Normalize the checked arena once, without an entry declaration or text.
fn build<'a, V>(
    checked: &Input<'a, V>,
    budget: &mut Budget<'_>,
    root: crate::Expr<'a>,
    parameter: Option<BindingId>,
    members: &[Member],
    prior: &mut Vec<bindings::Prior<'a>>,
    queue: &mut Queue,
) -> Result<(Program<'a>, Id), Failure> {
    let revision = checked.revision;
    let unsupported = |span| {
        Failure::Unsupported(Origin {
            source: revision,
            span,
        })
    };
    let mut arena = input::Arena::default();
    let mut nodes = Vec::new();
    let mut stages = Vec::new();
    let mut steps = Vec::new();
    let mut bodies = members.iter().peekable();
    for expr in root
        .arena_expressions()
        .skip(checked.range.start)
        .take(checked.range.len())
    {
        if bodies.peek().is_some_and(|m| expr.index() > m.root.0) {
            bodies.next();
        }
        let parameter = bodies.peek().map_or(parameter, |m| m.declaration.parameter);
        budget.charge(1)?;
        let fact = checked.fact(expr).ok_or(Failure::InconsistentAnalysis)?;
        let op = match expr.kind() {
            _ if (fact.constructor.is_some()
                && matches!(
                    expr.kind(),
                    Expression::Name(_)
                        | Expression::OptionSome(_)
                        | Expression::OptionNone
                        | Expression::Let(..)
                ))
                || matches!(
                    expr.kind(),
                    Expression::Tuple(_)
                        | Expression::Pair(..)
                        | Expression::Bool(_)
                        | Expression::Match(..)
                        | Expression::Destructure(..)
                ) =>
            {
                if !budget.algebraic {
                    return Err(unsupported(expr.span()));
                }
                arena.operation(checked, expr, budget)?
            }
            Expression::Unit => Op::Unit,
            Expression::Integer(value) => Op::Integer(value),
            Expression::Magnitude {
                negative: true,
                magnitude: Some(0),
            } => Op::Integer(0),
            Expression::Magnitude { .. } => return Err(unsupported(expr.span())),
            Expression::Compare(..) | Expression::If(..) => {
                crate::ir::build::checked_control(checked.graph, revision, expr, |e| {
                    Some((*checked.fact(e)?, checked.effect(e)?))
                })
                .ok_or(Failure::InconsistentAnalysis)?
            }
            Expression::Name(name) => {
                let instance = checked
                    .graph
                    .instance(fact.reference.ok_or(Failure::InconsistentAnalysis)?)?;
                if instance.ty != fact.judgment.ty
                    || instance.origin.source != revision
                    || instance.origin.span != expr.span()
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                if let Some(ordinary) = checked.ordinary(instance.binding) {
                    if name.module.is_none()
                        || checked.graph.initializer(instance.binding)?.1 != ordinary.origin
                    {
                        return Err(Failure::InconsistentAnalysis);
                    }
                    Op::Ordinary {
                        instance,
                        declaration: ordinary.id,
                        kind: ordinary.kind,
                    }
                } else if budget.algebraic && checked.is_local(instance.binding) {
                    Op::Session(instance, None)
                } else {
                    checked.reference(
                        instance,
                        name.module.is_some(),
                        parameter,
                        prior,
                        queue,
                        budget,
                    )?
                }
            }
            Expression::Apply(callee, args)
                if matches!(
                    nodes.get(callee.index()).map(|n: &Node| n.op),
                    Some(Op::Ordinary { .. })
                ) =>
            {
                let calls = checked.stages(expr).ok_or(Failure::InconsistentAnalysis)?;
                let start = u32::try_from(stages.len()).map_err(|_| Failure::StorageLimit)?;
                if calls.len() != args.iter().len() || calls.len() == 0 || calls.len() > 2 {
                    return Err(unsupported(expr.span()));
                }
                let mut expected = checked
                    .fact(callee)
                    .ok_or(Failure::InconsistentAnalysis)?
                    .judgment;
                let mut effect = None;
                for (arg, call) in calls {
                    let origin = Origin {
                        source: revision,
                        span: call.span.clone(),
                    };
                    let join =
                        checked_join(checked.graph, call.effect, &origin, call.result.evaluation)
                            .ok_or(Failure::InconsistentAnalysis)?;
                    if call.callee != expected
                        || arg.index() >= expr.index()
                        || checked.fact(arg).map(|f| f.judgment) != Some(call.argument)
                        || join.right.row() != call.latent
                    {
                        return Err(Failure::InconsistentAnalysis);
                    }
                    expected = call.result;
                    effect = Some(call.effect);
                    budget.push(
                        &mut stages,
                        Stage {
                            argument: Id(arg.index()),
                            call,
                        },
                    )?;
                }
                if expected != fact.judgment || effect != checked.effect(expr) {
                    return Err(Failure::InconsistentAnalysis);
                }
                Op::Apply {
                    callee: Id(callee.index()),
                    start,
                    len: args.iter().len() as u32,
                }
            }
            Expression::Apply(callee, args) => {
                if args.iter().len() != 1 {
                    return Err(unsupported(expr.span()));
                }
                let (arg, call) = checked.stage(expr).ok_or(Failure::InconsistentAnalysis)?;
                if arg.index() >= expr.index()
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
                        checked.fact(x).is_some()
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
        algebraic: arena.data,
        owner: 0,
        modules: Vec::new(),
        imports: std::collections::HashMap::new(),
        positions: std::collections::HashMap::new(),
        node_base: checked.range.start,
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
        patterns: arena.patterns,
        match_arms: arena.arms,
        list_items: Vec::new(),
        collections: Vec::new(),
        ordinary_bindings: Vec::new(),
        pinned_bindings: Vec::new(),
    };
    Ok((program, Id(root.index())))
}
