//! Direct consumption of compiler-admitted operations. No syntax, spelling or
//! checker lookup occurs here. Calls borrow exact user plans or module bodies.
use super::modules::{ModuleBody, ModuleEntry};
use super::plan::{self, Admitted, Resolved};
use super::{EvalError, Failure, Handle, ModuleErrorKind, Running, Scalar};
use crate::transport::Endpoint;
use crate::{State, Ticket};
use glia_frontend::analysis::ArithmeticOperator;
use glia_frontend::phrase::{Call, Kind, Operation};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyId {
    Current,
    User(usize),
    Module(usize),
}

#[derive(Clone, Copy)]
struct BodyView<'a> {
    operations: &'a [Operation],
    calls: &'a [Call],
    refs: &'a [Resolved],
}

impl<'a> BodyView<'a> {
    fn admitted(plan: &'a Admitted) -> Self {
        Self {
            operations: plan.plan.operations(),
            calls: plan.calls(),
            refs: &plan.refs,
        }
    }

    fn module(body: &'a ModuleBody) -> Self {
        Self {
            operations: &body.operations,
            calls: &body.calls,
            refs: &body.refs,
        }
    }
}

struct Target {
    body: BodyId,
    operations: Range<usize>,
    calls: Range<usize>,
    parameter: BindingId,
    owner: Option<usize>,
}

