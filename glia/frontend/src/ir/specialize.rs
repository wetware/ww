//! A program-local plan for closed unary calls. Code is shared, values are
//! evaluated at their source sites. No instruction here depends on a Wasm ABI.
use super::{
    ArithmeticOperator, Definition, Id, Initializer, Node, Op, PipeInput, PipeStage, Program, Step,
};
use crate::analysis::Application;
use crate::types::{BindingId, Error, Instance, Origin, Row, RowExpr, Shape, Slot, Ty};
use crate::{Comparison, ShortCircuitOperator, Span};
use std::ops::Range;

mod budget;
mod write;
#[cfg(test)]
mod write_tests;
use budget::Budget;
pub use budget::Limits;
use budget::Usage;
pub(crate) use write::ByteAction;

#[cfg(test)]
mod controls;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Scalar {
    Unit,
    I32,
    Text,
    Bool,
}

/// Local values only. A function key always has a scalar argument and result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValueKind {
    Scalar(Scalar),
    Pair([Scalar; 2]),
    Byte,
    OptionByte,
}

impl ValueKind {
    pub(super) const TEXT: Self = Self::Scalar(Scalar::Text);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub declaration: BindingId,
    pub argument: Scalar,
    pub result: Scalar,
}

impl Key {
    // Used only to choose a fork. Equality always checks the full key.
    fn signature(self) -> u16 {
        u16::from_be_bytes([self.argument as u8, self.result as u8])
    }
}

#[derive(Clone, Copy)]
enum Target {
    Vacant,
    Body(usize),
    Split(usize),
}

struct Fork {
    mask: u16,
    branches: [Target; 2],
}

pub(crate) struct Plan<'p> {
    pub program: &'p Program<'p>,
    /// Execute once in order, then invoke entry with unit.
    pub init: Range<usize>,
    pub entry: usize,
    pub bodies: Vec<Body<'p>>,
    pub ops: Vec<Action<'p>>,
    pub usage: Usage,
    // Reached calls whose argument or result is string-valued.
    pub text_calls: bool,
    // Reached booleans, comparisons or conditionals.
    pub branching: bool,
    // Reached forward-application stages.
    pub pipeline: bool,
}

pub(crate) struct Body<'p> {
    pub def: &'p Definition,
    pub key: Key,
    pub ops: Range<usize>,
}

