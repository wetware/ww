//! Direct consumption of compiler-admitted operations. No syntax, spelling or
//! checker lookup occurs here. Calls borrow the exact published plan.
use super::plan::{self, Admitted, BodyRange, Resolved};
use super::{EvalError, Failure, Handle, Running, Scalar};
use crate::transport::Endpoint;
use crate::{State, Ticket};
use glia_frontend::analysis::ArithmeticOperator;
use glia_frontend::phrase::Kind;
use glia_frontend::types::{BindingId, Error, Origin};
use glia_frontend::{Comparison, Operator};
use std::ops::{AsyncFnMut, Range};

const CALLS: usize = 128;
const OPERANDS: usize = 1024;
const QUANTUM: usize = 64;

#[derive(Clone, Copy)]
pub(super) enum Value {
    Unit,
    I32(i32, Option<Handle>),
    Function(Option<Handle>),
}

impl Value {
    pub(super) fn display(self) -> Scalar {
        match self {
            Self::Unit => Scalar::Unit,
            Self::I32(n, _) => Scalar::I32(n),
            Self::Function(_) => Scalar::Function,
        }
    }
}

pub(super) enum Stored {
    Unit,
    Integer(super::heap::Root),
    Function(Handle),
}

struct Target<'a> {
    plan: &'a Admitted,
    owner: usize,
    body: BodyRange,
}

impl Running<'_, Stored> {
    fn entry(&self, handle: Handle) -> Result<(&Admitted, Option<&Stored>), EvalError> {
        if self.revision() == Some(handle.index) {
            let expected = self
                .plan
                .expected_id(handle.member)
                .ok_or(EvalError::InvalidBody)?;
            if expected != handle.id {
                return Err(EvalError::InvalidBody);
            }
            Ok((&self.plan, None))
        } else {
            self.store().lookup(handle).ok_or(EvalError::InvalidBody)
        }
    }

    fn load(&self, handle: Handle) -> Result<Value, EvalError> {
        let (_, value) = self.entry(handle)?;
        Ok(match value {
            None => Value::Function(Some(handle)),
            Some(Stored::Unit) => Value::Unit,
            Some(Stored::Function(target)) => Value::Function(Some(*target)),
            Some(Stored::Integer(root)) => {
                Value::I32(root.read().ok_or(EvalError::InvalidBody)?, Some(handle))
            }
        })
    }

    fn target<'a>(&'a self, handle: Handle) -> Result<Target<'a>, EvalError> {
        let (plan, _) = self.entry(handle)?;
        let body = plan.body(handle.member).ok_or(EvalError::InvalidBody)?;
        Ok(Target {
            plan,
            owner: handle.index,
            body,
        })
    }

    fn apply_target<'a>(&'a self, handle: Handle) -> Result<Target<'a>, EvalError> {
        let (_, value) = self.entry(handle)?;
        let closure = match value {
            Some(Stored::Function(target)) => *target,
            None => handle,
            _ => return Err(EvalError::InvalidBody),
        };
        self.target(closure)
    }

    fn callee<'a>(&'a self, handle: Handle, original: BindingId) -> Result<Target<'a>, EvalError> {
        let (_, value) = self.entry(handle)?;
        let closure = match value {
            Some(Stored::Function(target)) => *target,
            None => handle,
            _ => return Err(EvalError::InvalidBody),
        };
        if closure.id != original {
            return Err(EvalError::InvalidBody);
        }
        self.target(closure)
    }

    pub(super) fn stage(&mut self, value: Value) -> Result<Stored, EvalError> {
        let index = self.revision().ok_or(EvalError::InvalidBody)?;
        Ok(match value {
            Value::Unit => Stored::Unit,
            Value::Function(Some(target)) => {
                if target.index != index {
                    self.provisional.store.revisions[index].alias = Some(target);
                }
                Stored::Function(target)
            }
            Value::Function(None) => return Err(EvalError::InvalidBody),
            Value::I32(n, prior) => {
                let mut root = self.root.take().ok_or(EvalError::InvalidBody)?;
                let source = match prior {
                    None => None,
                    Some(handle) => match self.store().lookup(handle) {
                        Some((_, Some(Stored::Integer(src)))) => Some(src),
                        _ => return Err(EvalError::InvalidBody),
                    },
                };
                if !root.initialize(n, source) {
                    return Err(EvalError::InvalidBody);
                }
                Stored::Integer(root)
            }
        })
    }
}

struct Frame<'a> {
    plan: &'a Admitted,
    operations: Range<usize>,
    calls: Range<usize>,
    pc: usize,
    base: usize,
    parameter: Option<(BindingId, i32)>,
    owner: Option<usize>,
}

impl<'a> Frame<'a> {
    fn new(
        plan: &'a Admitted,
        body: BodyRange,
        base: usize,
        parameter: Option<(BindingId, i32)>,
        owner: Option<usize>,
    ) -> Self {
        let pc = body.operations.start;
        Self {
            plan,
            operations: body.operations,
            calls: body.calls,
            pc,
            base,
            parameter,
            owner,
        }
    }

