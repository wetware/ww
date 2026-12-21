//! A program-local plan for closed unary calls. Code is shared, values are
//! evaluated at their source sites. No instruction here depends on a Wasm ABI.
use super::{ArithmeticOperator, Definition, Id, Initializer, Node, Op, Program, Step};
use crate::types::{BindingId, Error, Instance, Origin, Row, RowExpr, Shape, Slot, Ty};
use crate::Span;
use std::ops::Range;

mod budget;
use budget::Budget;
pub use budget::Limits;
use budget::Usage;

#[cfg(test)]
mod controls;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scalar {
    Unit,
    I32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub declaration: BindingId,
    pub argument: Scalar,
    pub result: Scalar,
}

impl Key {
    fn slot(self) -> usize {
        self.argument as usize * 2 + self.result as usize
    }
}

pub(crate) struct Plan<'p> {
    pub program: &'p Program<'p>,
    /// Execute once in order, then invoke entry with unit.
    pub init: Range<usize>,
    pub entry: usize,
    pub bodies: Vec<Body<'p>>,
    pub ops: Vec<Action<'p>>,
    pub usage: Usage,
}

pub(crate) struct Body<'p> {
    pub def: &'p Definition,
    pub key: Key,
    pub ops: Range<usize>,
}

/// Straight-line actions in evaluation order. Unit is a logical value too.
/// A body receives its argument in the formal binding and leaves one result.
#[derive(Clone, Copy)]
pub(crate) enum Action<'p> {
    /// Static function or alias. No body evaluation.
    Declare(&'p Definition),
    /// Push a literal or load a binding in the current activation.
    Value(&'p Node<'p>, Scalar),
    /// Consume the initializer result, storing it once unless discarded.
    Bind(&'p Definition, Scalar),
    /// Suspend one i32 while evaluating this step's right operand.
    BeginRhs(&'p Step),
    /// Apply wrapping negation or combine with the matching suspended i32.
    Arithmetic(&'p Step),
    /// Consume one argument and push one result. Preserve the actual use
    /// (possibly an alias) and the original call's effect occurrence.
    Call {
        site: &'p Node<'p>,
        instance: &'p Instance,
        target: usize,
    },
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

// Index by original binding, then by the four possible scalar signatures.
// The command graph assigns dense binding indices within this one program.
#[derive(Clone, Copy)]
enum Binding<'p> {
    Vacant,
    Function(&'p Definition, [Option<usize>; 4]),
    Alias,
    Data(Option<usize>), // None is command initialization, Some is a body.
}

enum Task<'p> {
    Eval(Id),
    Step(&'p [Step]),
    Combine(&'p Step),
    Bind(&'p Definition),
    Call(&'p Node<'p>, &'p Instance),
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
    tasks: Vec<Task<'p>>,
    ops: Vec<Action<'p>>,
    // The body vector is also the FIFO. Entries before next have been
    // dequeued. No second queue or iteration over a hash table is needed.
    bodies: Vec<Body<'p>>,
    next: usize,
    frame: Option<Frame>,
}

impl<'p> Plan<'p> {
    pub fn build(program: &'p Program<'p>, work: &mut u32, limits: Limits) -> Result<Self> {
        let mut budget = Budget::new(work, limits);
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
                bindings[def.binding.index as usize] = Binding::Function(def, [None; 4]);
            }
        }
        let mut b = Builder {
            program,
            budget,
            bindings,
            tasks: Vec::new(),
            ops: Vec::new(),
            bodies: Vec::new(),
            next: 0,
            frame: None,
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
        match shape {
            Shape::Unit => Ok(Scalar::Unit),
            Shape::I32 => Ok(Scalar::I32),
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

    fn register(&mut self, key: Key) -> Result<usize> {
        self.budget.charge(1)?;
        // Correspondence returns the original declaration, not the alias at
        // the call site. Require the exact source function before sharing code.
        let Some(Binding::Function(def, targets)) =
            self.bindings.get_mut(key.declaration.index as usize)
        else {
            return Err(Failure::InconsistentAnalysis);
        };
        if def.binding != key.declaration {
            return Err(Failure::InconsistentAnalysis);
        }
        let cell = &mut targets[key.slot()];
        if let Some(number) = *cell {
            return Ok(number);
        }
        let number = self.bodies.len();
        if number >= self.budget.limits.bodies {
            return Err(Failure::BodyLimit);
        }
        self.budget.pending(number - self.next, self.tasks.len())?;
        *cell = Some(number);
        let body = Body {
            def,
            key,
            ops: 0..0,
        };
        // The FIFO must already be addressable by key at enqueue time,
        // including when another call discovers it before the first dequeue.
        #[cfg(test)]
        assert!(matches!(self.bindings[body.key.declaration.index as usize],
            Binding::Function(_, slots) if slots[body.key.slot()] == Some(self.bodies.len())));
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
        self.pure(latent, &self.program.node(def.body).span)?;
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
            self.bindings[id.index as usize] = Binding::Data(Some(number));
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
                Task::Eval(id) => self.eval(id)?,
                Task::Step(steps) => self.step(steps)?,
                Task::Combine(step) => self.emit(Action::Arithmetic(step))?,
                Task::Bind(def) => {
                    let value = self.program.node(def.body);
                    let scalar = self.scalar(value.judgment.ty, &value.span)?;
                    self.bindings[def.binding.index as usize] =
                        Binding::Data(self.frame.as_ref().map(|f| f.number));
                    self.emit(Action::Bind(def, scalar))?;
                }
                Task::Call(site, instance) => self.invoke(site, instance)?,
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

    fn eval(&mut self, id: Id) -> Result<()> {
        let node = self.program.node(id);
        self.pure(node.judgment.evaluation, &node.span)?;
        match node.op {
            Op::Unit | Op::Integer(_) | Op::Reference(_) => {
                if let Op::Reference(instance) = node.op {
                    let owner = self.frame.as_ref().map(|f| f.number);
                    if !matches!(self.bindings[instance.binding.index as usize], Binding::Data(scope) if scope == owner)
                    {
                        return Err(self.unsupported(&node.span));
                    }
                }
                let scalar = self.scalar(node.judgment.ty, &node.span)?;
                self.emit(Action::Value(node, scalar))
            }
            Op::Group(child) => self.schedule(Task::Eval(child)),
            Op::Pair { .. } => Err(self.unsupported(&node.span)),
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
        self.budget.call()?;
        let target = self.register(key)?;
        self.emit(Action::Call {
            site,
            instance,
            target,
        })
    }
}