/// Ordered actions with structured conditional callback regions. Unit is a logical value too.
/// A body receives its argument in the formal binding and leaves one result.
#[derive(Clone, Copy)]
pub(crate) enum Action<'p> {
    Byte(ByteAction),
    /// Static function or alias. No body evaluation.
    Declare(&'p Definition),
    /// Push a literal or load a binding in the current activation.
    Value(&'p Node<'p>, ValueKind),
    /// Consume the initializer result, storing it once unless discarded.
    Bind(&'p Definition, ValueKind),
    /// Save the left value, including unit, while the right field runs.
    SaveLeft(&'p Node<'p>),
    /// Match the exact construction site. Op::Pair retains the ordered join.
    FinishPair(&'p Node<'p>, [Scalar; 2]),
    /// Suspend one i32 while evaluating this step's right operand.
    BeginRhs(&'p Step),
    /// Apply wrapping negation or combine with the matching suspended i32.
    Arithmetic(&'p Step),
    /// Suspend the evaluated left comparison operand while right runs.
    CompareLeft(&'p Node<'p>, Scalar),
    /// Combine the suspended left operand and current right into a bool.
    Compare(&'p Node<'p>, Scalar),
    /// Structured conditional region. The condition runs once beforehand.
    If(IfAction<'p>),
    /// Structured short-circuit region with explicit operator identity.
    ShortCircuit(ShortCircuitAction<'p>),
    /// Suspend the evaluated pipe input while stage construction runs.
    PipeSuspend {
        stage: &'p PipeStage<'p>,
        input: ValueKind,
    },
    /// Invoke a statically known closed unary stage on the suspended input.
    PipeCall {
        stage: &'p PipeStage<'p>,
        instance: &'p Instance,
        target: usize,
        input: ValueKind,
        result: ValueKind,
    },
    /// Bind the suspended input to a closed callback formal and enter its body.
    PipeCallbackBegin {
        stage: &'p PipeStage<'p>,
        callback: &'p Node<'p>,
        formal: Option<BindingId>,
        input: ValueKind,
        result: ValueKind,
    },
    /// Leave the callback body and keep its result as the next pipe input.
    PipeCallbackEnd {
        stage: &'p PipeStage<'p>,
        result: ValueKind,
    },
    /// Consume one argument and push one result. Preserve the actual use
    /// (possibly an alias) and the original call's effect occurrence.
    Call {
        site: &'p Node<'p>,
        instance: &'p Instance,
        target: usize,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum IfAction<'p> {
    Begin(&'p Node<'p>, ValueKind),
    Else(&'p Node<'p>, ValueKind),
    End(&'p Node<'p>, ValueKind),
}

#[derive(Clone, Copy)]
pub(crate) enum ShortCircuitAction<'p> {
    Begin(&'p Node<'p>),
    Value(&'p Node<'p>, bool),
    Else(&'p Node<'p>),
    End(&'p Node<'p>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Unsupported(Origin),
    WorkLimit,
    StorageLimit,
    BodyLimit,
    PendingLimit,
    OperationLimit,
    CallLimit,
    Allocation,
    InconsistentAnalysis,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::WorkLimit => Self::WorkLimit,
            Error::Allocation => Self::Allocation,
            _ => Self::InconsistentAnalysis,
        }
    }
}

type Result<T> = std::result::Result<T, Failure>;

// A declaration's first body lives directly in its slot. Only additional
// signatures need forks. No signature index survives plan construction.
#[derive(Clone, Copy)]
enum Binding<'p> {
    Vacant,
    Function(&'p Definition, Target),
    Alias,
    Ordinary(BindingId, crate::analysis::Ordinary<'p>),
    Data {
        id: BindingId,
        owner: Option<usize>, // None is command initialization, Some is a body.
        callback: Option<Id>,
        kind: ValueKind,
    },
}

enum Task<'p> {
    Action(Action<'p>),
    Byte(ByteAction),
    EndFold(Id, Option<Id>),
    Eval(Id),
    SaveLeft(&'p Node<'p>),
    FinishPair(&'p Node<'p>, [Scalar; 2]),
    Step(&'p [Step]),
    Combine(&'p Step),
    Bind(&'p Definition),
    Call(&'p Node<'p>, &'p Instance),
    PipeStage(&'p Node<'p>, usize),
    PipeConstruct(Id),
    PipeInvoke(&'p Node<'p>, usize),
    PipeCallbackEnd {
        stage: &'p PipeStage<'p>,
        result: ValueKind,
        outer_callback: Option<Id>,
    },
}

struct Frame {
    number: usize,
    argument: Ty,
    result: Ty,
    key: Key,
}

struct Builder<'p, 'w> {
    program: &'p Program<'p>,
    budget: Budget<'w>,
    bindings: Vec<Binding<'p>>,
    forks: Vec<Fork>,
    text_calls: bool,
    branching: bool,
    pipeline: bool,
    tasks: Vec<Task<'p>>,
    ops: Vec<Action<'p>>,
    // The body vector is also the FIFO. Entries before next have been
    // dequeued. No second queue or iteration over a hash table is needed.
    bodies: Vec<Body<'p>>,
    next: usize,
    frame: Option<Frame>,
    callback: Option<Id>,
    equalities: Vec<u32>,
}

impl<'p> Plan<'p> {
    pub fn build(program: &'p Program<'p>, work: &mut u32, limits: Limits) -> Result<Self> {
        let mut budget = Budget::new(work, limits);
        if program.first_byte.is_some() {
            write::check_inventory(program, &mut budget)?;
        }
        budget.charge(program.definitions.len())?;
        let count = program
            .definitions
            .iter()
            .map(|d| d.binding.index as usize + 1)
            .max()
            .ok_or(Failure::InconsistentAnalysis)?;
        let mut bindings = budget.table(count, Binding::Vacant)?;
        for def in &program.definitions {
            if matches!(def.kind, Initializer::Function { .. }) {
                bindings[def.binding.index as usize] = Binding::Function(def, Target::Vacant);
            }
        }
        let mut b = Builder {
            program,
            bindings,
            forks: Vec::new(),
            text_calls: false,
            branching: false,
            pipeline: false,
            tasks: Vec::new(),
            ops: Vec::new(),
            bodies: Vec::new(),
            next: 0,
            frame: None,
            callback: None,
            equalities: write::equality_index(program, &mut budget)?,
            budget,
        };
        for def in program.roots() {
            b.define(def)?;
            b.drain()?;
        }
        let init = 0..b.ops.len();
        let entry = b.register(Key {
            declaration: program.entry,
            argument: Scalar::Unit,
            result: Scalar::Unit,
        })?;
        while b.next < b.bodies.len() {
            b.body()?;
        }
        Ok(Self {
            program,
            entry,
            init,
            bodies: b.bodies,
            ops: b.ops,
            usage: b.budget.usage,
            text_calls: b.text_calls,
            branching: b.branching,
            pipeline: b.pipeline,
        })
    }
}

impl<'p> Builder<'p, '_> {
    fn unsupported(&self, span: &Span) -> Failure {
        Failure::Unsupported(Origin {
            source: self.program.revision,
            span: span.clone(),
        })
    }

    fn pure(&mut self, row: Row, span: &Span) -> Result<()> {
        if let RowExpr::Fixed(mut labels, _) = self.program.graph.inspect(row, self.budget.work)? {
            if labels.next().is_none() {
                return Ok(());
            }
        }
        // A flexible row is not evidence of purity, even if a particular
        // assignment could make it empty.
        Err(self.unsupported(span))
    }

    fn resolve(&mut self, ty: Ty) -> Result<(Ty, Shape)> {
        Ok(self.program.graph.resolve(ty, self.budget.work)?)
    }

    // Only the two roots in a closed unary signature can supply a scalar
    // substitution. Nested calls use their checked instance in this frame.
    fn scalar(&mut self, ty: Ty, span: &Span) -> Result<Scalar> {
        let (root, shape) = self.resolve(ty)?;
        self.resolved_scalar(root, shape, span)
    }

    fn resolved_scalar(&self, root: Ty, shape: Shape, span: &Span) -> Result<Scalar> {
        match shape {
            Shape::Unit => Ok(Scalar::Unit),
            Shape::I32 => Ok(Scalar::I32),
            Shape::String => Ok(Scalar::Text),
            Shape::Bool => Ok(Scalar::Bool),
            Shape::Variable => {
                if let Some(frame) = &self.frame {
                    if root == frame.argument {
                        return Ok(frame.key.argument);
                    }
                    if root == frame.result {
                        return Ok(frame.key.result);
                    }
                }
                Err(self.unsupported(span))
            }
            _ => Err(self.unsupported(span)),
        }
    }

    fn value_kind(&mut self, node: &Node<'_>) -> Result<ValueKind> {
        self.value_kind_ty(node.judgment.ty, &node.span)
    }

    fn value_kind_ty(&mut self, ty: Ty, span: &Span) -> Result<ValueKind> {
        let (root, shape) = self.resolve(ty)?;
        match shape {
            Shape::Byte => Ok(ValueKind::Byte),
            Shape::Option(inner) if self.resolve(inner)?.1 == Shape::Byte => {
                Ok(ValueKind::OptionByte)
            }
            Shape::Pair(left, right) => {
                let fields = [self.scalar(left, span)?, self.scalar(right, span)?];
                if fields.contains(&Scalar::Text) {
                    return Err(self.unsupported(span));
                }
                Ok(ValueKind::Pair(fields))
            }
            _ => self
                .resolved_scalar(root, shape, span)
                .map(ValueKind::Scalar),
        }
    }

    fn register(&mut self, key: Key) -> Result<usize> {
        self.budget.charge(1)?;
        // Correspondence returns the original declaration, not the alias at
        // the call site. Require the exact source function before sharing code.
        let Some(Binding::Function(def, root)) =
            self.bindings.get_mut(key.declaration.index as usize)
        else {
            return Err(Failure::InconsistentAnalysis);
        };
        if def.binding != key.declaration {
            return Err(Failure::InconsistentAnalysis);
        }
        let bits = key.signature();
        let mut edge = *root;
        let mut parent = None;
        // A split distinguishes two keys that agreed at every ancestor.
        // Its bit is therefore new on this path. At most 16 visits.
        while let Target::Split(index) = edge {
            self.budget.charge(1)?;
            let fork = &self.forks[index];
            let side = usize::from(bits & fork.mask != 0);
            parent = Some((index, side));
            edge = fork.branches[side];
        }
        let split = if let Target::Body(previous) = edge {
            let old = self.bodies[previous].key;
            if old == key {
                return Ok(previous);
            }
            let diff = old.signature() ^ bits;
            if diff == 0 {
                return Err(Failure::InconsistentAnalysis);
            }
            Some(1u16 << diff.trailing_zeros())
        } else {
            None
        };
        let number = self.bodies.len();
        if number >= self.budget.limits.bodies {
            return Err(Failure::BodyLimit);
        }
        self.budget.pending(number - self.next, self.tasks.len())?;
        // Register before enqueueing. Body numbers follow discovery order,
        // never tree order. A failed allocation discards the entire builder.
        let replacement = if let Some(mask) = split {
            let mut branches = [edge; 2];
            branches[usize::from(bits & mask != 0)] = Target::Body(number);
            let index = self.forks.len();
            self.budget.push(&mut self.forks, Fork { mask, branches })?;
            Target::Split(index)
        } else {
            Target::Body(number)
        };
        if let Some((index, side)) = parent {
            self.forks[index].branches[side] = replacement;
        } else {
            *root = replacement;
        }
        let body = Body {
            def,
            key,
            ops: 0..0,
        };
        #[cfg(test)]
        {
            let mut target = *root;
            while let Target::Split(index) = target {
                let fork = &self.forks[index];
                target = fork.branches[usize::from(bits & fork.mask != 0)];
            }
            assert!(matches!(target, Target::Body(n) if n == number));
        }
        self.budget.push(&mut self.bodies, body)?;
        Ok(number)
    }

    fn body(&mut self) -> Result<()> {
        let number = self.next;
        self.next += 1;
        let Body { def, key, .. } = self.bodies[number];
        let Initializer::Function { parameter, .. } = def.kind else {
            return Err(Failure::InconsistentAnalysis);
        };
        let (signature, _, _) = self.program.graph.initializer(def.binding)?;
        let (
            _,
            Shape::Arrow {
                argument,
                result,
                latent,
            },
        ) = self.resolve(signature.ty)?
        else {
            return Err(Failure::InconsistentAnalysis);
        };
        let body = self.program.node(def.body);
        if self.program.first_byte.is_some() && key.declaration == self.program.entry {
            // Validate the entry by its actual ordered actions. Only the
            // closed callback regions and explicit byte operations may add effects.
            if latent != body.judgment.evaluation {
                return Err(self.unsupported(&body.span));
            }
        } else {
            self.pure(latent, &body.span)?;
        }
        let argument = self.resolve(argument)?.0;
        let result = self.resolve(result)?.0;
        self.frame = Some(Frame {
            number,
            argument,
            result,
            key,
        });
        if self.scalar(argument, &def.span)? != key.argument
            || self.scalar(result, &def.span)? != key.result
        {
            return Err(Failure::InconsistentAnalysis);
        }
        if let Some(id) = parameter {
            self.bindings[id.index as usize] = Binding::Data {
                id,
                owner: Some(number),
                callback: None,
                kind: ValueKind::Scalar(key.argument),
            };
        }
        let start = self.ops.len();
        self.schedule(Task::Eval(def.body))?;
        self.drain()?;
        self.bodies[number].ops = start..self.ops.len();
        Ok(())
    }

    fn schedule(&mut self, task: Task<'p>) -> Result<()> {
        self.budget
            .pending(self.bodies.len() - self.next, self.tasks.len())?;
        self.budget.push(&mut self.tasks, task)
    }

    fn emit(&mut self, action: Action<'p>) -> Result<()> {
        if self.ops.len() >= self.budget.limits.operations {
            return Err(Failure::OperationLimit);
        }
        self.budget.push(&mut self.ops, action)
    }

    fn define(&mut self, def: &'p Definition) -> Result<()> {
        if let Initializer::Alias(target) = def.kind {
            if self.program.first_byte.is_some() && self.ordinary_alias(def, target)? {
                return self.emit(Action::Declare(def));
            }
        }
        match def.kind {
            Initializer::Function { .. } => return self.emit(Action::Declare(def)),
            Initializer::Alias(target)
                if matches!(
                    self.bindings[target.index as usize],
                    Binding::Function(..) | Binding::Alias
                ) =>
            {
                self.bindings[def.binding.index as usize] = Binding::Alias;
                return self.emit(Action::Declare(def));
            }
            _ => {}
        }
        self.schedule(Task::Bind(def))?;
        self.schedule(Task::Eval(def.body))
    }

    fn drain(&mut self) -> Result<()> {
        while let Some(task) = self.tasks.pop() {
            self.budget.charge(1)?;
            match task {
                Task::Action(action) => self.emit(action)?,
                Task::Eval(id) => self.eval(id)?,
                Task::Byte(op) => self.byte(op)?,
                Task::EndFold(fold, outer) => {
                    self.callback = outer;
                    self.byte(ByteAction::End(fold))?;
                }
                Task::SaveLeft(node) => self.emit(Action::SaveLeft(node))?,
                Task::FinishPair(node, fields) => self.emit(Action::FinishPair(node, fields))?,
                Task::Step(steps) => self.step(steps)?,
                Task::Combine(step) => self.emit(Action::Arithmetic(step))?,
                Task::Bind(def) => {
                    let value = self.program.node(def.body);
                    let kind = self.value_kind(value)?;
                    self.bindings[def.binding.index as usize] = Binding::Data {
                        id: def.binding,
                        owner: self.frame.as_ref().map(|f| f.number),
                        callback: self.callback,
                        kind,
                    };
                    self.emit(Action::Bind(def, kind))?;
                }
                Task::Call(site, instance) => self.invoke(site, instance)?,
                Task::PipeStage(node, index) => self.pipe_stage(node, index)?,
                Task::PipeConstruct(id) => self.pipe_construct(id)?,
                Task::PipeInvoke(node, index) => self.pipe_invoke(node, index)?,
                Task::PipeCallbackEnd {
                    stage,
                    result,
                    outer_callback,
                } => {
                    self.emit(Action::PipeCallbackEnd { stage, result })?;
                    self.callback = outer_callback;
                }
            }
        }
        Ok(())
    }

    fn operand(&mut self, owner: Id, id: Id) -> Result<()> {
        // The append-only arena places every child before its parent.
        if id.0 >= owner.0 {
            return Err(Failure::InconsistentAnalysis);
        }
        let node = self
            .program
            .nodes
            .get(id.0)
            .ok_or(Failure::InconsistentAnalysis)?;
        if self.scalar(node.judgment.ty, &node.span)? != Scalar::I32 {
            return Err(Failure::InconsistentAnalysis);
        }
        self.schedule(Task::Eval(id))
    }

    fn step(&mut self, steps: &'p [Step]) -> Result<()> {
        let (step, rest) = steps.split_first().ok_or(Failure::InconsistentAnalysis)?;
        self.pure(step.result.evaluation, &step.span)?;
        // Keep only one cursor for the remaining flat chain. The LIFO runs
        // the whole RHS, then combines, before resuming the cursor.
        if !rest.is_empty() {
            self.schedule(Task::Step(rest))?;
        }
        match (step.operator, step.right) {
            (ArithmeticOperator::Negate, None) => self.emit(Action::Arithmetic(step)),
            (ArithmeticOperator::Infix(_), Some(rhs)) => {
                self.emit(Action::BeginRhs(step))?;
                self.schedule(Task::Combine(step))?;
                self.operand(step.owner, rhs)
            }
            _ => Err(Failure::InconsistentAnalysis),
        }
    }

    fn pair(&mut self, owner: Id, node: &'p Node<'p>, left: Id, right: Id) -> Result<()> {
        let (_, Shape::Pair(a, b)) = self.resolve(node.judgment.ty)? else {
            return Err(Failure::InconsistentAnalysis);
        };
        let mut field = |id: Id, ty| {
            if id.0 >= owner.0 {
                return Err(Failure::InconsistentAnalysis);
            }
            let child = self.program.node(id);
            let (root, shape) = self.resolve(child.judgment.ty)?;
            if child.scope != node.scope || self.resolve(ty)?.0 != root {
                return Err(Failure::InconsistentAnalysis);
            }
            match self.resolved_scalar(root, shape, &child.span)? {
                Scalar::Text => Err(self.unsupported(&child.span)),
                field => Ok(field),
            }
        };
        let fields = [field(left, a)?, field(right, b)?];
        // LIFO. Each saved field has a pending completion, even across a
        // local initializer or a suspended arithmetic operand on the right.
        self.schedule(Task::FinishPair(node, fields))?;
        self.schedule(Task::Eval(right))?;
        self.schedule(Task::SaveLeft(node))?;
        self.schedule(Task::Eval(left))
    }

    fn eval(&mut self, id: Id) -> Result<()> {
        let node = self.program.node(id);
        // In the byte subset, groups and lets sequence their children.
        // Applications still need a pure target or a verified fold.
        if self.io_scope() {
            match node.op {
                Op::Perform { .. } => return self.perform(id, node),
                Op::Fold { .. } => return self.fold(id, node),
                Op::Group(_)
                | Op::Let(..)
                | Op::Apply { .. }
                | Op::Compare { .. }
                | Op::ShortCircuit { .. }
                | Op::If { .. }
                | Op::Pipe { .. } => {}
                _ => self.pure(node.judgment.evaluation, &node.span)?,
            }
        } else {
            self.pure(node.judgment.evaluation, &node.span)?;
        }
        match node.op {
            Op::Ordinary { .. } | Op::Perform { .. } | Op::Callback { .. } | Op::Fold { .. } => {
                Err(self.unsupported(&node.span))
            }
            Op::String(_) => {
                if self.value_kind(node)? != ValueKind::TEXT {
                    return Err(Failure::InconsistentAnalysis);
                }
                self.emit(Action::Value(node, ValueKind::TEXT))
            }
            Op::Unit | Op::Integer(_) => {
                let scalar = self.scalar(node.judgment.ty, &node.span)?;
                self.emit(Action::Value(node, ValueKind::Scalar(scalar)))
            }
            Op::Bool(_) => {
                if self.value_kind(node)? != ValueKind::Scalar(Scalar::Bool) {
                    return Err(Failure::InconsistentAnalysis);
                }
                self.branching = true;
                self.emit(Action::Value(node, ValueKind::Scalar(Scalar::Bool)))
            }
            Op::Compare {
                left,
                right,
                comparison,
                ..
            } => self.compare(id, node, left, right, comparison),
            Op::ShortCircuit {
                left,
                right,
                operator,
                ..
            } => self.short_circuit(id, node, left, right, operator),
            Op::If {
                condition, yes, no, ..
            } => self.conditional(id, node, condition, yes, no),
            Op::Pipe { first, start, end } => self.pipe(id, node, first, start, end),
            Op::Reference(instance) => {
                let slot = self
                    .bindings
                    .get(instance.binding.index as usize)
                    .ok_or(Failure::InconsistentAnalysis)?;
                let Binding::Data {
                    id,
                    owner,
                    callback,
                    kind,
                } = *slot
                else {
                    return Err(self.unsupported(&node.span));
                };
                if id != instance.binding {
                    return Err(Failure::InconsistentAnalysis);
                }
                // Reject captures before resolving in an unrelated scalar frame.
                if owner != self.frame.as_ref().map(|f| f.number) || callback != self.callback {
                    return Err(self.unsupported(&node.span));
                }
                if self.value_kind(node)? != kind {
                    return Err(Failure::InconsistentAnalysis);
                }
                self.emit(Action::Value(node, kind))
            }
            Op::Group(child) => self.schedule(Task::Eval(child)),
            Op::Pair { left, right, .. } => self.pair(id, node, left, right),
            Op::Arithmetic { first, start, end } => {
                let steps = self
                    .program
                    .steps
                    .get(start..end)
                    .ok_or(Failure::InconsistentAnalysis)?;
                let last = steps.last().ok_or(Failure::InconsistentAnalysis)?;
                // Construction checks the common i32 handle at every step.
                if steps[0].owner != id
                    || last.owner != id
                    || last.result != node.judgment
                    || (start > 0 && self.program.steps[start - 1].owner == id)
                    || self.program.steps.get(end).is_some_and(|s| s.owner == id)
                    || self.scalar(node.judgment.ty, &node.span)? != Scalar::I32
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                self.schedule(Task::Step(steps))?;
                self.operand(id, first)
            }
            Op::Let(local, tail) => {
                self.schedule(Task::Eval(tail))?;
                self.define(self.program.local(local))
            }
            Op::Apply {
                mut callee,
                argument,
                latent,
                ..
            } => {
                if self.io_scope() {
                    if let Some((_, d)) = self.ordinary(callee)? {
                        return self.convert(id, d, argument, *latent);
                    }
                }
                // A direct reference or group costs no runtime lookup.
                // Never bypass an expression that computes the callee.
                let instance = loop {
                    self.budget.charge(1)?;
                    let f = self.program.node(callee);
                    match f.op {
                        Op::Group(inner) => callee = inner,
                        Op::Reference(instance) => break instance,
                        _ => return Err(self.unsupported(&f.span)),
                    }
                };
                self.pure(*latent, &node.span)?;
                self.schedule(Task::Call(node, instance))?;
                self.schedule(Task::Eval(argument))
            }
        }
    }

    fn compare(
        &mut self,
        id: Id,
        node: &'p Node<'p>,
        left: Id,
        right: Id,
        comparison: Comparison,
    ) -> Result<()> {
        if left.0 >= id.0 || right.0 >= id.0 {
            return Err(Failure::InconsistentAnalysis);
        }
        if self.value_kind(node)? != ValueKind::Scalar(Scalar::Bool) {
            return Err(Failure::InconsistentAnalysis);
        }
        let left_node = self.program.node(left);
        let right_node = self.program.node(right);
        if left_node.scope != node.scope || right_node.scope != node.scope {
            return Err(Failure::InconsistentAnalysis);
        }
        let kind = self.scalar(left_node.judgment.ty, &left_node.span)?;
        if self.scalar(right_node.judgment.ty, &right_node.span)? != kind {
            return Err(Failure::InconsistentAnalysis);
        }
        match (comparison.is_equality(), kind) {
            (true, Scalar::I32 | Scalar::Text) | (false, Scalar::I32) => {}
            _ => return Err(Failure::InconsistentAnalysis),
        }
        self.branching = true;
        self.schedule(Task::Action(Action::Compare(node, kind)))?;
        self.schedule(Task::Eval(right))?;
        self.schedule(Task::Action(Action::CompareLeft(node, kind)))?;
        self.schedule(Task::Eval(left))
    }

    fn short_circuit(
        &mut self,
        id: Id,
        node: &'p Node<'p>,
        left: Id,
        right: Id,
        operator: ShortCircuitOperator,
    ) -> Result<()> {
        if left.0 >= id.0 || right.0 >= id.0 {
            return Err(Failure::InconsistentAnalysis);
        }
        let bool_kind = ValueKind::Scalar(Scalar::Bool);
        if self.value_kind(node)? != bool_kind {
            return Err(Failure::InconsistentAnalysis);
        }
        let Op::ShortCircuit {
            operator: retained_operator,
            operator_start,
            operator_end,
            join,
            ..
        } = node.op
        else {
            return Err(Failure::InconsistentAnalysis);
        };
        let left_node = self.program.node(left);
        let right_node = self.program.node(right);
        if retained_operator != operator
            || operator_start >= operator_end
            || operator_start < node.span.start
            || operator_end > node.span.end
            || join.origin.source != self.program.revision
            || join.origin.span != node.span
            || join.result.row() != node.judgment.evaluation
            || join.left.row() != left_node.judgment.evaluation
            || join.right.row() != right_node.judgment.evaluation
            || left_node.scope != node.scope
            || right_node.scope != node.scope
            || self.value_kind(left_node)? != bool_kind
            || self.value_kind(right_node)? != bool_kind
        {
            return Err(Failure::InconsistentAnalysis);
        }
        self.branching = true;
        self.schedule(Task::Action(Action::ShortCircuit(ShortCircuitAction::End(
            node,
        ))))?;
        match operator {
            ShortCircuitOperator::And => {
                self.schedule(Task::Action(Action::ShortCircuit(
                    ShortCircuitAction::Value(node, false),
                )))?;
                self.schedule(Task::Action(Action::ShortCircuit(
                    ShortCircuitAction::Else(node),
                )))?;
                self.schedule(Task::Eval(right))?;
                self.schedule(Task::Action(Action::ShortCircuit(
                    ShortCircuitAction::Begin(node),
                )))?;
            }
            ShortCircuitOperator::Or => {
                self.schedule(Task::Eval(right))?;
                self.schedule(Task::Action(Action::ShortCircuit(
                    ShortCircuitAction::Else(node),
                )))?;
                self.schedule(Task::Action(Action::ShortCircuit(
                    ShortCircuitAction::Value(node, true),
                )))?;
                self.schedule(Task::Action(Action::ShortCircuit(
                    ShortCircuitAction::Begin(node),
                )))?;
            }
        }
        self.schedule(Task::Eval(left))
    }

    fn conditional(
        &mut self,
        id: Id,
        node: &'p Node<'p>,
        condition: Id,
        yes: Id,
        no: Id,
    ) -> Result<()> {
        if condition.0 >= id.0 || yes.0 >= id.0 || no.0 >= id.0 {
            return Err(Failure::InconsistentAnalysis);
        }
        let kind = self.value_kind(node)?;
        let condition_node = self.program.node(condition);
        let yes_node = self.program.node(yes);
        let no_node = self.program.node(no);
        if condition_node.scope != node.scope
            || yes_node.scope != node.scope
            || no_node.scope != node.scope
        {
            return Err(Failure::InconsistentAnalysis);
        }
        if self.value_kind(condition_node)? != ValueKind::Scalar(Scalar::Bool)
            || self.value_kind(yes_node)? != kind
            || self.value_kind(no_node)? != kind
        {
            return Err(Failure::InconsistentAnalysis);
        }
        self.branching = true;
        self.schedule(Task::Action(Action::If(IfAction::End(node, kind))))?;
        self.schedule(Task::Eval(no))?;
        self.schedule(Task::Action(Action::If(IfAction::Else(node, kind))))?;
        self.schedule(Task::Eval(yes))?;
        self.schedule(Task::Action(Action::If(IfAction::Begin(node, kind))))?;
        self.schedule(Task::Eval(condition))
    }

    fn pipe(
        &mut self,
        id: Id,
        node: &'p Node<'p>,
        first: Id,
        start: usize,
        end: usize,
    ) -> Result<()> {
        let stages = self
            .program
            .pipes
            .get(start..end)
            .ok_or(Failure::InconsistentAnalysis)?;
        if stages.is_empty() || first.0 >= id.0 {
            return Err(Failure::InconsistentAnalysis);
        }
        let first_node = self.program.node(first);
        let mut previous: Option<&'p Application> = None;
        for (index, stage) in stages.iter().enumerate() {
            if stage.owner != id
                || stage.stage.0 >= id.0
                || stage.application.span != stage.span
                || stage.pipe.start >= stage.pipe.end
                || stage.pipe.start < stage.span.start
                || stage.pipe.end > stage.span.end
                || stage.outer.origin.source != self.program.revision
                || stage.outer.origin.span != stage.span
                || stage.outer.result != stage.application.effect
                || stage.inner.origin.source != self.program.revision
                || stage.inner.origin.span != stage.span
                || stage.inner.result != stage.outer.left
            {
                return Err(Failure::InconsistentAnalysis);
            }
            match (index, stage.input) {
                (0, PipeInput::First(source)) if source == first => {}
                (i, PipeInput::Previous(prev)) if i > 0 && prev + 1 == i => {}
                _ => return Err(Failure::InconsistentAnalysis),
            }
            let stage_node = self.program.node(stage.stage);
            if stage.application.callee != stage_node.judgment {
                return Err(Failure::InconsistentAnalysis);
            }
            let input_judgment = if index == 0 {
                first_node.judgment
            } else {
                previous.ok_or(Failure::InconsistentAnalysis)?.result
            };
            if stage.application.argument != input_judgment
                || stage.application.result.evaluation != stage.application.effect.row()
            {
                return Err(Failure::InconsistentAnalysis);
            }
            previous = Some(stage.application);
        }
        if previous.ok_or(Failure::InconsistentAnalysis)?.result != node.judgment {
            return Err(Failure::InconsistentAnalysis);
        }
        self.pipeline = true;
        self.schedule(Task::PipeStage(node, 0))?;
        self.schedule(Task::Eval(first))
    }

    fn pipe_stage(&mut self, node: &'p Node<'p>, index: usize) -> Result<()> {
        let Op::Pipe { start, end, .. } = node.op else {
            return Err(Failure::InconsistentAnalysis);
        };
        if end <= start || index >= end - start {
            return Err(Failure::InconsistentAnalysis);
        }
        let stage = self
            .program
            .pipes
            .get(start + index)
            .ok_or(Failure::InconsistentAnalysis)?;
        let input = self.value_kind_ty(stage.application.argument.ty, &stage.span)?;
        if matches!(input, ValueKind::Pair(_)) {
            return Err(self.unsupported(&stage.span));
        }
        self.emit(Action::PipeSuspend { stage, input })?;
        self.schedule(Task::PipeInvoke(node, index))?;
        self.schedule(Task::PipeConstruct(stage.stage))
    }

    fn pipe_construct(&mut self, id: Id) -> Result<()> {
        let node = self.program.node(id);
        match node.op {
            Op::Group(child) => self.schedule(Task::PipeConstruct(child)),
            Op::Let(local, tail) => {
                self.schedule(Task::PipeConstruct(tail))?;
                self.define(self.program.local(local))
            }
            Op::Reference(_) | Op::Callback { .. } => Ok(()),
            _ => Err(self.unsupported(&node.span)),
        }
    }

    fn pipe_invoke(&mut self, node: &'p Node<'p>, index: usize) -> Result<()> {
        let Op::Pipe { start, end, .. } = node.op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let count = end
            .checked_sub(start)
            .filter(|&count| count > 0 && index < count)
            .ok_or(Failure::InconsistentAnalysis)?;
        let stage = self
            .program
            .pipes
            .get(start + index)
            .ok_or(Failure::InconsistentAnalysis)?;
        let input = self.value_kind_ty(stage.application.argument.ty, &stage.span)?;
        let result = self.value_kind_ty(stage.application.result.ty, &stage.span)?;
        if matches!(input, ValueKind::Pair(_)) || matches!(result, ValueKind::Pair(_)) {
            return Err(self.unsupported(&stage.span));
        }
        let mut callable_id = stage.stage;
        loop {
            self.budget.charge(1)?;
            let callable = self.program.node(callable_id);
            match callable.op {
                Op::Group(next) | Op::Let(_, next) => callable_id = next,
                _ => break,
            }
        }
        let callable = self.program.node(callable_id);
        match callable.op {
            Op::Reference(instance) => {
                self.pure(stage.application.latent, &stage.span)?;
                let mut map = self
                    .program
                    .graph
                    .correspondence(instance.id, self.budget.work)?;
                let declaration = map.declaration();
                let Some(root) = map.root() else {
                    return Err(self.unsupported(&stage.span));
                };
                if map.type_slot(root)? != Some(Slot::Fresh(instance.ty)) {
                    return Err(Failure::InconsistentAnalysis);
                }
                let (
                    _,
                    Shape::Arrow {
                        argument,
                        result: result_ty,
                        ..
                    },
                ) = self.resolve(instance.ty)?
                else {
                    return Err(Failure::InconsistentAnalysis);
                };
                let key = Key {
                    declaration,
                    argument: self.scalar(argument, &stage.span)?,
                    result: self.scalar(result_ty, &stage.span)?,
                };
                if ValueKind::Scalar(key.argument) != input
                    || ValueKind::Scalar(key.result) != result
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                if key.argument == Scalar::Text || key.result == Scalar::Text {
                    self.text_calls = true;
                }
                self.budget.call()?;
                let target = self.register(key)?;
                self.emit(Action::PipeCall {
                    stage,
                    instance,
                    target,
                    input,
                    result,
                })?;
                if index + 1 < count {
                    self.schedule(Task::PipeStage(node, index + 1))?;
                }
                Ok(())
            }
            Op::Callback { formal, body, .. } => {
                let body_node = self.program.node(body);
                if self.value_kind(body_node)? != result
                    || self.value_kind_ty(formal.ty, &stage.span)? != input
                    || (formal.binding.is_none() && input != ValueKind::Scalar(Scalar::Unit))
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                if !self.io_scope() {
                    self.pure(stage.application.latent, &stage.span)?;
                }
                self.callback_effect(
                    stage.application.latent,
                    body_node.judgment.evaluation,
                    &stage.span,
                )?;
                if let Some(id) = formal.binding {
                    let slot = self
                        .bindings
                        .get_mut(id.index as usize)
                        .ok_or(Failure::InconsistentAnalysis)?;
                    *slot = Binding::Data {
                        id,
                        owner: self.frame.as_ref().map(|frame| frame.number),
                        callback: Some(callable_id),
                        kind: input,
                    };
                }
                self.emit(Action::PipeCallbackBegin {
                    stage,
                    callback: callable,
                    formal: formal.binding,
                    input,
                    result,
                })?;
                if index + 1 < count {
                    self.schedule(Task::PipeStage(node, index + 1))?;
                }
                let outer_callback = self.callback;
                self.callback = Some(callable_id);
                self.schedule(Task::PipeCallbackEnd {
                    stage,
                    result,
                    outer_callback,
                })?;
                self.schedule(Task::Eval(body))
            }
            _ => Err(self.unsupported(&stage.span)),
        }
    }

    fn invoke(&mut self, site: &'p Node<'p>, instance: &'p Instance) -> Result<()> {
        let mut map = self
            .program
            .graph
            .correspondence(instance.id, self.budget.work)?;
        let declaration = map.declaration();
        let Some(root) = map.root() else {
            return Err(self.unsupported(&site.span));
        };
        if map.type_slot(root)? != Some(Slot::Fresh(instance.ty)) {
            return Err(Failure::InconsistentAnalysis);
        }
        let (
            _,
            Shape::Arrow {
                argument, result, ..
            },
        ) = self.resolve(instance.ty)?
        else {
            return Err(Failure::InconsistentAnalysis);
        };
        let key = Key {
            declaration,
            argument: self.scalar(argument, &site.span)?,
            result: self.scalar(result, &site.span)?,
        };
        if key.argument == Scalar::Text || key.result == Scalar::Text {
            self.text_calls = true;
        }
        self.budget.call()?;
        let target = self.register(key)?;
        self.emit(Action::Call {
            site,
            instance,
            target,
        })
    }
}
