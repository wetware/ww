//! Direct consumption of admitted scalar records. No syntax, spelling or
//! checker lookup occurs here. Calls borrow the exact published body.
use super::body::{Initializer, Op, Record};
use super::{EvalError, Failure, Handle, Running, Scalar};
use crate::transport::Endpoint;
use crate::{State, Ticket};
use glia_frontend::analysis::ArithmeticOperator;
use glia_frontend::types::{BindingId, Error, Origin};
use glia_frontend::{Comparison, Operator};
use std::ops::AsyncFnMut;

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

impl Running<'_, Stored> {
    fn load(&self, handle: Handle) -> Result<Value, EvalError> {
        Ok(
            match self.store().lookup(handle).ok_or(EvalError::InvalidBody)?.1 {
                None => Value::Function(Some(handle)),
                Some(Stored::Unit) => Value::Unit,
                Some(Stored::Function(target)) => Value::Function(Some(*target)),
                Some(Stored::Integer(root)) => {
                    Value::I32(root.read().ok_or(EvalError::InvalidBody)?, Some(handle))
                }
            },
        )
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
    remaining: &'a [Record],
    parameter: Option<(BindingId, i32)>,
    base: usize,
}

pub(super) struct Stack<'a> {
    callers: Vec<Frame<'a>>,
    values: Vec<Value>,
    fuel: u32,
}

impl<'a> Stack<'a> {
    // At most one push per charged record. Never allocate after start.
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
        if let Some(def) = &running.body.definition {
            if matches!(def.initializer, Initializer::Function { .. }) {
                self.charge(1, &def.binder)?;
                for (n, handle) in running.handles.iter().enumerate() {
                    if (n + 1) % QUANTUM == 0 {
                        service(endpoint).await;
                        if endpoint.editor().map(|e| e.state()) != Some(State::Pending(ticket)) {
                            return Err(EvalError::Cancelled);
                        }
                    }
                    let sibling = &running.store().revisions[handle.index].siblings[n];
                    let site = &sibling
                        .definition
                        .as_ref()
                        .ok_or(EvalError::InvalidBody)?
                        .binder;
                    self.charge(1, site)?;
                }
                // Publication fills the provisional slot for a named function.
                // A discarded function has no slot or handle and is display-only.
                return Ok(Value::Function(running.revision().map(|index| Handle {
                    index,
                    member: 0,
                    id: def.id,
                })));
            }
        }

        let mut frame = Frame {
            remaining: &running.body.code,
            parameter: None,
            base: 0,
        };
        let mut batch = 0;
        loop {
            let Some((record, rest)) = frame.remaining.split_first() else {
                // A returning body leaves its one result on the caller's stack.
                if self.values.len() != frame.base + 1 {
                    return Err(EvalError::InvalidBody);
                }
                let Some(caller) = self.callers.pop() else {
                    return self.pop(0);
                };
                frame = caller;
                continue;
            };
            if batch == QUANTUM {
                service(endpoint).await;
                if endpoint.editor().map(|e| e.state()) != Some(State::Pending(ticket)) {
                    return Err(EvalError::Cancelled);
                }
                batch = 0;
            }
            batch += 1;
            frame.remaining = rest;
            // Each record pays for itself. References also pay for lookup,
            // and Apply pays for body lookup plus one invocation.
            let site = &record.site;
            self.charge(1, site)?;
            let value = match &record.op {
                Op::Integer(i) => Value::I32(*i, None),
                Op::Unit => Value::Unit,
                Op::Group => continue,
                Op::Reference {
                    instance, prior, ..
                } => {
                    self.charge(1, site)?;
                    match prior {
                        Some(handle) if handle.id == instance.binding => running.load(*handle)?,
                        None => {
                            let (id, arg) = frame.parameter.ok_or(EvalError::InvalidBody)?;
                            if instance.binding != id {
                                return Err(EvalError::InvalidBody);
                            }
                            Value::I32(arg, None)
                        }
                        _ => return Err(EvalError::InvalidBody),
                    }
                }
                Op::Compare(operator) => {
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
                Op::BranchFalse(skip) => {
                    if self.integer(frame.base)? == 0 {
                        frame.remaining = rest.get(*skip..).ok_or(EvalError::InvalidBody)?;
                    }
                    continue;
                }
                Op::Jump(skip) => {
                    frame.remaining = rest.get(*skip..).ok_or(EvalError::InvalidBody)?;
                    continue;
                }
                Op::Arithmetic { operator, .. } => {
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
                Op::Apply { tail, .. } => {
                    self.charge(2, site)?;
                    if !tail && self.callers.len() == CALLS {
                        return Err(EvalError::CallLimit(site.clone()));
                    }
                    let arg = self.integer(frame.base)?;
                    let Value::Function(Some(handle)) = self.pop(frame.base)? else {
                        return Err(EvalError::InvalidBody);
                    };
                    let (body, _) = running
                        .store()
                        .lookup(handle)
                        .ok_or(EvalError::InvalidBody)?;
                    let def = body.definition.as_ref().ok_or(EvalError::InvalidBody)?;
                    let Initializer::Function { formal, .. } = def.initializer else {
                        return Err(EvalError::InvalidBody);
                    };
                    let id = formal.binding.ok_or(EvalError::InvalidBody)?;
                    if *tail {
                        if self.values.len() != frame.base {
                            return Err(EvalError::InvalidBody);
                        }
                    } else {
                        self.callers.push(frame);
                    }
                    frame = Frame {
                        remaining: &body.code,
                        parameter: Some((id, arg)),
                        base: self.values.len(),
                    };
                    continue;
                }
            };
            if self.values.len() == OPERANDS {
                return Err(EvalError::OperandLimit(site.clone()));
            }
            self.values.push(value);
        }
    }
}
