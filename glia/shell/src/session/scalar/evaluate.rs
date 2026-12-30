//! Direct consumption of compiler-admitted operations. No syntax, spelling or
//! checker lookup occurs here. Calls borrow exact user plans or module bodies.
use super::heap::{Root, RootKind, WriteError};
use super::modules::{ModuleBody, ModuleEntry};
use super::plan::{self, Admitted, Resolved};
use super::{EvalError, Failure, Handle, ModuleErrorKind, Running, Scalar};
use crate::transport::Endpoint;
use crate::{State, Ticket};
use glia_frontend::analysis::ArithmeticOperator;
use glia_frontend::phrase::descriptors::Translation;
use glia_frontend::phrase::equality::{
    Equality, Failure as EqualityFailure, Header, Storage as EqualityStorageTrait,
    Value as EqualityValue,
};
use glia_frontend::phrase::{Call, Kind, Operation, Pattern, Test, TypeId, TypeKey, TypeTable};
use glia_frontend::types::{BindingId, Error, Origin};
use glia_frontend::{Comparison, Operator};
use std::collections::HashMap;
use std::ops::{AsyncFnMut, ControlFlow, Range};
use std::sync::Arc;

const CALLS: usize = 128;
const OPERANDS: usize = 1024;
const QUANTUM: usize = 64;

#[derive(Clone)]
pub(super) enum Value {
    Unit,
    I32(i32, Option<Handle>),
    Bool(bool),
    Function(Option<Handle>),
    Composite(Arc<Root>),
}

pub(super) enum Stored {
    Unit,
    Bool(bool),
    Integer(Root),
    Composite(Arc<Root>),
    Function(Handle),
}

const EQUALITY_PAIRS: u32 = 256;

enum EqualityStorageError {
    Invalid,
    Limit,
}

struct ShellEqualityStorage;

impl EqualityStorageTrait for ShellEqualityStorage {
    type Root = Arc<Root>;
    type Error = EqualityStorageError;

    fn same(&mut self, left: &Self::Root, right: &Self::Root) -> Result<bool, Self::Error> {
        left.same(right).ok_or(EqualityStorageError::Invalid)
    }

    fn header(&mut self, root: &Self::Root) -> Result<Header, Self::Error> {
        let descriptor = root
            .tag(0)
            .and_then(|value| u64::try_from(value).ok())
            .ok_or(EqualityStorageError::Invalid)?;
        let constructor = match root.tag(1) {
            Some(value) if value >= 0 => {
                Some(u32::try_from(value).map_err(|_| EqualityStorageError::Invalid)?)
            }
            Some(_) => None,
            None => return Err(EqualityStorageError::Invalid),
        };
        let fields = u32::try_from(root.field_count().ok_or(EqualityStorageError::Invalid)?)
            .map_err(|_| EqualityStorageError::Invalid)?;
        Ok(Header {
            descriptor,
            constructor,
            fields,
            hint: 0,
            cached_hash: None,
        })
    }

    fn field(
        &mut self,
        root: &Self::Root,
        index: u32,
    ) -> Result<EqualityValue<Self::Root>, Self::Error> {
        let index = usize::try_from(index).map_err(|_| EqualityStorageError::Invalid)?;
        let kind = root
            .field_kind(index)
            .ok_or(EqualityStorageError::Invalid)?;
        match kind {
            RootKind::Unit => Ok(EqualityValue::Unit),
            RootKind::Scalar => Ok(EqualityValue::Bits(
                root.field_i32(index).ok_or(EqualityStorageError::Invalid)?,
            )),
            RootKind::Record => {
                let mut destination = Root::reserve().ok_or(EqualityStorageError::Limit)?;
                if !root.project(index, &mut destination) {
                    return Err(EqualityStorageError::Invalid);
                }
                Ok(EqualityValue::Record(Arc::new(destination)))
            }
            _ => Err(EqualityStorageError::Invalid),
        }
    }
}

struct PendingEquality {
    state: Equality<Arc<Root>>,
    origin: Origin,
    body: BodyId,
}

struct PendingPattern {
    body: BodyId,
    start: usize,
    end: usize,
    otherwise: Option<usize>,
    site: Origin,
    subject: Value,
    values: Vec<Option<Value>>,
    bindings: Vec<(BindingId, Value)>,
    index: usize,
}