impl Running<'_, Stored> {
    fn entry_user(&self, handle: Handle) -> Result<(&Admitted, Option<&Stored>), EvalError> {
        let Handle::User { index, member, id } = handle else {
            return Err(EvalError::InvalidBody);
        };
        if self.revision() == Some(index) {
            let expected = self
                .plan
                .expected_id(member)
                .ok_or(EvalError::InvalidBody)?;
            if expected != id {
                return Err(EvalError::InvalidBody);
            }
            Ok((&self.plan, None))
        } else {
            self.store().lookup(handle).ok_or(EvalError::InvalidBody)
        }
    }

    fn module_entry(&self, index: usize) -> Result<&ModuleEntry, EvalError> {
        self.store()
            .modules
            .entry(index)
            .ok_or(EvalError::InvalidBody)
    }

    fn error(&self, kind: ModuleErrorKind, body: BodyId, origin: &Origin) -> EvalError {
        if let BodyId::Module(index) = body {
            if let Some(entry) = self.store().modules.entry(index) {
                return EvalError::Module {
                    kind,
                    module: entry.identity.clone(),
                    span: origin.span.clone(),
                };
            }
        }
        match kind {
            ModuleErrorKind::Fuel => EvalError::Fuel(origin.clone()),
            ModuleErrorKind::CallLimit => EvalError::CallLimit(origin.clone()),
            ModuleErrorKind::OperandLimit => EvalError::OperandLimit(origin.clone()),
        }
    }

    pub(super) fn take_module_root(
        &mut self,
        at: usize,
    ) -> Result<Option<super::heap::Root>, EvalError> {
        self.module_roots
            .get_mut(at)
            .map(Option::take)
            .ok_or(EvalError::InvalidBody)
    }

    fn view(&self, body: BodyId) -> Result<BodyView<'_>, EvalError> {
        match body {
            BodyId::Current => Ok(BodyView::admitted(&self.plan)),
            BodyId::User(index) => {
                let plan = self.store().plan(index).ok_or(EvalError::InvalidBody)?;
                Ok(BodyView::admitted(plan))
            }
            BodyId::Module(index) => {
                let entry = self.module_entry(index)?;
                let body = entry.body.as_ref().ok_or(EvalError::InvalidBody)?;
                Ok(BodyView::module(body))
            }
        }
    }

    fn admitted(&self, body: BodyId) -> Option<&Admitted> {
        match body {
            BodyId::Current => Some(&self.plan),
            BodyId::User(index) => self.store().plan(index),
            BodyId::Module(_) => None,
        }
    }

    fn integer_root(&self, handle: Handle) -> Result<&super::heap::Root, EvalError> {
        match handle {
            Handle::User { .. } => match self.entry_user(handle)?.1 {
                Some(Stored::Integer(root)) => Ok(root),
                _ => Err(EvalError::InvalidBody),
            },
            Handle::Module { index } => {
                let entry = self.module_entry(index)?;
                if !entry.initialized {
                    return Err(EvalError::InvalidBody);
                }
                match entry.value.as_ref() {
                    Some(Stored::Integer(root)) => Ok(root),
                    _ => Err(EvalError::InvalidBody),
                }
            }
        }
    }

    fn load(&self, handle: Handle) -> Result<Value, EvalError> {
        match handle {
            Handle::User { .. } => {
                let (_, value) = self.entry_user(handle)?;
                Ok(match value {
                    None => Value::Function(Some(handle)),
                    Some(Stored::Unit) => Value::Unit,
                    Some(Stored::Function(target)) => Value::Function(Some(*target)),
                    Some(Stored::Integer(root)) => {
                        Value::I32(root.read().ok_or(EvalError::InvalidBody)?, Some(handle))
                    }
                })
            }
            Handle::Module { index } => {
                let entry = self.module_entry(index)?;
                if entry.parameter.is_some() {
                    return Ok(Value::Function(Some(handle)));
                }
                if !entry.initialized {
                    return Err(EvalError::InvalidBody);
                }
                Ok(match entry.value.as_ref() {
                    Some(Stored::Unit) => Value::Unit,
                    Some(Stored::Integer(root)) => {
                        Value::I32(root.read().ok_or(EvalError::InvalidBody)?, Some(handle))
                    }
                    Some(Stored::Function(target)) => Value::Function(Some(*target)),
                    None => return Err(EvalError::InvalidBody),
                })
            }
        }
    }

    fn closure(&self, handle: Handle) -> Result<Handle, EvalError> {
        match handle {
            Handle::User { member, .. } => {
                let (plan, value) = self.entry_user(handle)?;
                if plan.body(member).is_some() {
                    return Ok(handle);
                }
                match value {
                    Some(Stored::Function(target)) => Ok(*target),
                    _ => Err(EvalError::InvalidBody),
                }
            }
            Handle::Module { index } => {
                let entry = self.module_entry(index)?;
                if entry.parameter.is_some() {
                    return Ok(handle);
                }
                if !entry.initialized {
                    return Err(EvalError::InvalidBody);
                }
                match entry.value.as_ref() {
                    Some(Stored::Function(target)) => Ok(*target),
                    _ => Err(EvalError::InvalidBody),
                }
            }
        }
    }

    fn direct_target(&self, handle: Handle) -> Result<Target, EvalError> {
        match handle {
            Handle::User { index, member, .. } => {
                let (plan, _) = self.entry_user(handle)?;
                let body = plan.body(member).ok_or(EvalError::InvalidBody)?;
                let body_id = if self.revision() == Some(index) {
                    BodyId::Current
                } else {
                    BodyId::User(index)
                };
                Ok(Target {
                    body: body_id,
                    operations: body.operations,
                    calls: body.calls,
                    parameter: body.parameter,
                    owner: Some(index),
                })
            }
            Handle::Module { index } => {
                let entry = self.module_entry(index)?;
                let parameter = entry.parameter.ok_or(EvalError::InvalidBody)?;
                let body = entry.body.as_ref().ok_or(EvalError::InvalidBody)?;
                Ok(Target {
                    body: BodyId::Module(index),
                    operations: 0..body.operations.len(),
                    calls: 0..body.calls.len(),
                    parameter,
                    owner: None,
                })
            }
        }
    }

    fn apply_target(&self, handle: Handle) -> Result<Target, EvalError> {
        let closure = self.closure(handle)?;
        self.direct_target(closure)
    }

    fn callee(
        &self,
        handle: Handle,
        original: BindingId,
        validate_user: bool,
    ) -> Result<Target, EvalError> {
        let closure = self.closure(handle)?;
        if validate_user {
            if let Handle::User { id, .. } = closure {
                if id != original {
                    return Err(EvalError::InvalidBody);
                }
            }
        }
        self.direct_target(closure)
    }

    pub(super) fn stage(&mut self, value: Value) -> Result<Stored, EvalError> {
        let index = self.revision().ok_or(EvalError::InvalidBody)?;
        Ok(match value {
            Value::Unit => Stored::Unit,
            Value::Function(Some(target)) => {
                if let Handle::User {
                    index: target_index,
                    ..
                } = target
                {
                    if target_index != index {
                        self.provisional.store.revisions[index].alias = Some(target);
                    }
                }
                Stored::Function(target)
            }
            Value::Function(None) => return Err(EvalError::InvalidBody),
            Value::I32(n, prior) => {
                let mut root = self.root.take().ok_or(EvalError::InvalidBody)?;
                let source = match prior {
                    None => None,
                    Some(handle) => Some(self.integer_root(handle)?),
                };
                if !root.initialize(n, source) {
                    return Err(EvalError::InvalidBody);
                }
                Stored::Integer(root)
            }
        })
    }

    pub(super) fn module_initializer_count(&self) -> usize {
        self.module_initializers.len()
    }

    pub(super) fn module_initializer(&self, at: usize) -> Option<usize> {
        self.module_initializers.get(at).copied()
    }

    pub(super) fn module_pending(&self, index: usize) -> Result<bool, EvalError> {
        let entry = self.module_entry(index)?;
        Ok(entry.parameter.is_none() && !entry.initialized)
    }

    pub(super) fn initialize_module(
        &mut self,
        index: usize,
        value: Value,
        mut root: Option<super::heap::Root>,
    ) -> Result<(), EvalError> {
        let discard = {
            let entry = self
                .provisional
                .store
                .modules
                .entry(index)
                .ok_or(EvalError::InvalidBody)?;
            if entry.parameter.is_some() || entry.initialized {
                return Err(EvalError::InvalidBody);
            }
            entry.discard
        };
        match value {
            Value::Unit => {
                if !discard {
                    let entry = self
                        .provisional
                        .store
                        .modules
                        .entry_mut(index)
                        .ok_or(EvalError::InvalidBody)?;
                    entry.value = Some(Stored::Unit);
                }
            }
            Value::Function(Some(target)) => {
                if !discard {
                    let entry = self
                        .provisional
                        .store
                        .modules
                        .entry_mut(index)
                        .ok_or(EvalError::InvalidBody)?;
                    entry.value = Some(Stored::Function(target));
                }
            }
            Value::Function(None) => return Err(EvalError::InvalidBody),
            Value::I32(n, prior) => {
                if !discard {
                    let mut root = root.take().ok_or(EvalError::InvalidBody)?;
                    let source = match prior {
                        None => None,
                        Some(handle) => Some(self.integer_root(handle)?),
                    };
                    if !root.initialize(n, source) {
                        return Err(EvalError::InvalidBody);
                    }
                    let entry = self
                        .provisional
                        .store
                        .modules
                        .entry_mut(index)
                        .ok_or(EvalError::InvalidBody)?;
                    entry.value = Some(Stored::Integer(root));
                }
            }
        }
        let (body_bytes, body_records) = {
            let entry = self
                .provisional
                .store
                .modules
                .entry_mut(index)
                .ok_or(EvalError::InvalidBody)?;
            entry.initialized = true;
            let bytes = entry.body.as_ref().map_or(0, ModuleBody::retained);
            let records = entry.body.as_ref().map_or(0, |body| body.operations.len());
            entry.body = None;
            (bytes, records)
        };
        self.provisional.store.retained -= body_bytes;
        self.provisional.store.records -= body_records;
        Ok(())
    }
}