    fn jump(&mut self, target: usize) -> Result<(), EvalError> {
        if target < self.operations.start || target > self.operations.end {
            return Err(EvalError::InvalidBody);
        }
        self.pc = target;
        Ok(())
    }
}

pub(super) struct Stack<'a> {
    callers: Vec<Frame<'a>>,
    values: Vec<Value>,
    fuel: u32,
}

impl<'a> Stack<'a> {
    // At most one push per charged operation. Never allocate after start.
    pub(super) fn reserve(fuel: u32) -> Result<Self, Failure> {
        let mut callers = Vec::new();
        let mut values = Vec::new();
        callers
            .try_reserve_exact(CALLS.min(fuel as usize))
            .map_err(|_| Error::Allocation)?;
        values
            .try_reserve_exact(OPERANDS.min(fuel as usize))
            .map_err(|_| Error::Allocation)?;
        Ok(Self {
            callers,
            values,
            fuel,
        })
    }

    fn charge(&mut self, cost: u32, site: &Origin) -> Result<(), EvalError> {
        self.fuel = self
            .fuel
            .checked_sub(cost)
            .ok_or_else(|| EvalError::Fuel(site.clone()))?;
        Ok(())
    }

    fn pop(&mut self, base: usize) -> Result<Value, EvalError> {
        if self.values.len() <= base {
            return Err(EvalError::InvalidBody);
        }
        self.values.pop().ok_or(EvalError::InvalidBody)
    }

    fn integer(&mut self, base: usize) -> Result<i32, EvalError> {
        match self.pop(base)? {
            Value::I32(i, _) => Ok(i),
            _ => Err(EvalError::InvalidBody),
        }
    }