fn equality_value(value: Value) -> Result<EqualityValue<Arc<Root>>, EvalError> {
    Ok(match value {
        Value::Unit => EqualityValue::Unit,
        Value::I32(value, _) => EqualityValue::Bits(value),
        Value::Bool(value) => EqualityValue::Bits(i32::from(value)),
        Value::Composite(root) => EqualityValue::Record(root),
        Value::Function(_) => return Err(EvalError::InvalidBody),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyId {
    Current,
    User(usize),
    Module(usize),
}

#[derive(Clone, Copy)]
struct BodyView<'a> {
    types: &'a TypeTable,
    results: &'a [Option<TypeId>],
    patterns: &'a [Pattern],
    descriptors: &'a Translation,
    operations: &'a [Operation],
    calls: &'a [Call],
    refs: &'a [Resolved],
}

impl<'a> BodyView<'a> {
    fn admitted(plan: &'a Admitted) -> Self {
        Self {
            types: plan.plan.types(),
            results: plan.plan.results(),
            patterns: plan.plan.patterns(),
            descriptors: &plan.descriptors,
            operations: plan.plan.operations(),
            calls: plan.calls(),
            refs: &plan.refs,
        }
    }

    fn module(body: &'a ModuleBody) -> Self {
        Self {
            types: &body.types,
            results: &body.results,
            patterns: &body.patterns,
            descriptors: &body.descriptors,
            operations: &body.operations,
            calls: &body.calls,
            refs: &body.refs,
        }
    }

    fn result_descriptor(&self, pc: usize) -> Option<u64> {
        let id = (*self.results.get(pc)?)?;
        self.descriptors.descriptor(id)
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
            ModuleErrorKind::Storage => EvalError::Storage(origin.clone()),
            ModuleErrorKind::Equality => EvalError::Equality(origin.clone()),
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
                    Some(Stored::Bool(value)) => Value::Bool(*value),
                    Some(Stored::Function(target)) => Value::Function(Some(*target)),
                    Some(Stored::Integer(root)) => {
                        Value::I32(root.read().ok_or(EvalError::InvalidBody)?, Some(handle))
                    }
                    Some(Stored::Composite(root)) => Value::Composite(Arc::clone(root)),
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
                    Some(Stored::Bool(value)) => Value::Bool(*value),
                    Some(Stored::Integer(root)) => {
                        Value::I32(root.read().ok_or(EvalError::InvalidBody)?, Some(handle))
                    }
                    Some(Stored::Function(target)) => Value::Function(Some(*target)),
                    Some(Stored::Composite(root)) => Value::Composite(Arc::clone(root)),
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
            Value::Bool(value) => Stored::Bool(value),
            Value::Composite(root) => Stored::Composite(root),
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
            Value::Bool(value) => {
                if !discard {
                    let entry = self
                        .provisional
                        .store
                        .modules
                        .entry_mut(index)
                        .ok_or(EvalError::InvalidBody)?;
                    entry.value = Some(Stored::Bool(value));
                }
            }
            Value::Composite(root) => {
                if !discard {
                    let entry = self
                        .provisional
                        .store
                        .modules
                        .entry_mut(index)
                        .ok_or(EvalError::InvalidBody)?;
                    entry.value = Some(Stored::Composite(root));
                }
            }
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
    parameter: Option<(BindingId, Value)>,
    locals: HashMap<BindingId, Value>,
    owner: Option<usize>,
}

impl Frame {
    fn new(
        body: BodyId,
        operations: Range<usize>,
        calls: Range<usize>,
        base: usize,
        parameter: Option<(BindingId, Value)>,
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
            locals: HashMap::new(),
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

fn write_error(
    running: &Running<'_, Stored>,
    body: BodyId,
    site: &Origin,
    error: WriteError,
) -> EvalError {
    match error {
        WriteError::Invalid => EvalError::InvalidBody,
        WriteError::Storage => running.error(ModuleErrorKind::Storage, body, site),
    }
}

fn set_field(root: &mut Root, index: usize, value: Value) -> Result<(), WriteError> {
    match value {
        Value::Unit => {
            if root.set_unit(index) {
                Ok(())
            } else {
                Err(WriteError::Invalid)
            }
        }
        Value::I32(value, _) => root.set_i32(index, value),
        Value::Bool(value) => root.set_i32(index, i32::from(value)),
        Value::Composite(child) => {
            if root.set_alias(index, &child) {
                Ok(())
            } else {
                Err(WriteError::Invalid)
            }
        }
        Value::Function(_) => Err(WriteError::Invalid),
    }
}

fn payload_tag(value: &Value) -> Option<i64> {
    match value {
        Value::Unit => Some(-1),
        Value::I32(..) => Some(-2),
        Value::Bool(_) => Some(-3),
        Value::Composite(root) => root.tag(0),
        Value::Function(_) => None,
    }
}
impl Running<'_, Stored> {
    pub(super) fn display_value(&self, value: &Value) -> Result<Scalar, EvalError> {
        Ok(match value {
            Value::Unit => Scalar::Unit,
            Value::I32(value, _) => Scalar::I32(*value),
            Value::Bool(value) => Scalar::Bool(*value),
            Value::Function(handle) => match self.function_display(*handle) {
                Some("i32 -> i32") => Scalar::Function,
                Some(display) => {
                    let mut ty = String::new();
                    ty.try_reserve_exact(display.len())
                        .map_err(|_| EvalError::InvalidBody)?;
                    ty.push_str(display);
                    Scalar::FunctionWithType { ty }
                }
                None => Scalar::Function,
            },
            Value::Composite(root) => super::display::composite_scalar(&self.store().types, root)
                .ok_or(EvalError::InvalidBody)?,
        })
    }

    fn function_display(&self, handle: Option<Handle>) -> Option<&str> {
        let Some(handle) = handle else {
            return self.plan.signatures.get(0);
        };
        match handle {
            Handle::User { index, member, .. } => {
                let plan = if self.revision() == Some(index) {
                    &self.plan
                } else {
                    self.store().plan(index)?
                };
                plan.signatures.get(member)
            }
            Handle::Module { index } => self.module_entry(index).ok()?.function_display.as_deref(),
        }
    }
}

pub(super) struct Stack {
    callers: Vec<Frame>,
    values: Vec<Value>,
    equality: Option<PendingEquality>,
    pattern: Option<PendingPattern>,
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
            equality: None,
            pattern: None,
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

    fn project_field(
        &mut self,
        running: &Running<'_, Stored>,
        view: &BodyView<'_>,
        body: BodyId,
        parent: &Value,
        field: usize,
        pattern: &Pattern,
    ) -> Result<Value, EvalError> {
        let Value::Composite(root) = parent else {
            return Err(EvalError::InvalidBody);
        };
        if root.kind() != Some(RootKind::Record) {
            return Err(EvalError::InvalidBody);
        }
        let shape = view.types.shape(pattern.ty).ok_or(EvalError::InvalidBody)?;
        let kind = root.field_kind(field).ok_or(EvalError::InvalidBody)?;
        match shape {
            TypeKey::Unit => {
                if kind != RootKind::Unit {
                    return Err(EvalError::InvalidBody);
                }
                Ok(Value::Unit)
            }
            TypeKey::Bool => {
                if kind != RootKind::Scalar {
                    return Err(EvalError::InvalidBody);
                }
                Ok(Value::Bool(match root.field_i32(field) {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(EvalError::InvalidBody),
                }))
            }
            TypeKey::I32 => {
                if kind != RootKind::Scalar {
                    return Err(EvalError::InvalidBody);
                }
                Ok(Value::I32(
                    root.field_i32(field).ok_or(EvalError::InvalidBody)?,
                    None,
                ))
            }
            TypeKey::Tuple(_) | TypeKey::Pair(..) | TypeKey::Nominal(_) => {
                if kind != RootKind::Record {
                    return Err(EvalError::InvalidBody);
                }
                let descriptor = view
                    .descriptors
                    .descriptor(pattern.ty)
                    .ok_or(EvalError::InvalidBody)?;
                let mut dest = Root::reserve().ok_or_else(|| {
                    running.error(ModuleErrorKind::Storage, body, &pattern.origin)
                })?;
                if !root.project(field, &mut dest) {
                    return Err(EvalError::InvalidBody);
                }
                if dest.tag(0) != Some(descriptor as i64) {
                    return Err(EvalError::InvalidBody);
                }
                Ok(Value::Composite(Arc::new(dest)))
            }
            _ => Err(EvalError::InvalidBody),
        }
    }

    fn begin_pattern(
        &mut self,
        running: &Running<'_, Stored>,
        view: &BodyView<'_>,
        body: BodyId,
        kind: &Kind,
        site: &Origin,
    ) -> Result<(), EvalError> {
        let Kind::Try {
            start,
            end,
            otherwise,
        } = kind
        else {
            return Err(EvalError::InvalidBody);
        };
        let (start, end, otherwise) = (*start, *end, *otherwise);
        if start > end || end > view.patterns.len() {
            return Err(EvalError::InvalidBody);
        }
        let subject = self.values.last().ok_or(EvalError::InvalidBody)?.clone();
        let span = end - start;
        let mut values = Vec::new();
        values
            .try_reserve_exact(span)
            .map_err(|_| running.error(ModuleErrorKind::Storage, body, site))?;
        for _ in 0..span {
            values.push(None);
        }
        let mut bindings = Vec::new();
        bindings
            .try_reserve_exact(span)
            .map_err(|_| running.error(ModuleErrorKind::Storage, body, site))?;
        self.pattern = Some(PendingPattern {
            body,
            start,
            end,
            otherwise,
            site: site.clone(),
            subject,
            values,
            bindings,
            index: start,
        });
        Ok(())
    }

    fn advance_pattern(
        &mut self,
        running: &Running<'_, Stored>,
        view: &BodyView<'_>,
        frame: &mut Frame,
        mut pending: PendingPattern,
    ) -> Result<Option<PendingPattern>, EvalError> {
        if pending.body != frame.body || pending.index >= pending.end {
            return Err(EvalError::InvalidBody);
        }
        let index = pending.index;
        let start = pending.start;
        let pattern = view.patterns.get(index).ok_or(EvalError::InvalidBody)?;
        self.charge_site(1, &pattern.origin, running, pending.body)?;
        let value = match pattern.projection {
            None => pending.subject.clone(),
            Some((parent, field)) => {
                if parent < start || parent >= index {
                    return Err(EvalError::InvalidBody);
                }
                let parent = pending
                    .values
                    .get(parent - start)
                    .and_then(Option::as_ref)
                    .ok_or(EvalError::InvalidBody)?;
                self.project_field(running, view, pending.body, parent, field as usize, pattern)?
            }
        };
        let ok = match pattern.test {
            Test::Bind(binder) => {
                if let Some(binding) = binder {
                    pending.bindings.push((binding, value.clone()));
                }
                true
            }
            Test::Bool(expected) => matches!(&value, Value::Bool(actual) if *actual == expected),
            Test::Tuple(arity) => {
                let Some(descriptor) = view.descriptors.descriptor(pattern.ty) else {
                    return Err(EvalError::InvalidBody);
                };
                match &value {
                    Value::Composite(root) => {
                        root.kind() == Some(RootKind::Record)
                            && root.tag(0) == Some(descriptor as i64)
                            && root.tag(1) == Some(-1)
                            && root.field_count() == Some(arity as usize)
                    }
                    _ => false,
                }
            }
            Test::Constructor(id) => {
                let Some(descriptor) = view.descriptors.descriptor(pattern.ty) else {
                    return Err(EvalError::InvalidBody);
                };
                match &value {
                    Value::Composite(root) => {
                        root.kind() == Some(RootKind::Record)
                            && root.tag(0) == Some(descriptor as i64)
                            && root.tag(1) == Some(i64::from(id.ordinal()))
                    }
                    _ => false,
                }
            }
        };
        pending.values[index - start] = Some(value);
        if !ok {
            let Some(target) = pending.otherwise else {
                return Err(EvalError::InvalidBody);
            };
            frame.jump(target)?;
            return Ok(None);
        }
        pending.index += 1;
        if pending.index == pending.end {
            let _subject = self.pop(frame.base)?;
            frame
                .locals
                .try_reserve(pending.bindings.len())
                .map_err(|_| {
                    running.error(ModuleErrorKind::Storage, pending.body, &pending.site)
                })?;
            for (id, value) in pending.bindings.drain(..) {
                if frame.locals.insert(id, value).is_some() {
                    return Err(EvalError::InvalidBody);
                }
            }
            Ok(None)
        } else {
            Ok(Some(pending))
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
            if batch == QUANTUM {
                service(endpoint).await;
                if endpoint.editor().map(|e| e.state()) != Some(State::Pending(ticket)) {
                    return Err(EvalError::Cancelled);
                }
                batch = 0;
            }
            if let Some(pending) = self.equality.take() {
                batch += 1;
                let PendingEquality {
                    state,
                    origin,
                    body,
                } = pending;
                let mut storage = ShellEqualityStorage;
                match state.step(&mut storage, &mut self.fuel) {
                    Ok(ControlFlow::Continue(state)) => {
                        self.equality = Some(PendingEquality {
                            state,
                            origin,
                            body,
                        });
                        continue;
                    }
                    Ok(ControlFlow::Break(result)) => {
                        if self.values.len() == OPERANDS {
                            return Err(running.error(
                                ModuleErrorKind::OperandLimit,
                                body,
                                &origin,
                            ));
                        }
                        self.values.push(Value::Bool(result));
                        continue;
                    }
                    Err(EqualityFailure::Work) => {
                        return Err(running.error(ModuleErrorKind::Fuel, body, &origin));
                    }
                    Err(EqualityFailure::Scratch | EqualityFailure::Allocation) => {
                        return Err(running.error(ModuleErrorKind::Equality, body, &origin));
                    }
                    Err(EqualityFailure::Storage(EqualityStorageError::Limit)) => {
                        return Err(running.error(ModuleErrorKind::Storage, body, &origin));
                    }
                    Err(EqualityFailure::Storage(EqualityStorageError::Invalid)) => {
                        return Err(EvalError::InvalidBody);
                    }
                }
            }
            if let Some(pending) = self.pattern.take() {
                batch += 1;
                let body = pending.body;
                let view = running.view(body)?;
                if let Some(next) = self.advance_pattern(running, &view, &mut frame, pending)? {
                    self.pattern = Some(next);
                }
                continue;
            }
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
            let resolved = view.refs.get(pc).copied().ok_or(EvalError::InvalidBody)?;
            let value = match &operation.kind {
                Kind::Unit => Value::Unit,
                Kind::I32(value) => Value::I32(*value, None),
                Kind::Bool(value) => Value::Bool(*value),
                Kind::Load(reference) | Kind::ImportLoad { reference, .. } => match resolved {
                    Resolved::Formal => {
                        let (id, arg) = frame.parameter.as_ref().ok_or(EvalError::InvalidBody)?;
                        if reference.binding != *id {
                            return Err(EvalError::InvalidBody);
                        }
                        arg.clone()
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
                Kind::Local(reference) => frame
                    .locals
                    .get(&reference.binding)
                    .cloned()
                    .ok_or(EvalError::InvalidBody)?,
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
                    Value::Bool(test)
                }
                Kind::BranchFalse(target) => {
                    match self.pop(frame.base)? {
                        Value::Bool(false) => frame.jump(*target)?,
                        Value::Bool(true) => {}
                        _ => return Err(EvalError::InvalidBody),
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
                Kind::Tuple(arity) => {
                    let arity = *arity as usize;
                    let descriptor = view.result_descriptor(pc).ok_or(EvalError::InvalidBody)?;
                    let mut root = Root::reserve()
                        .ok_or_else(|| running.error(ModuleErrorKind::Storage, frame.body, site))?;
                    root.record([descriptor as i64, -1, 0], arity)
                        .map_err(|error| write_error(running, frame.body, site, error))?;
                    for index in (0..arity).rev() {
                        let field = self.pop(frame.base)?;
                        set_field(&mut root, index, field)
                            .map_err(|error| write_error(running, frame.body, site, error))?;
                    }
                    root.seal()
                        .map_err(|error| write_error(running, frame.body, site, error))?;
                    Value::Composite(Arc::new(root))
                }
                Kind::Construct { id, payload } => {
                    let descriptor = view.result_descriptor(pc).ok_or(EvalError::InvalidBody)?;
                    let payload_value = if *payload {
                        Some(self.pop(frame.base)?)
                    } else {
                        None
                    };
                    let payload_descriptor = match payload_value.as_ref() {
                        Some(value) => Some(payload_tag(value).ok_or(EvalError::InvalidBody)?),
                        None => None,
                    };
                    let tag2 = payload_descriptor.unwrap_or(0);
                    let arity = if *payload { 1 } else { 0 };
                    let mut root = Root::reserve()
                        .ok_or_else(|| running.error(ModuleErrorKind::Storage, frame.body, site))?;
                    root.record([descriptor as i64, i64::from(id.ordinal()), tag2], arity)
                        .map_err(|error| write_error(running, frame.body, site, error))?;
                    if let Some(value) = payload_value {
                        set_field(&mut root, 0, value)
                            .map_err(|error| write_error(running, frame.body, site, error))?;
                    }
                    root.seal()
                        .map_err(|error| write_error(running, frame.body, site, error))?;
                    Value::Composite(Arc::new(root))
                }
                Kind::Try { .. } => {
                    self.begin_pattern(running, &view, frame.body, &operation.kind, site)?;
                    continue;
                }
                Kind::Equal { .. } => {
                    let right = self.pop(frame.base)?;
                    let left = self.pop(frame.base)?;
                    let left = equality_value(left)?;
                    let right = equality_value(right)?;
                    let Some(state) = Equality::start(operation.kind, left, right, EQUALITY_PAIRS)
                    else {
                        return Err(EvalError::InvalidBody);
                    };
                    self.equality = Some(PendingEquality {
                        state,
                        origin: site.clone(),
                        body: frame.body,
                    });
                    continue;
                }
                Kind::Apply => {
                    let tail = plan::call_at(&view.calls[frame.calls.clone()], pc)
                        .ok_or(EvalError::InvalidBody)?
                        .tail;
                    let arg = self.pop(frame.base)?;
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
                    let arg = self.pop(frame.base)?;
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
                    let arg = self.pop(frame.base)?;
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