#[derive(Clone)]
struct Frame {
    body: BodyId,
    operations: Range<usize>,
    calls: Range<usize>,
    pc: usize,
    base: usize,
    parameter: Option<(BindingId, i32)>,
    owner: Option<usize>,
}

impl Frame {
    fn new(
        body: BodyId,
        operations: Range<usize>,
        calls: Range<usize>,
        base: usize,
        parameter: Option<(BindingId, i32)>,
        owner: Option<usize>,
    ) -> Self {
        let pc = operations.start;
        Self {
            body,
            operations,
            calls,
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

pub(super) struct Stack {
    callers: Vec<Frame>,
    values: Vec<Value>,
    fuel: u32,
}

impl Stack {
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

    fn charge_site(
        &mut self,
        cost: u32,
        site: &Origin,
        running: &Running<'_, Stored>,
        body: BodyId,
    ) -> Result<(), EvalError> {
        self.fuel = self
            .fuel
            .checked_sub(cost)
            .ok_or_else(|| running.error(ModuleErrorKind::Fuel, body, site))?;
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
        &mut self,
        running: &Running<'_, Stored>,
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
            return Ok(Value::Function(running.revision().map(|index| {
                Handle::User {
                    index,
                    member: 0,
                    id,
                }
            })));
        }
        if let Some(declaration) = running.plan.definition() {
            if declaration.parameter.is_some() {
                self.charge(1, &declaration.origin)?;
                return Ok(Value::Function(running.revision().map(|index| {
                    Handle::User {
                        index,
                        member: 0,
                        id: declaration.binding,
                    }
                })));
            }
        }

        let frame = Frame::new(
            BodyId::Current,
            0..running.plan.plan.operations().len(),
            0..running.plan.calls().len(),
            0,
            None,
            running.revision(),
        );
        self.run(running, frame, ticket, endpoint, service).await
    }

    pub(super) async fn execute_module(
        &mut self,
        running: &Running<'_, Stored>,
        index: usize,
        ticket: Ticket,
        endpoint: &mut Endpoint,
        service: &mut impl AsyncFnMut(&mut Endpoint),
    ) -> Result<Value, EvalError> {
        let entry = running.module_entry(index)?;
        let body = entry.body.as_ref().ok_or(EvalError::InvalidBody)?;
        let frame = Frame::new(
            BodyId::Module(index),
            0..body.operations.len(),
            0..body.calls.len(),
            0,
            None,
            None,
        );
        self.run(running, frame, ticket, endpoint, service).await
    }

    async fn run(
        &mut self,
        running: &Running<'_, Stored>,
        mut frame: Frame,
        ticket: Ticket,
        endpoint: &mut Endpoint,
        service: &mut impl AsyncFnMut(&mut Endpoint),
    ) -> Result<Value, EvalError> {
        debug_assert!(self.callers.is_empty());
        debug_assert!(self.values.is_empty());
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
            let view = running.view(frame.body)?;
            let Some(operation) = view.operations.get(pc) else {
                return Err(EvalError::InvalidBody);
            };
            let cost = match &operation.kind {
                Kind::Load(_) | Kind::ImportLoad { .. } => 2,
                Kind::Call(_) | Kind::ImportCall { .. } | Kind::PeerCall { .. } => 5,
                Kind::Apply => 3,
                _ => 1,
            };
            let site = &operation.origin;
            self.charge_site(cost, site, running, frame.body)?;
            frame.pc = pc + 1;
            let resolved = *view.refs.get(pc).ok_or(EvalError::InvalidBody)?;
            let value = match &operation.kind {
                Kind::Unit => Value::Unit,
                Kind::I32(value) => Value::I32(*value, None),
                Kind::Load(reference) | Kind::ImportLoad { reference, .. } => match resolved {
                    Resolved::Formal => {
                        let (id, arg) = frame.parameter.ok_or(EvalError::InvalidBody)?;
                        if reference.binding != id {
                            return Err(EvalError::InvalidBody);
                        }
                        Value::I32(arg, None)
                    }
                    Resolved::Current(member) => {
                        let owner = frame.owner.ok_or(EvalError::InvalidBody)?;
                        let plan = running.admitted(frame.body).ok_or(EvalError::InvalidBody)?;
                        let id = plan.expected_id(member).ok_or(EvalError::InvalidBody)?;
                        if reference.binding != id {
                            return Err(EvalError::InvalidBody);
                        }
                        Value::Function(Some(Handle::User {
                            index: owner,
                            member,
                            id,
                        }))
                    }
                    Resolved::Prior(handle) => {
                        if let Handle::User { id, .. } = handle {
                            if id != reference.binding {
                                return Err(EvalError::InvalidBody);
                            }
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
                    let tail = plan::call_at(&view.calls[frame.calls.clone()], pc)
                        .ok_or(EvalError::InvalidBody)?
                        .tail;
                    let arg = self.integer(frame.base)?;
                    let Value::Function(Some(handle)) = self.pop(frame.base)? else {
                        return Err(EvalError::InvalidBody);
                    };
                    if !tail && self.callers.len() == CALLS {
                        return Err(running.error(ModuleErrorKind::CallLimit, frame.body, site));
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
                    frame = Frame::new(
                        target.body,
                        target.operations,
                        target.calls,
                        base,
                        Some((target.parameter, arg)),
                        target.owner,
                    );
                    continue;
                }
                Kind::Call(reference) | Kind::ImportCall { reference, .. } => {
                    let Resolved::Prior(handle) = resolved else {
                        return Err(EvalError::InvalidBody);
                    };
                    let validate_user = matches!(operation.kind, Kind::Call(_));
                    let target = running.callee(handle, reference.original, validate_user)?;
                    let tail = plan::call_at(&view.calls[frame.calls.clone()], pc)
                        .ok_or(EvalError::InvalidBody)?
                        .tail;
                    let arg = self.integer(frame.base)?;
                    if !tail && self.callers.len() == CALLS {
                        return Err(running.error(ModuleErrorKind::CallLimit, frame.body, site));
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
                    frame = Frame::new(
                        target.body,
                        target.operations,
                        target.calls,
                        base,
                        Some((target.parameter, arg)),
                        target.owner,
                    );
                    continue;
                }
                Kind::PeerCall { reference, member } => {
                    let plan = running.admitted(frame.body).ok_or(EvalError::InvalidBody)?;
                    if *member >= plan.members().len() {
                        return Err(EvalError::InvalidBody);
                    }
                    let declaration = &plan.members()[*member].declaration;
                    if declaration.binding != reference.binding {
                        return Err(EvalError::InvalidBody);
                    }
                    let tail = plan::call_at(&view.calls[frame.calls.clone()], pc)
                        .ok_or(EvalError::InvalidBody)?
                        .tail;
                    let body = plan.body(*member).ok_or(EvalError::InvalidBody)?;
                    let arg = self.integer(frame.base)?;
                    if !tail && self.callers.len() == CALLS {
                        return Err(running.error(ModuleErrorKind::CallLimit, frame.body, site));
                    }
                    let owner = frame.owner.ok_or(EvalError::InvalidBody)?;
                    let body_id = frame.body;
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
                    frame = Frame::new(
                        body_id,
                        body.operations,
                        body.calls,
                        base,
                        Some((body.parameter, arg)),
                        Some(owner),
                    );
                    continue;
                }
                _ => return Err(EvalError::InvalidBody),
            };
            if self.values.len() == OPERANDS {
                return Err(running.error(ModuleErrorKind::OperandLimit, frame.body, site));
            }
            self.values.push(value);
        }
    }
}