    pub(super) async fn execute(
        mut self,
        running: &'a Running<'_, Stored>,
        ticket: Ticket,
        endpoint: &mut Endpoint,
        service: &mut impl AsyncFnMut(&mut Endpoint),
    ) -> Result<Value, EvalError> {
        if !running.plan.members().is_empty() {
            for (index, member) in running.plan.members().iter().enumerate() {
                if index > 0 && index % QUANTUM == 0 {
                    service(endpoint).await;
                    if endpoint.editor().map(|e| e.state()) != Some(State::Pending(ticket)) {
                        return Err(EvalError::Cancelled);
                    }
                }
                self.charge(1, &member.declaration.origin)?;
            }
            let id = running.plan.members()[0].declaration.binding;
            return Ok(Value::Function(running.revision().map(|index| Handle {
                index,
                member: 0,
                id,
            })));
        }
        if let Some(declaration) = running.plan.definition() {
            if declaration.parameter.is_some() {
                self.charge(1, &declaration.origin)?;
                return Ok(Value::Function(running.revision().map(|index| Handle {
                    index,
                    member: 0,
                    id: declaration.binding,
                })));
            }
        }

        let mut frame = Frame {
            plan: &running.plan,
            operations: 0..running.plan.plan.operations().len(),
            calls: 0..running.plan.calls().len(),
            pc: 0,
            base: 0,
            parameter: None,
            owner: running.revision(),
        };
        let mut batch = 0;
        loop {
            if frame.pc >= frame.operations.end {
                if self.values.len() != frame.base + 1 {
                    return Err(EvalError::InvalidBody);
                }
                let Some(caller) = self.callers.pop() else {
                    return self.pop(0);
                };
                frame = caller;
                continue;
            }
            if batch == QUANTUM {
                service(endpoint).await;
                if endpoint.editor().map(|e| e.state()) != Some(State::Pending(ticket)) {
                    return Err(EvalError::Cancelled);
                }
                batch = 0;
            }
            batch += 1;
            let pc = frame.pc;
            let plan = frame.plan;
            let Some(operation) = plan.plan.operations().get(pc) else {
                return Err(EvalError::InvalidBody);
            };
            let cost = match &operation.kind {
                Kind::Load(_) => 2,
                Kind::Call(_) | Kind::PeerCall { .. } => 5,
                Kind::Apply => 3,
                _ => 1,
            };
            let site = &operation.origin;
            self.charge(cost, site)?;
            frame.pc = pc + 1;
            let resolved = *plan.refs.get(pc).ok_or(EvalError::InvalidBody)?;
            let value = match &operation.kind {
                Kind::Unit => Value::Unit,
                Kind::I32(value) => Value::I32(*value, None),
                Kind::Load(reference) => match resolved {
                    Resolved::Formal => {
                        let (id, arg) = frame.parameter.ok_or(EvalError::InvalidBody)?;
                        if reference.binding != id {
                            return Err(EvalError::InvalidBody);
                        }
                        Value::I32(arg, None)
                    }
                    Resolved::Current(member) => {
                        let owner = frame.owner.ok_or(EvalError::InvalidBody)?;
                        let id = plan.expected_id(member).ok_or(EvalError::InvalidBody)?;
                        if reference.binding != id {
                            return Err(EvalError::InvalidBody);
                        }
                        Value::Function(Some(Handle {
                            index: owner,
                            member,
                            id,
                        }))
                    }
                    Resolved::Prior(handle) => {
                        if handle.id != reference.binding {
                            return Err(EvalError::InvalidBody);
                        }
                        running.load(handle)?
                    }
                    Resolved::None => return Err(EvalError::InvalidBody),
                },
                Kind::Compare(operator) => {
                    let right = self.integer(frame.base)?;
                    let left = self.integer(frame.base)?;
                    let test = match operator {
                        Comparison::Equal => left == right,
                        Comparison::NotEqual => left != right,
                        Comparison::Less => left < right,
                        Comparison::LessEqual => left <= right,
                        Comparison::Greater => left > right,
                        Comparison::GreaterEqual => left >= right,
                    };
                    Value::I32(i32::from(test), None)
                }
                Kind::BranchFalse(target) => {
                    if self.integer(frame.base)? == 0 {
                        frame.jump(*target)?;
                    }
                    continue;
                }
                Kind::Jump(target) => {
                    frame.jump(*target)?;
                    continue;
                }
                Kind::Arithmetic(operator) => {
                    let right = self.integer(frame.base)?;
                    Value::I32(
                        match operator {
                            ArithmeticOperator::Negate => right.wrapping_neg(),
                            ArithmeticOperator::Infix(op) => {
                                let left = self.integer(frame.base)?;
                                match op {
                                    Operator::Add => left.wrapping_add(right),
                                    Operator::Subtract => left.wrapping_sub(right),
                                    Operator::Multiply => left.wrapping_mul(right),
                                }
                            }
                        },
                        None,
                    )
                }
                Kind::Apply => {
                    let tail = plan::call_at(&plan.calls()[frame.calls.clone()], pc)
                        .ok_or(EvalError::InvalidBody)?
                        .tail;
                    let arg = self.integer(frame.base)?;
                    let Value::Function(Some(handle)) = self.pop(frame.base)? else {
                        return Err(EvalError::InvalidBody);
                    };
                    if !tail && self.callers.len() == CALLS {
                        return Err(EvalError::CallLimit(site.clone()));
                    }
                    let target = running.apply_target(handle)?;
                    let base = if tail {
                        if self.values.len() != frame.base {
                            return Err(EvalError::InvalidBody);
                        }
                        frame.base
                    } else {
                        let base = self.values.len();
                        self.callers.push(frame);
                        base
                    };
                    let parameter = target.body.parameter;
                    frame = Frame::new(
                        target.plan,
                        target.body,
                        base,
                        Some((parameter, arg)),
                        Some(target.owner),
                    );
                    continue;
                }
                Kind::Call(reference) => {
                    let Resolved::Prior(handle) = resolved else {
                        return Err(EvalError::InvalidBody);
                    };
                    let target = running.callee(handle, reference.original)?;
                    let tail = plan::call_at(&plan.calls()[frame.calls.clone()], pc)
                        .ok_or(EvalError::InvalidBody)?
                        .tail;
                    let arg = self.integer(frame.base)?;
                    if !tail && self.callers.len() == CALLS {
                        return Err(EvalError::CallLimit(site.clone()));
                    }
                    let base = if tail {
                        if self.values.len() != frame.base {
                            return Err(EvalError::InvalidBody);
                        }
                        frame.base
                    } else {
                        let base = self.values.len();
                        self.callers.push(frame);
                        base
                    };
                    let parameter = target.body.parameter;
                    frame = Frame::new(
                        target.plan,
                        target.body,
                        base,
                        Some((parameter, arg)),
                        Some(target.owner),
                    );
                    continue;
                }
                Kind::PeerCall { reference, member } => {
                    if *member >= plan.members().len() {
                        return Err(EvalError::InvalidBody);
                    }
                    let declaration = &plan.members()[*member].declaration;
                    if declaration.binding != reference.binding {
                        return Err(EvalError::InvalidBody);
                    }
                    let tail = plan::call_at(&plan.calls()[frame.calls.clone()], pc)
                        .ok_or(EvalError::InvalidBody)?
                        .tail;
                    let body = plan.body(*member).ok_or(EvalError::InvalidBody)?;
                    let arg = self.integer(frame.base)?;
                    if !tail && self.callers.len() == CALLS {
                        return Err(EvalError::CallLimit(site.clone()));
                    }
                    let owner = frame.owner.ok_or(EvalError::InvalidBody)?;
                    let base = if tail {
                        if self.values.len() != frame.base {
                            return Err(EvalError::InvalidBody);
                        }
                        frame.base
                    } else {
                        let base = self.values.len();
                        self.callers.push(frame);
                        base
                    };
                    let parameter = body.parameter;
                    frame = Frame::new(plan, body, base, Some((parameter, arg)), Some(owner));
                    continue;
                }
                _ => return Err(EvalError::InvalidBody),
            };
            if self.values.len() == OPERANDS {
                return Err(EvalError::OperandLimit(site.clone()));
            }
            self.values.push(value);
        }
    }
}
