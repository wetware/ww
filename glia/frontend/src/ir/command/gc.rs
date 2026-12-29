//! Private WasmGC lowering behind the checked source judgments.
//!
//! This backend is intentionally private to the command emitter. It consumes
//! committed facts, types, joins, pattern bindings and pinned collection
//! schemas; it does not add a public IR or runtime authority surface. Scalar
//! programs that do not use managed values continue through the legacy path.
use super::*;
use crate::analysis::{
    Analysis, BindingKind, CallbackTarget, CallbackTargetIssue, CollectionCall, OrdinaryKind,
    PinnedKind,
};
use crate::ir::Failure as IrFailure;
use crate::types::{BindingId, Error, Origin, RowExpr, Shape, Ty};
use crate::{Definition, Expr, Expression, Operation, Pattern, PatternKind, Span, Type};
use std::collections::HashMap;

const STRING_START: usize = 32 + 4096;

type GcResult<T> = std::result::Result<T, Failure>;
type Env = HashMap<u32, LocalValue>;
type Subst = Vec<(Ty, TypeKey)>;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum TypeKey {
    Unit,
    I32,
    Bool,
    Byte,
    String,
    Option(Box<TypeKey>),
    List(Box<TypeKey>),
    Pair(Box<TypeKey>, Box<TypeKey>),
}

impl TypeKey {
    fn option_byte(&self) -> bool {
        matches!(self, TypeKey::Option(inner) if inner.as_ref() == &TypeKey::Byte)
    }
}

#[derive(Clone)]
struct LocalValue {
    key: TypeKey,
    local: Option<String>,
}

#[derive(Clone)]
struct Val {
    key: TypeKey,
    local: Option<String>,
    owned: bool,
}

impl Val {
    fn unit() -> Self {
        Self {
            key: TypeKey::Unit,
            local: None,
            owned: false,
        }
    }

    fn owned(key: TypeKey, local: String) -> Self {
        Self {
            key,
            local: Some(local),
            owned: true,
        }
    }

    fn borrowed(key: TypeKey, local: String) -> Self {
        Self {
            key,
            local: Some(local),
            owned: false,
        }
    }
}

#[derive(Clone)]
struct PolyValue<'a> {
    body: Expr<'a>,
    ty: Ty,
    span: Span,
}

struct OperationShape {
    input: (bool, &'static str),
    output: (bool, &'static str),
    effects: &'static [(&'static str, Option<&'static str>)],
}

#[derive(Clone, Copy)]
struct ParamInfo {
    binding: Option<BindingId>,
    ty: Ty,
}

#[derive(Clone)]
struct CallableInfo<'a> {
    body: Expr<'a>,
    params: Vec<ParamInfo>,
    result_ty: Ty,
}

#[derive(Clone)]
struct DefInfo<'a> {
    body: Expr<'a>,
    params: Vec<ParamInfo>,
    result_ty: Ty,
}

enum Callee<'a> {
    Ordinary(OrdinaryKind),
    Callable(CallableInfo<'a>),
}

struct TypeRegistry {
    map: HashMap<TypeKey, String>,
    defs: Vec<(String, String)>,
    next: usize,
}

impl TypeRegistry {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            defs: Vec::new(),
            next: 0,
        }
    }
}

fn callback_expr_supported(expr: Expr<'_>) -> bool {
    let mut current = expr;
    let mut constructed = false;
    loop {
        while let Expression::Group(child) = current.kind() {
            current = child;
        }
        match current.kind() {
            Expression::Let(def, tail) if def.binder.value.is_none() => {
                constructed = true;
                current = tail;
            }
            Expression::Func(..) | Expression::Name(_) => return constructed,
            _ => return false,
        }
    }
}

fn callback_schema_supported(callback: &crate::analysis::CallbackSchema<'_>) -> bool {
    match &callback.target {
        CallbackTarget::Literal { .. } | CallbackTarget::Reference { .. } => true,
        CallbackTarget::Unsupported {
            expression,
            reason: CallbackTargetIssue::Computed | CallbackTargetIssue::Other,
        } => callback_expr_supported(*expression),
        CallbackTarget::Unsupported { .. } => false,
    }
}

struct GcCompiler<'a, 's, 'w> {
    analysis: &'a Analysis<'s>,
    work: &'w mut u32,
    specialization: SpecializationLimits,
    limits: Limits,
    types: TypeRegistry,
    defs: HashMap<u32, DefInfo<'a>>,
    poly_defs: HashMap<u32, PolyValue<'a>>,
    data: Vec<u8>,
    data_encoded_len: usize,
    other_storage_bytes: usize,
    body: String,
    locals: Vec<(String, String)>,
    temps: HashMap<String, Vec<String>>,
    next_local: usize,
    next_label: usize,
    operations: usize,
    calls: usize,
    pending: usize,
    uses_read: bool,
    uses_write: bool,
    uses_memory: bool,
    uses_equal: bool,
}

pub(super) fn requires_gc(analysis: &Analysis<'_>) -> bool {
    for expr in analysis.file().expressions() {
        match expr.kind() {
            Expression::Pair(..)
            | Expression::List(..)
            | Expression::OptionSome(_)
            | Expression::OptionNone
            | Expression::Match(..)
            | Expression::Destructure(..) => return true,
            Expression::Apply(..) if analysis.collection(expr).is_some() => return true,
            _ => {}
        }
    }
    false
}

pub(super) fn core_wat(
    analysis: &Analysis<'_>,
    work: &mut u32,
    specialization: SpecializationLimits,
    limits: Limits,
) -> GcResult<String> {
    let mut compiler = GcCompiler {
        analysis,
        work,
        specialization,
        limits,
        types: TypeRegistry::new(),
        defs: HashMap::new(),
        poly_defs: HashMap::new(),
        data: Vec::new(),
        data_encoded_len: 0,
        other_storage_bytes: 0,
        body: String::new(),
        locals: Vec::new(),
        temps: HashMap::new(),
        next_local: 0,
        next_label: 0,
        operations: 0,
        calls: 0,
        pending: 0,
        uses_read: false,
        uses_write: false,
        uses_memory: false,
        uses_equal: false,
    };
    compiler.collect_definitions()?;
    compiler.compile_program()
}

impl<'a, 's, 'w> GcCompiler<'a, 's, 'w> {
    fn origin(&self, span: &Span) -> Origin {
        Origin {
            source: self.analysis.origin_source(),
            span: span.clone(),
        }
    }

    fn unsupported(&self, span: &Span) -> Failure {
        Failure::Ir(IrFailure::Unsupported(self.origin(span)))
    }

    fn work_failure(&self) -> Failure {
        Failure::Emission(EmitFailure::WorkLimit)
    }

    fn charge(&mut self, amount: usize) -> GcResult<()> {
        if amount > *self.work as usize {
            *self.work = 0;
            return Err(self.work_failure());
        }
        *self.work -= amount as u32;
        Ok(())
    }

    fn graph_error(&self, error: Error, span: &Span) -> Failure {
        match error {
            Error::WorkLimit => self.work_failure(),
            Error::Allocation => Failure::Emission(EmitFailure::Allocation),
            _ => self.unsupported(span),
        }
    }

    fn step(&mut self) -> GcResult<()> {
        self.charge(1)?;
        if self.operations >= self.limits.operations {
            return Err(Failure::Emission(EmitFailure::OperationLimit));
        }
        if self.operations >= self.specialization.operations {
            return Err(Failure::Specialization(
                SpecializationFailure::OperationLimit,
            ));
        }
        self.operations += 1;
        Ok(())
    }

    fn storage_total(
        &self,
        body_capacity: usize,
        data_capacity: usize,
        extra: usize,
    ) -> GcResult<()> {
        let total = body_capacity
            .checked_add(data_capacity)
            .and_then(|n| n.checked_add(self.other_storage_bytes))
            .and_then(|n| n.checked_add(extra))
            .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
        if total > self.specialization.bytes {
            return Err(Failure::Specialization(SpecializationFailure::StorageLimit));
        }
        Ok(())
    }

    fn reserve_other(&mut self, bytes: usize) -> GcResult<()> {
        let next = self
            .other_storage_bytes
            .checked_add(bytes)
            .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
        self.storage_total(self.body.capacity(), self.data.capacity(), bytes)?;
        self.other_storage_bytes = next;
        Ok(())
    }

    fn reserve_env(&mut self, len: usize) -> GcResult<()> {
        let bytes = len
            .checked_mul(size_of::<(u32, LocalValue)>() + 16)
            .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
        self.reserve_other(bytes)
    }

    fn clone_env(&mut self, env: &Env) -> GcResult<Env> {
        self.reserve_env(env.len())?;
        Ok(env.clone())
    }

    fn clone_subst(&mut self, subst: &Subst) -> GcResult<Subst> {
        let bytes = subst
            .len()
            .checked_mul(size_of::<(Ty, TypeKey)>() + 16)
            .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
        self.reserve_other(bytes)?;
        Ok(subst.clone())
    }

    fn insert_env(&mut self, env: &mut Env, binding: BindingId, value: LocalValue) -> GcResult<()> {
        if !env.contains_key(&binding.index) {
            self.reserve_other(size_of::<(u32, LocalValue)>() + 32)?;
        }
        env.insert(binding.index, value);
        Ok(())
    }

    fn register_poly(&mut self, binding: BindingId, value: PolyValue<'a>) -> GcResult<()> {
        if !self.poly_defs.contains_key(&binding.index) {
            if self.defs.len() + self.poly_defs.len() >= self.specialization.bodies {
                return Err(Failure::Specialization(SpecializationFailure::BodyLimit));
            }
            self.reserve_other(size_of::<PolyValue<'a>>() + 64)?;
        }
        self.poly_defs.insert(binding.index, value);
        Ok(())
    }

    fn push_charged<T>(&mut self, values: &mut Vec<T>, value: T) -> GcResult<()> {
        if values.len() == values.capacity() {
            let next = values.len().saturating_mul(2).max(4);
            let bytes = next
                .checked_mul(size_of::<T>())
                .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
            self.reserve_other(bytes)?;
            self.charge(values.len())?;
            self.charge(1)?;
            values
                .try_reserve_exact(next - values.len())
                .map_err(|_| Failure::Emission(EmitFailure::Allocation))?;
        } else {
            self.charge(1)?;
        }
        values.push(value);
        Ok(())
    }

    fn put(&mut self, text: &str) -> GcResult<()> {
        let needed = self
            .body
            .len()
            .checked_add(text.len())
            .ok_or(Failure::Emission(EmitFailure::OutputLimit))?;
        let cap = self.limits.output_bytes.min(STAGE_LIMIT);
        if needed > cap {
            return Err(Failure::Emission(EmitFailure::OutputLimit));
        }
        let grow = if needed > self.body.capacity() {
            let remaining = self.specialization.bytes.saturating_sub(
                self.data
                    .capacity()
                    .saturating_add(self.other_storage_bytes),
            );
            let want = self.body.capacity().saturating_mul(2).max(128).max(needed);
            let capped = want.min(cap).min(remaining);
            if capped < needed {
                return Err(Failure::Specialization(SpecializationFailure::StorageLimit));
            }
            capped
        } else {
            self.body.capacity()
        };
        self.storage_total(grow, self.data.capacity(), 0)?;
        self.charge(text.len())?;
        if grow > self.body.capacity() {
            self.charge(self.body.len())?;
            self.body
                .try_reserve_exact(grow - self.body.len())
                .map_err(|_| Failure::Emission(EmitFailure::Allocation))?;
        }
        self.body.push_str(text);
        Ok(())
    }

    fn line(&mut self, text: &str) -> GcResult<()> {
        self.put("    ")?;
        self.put(text)?;
        self.put("\n")
    }

    fn label(&mut self, prefix: &str) -> String {
        let id = self.next_label;
        self.next_label += 1;
        format!("${prefix}{id}")
    }

    fn collect_definitions(&mut self) -> GcResult<()> {
        let mut definitions = Vec::new();
        for (def, binding) in self.analysis.definitions() {
            self.push_charged(&mut definitions, (def, binding.id))?;
        }
        for (def, binding) in definitions {
            self.register_definition(def, binding)?;
        }
        if self.defs.len() > self.specialization.bodies {
            return Err(Failure::Specialization(SpecializationFailure::BodyLimit));
        }
        let mut exprs = Vec::new();
        for expr in self.analysis.file().expressions() {
            self.push_charged(&mut exprs, expr)?;
        }
        for expr in exprs {
            match expr.kind() {
                Expression::Map(..) | Expression::Pipe(..) => {
                    return Err(self.unsupported(&expr.span()));
                }
                Expression::Apply(..) => {
                    if let Some(call) = self.analysis.collection(expr) {
                        let supported = matches!(
                            call.declaration.kind,
                            PinnedKind::ListMap | PinnedKind::ListFold
                        ) && call.invocation.is_some()
                            && call
                                .callback
                                .as_ref()
                                .is_some_and(callback_schema_supported);
                        if !supported {
                            return Err(self.unsupported(&expr.span()));
                        }
                    }
                }
                Expression::Let(def, _) => {
                    let Some(binding) = self.analysis.fact(expr).and_then(|fact| fact.binding)
                    else {
                        continue;
                    };
                    if matches!(
                        self.analysis.binding(binding).map(|b| &b.kind),
                        Some(BindingKind::Function { .. })
                    ) {
                        self.register_definition(def, binding)?;
                    }
                }
                _ => {}
            }
        }
        if self.defs.len() > self.specialization.bodies {
            return Err(Failure::Specialization(SpecializationFailure::BodyLimit));
        }
        Ok(())
    }

    fn register_definition(&mut self, def: Definition<'a>, binding: BindingId) -> GcResult<()> {
        let Some(info) = self.analysis.binding(binding) else {
            return Ok(());
        };
        let BindingKind::Function { .. } = info.kind else {
            return Ok(());
        };
        let Some(parameter_facts) = self.analysis.parameters(binding) else {
            return Err(self.unsupported(&def.span));
        };
        let params: Vec<ParamInfo> = parameter_facts
            .iter()
            .map(|fact| ParamInfo {
                binding: fact.binding,
                ty: fact.ty,
            })
            .collect();
        let (body, result_ty) = if !def.parameters.is_empty() {
            let Some(fact) = self.analysis.fact(def.body) else {
                return Err(self.unsupported(&def.span));
            };
            (def.body, fact.judgment.ty)
        } else {
            let mut inner = def.body;
            loop {
                match inner.kind() {
                    Expression::Group(child) => inner = child,
                    Expression::Func(_, body) => {
                        let Some(fact) = self.analysis.fact(body) else {
                            return Err(self.unsupported(&inner.span()));
                        };
                        break (body, fact.judgment.ty);
                    }
                    _ => return Err(self.unsupported(&inner.span())),
                }
            }
        };
        if !self.defs.contains_key(&binding.index) {
            if self.defs.len() >= self.specialization.bodies {
                return Err(Failure::Specialization(SpecializationFailure::BodyLimit));
            }
            self.reserve_other(
                size_of::<DefInfo<'a>>()
                    .checked_add(params.len().saturating_mul(size_of::<ParamInfo>()))
                    .and_then(|n| n.checked_add(64))
                    .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?,
            )?;
        }
        self.defs.insert(
            binding.index,
            DefInfo {
                body,
                params,
                result_ty,
            },
        );
        Ok(())
    }

    fn resolve_key(&mut self, ty: Ty, subst: &Subst, span: &Span) -> GcResult<TypeKey> {
        self.try_resolve_key(ty, subst, span)?
            .ok_or_else(|| self.unsupported(span))
    }

    fn try_resolve_key(&mut self, ty: Ty, subst: &Subst, span: &Span) -> GcResult<Option<TypeKey>> {
        let (root, shape) = self
            .analysis
            .graph()
            .resolve(ty, self.work)
            .map_err(|e| self.graph_error(e, span))?;
        if let Some((_, key)) = subst.iter().rev().find(|(declared, _)| *declared == root) {
            return Ok(Some(key.clone()));
        }
        match shape {
            Shape::Unit => Ok(Some(TypeKey::Unit)),
            Shape::I32 => Ok(Some(TypeKey::I32)),
            Shape::Bool => Ok(Some(TypeKey::Bool)),
            Shape::Byte => Ok(Some(TypeKey::Byte)),
            Shape::String => Ok(Some(TypeKey::String)),
            Shape::Option(inner) => match self.try_resolve_key(inner, subst, span)? {
                Some(inner) => Ok(Some(TypeKey::Option(Box::new(inner)))),
                None => Ok(None),
            },
            Shape::List(inner) => match self.try_resolve_key(inner, subst, span)? {
                Some(inner) => Ok(Some(TypeKey::List(Box::new(inner)))),
                None => Ok(None),
            },
            Shape::Pair(left, right) => {
                let left = self.try_resolve_key(left, subst, span)?;
                let right = self.try_resolve_key(right, subst, span)?;
                match (left, right) {
                    (Some(left), Some(right)) => {
                        Ok(Some(TypeKey::Pair(Box::new(left), Box::new(right))))
                    }
                    _ => Ok(None),
                }
            }
            Shape::Variable => Ok(None),
            Shape::Arrow { .. } | Shape::Map(_) => Err(self.unsupported(span)),
        }
    }

    fn type_has_variable(&mut self, ty: Ty, subst: &Subst, span: &Span) -> GcResult<bool> {
        let (root, shape) = self
            .analysis
            .graph()
            .resolve(ty, self.work)
            .map_err(|e| self.graph_error(e, span))?;
        if subst.iter().rev().any(|(declared, _)| *declared == root) {
            return Ok(false);
        }
        match shape {
            Shape::Variable => Ok(true),
            Shape::Option(inner) | Shape::List(inner) => self.type_has_variable(inner, subst, span),
            Shape::Pair(left, right) => Ok(self.type_has_variable(left, subst, span)?
                || self.type_has_variable(right, subst, span)?),
            Shape::Unit
            | Shape::I32
            | Shape::Bool
            | Shape::Byte
            | Shape::String
            | Shape::Arrow { .. }
            | Shape::Map(_) => Ok(false),
        }
    }

    fn row_is_empty(&mut self, expr: Expr<'a>, span: &Span) -> GcResult<bool> {
        let Some(fact) = self.analysis.fact(expr) else {
            return Err(self.unsupported(span));
        };
        match self
            .analysis
            .graph()
            .inspect(fact.judgment.evaluation, self.work)
        {
            Ok(RowExpr::Fixed(mut labels, _)) => Ok(labels.next().is_none()),
            Ok(RowExpr::Unknown) | Ok(RowExpr::Union(..)) => Ok(false),
            Err(error) => Err(self.graph_error(error, span)),
        }
    }

    fn instantiate_poly(
        &mut self,
        poly: &PolyValue<'a>,
        actual: &TypeKey,
        env: &Env,
        subst: &Subst,
        span: &Span,
    ) -> GcResult<Val> {
        if self.calls >= self.specialization.calls {
            return Err(Failure::Specialization(SpecializationFailure::CallLimit));
        }
        if self.pending >= self.specialization.pending {
            return Err(Failure::Specialization(SpecializationFailure::PendingLimit));
        }
        self.calls += 1;
        self.pending += 1;
        let result = (|| -> GcResult<Val> {
            self.reserve_env(env.len())?;
            let mut inner = self.clone_subst(subst)?;
            self.unify_declared(poly.ty, actual, &mut inner, &poly.span)?;
            let value = self.compile_expr(poly.body, env, &inner)?;
            if value.key != *actual {
                return Err(self.unsupported(span));
            }
            Ok(value)
        })();
        self.pending -= 1;
        result
    }

    fn unify_declared(
        &mut self,
        declared: Ty,
        actual: &TypeKey,
        subst: &mut Subst,
        span: &Span,
    ) -> GcResult<()> {
        let (root, shape) = self
            .analysis
            .graph()
            .resolve(declared, self.work)
            .map_err(|e| self.graph_error(e, span))?;
        if let Some((_, key)) = subst.iter().rev().find(|(declared, _)| *declared == root) {
            if key != actual {
                return Err(self.unsupported(span));
            }
            return Ok(());
        }
        match shape {
            Shape::Variable => {
                self.reserve_other(size_of::<(Ty, TypeKey)>() + 16)?;
                subst.push((root, actual.clone()));
                Ok(())
            }
            Shape::Unit if *actual == TypeKey::Unit => Ok(()),
            Shape::I32 if *actual == TypeKey::I32 => Ok(()),
            Shape::Bool if *actual == TypeKey::Bool => Ok(()),
            Shape::Byte if *actual == TypeKey::Byte => Ok(()),
            Shape::String if *actual == TypeKey::String => Ok(()),
            Shape::Option(inner) => {
                let TypeKey::Option(actual_inner) = actual else {
                    return Err(self.unsupported(span));
                };
                self.unify_declared(inner, actual_inner, subst, span)
            }
            Shape::List(inner) => {
                let TypeKey::List(actual_inner) = actual else {
                    return Err(self.unsupported(span));
                };
                self.unify_declared(inner, actual_inner, subst, span)
            }
            Shape::Pair(left, right) => {
                let TypeKey::Pair(actual_left, actual_right) = actual else {
                    return Err(self.unsupported(span));
                };
                self.unify_declared(left, actual_left, subst, span)?;
                self.unify_declared(right, actual_right, subst, span)
            }
            _ => Err(self.unsupported(span)),
        }
    }

    fn field_type(&mut self, key: &TypeKey, span: &Span) -> GcResult<Option<String>> {
        match key {
            TypeKey::Unit => Ok(None),
            TypeKey::I32 | TypeKey::Bool | TypeKey::Byte => Ok(Some("i32".into())),
            TypeKey::Option(inner) if inner.as_ref() == &TypeKey::Byte => Ok(Some("i32".into())),
            _ => {
                let name = self.ensure_type(key, span)?;
                Ok(Some(format!("(ref null {name})")))
            }
        }
    }

    fn ensure_type(&mut self, key: &TypeKey, span: &Span) -> GcResult<String> {
        if let Some(name) = self.types.map.get(key) {
            return Ok(name.clone());
        }
        let name = format!("$t{}", self.types.next);
        self.reserve_other(
            size_of::<(TypeKey, String)>()
                .checked_add(name.len())
                .and_then(|n| n.checked_add(64))
                .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?,
        )?;
        self.types.next += 1;
        self.types.map.insert(key.clone(), name.clone());
        let def = match key {
            TypeKey::Unit | TypeKey::I32 | TypeKey::Bool | TypeKey::Byte => {
                return Err(self.unsupported(span))
            }
            TypeKey::Option(inner) if inner.as_ref() == &TypeKey::Byte => {
                return Err(self.unsupported(span))
            }
            TypeKey::String => "(struct (field i32) (field i32))".to_string(),
            TypeKey::Option(inner) => match self.field_type(inner, span)? {
                Some(field) => format!("(struct (field {field}))"),
                None => "(struct)".to_string(),
            },
            TypeKey::List(elem) => {
                let tail = format!("(ref null {name})");
                match self.field_type(elem, span)? {
                    Some(head) => format!("(struct (field {head}) (field {tail}))"),
                    None => format!("(struct (field {tail}))"),
                }
            }
            TypeKey::Pair(left, right) => {
                let mut fields = Vec::new();
                if let Some(field) = self.field_type(left, span)? {
                    fields.push(format!("(field {field})"));
                }
                if let Some(field) = self.field_type(right, span)? {
                    fields.push(format!("(field {field})"));
                }
                if fields.is_empty() {
                    "(struct)".to_string()
                } else {
                    format!("(struct {})", fields.join(" "))
                }
            }
        };
        self.reserve_other(
            size_of::<(String, String)>()
                .checked_add(name.len())
                .and_then(|n| n.checked_add(def.len()))
                .and_then(|n| n.checked_add(32))
                .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?,
        )?;
        self.types.defs.push((name.clone(), def));
        Ok(name)
    }

    fn storage(&mut self, key: &TypeKey, span: &Span) -> GcResult<Option<String>> {
        match key {
            TypeKey::Unit => Ok(None),
            TypeKey::I32 | TypeKey::Bool | TypeKey::Byte => Ok(Some("i32".into())),
            TypeKey::Option(inner) if inner.as_ref() == &TypeKey::Byte => Ok(Some("i32".into())),
            _ => Ok(Some(format!("(ref null {})", self.ensure_type(key, span)?))),
        }
    }

    fn alloc_local(&mut self, storage: &str) -> GcResult<String> {
        if self.locals.len() >= self.limits.locals {
            return Err(Failure::Emission(EmitFailure::LocalLimit));
        }
        let bytes = self
            .locals
            .len()
            .checked_add(1)
            .and_then(|n| n.checked_mul(16))
            .ok_or(Failure::Emission(EmitFailure::ScratchLimit))?;
        if bytes > self.limits.scratch_bytes {
            return Err(Failure::Emission(EmitFailure::ScratchLimit));
        }
        let name = format!("$l{}", self.next_local);
        self.reserve_other(
            size_of::<(String, String)>()
                .checked_add(name.len())
                .and_then(|n| n.checked_add(storage.len()))
                .and_then(|n| n.checked_add(32))
                .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?,
        )?;
        self.next_local += 1;
        self.locals.push((name.clone(), storage.to_string()));
        Ok(name)
    }

    fn alloc_temp(&mut self, key: &TypeKey, span: &Span) -> GcResult<Option<String>> {
        let Some(storage) = self.storage(key, span)? else {
            return Ok(None);
        };
        if let Some(local) = self.temps.get_mut(&storage).and_then(|pool| pool.pop()) {
            return Ok(Some(local));
        }
        Ok(Some(self.alloc_local(&storage)?))
    }

    fn alloc_persistent(&mut self, key: &TypeKey, span: &Span) -> GcResult<Option<String>> {
        let Some(storage) = self.storage(key, span)? else {
            return Ok(None);
        };
        Ok(Some(self.alloc_local(&storage)?))
    }

    fn release(&mut self, val: Val, span: &Span) -> GcResult<()> {
        if !val.owned {
            return Ok(());
        }
        if let Some(local) = val.local {
            if let Some(storage) = self.storage(&val.key, span)? {
                let mut extra = size_of::<String>()
                    .checked_add(local.len())
                    .and_then(|n| n.checked_add(16))
                    .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
                if !self.temps.contains_key(&storage) {
                    let initial_pool = 4usize
                        .checked_mul(size_of::<String>() + 16)
                        .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
                    extra = extra
                        .checked_add(storage.len() + 32)
                        .and_then(|n| n.checked_add(initial_pool))
                        .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
                }
                if let Some(pool) = self.temps.get(&storage) {
                    if pool.len() == pool.capacity() {
                        let next = pool.len().saturating_mul(2).max(4);
                        let growth = next
                            .checked_mul(size_of::<String>() + 16)
                            .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
                        extra = extra
                            .checked_add(growth)
                            .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
                    }
                }
                self.reserve_other(extra)?;
                self.temps.entry(storage).or_default().push(local);
            }
        }
        Ok(())
    }

    fn load_value(&mut self, val: &Val, span: &Span) -> GcResult<()> {
        if let Some(local) = &val.local {
            self.line(&format!("local.get {local}"))?;
        } else if val.key != TypeKey::Unit {
            return Err(self.unsupported(span));
        }
        Ok(())
    }

    fn copy_to(&mut self, source: &Val, dest: &str, span: &Span) -> GcResult<()> {
        if source.key == TypeKey::Unit {
            return Ok(());
        }
        self.load_value(source, span)?;
        self.line(&format!("local.set {dest}"))
    }

    fn load_binding(&mut self, local: &LocalValue, span: &Span) -> GcResult<Val> {
        if local.key == TypeKey::Unit {
            return Ok(Val::unit());
        }
        let temp = self
            .alloc_temp(&local.key, span)?
            .ok_or_else(|| self.unsupported(span))?;
        let source = local.local.as_ref().ok_or_else(|| self.unsupported(span))?;
        self.line(&format!("local.get {source}"))?;
        self.line(&format!("local.set {temp}"))?;
        Ok(Val::owned(local.key.clone(), temp))
    }

    fn bind_local(
        &mut self,
        env: &mut Env,
        binding: BindingId,
        val: &Val,
        span: &Span,
    ) -> GcResult<()> {
        if val.key == TypeKey::Unit {
            self.insert_env(
                env,
                binding,
                LocalValue {
                    key: TypeKey::Unit,
                    local: None,
                },
            )?;
            return Ok(());
        }
        let local = self
            .alloc_persistent(&val.key, span)?
            .ok_or_else(|| self.unsupported(span))?;
        self.copy_to(val, &local, span)?;
        self.insert_env(
            env,
            binding,
            LocalValue {
                key: val.key.clone(),
                local: Some(local),
            },
        )
    }

    fn compile_program(&mut self) -> GcResult<String> {
        if self.limits.functions == 0 {
            return Err(Failure::Emission(EmitFailure::FunctionLimit));
        }
        if self.limits.output_bytes == 0 {
            return Err(Failure::Emission(EmitFailure::OutputLimit));
        }
        let mut env = Env::new();
        let subst = Subst::new();
        let mut roots = Vec::new();
        for (def, binding) in self.analysis.definitions() {
            self.push_charged(&mut roots, (def, binding.id))?;
        }
        for (def, binding) in roots {
            let Some(info) = self.analysis.binding(binding) else {
                continue;
            };
            if matches!(info.kind, BindingKind::Function { .. }) {
                continue;
            }
            let initial = self
                .analysis
                .graph()
                .initializer(binding)
                .map_err(|e| self.graph_error(e, &def.span))?;
            let (_, shape) = self
                .analysis
                .graph()
                .resolve(initial.0.ty, self.work)
                .map_err(|e| self.graph_error(e, &def.span))?;
            if matches!(shape, Shape::Arrow { .. }) {
                continue;
            }
            let body_ty = self
                .analysis
                .fact(def.body)
                .map(|fact| fact.judgment.ty)
                .ok_or_else(|| self.unsupported(&def.span))?;
            if self.type_has_variable(body_ty, &subst, &def.span)? {
                if !self.row_is_empty(def.body, &def.span)? {
                    return Err(self.unsupported(&def.span));
                }
                if def.binder.value.is_some() {
                    self.register_poly(
                        binding,
                        PolyValue {
                            body: def.body,
                            ty: body_ty,
                            span: def.span.clone(),
                        },
                    )?;
                }
                continue;
            }
            let value = self.compile_expr(def.body, &env, &subst)?;
            if let Some(binder) = def.binder.value.as_ref() {
                let _ = binder;
                self.bind_local(&mut env, binding, &value, &def.span)?;
            }
            self.release(value, &def.span)?;
        }
        let len = self.analysis.source().len();
        let empty_span = len..len;
        let entry = self
            .defs
            .get(&self.analysis.entry().index)
            .cloned()
            .ok_or_else(|| self.unsupported(&empty_span))?;
        if entry.params.len() != 1 {
            return Err(self.unsupported(&empty_span));
        }
        let unit = Val::unit();
        let entry = CallableInfo {
            body: entry.body,
            params: entry.params,
            result_ty: entry.result_ty,
        };
        let result = self.invoke_callable(
            &entry,
            vec![unit],
            &TypeKey::Unit,
            &env,
            &subst,
            &empty_span,
        )?;
        if result.key != TypeKey::Unit {
            return Err(self.unsupported(&empty_span));
        }
        self.release(result, &empty_span)?;
        self.line("i32.const 0")?;
        self.assemble_module()
    }

    fn append_data(&mut self, text: &str, _span: &Span) -> GcResult<usize> {
        let encoded =
            encoded_len(text.as_bytes()).ok_or(Failure::Emission(EmitFailure::OutputLimit))?;
        let cap = self.limits.output_bytes.min(STAGE_LIMIT);
        let next_encoded = self
            .data_encoded_len
            .checked_add(encoded)
            .ok_or(Failure::Emission(EmitFailure::OutputLimit))?;
        if next_encoded > cap {
            return Err(Failure::Emission(EmitFailure::OutputLimit));
        }
        let offset = STRING_START
            .checked_add(self.data.len())
            .ok_or(Failure::Emission(EmitFailure::OutputLimit))?;
        let needed = self
            .data
            .len()
            .checked_add(text.len())
            .ok_or(Failure::Specialization(SpecializationFailure::StorageLimit))?;
        if needed > self.specialization.bytes {
            return Err(Failure::Specialization(SpecializationFailure::StorageLimit));
        }
        let grow = if needed > self.data.capacity() {
            let remaining = self.specialization.bytes.saturating_sub(
                self.body
                    .capacity()
                    .saturating_add(self.other_storage_bytes),
            );
            let capped = self
                .data
                .capacity()
                .saturating_mul(2)
                .max(16)
                .max(needed)
                .min(remaining);
            if capped < needed {
                return Err(Failure::Specialization(SpecializationFailure::StorageLimit));
            }
            capped
        } else {
            self.data.capacity()
        };
        self.storage_total(self.body.capacity(), grow, 0)?;
        self.charge(encoded)?;
        if grow > self.data.capacity() {
            self.charge(self.data.len())?;
            self.data
                .try_reserve_exact(grow - self.data.len())
                .map_err(|_| Failure::Emission(EmitFailure::Allocation))?;
        }
        self.data.extend_from_slice(text.as_bytes());
        self.data_encoded_len = next_encoded;
        Ok(offset)
    }

    fn assemble_module(&mut self) -> GcResult<String> {
        let functions = 1
            + usize::from(self.uses_write)
            + 2 * usize::from(self.uses_read)
            + usize::from(self.uses_equal);
        if functions > self.limits.functions {
            return Err(Failure::Emission(EmitFailure::FunctionLimit));
        }
        let mut prefix = String::new();
        prefix.push_str("(module\n");
        if self.uses_read || self.uses_write {
            let pages = ((STRING_START + self.data.len()).div_ceil(65536)).max(1);
            prefix.push_str(&format!(
                "  (import \"glia.data.v2\" \"memory\" (memory {pages}))\n"
            ));
        } else if self.uses_memory {
            let pages = ((STRING_START + self.data.len()).div_ceil(65536)).max(1);
            prefix.push_str(&format!("  (memory {pages})\n"));
        }
        if self.uses_write {
            prefix.push_str(
                "  (import \"glia.command.v2\" \"write\" (func $write_call (param i32 i32) (result i32)))\n",
            );
        }
        if self.uses_read {
            prefix.push_str(
                "  (import \"glia.command.v2\" \"read\" (func $refill (param i32 i32) (result i32)))\n",
            );
        }
        let data_start = (self.uses_memory && !self.data.is_empty())
            .then(|| format!("  (data (i32.const {STRING_START}) \""));
        let data_suffix = "\")\n";
        let mut suffix = String::new();
        if !self.types.defs.is_empty() {
            suffix.push_str("  (rec\n");
            for (name, def) in &self.types.defs {
                suffix.push_str(&format!("    (type {name} {def})\n"));
            }
            suffix.push_str("  )\n");
        }
        if self.uses_read {
            suffix.push_str(read::READER);
        }
        if self.uses_equal {
            suffix.push_str(equal::HELPER);
        }
        suffix.push_str("  (func (export \"glia_main_v2\") (result i32)\n");
        for (name, storage) in &self.locals {
            suffix.push_str(&format!("    (local {name} {storage})\n"));
        }
        if self.uses_read {
            suffix.push_str(read::RESET);
        }
        let closing = "  )\n)\n";
        let data_bytes = data_start.as_ref().map_or(0, |start| {
            start.len() + self.data_encoded_len + data_suffix.len()
        });
        let total = prefix
            .len()
            .checked_add(data_bytes)
            .and_then(|n| n.checked_add(suffix.len()))
            .and_then(|n| n.checked_add(self.body.len()))
            .and_then(|n| n.checked_add(closing.len()))
            .ok_or(Failure::Emission(EmitFailure::OutputLimit))?;
        let limit = self.limits.output_bytes.min(STAGE_LIMIT);
        if total > limit {
            return Err(Failure::Emission(EmitFailure::OutputLimit));
        }
        self.storage_total(self.body.capacity(), self.data.capacity(), total)?;
        let data_structure = data_start
            .as_ref()
            .map_or(0, |start| start.len() + data_suffix.len());
        self.charge(prefix.len() + data_structure + suffix.len() + closing.len())?;
        let mut output = String::new();
        output
            .try_reserve_exact(total)
            .map_err(|_| Failure::Emission(EmitFailure::Allocation))?;
        output.push_str(&prefix);
        if let Some(start) = data_start {
            output.push_str(&start);
            push_data(&mut output, &self.data);
            output.push_str(data_suffix);
        }
        output.push_str(&suffix);
        output.push_str(&self.body);
        output.push_str(closing);
        debug_assert_eq!(output.len(), total);
        Ok(output)
    }

    fn compile_expr(&mut self, expr: Expr<'a>, env: &Env, subst: &Subst) -> GcResult<Val> {
        self.step()?;
        let span = expr.span();
        match expr.kind() {
            Expression::Unit => Ok(Val::unit()),
            Expression::Integer(value) => {
                let local = self
                    .alloc_temp(&TypeKey::I32, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("i32.const {value}"))?;
                self.line(&format!("local.set {local}"))?;
                Ok(Val::owned(TypeKey::I32, local))
            }
            Expression::Bool(value) => {
                let local = self
                    .alloc_temp(&TypeKey::Bool, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("i32.const {}", if value { 1 } else { 0 }))?;
                self.line(&format!("local.set {local}"))?;
                Ok(Val::owned(TypeKey::Bool, local))
            }
            Expression::String(text) => {
                let offset = self.append_data(text, &span)?;
                self.uses_memory = true;
                let ty = self.ensure_type(&TypeKey::String, &span)?;
                let local = self
                    .alloc_temp(&TypeKey::String, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("i32.const {offset}"))?;
                self.line(&format!("i32.const {}", text.len()))?;
                self.line(&format!("struct.new {ty}"))?;
                self.line(&format!("local.set {local}"))?;
                Ok(Val::owned(TypeKey::String, local))
            }
            Expression::Name(_) => {
                let reference = self
                    .analysis
                    .fact(expr)
                    .and_then(|fact| fact.reference)
                    .ok_or_else(|| self.unsupported(&span))?;
                let instance = self
                    .analysis
                    .graph()
                    .instance(reference)
                    .map_err(|e| self.graph_error(e, &span))?;
                let binding = instance.binding;
                if let Some(local) = env.get(&binding.index) {
                    return self.load_binding(local, &span);
                }
                let Some(poly) = self.poly_defs.get(&binding.index).cloned() else {
                    return Err(self.unsupported(&span));
                };
                let use_ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let actual = self.resolve_key(use_ty, subst, &span)?;
                self.instantiate_poly(&poly, &actual, env, subst, &span)
            }
            Expression::Group(child) => self.compile_expr(child, env, subst),
            Expression::Pair(left, right) => {
                let left_val = self.compile_expr(left, env, subst)?;
                let right_val = self.compile_expr(right, env, subst)?;
                let key = TypeKey::Pair(
                    Box::new(left_val.key.clone()),
                    Box::new(right_val.key.clone()),
                );
                let ty = self.ensure_type(&key, &span)?;
                let local = self
                    .alloc_temp(&key, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                if left_val.key != TypeKey::Unit {
                    self.load_value(&left_val, &span)?;
                }
                if right_val.key != TypeKey::Unit {
                    self.load_value(&right_val, &span)?;
                }
                self.line(&format!("struct.new {ty}"))?;
                self.line(&format!("local.set {local}"))?;
                self.release(left_val, &span)?;
                self.release(right_val, &span)?;
                Ok(Val::owned(key, local))
            }
            Expression::OptionSome(child) => {
                let child_val = self.compile_expr(child, env, subst)?;
                let key = TypeKey::Option(Box::new(child_val.key.clone()));
                if key.option_byte() {
                    let local = self
                        .alloc_temp(&key, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.load_value(&child_val, &span)?;
                    self.line(&format!("local.set {local}"))?;
                    self.release(child_val, &span)?;
                    return Ok(Val::owned(key, local));
                }
                let ty = self.ensure_type(&key, &span)?;
                let local = self
                    .alloc_temp(&key, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                if child_val.key != TypeKey::Unit {
                    self.load_value(&child_val, &span)?;
                }
                self.line(&format!("struct.new {ty}"))?;
                self.line(&format!("local.set {local}"))?;
                self.release(child_val, &span)?;
                Ok(Val::owned(key, local))
            }
            Expression::OptionNone => {
                let ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let key = self.resolve_key(ty, subst, &span)?;
                let TypeKey::Option(inner) = &key else {
                    return Err(self.unsupported(&span));
                };
                if inner.as_ref() == &TypeKey::Byte {
                    let local = self
                        .alloc_temp(&key, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line("i32.const 256")?;
                    self.line(&format!("local.set {local}"))?;
                    return Ok(Val::owned(key, local));
                }
                let ty = self.ensure_type(&key, &span)?;
                let local = self
                    .alloc_temp(&key, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("ref.null {ty}"))?;
                self.line(&format!("local.set {local}"))?;
                Ok(Val::owned(key, local))
            }
            Expression::List(items, tail) => {
                let ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let key = self.resolve_key(ty, subst, &span)?;
                let TypeKey::List(elem) = &key else {
                    return Err(self.unsupported(&span));
                };
                let elem = elem.as_ref().clone();
                let mut values = Vec::new();
                for item in items.iter() {
                    let value = self.compile_expr(item, env, subst)?;
                    if value.key != elem {
                        return Err(self.unsupported(&item.span()));
                    }
                    values.push(value);
                }
                let tail_val = if let Some(tail) = tail {
                    let value = self.compile_expr(tail, env, subst)?;
                    if value.key != key {
                        return Err(self.unsupported(&tail.span()));
                    }
                    Some(value)
                } else {
                    None
                };
                let list_ty = self.ensure_type(&key, &span)?;
                let acc = self
                    .alloc_temp(&key, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                if let Some(tail) = tail_val {
                    self.copy_to(&tail, &acc, &span)?;
                    self.release(tail, &span)?;
                } else {
                    self.line(&format!("ref.null {list_ty}"))?;
                    self.line(&format!("local.set {acc}"))?;
                }
                for value in values.into_iter().rev() {
                    if elem != TypeKey::Unit {
                        self.load_value(&value, &span)?;
                    }
                    self.line(&format!("local.get {acc}"))?;
                    self.line(&format!("struct.new {list_ty}"))?;
                    self.line(&format!("local.set {acc}"))?;
                    self.release(value, &span)?;
                }
                Ok(Val::owned(key, acc))
            }
            Expression::Match(subject, arms) => {
                let subject_val = self.compile_expr(subject, env, subst)?;
                let result_ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let result_key = self.resolve_key(result_ty, subst, &span)?;
                let result_local = if result_key == TypeKey::Unit {
                    None
                } else {
                    self.alloc_temp(&result_key, &span)?
                };
                let done = self.label("match_done");
                self.line(&format!("block {done}"))?;
                for (pattern, body) in arms.iter() {
                    let fail = self.label("match_fail");
                    self.line(&format!("block {fail}"))?;
                    let mut arm_env = self.clone_env(env)?;
                    let mut arm_subst = self.clone_subst(subst)?;
                    let subject_borrowed = if subject_val.key == TypeKey::Unit {
                        Val::unit()
                    } else {
                        Val::borrowed(
                            subject_val.key.clone(),
                            subject_val
                                .local
                                .clone()
                                .ok_or_else(|| self.unsupported(&subject.span()))?,
                        )
                    };
                    self.compile_pattern(
                        pattern,
                        &subject_borrowed,
                        &mut arm_env,
                        &mut arm_subst,
                        Some(&fail),
                    )?;
                    let value = self.compile_expr(body, &arm_env, &arm_subst)?;
                    if value.key != result_key {
                        return Err(self.unsupported(&body.span()));
                    }
                    if let Some(local) = &result_local {
                        self.copy_to(&value, local, &body.span())?;
                    }
                    self.release(value, &body.span())?;
                    self.line(&format!("br {done}"))?;
                    self.line("end")?;
                }
                self.line("unreachable")?;
                self.line("end")?;
                self.release(subject_val, &subject.span())?;
                match result_local {
                    Some(local) => Ok(Val::owned(result_key, local)),
                    None => Ok(Val::unit()),
                }
            }
            Expression::Destructure(pattern, rhs, body) => {
                let rhs_val = self.compile_expr(rhs, env, subst)?;
                let mut inner_env = self.clone_env(env)?;
                let mut inner_subst = self.clone_subst(subst)?;
                let borrowed = if rhs_val.key == TypeKey::Unit {
                    Val::unit()
                } else {
                    Val::borrowed(
                        rhs_val.key.clone(),
                        rhs_val
                            .local
                            .clone()
                            .ok_or_else(|| self.unsupported(&rhs.span()))?,
                    )
                };
                self.compile_irrefutable_pattern(
                    pattern,
                    &borrowed,
                    &mut inner_env,
                    &mut inner_subst,
                )?;
                let value = self.compile_expr(body, &inner_env, &inner_subst)?;
                self.release(rhs_val, &rhs.span())?;
                Ok(value)
            }
            Expression::Let(def, tail) => {
                let binding = self.analysis.fact(expr).and_then(|fact| fact.binding);
                if let Some(binding) = binding {
                    if let Some(info) = self.analysis.binding(binding) {
                        let is_function = matches!(info.kind, BindingKind::Function { .. });
                        let is_arrow = if matches!(info.kind, BindingKind::Alias(_)) {
                            let initial = self
                                .analysis
                                .graph()
                                .initializer(binding)
                                .map_err(|e| self.graph_error(e, &span))?;
                            let (_, shape) = self
                                .analysis
                                .graph()
                                .resolve(initial.0.ty, self.work)
                                .map_err(|e| self.graph_error(e, &span))?;
                            matches!(shape, Shape::Arrow { .. })
                        } else {
                            false
                        };
                        if is_function || is_arrow {
                            return self.compile_expr(tail, env, subst);
                        }
                    }
                }
                let initial_ty = self
                    .analysis
                    .fact(def.body)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&def.span))?;
                if self.type_has_variable(initial_ty, subst, &span)? {
                    if !self.row_is_empty(def.body, &def.span)? {
                        return Err(self.unsupported(&span));
                    }
                    if def.binder.value.is_some() {
                        let binding = binding.ok_or_else(|| self.unsupported(&span))?;
                        self.register_poly(
                            binding,
                            PolyValue {
                                body: def.body,
                                ty: initial_ty,
                                span: def.span.clone(),
                            },
                        )?;
                    }
                    return self.compile_expr(tail, env, subst);
                }
                let value = self.compile_expr(def.body, env, subst)?;
                let mut inner_env = self.clone_env(env)?;
                if def.binder.value.is_some() {
                    let binding = binding.ok_or_else(|| self.unsupported(&span))?;
                    self.bind_local(&mut inner_env, binding, &value, &def.span)?;
                }
                self.release(value, &def.span)?;
                self.compile_expr(tail, &inner_env, subst)
            }
            Expression::If(condition, yes, no) => {
                let cond = self.compile_expr(condition, env, subst)?;
                if cond.key != TypeKey::Bool {
                    return Err(self.unsupported(&condition.span()));
                }
                let result_ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let result_key = self.resolve_key(result_ty, subst, &span)?;
                let result = if result_key == TypeKey::Unit {
                    None
                } else {
                    self.alloc_temp(&result_key, &span)?
                };
                self.load_value(&cond, &span)?;
                self.line("if")?;
                {
                    let mut branch_env = self.clone_env(env)?;
                    let value = self.compile_expr(yes, &branch_env, subst)?;
                    if value.key != result_key {
                        return Err(self.unsupported(&yes.span()));
                    }
                    if let Some(local) = &result {
                        self.copy_to(&value, local, &yes.span())?;
                    }
                    self.release(value, &yes.span())?;
                    branch_env.clear();
                }
                self.line("else")?;
                {
                    let mut branch_env = self.clone_env(env)?;
                    let value = self.compile_expr(no, &branch_env, subst)?;
                    if value.key != result_key {
                        return Err(self.unsupported(&no.span()));
                    }
                    if let Some(local) = &result {
                        self.copy_to(&value, local, &no.span())?;
                    }
                    self.release(value, &no.span())?;
                    branch_env.clear();
                }
                self.line("end")?;
                self.release(cond, &condition.span())?;
                match result {
                    Some(local) => Ok(Val::owned(result_key, local)),
                    None => Ok(Val::unit()),
                }
            }
            Expression::Compare(left, op, right) => {
                self.compile_compare(expr, left, op.value, right, env, subst)
            }
            Expression::ShortCircuit(left, op, right) => {
                self.compile_short_circuit(expr, left, op.value, right, env, subst)
            }
            Expression::Negate(_, child) => {
                let value = self.compile_expr(child, env, subst)?;
                if value.key != TypeKey::I32 {
                    return Err(self.unsupported(&child.span()));
                }
                let local = self
                    .alloc_temp(&TypeKey::I32, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line("i32.const -1")?;
                self.load_value(&value, &span)?;
                self.line("i32.mul")?;
                self.line(&format!("local.set {local}"))?;
                self.release(value, &child.span())?;
                Ok(Val::owned(TypeKey::I32, local))
            }
            Expression::Infix(first, terms) => {
                let mut acc = self.compile_expr(first, env, subst)?;
                if acc.key != TypeKey::I32 {
                    return Err(self.unsupported(&first.span()));
                }
                for (op, rhs) in terms.iter() {
                    let right = self.compile_expr(rhs, env, subst)?;
                    if right.key != TypeKey::I32 {
                        return Err(self.unsupported(&rhs.span()));
                    }
                    let next = self
                        .alloc_temp(&TypeKey::I32, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.load_value(&acc, &span)?;
                    self.load_value(&right, &rhs.span())?;
                    self.line(match op.value {
                        Operator::Add => "i32.add",
                        Operator::Subtract => "i32.sub",
                        Operator::Multiply => "i32.mul",
                    })?;
                    self.line(&format!("local.set {next}"))?;
                    self.release(acc, &span)?;
                    self.release(right, &rhs.span())?;
                    acc = Val::owned(TypeKey::I32, next);
                }
                Ok(acc)
            }
            Expression::Perform(name, argument) => {
                self.compile_perform(expr, name, argument, env, subst)
            }
            Expression::Apply(callee, args) => {
                if let Some(call) = self.analysis.collection(expr) {
                    return self.compile_collection_call(expr, call, env, subst);
                }
                self.compile_apply(expr, callee, args, env, subst)
            }
            Expression::Func(..) => Err(self.unsupported(&span)),
            Expression::Map(..) => Err(self.unsupported(&span)),
            Expression::Pipe(..) => Err(self.unsupported(&span)),
        }
    }

    fn compile_compare(
        &mut self,
        expr: Expr<'a>,
        left: Expr<'a>,
        comparison: Comparison,
        right: Expr<'a>,
        env: &Env,
        subst: &Subst,
    ) -> GcResult<Val> {
        let left_val = self.compile_expr(left, env, subst)?;
        let right_val = self.compile_expr(right, env, subst)?;
        if left_val.key != right_val.key {
            return Err(self.unsupported(&expr.span()));
        }
        let result = self
            .alloc_temp(&TypeKey::Bool, &expr.span())?
            .ok_or_else(|| self.unsupported(&expr.span()))?;
        match left_val.key {
            TypeKey::I32 => {
                self.load_value(&left_val, &left.span())?;
                self.load_value(&right_val, &right.span())?;
                let op = match comparison {
                    Comparison::Equal => "i32.eq",
                    Comparison::NotEqual => "i32.ne",
                    Comparison::Less => "i32.lt_s",
                    Comparison::LessEqual => "i32.le_s",
                    Comparison::Greater => "i32.gt_s",
                    Comparison::GreaterEqual => "i32.ge_s",
                };
                self.line(op)?;
            }
            TypeKey::Byte | TypeKey::Bool => {
                if !matches!(comparison, Comparison::Equal | Comparison::NotEqual) {
                    return Err(self.unsupported(&expr.span()));
                }
                self.load_value(&left_val, &left.span())?;
                self.load_value(&right_val, &right.span())?;
                self.line(match comparison {
                    Comparison::Equal => "i32.eq",
                    _ => "i32.ne",
                })?;
            }
            TypeKey::String => {
                if !matches!(comparison, Comparison::Equal | Comparison::NotEqual) {
                    return Err(self.unsupported(&expr.span()));
                }
                self.uses_equal = true;
                self.uses_memory = true;
                let ty = self.ensure_type(&TypeKey::String, &left.span())?;
                self.load_string_field(&left_val, &ty, 0, &left.span())?;
                self.load_string_field(&left_val, &ty, 1, &left.span())?;
                self.load_string_field(&right_val, &ty, 0, &right.span())?;
                self.load_string_field(&right_val, &ty, 1, &right.span())?;
                self.line("call $bytes_equal")?;
                if comparison == Comparison::NotEqual {
                    self.line("i32.eqz")?;
                }
            }
            _ => return Err(self.unsupported(&expr.span())),
        }
        self.line(&format!("local.set {result}"))?;
        self.release(left_val, &left.span())?;
        self.release(right_val, &right.span())?;
        Ok(Val::owned(TypeKey::Bool, result))
    }

    fn load_string_field(
        &mut self,
        val: &Val,
        ty: &str,
        field: usize,
        span: &Span,
    ) -> GcResult<()> {
        self.load_value(val, span)?;
        self.line("ref.as_non_null")?;
        self.line(&format!("struct.get {ty} {field}"))
    }

    fn compile_short_circuit(
        &mut self,
        expr: Expr<'a>,
        left: Expr<'a>,
        operator: ShortCircuitOperator,
        right: Expr<'a>,
        env: &Env,
        subst: &Subst,
    ) -> GcResult<Val> {
        let left_val = self.compile_expr(left, env, subst)?;
        if left_val.key != TypeKey::Bool {
            return Err(self.unsupported(&left.span()));
        }
        let result = self
            .alloc_temp(&TypeKey::Bool, &expr.span())?
            .ok_or_else(|| self.unsupported(&expr.span()))?;
        self.copy_to(&left_val, &result, &expr.span())?;
        self.load_value(&left_val, &left.span())?;
        self.line("if")?;
        match operator {
            ShortCircuitOperator::And => {
                let value = self.compile_expr(right, env, subst)?;
                if value.key != TypeKey::Bool {
                    return Err(self.unsupported(&right.span()));
                }
                self.copy_to(&value, &result, &right.span())?;
                self.release(value, &right.span())?;
            }
            ShortCircuitOperator::Or => {}
        }
        self.line("else")?;
        match operator {
            ShortCircuitOperator::And => {}
            ShortCircuitOperator::Or => {
                let value = self.compile_expr(right, env, subst)?;
                if value.key != TypeKey::Bool {
                    return Err(self.unsupported(&right.span()));
                }
                self.copy_to(&value, &result, &right.span())?;
                self.release(value, &right.span())?;
            }
        }
        self.line("end")?;
        self.release(left_val, &left.span())?;
        Ok(Val::owned(TypeKey::Bool, result))
    }

    fn validate_operation_signature(
        &self,
        signature: &Operation,
        member: &str,
        span: &Span,
    ) -> GcResult<TypeKey> {
        let matches_type = |ty: &Type, option: bool, name: &str| {
            ty.option.is_some() == option && ty.name.value == name
        };
        let shape = match member {
            "read_byte" => OperationShape {
                input: (false, "unit"),
                output: (true, "Byte"),
                effects: &[
                    ("input", None),
                    ("suspend", None),
                    ("fail", Some("ReadError")),
                ],
            },
            "write_byte" => OperationShape {
                input: (false, "Byte"),
                output: (false, "unit"),
                effects: &[
                    ("output", None),
                    ("suspend", None),
                    ("fail", Some("WriteError")),
                ],
            },
            "write_string" => OperationShape {
                input: (false, "string"),
                output: (false, "unit"),
                effects: &[
                    ("output", None),
                    ("suspend", None),
                    ("fail", Some("WriteError")),
                ],
            },
            _ => return Err(self.unsupported(span)),
        };
        if !matches_type(&signature.input, shape.input.0, shape.input.1)
            || !matches_type(&signature.output, shape.output.0, shape.output.1)
            || signature.effects.value.len() != shape.effects.len()
        {
            return Err(self.unsupported(span));
        }
        for (expected_name, expected_arg) in shape.effects.iter() {
            let matches = signature
                .effects
                .value
                .iter()
                .filter(|effect| {
                    effect.name.value == *expected_name
                        && effect.argument.as_ref().map(|arg| arg.value.as_str()) == *expected_arg
                })
                .count();
            if matches != 1 {
                return Err(self.unsupported(span));
            }
        }
        Ok(match member {
            "read_byte" => TypeKey::Option(Box::new(TypeKey::Byte)),
            _ => TypeKey::Unit,
        })
    }

    fn compile_perform(
        &mut self,
        expr: Expr<'a>,
        name: &crate::Name,
        argument: Expr<'a>,
        env: &Env,
        subst: &Subst,
    ) -> GcResult<Val> {
        let span = expr.span();
        let fact = self
            .analysis
            .fact(expr)
            .ok_or_else(|| self.unsupported(&span))?;
        let occurrence = self
            .analysis
            .performed(expr)
            .ok_or_else(|| self.unsupported(&span))?;
        let signature = self
            .analysis
            .operation(occurrence.declaration)
            .ok_or_else(|| self.unsupported(&span))?;
        let module = signature.name.module.as_ref().map(|m| m.value.as_str());
        let member = signature.name.member.value.as_str();
        let argument_judgment = self
            .analysis
            .fact(argument)
            .map(|fact| fact.judgment)
            .ok_or_else(|| self.unsupported(&span))?;
        if module != Some("IO")
            || name.module.as_ref().map(|m| m.value.as_str()) != Some("IO")
            || name.member.value != signature.name.member.value
            || occurrence.span != span
            || occurrence.result != fact.judgment
            || occurrence.argument != argument_judgment
        {
            return Err(self.unsupported(&span));
        }
        let expected_result = self.validate_operation_signature(signature, member, &span)?;
        let result_key = self.resolve_key(fact.judgment.ty, subst, &span)?;
        if result_key != expected_result {
            return Err(self.unsupported(&span));
        }
        let value = self.compile_expr(argument, env, subst)?;
        match member {
            "read_byte" => {
                if value.key != TypeKey::Unit {
                    return Err(self.unsupported(&argument.span()));
                }
                self.uses_read = true;
                self.uses_memory = true;
                let local = self
                    .alloc_temp(&TypeKey::Option(Box::new(TypeKey::Byte)), &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line("call $byte")?;
                self.line(&format!("local.set {local}"))?;
                self.line(&format!("local.get {local}"))?;
                self.line("i32.const -1")?;
                self.line("i32.eq")?;
                self.line("if")?;
                self.line("i32.const 1")?;
                self.line("return")?;
                self.line("end")?;
                self.release(value, &argument.span())?;
                Ok(Val::owned(expected_result, local))
            }
            "write_byte" => {
                if value.key != TypeKey::Byte {
                    return Err(self.unsupported(&argument.span()));
                }
                self.uses_write = true;
                self.uses_memory = true;
                self.line("i32.const 16")?;
                self.load_value(&value, &span)?;
                self.line("i32.store8")?;
                self.line("i32.const 16")?;
                self.line("i32.const 1")?;
                self.line("call $write_call")?;
                self.line("if")?;
                self.line("i32.const 1")?;
                self.line("return")?;
                self.line("end")?;
                self.release(value, &argument.span())?;
                Ok(Val::unit())
            }
            "write_string" => {
                if value.key != TypeKey::String {
                    return Err(self.unsupported(&argument.span()));
                }
                self.uses_write = true;
                self.uses_memory = true;
                let ty = self.ensure_type(&TypeKey::String, &span)?;
                self.load_string_field(&value, &ty, 0, &span)?;
                self.load_string_field(&value, &ty, 1, &span)?;
                self.line("call $write_call")?;
                self.line("if")?;
                self.line("i32.const 1")?;
                self.line("return")?;
                self.line("end")?;
                self.release(value, &argument.span())?;
                Ok(Val::unit())
            }
            _ => Err(self.unsupported(&span)),
        }
    }

    fn compile_irrefutable_pattern(
        &mut self,
        pattern: Pattern<'a>,
        value: &Val,
        env: &mut Env,
        subst: &mut Subst,
    ) -> GcResult<()> {
        self.compile_pattern(pattern, value, env, subst, None)
    }

    fn compile_pattern(
        &mut self,
        pattern: Pattern<'a>,
        value: &Val,
        env: &mut Env,
        subst: &mut Subst,
        fail: Option<&str>,
    ) -> GcResult<()> {
        self.step()?;
        let span = pattern.span();
        let fact = self
            .analysis
            .pattern(pattern)
            .ok_or_else(|| self.unsupported(&span))?;
        self.unify_declared(fact.ty, &value.key, subst, &span)?;
        let source = value.local.clone().filter(|_| value.key != TypeKey::Unit);
        match pattern.kind() {
            PatternKind::Bind(binder) => {
                if let Some(binding) = fact.binding {
                    if binder.value.is_some() {
                        self.bind_local(env, binding, value, &span)?;
                    }
                }
                Ok(())
            }
            PatternKind::Bool(expected) => {
                if value.key != TypeKey::Bool {
                    return Err(self.unsupported(&span));
                }
                let Some(fail) = fail else {
                    return Err(self.unsupported(&span));
                };
                let source = source.ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("local.get {source}"))?;
                self.line(&format!("i32.const {}", if expected { 1 } else { 0 }))?;
                self.line("i32.ne")?;
                self.line(&format!("br_if {fail}"))
            }
            PatternKind::None => {
                let Some(fail) = fail else {
                    return Err(self.unsupported(&span));
                };
                let source = source.ok_or_else(|| self.unsupported(&span))?;
                if value.key.option_byte() {
                    self.line(&format!("local.get {source}"))?;
                    self.line("i32.const 256")?;
                    self.line("i32.ne")?;
                } else {
                    let TypeKey::Option(_) = &value.key else {
                        return Err(self.unsupported(&span));
                    };
                    self.line(&format!("local.get {source}"))?;
                    self.line("ref.is_null")?;
                    self.line("i32.eqz")?;
                }
                self.line(&format!("br_if {fail}"))
            }
            PatternKind::Some(child) => {
                let Some(fail) = fail else {
                    return Err(self.unsupported(&span));
                };
                let source = source.ok_or_else(|| self.unsupported(&span))?;
                if value.key.option_byte() {
                    self.line(&format!("local.get {source}"))?;
                    self.line("i32.const 256")?;
                    self.line("i32.eq")?;
                    self.line(&format!("br_if {fail}"))?;
                    let child_value = Val::borrowed(TypeKey::Byte, source);
                    return self.compile_pattern(child, &child_value, env, subst, Some(fail));
                }
                let TypeKey::Option(inner) = &value.key else {
                    return Err(self.unsupported(&span));
                };
                let inner = inner.as_ref().clone();
                let ty = self.ensure_type(&value.key, &span)?;
                self.line(&format!("local.get {source}"))?;
                self.line("ref.is_null")?;
                self.line(&format!("br_if {fail}"))?;
                if inner == TypeKey::Unit {
                    let unit = Val::unit();
                    self.compile_pattern(child, &unit, env, subst, Some(fail))
                } else {
                    let local = self
                        .alloc_temp(&inner, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line(&format!("local.get {source}"))?;
                    self.line("ref.as_non_null")?;
                    self.line(&format!("struct.get {ty} 0"))?;
                    self.line(&format!("local.set {local}"))?;
                    let child_value = Val::owned(inner, local.clone());
                    self.compile_pattern(child, &child_value, env, subst, Some(fail))?;
                    self.release(child_value, &span)
                }
            }
            PatternKind::Pair(left, right) => {
                let TypeKey::Pair(left_key, right_key) = &value.key else {
                    return Err(self.unsupported(&span));
                };
                let left_key = left_key.as_ref().clone();
                let right_key = right_key.as_ref().clone();
                let ty = self.ensure_type(&value.key, &span)?;
                let source = source.ok_or_else(|| self.unsupported(&span))?;
                let mut field_index = 0usize;
                if left_key == TypeKey::Unit {
                    let unit = Val::unit();
                    self.compile_pattern(left, &unit, env, subst, fail)?;
                } else {
                    let local = self
                        .alloc_temp(&left_key, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line(&format!("local.get {source}"))?;
                    self.line("ref.as_non_null")?;
                    self.line(&format!("struct.get {ty} {field_index}"))?;
                    self.line(&format!("local.set {local}"))?;
                    let left_value = Val::owned(left_key, local);
                    self.compile_pattern(left, &left_value, env, subst, fail)?;
                    self.release(left_value, &span)?;
                    field_index += 1;
                }
                if right_key == TypeKey::Unit {
                    let unit = Val::unit();
                    self.compile_pattern(right, &unit, env, subst, fail)
                } else {
                    let local = self
                        .alloc_temp(&right_key, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line(&format!("local.get {source}"))?;
                    self.line("ref.as_non_null")?;
                    self.line(&format!("struct.get {ty} {field_index}"))?;
                    self.line(&format!("local.set {local}"))?;
                    let right_value = Val::owned(right_key, local);
                    self.compile_pattern(right, &right_value, env, subst, fail)?;
                    self.release(right_value, &span)
                }
            }
            PatternKind::EmptyList => {
                let Some(fail) = fail else {
                    return Err(self.unsupported(&span));
                };
                if !matches!(value.key, TypeKey::List(_)) {
                    return Err(self.unsupported(&span));
                }
                let source = source.ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("local.get {source}"))?;
                self.line("ref.is_null")?;
                self.line("i32.eqz")?;
                self.line(&format!("br_if {fail}"))
            }
            PatternKind::Cons(head, tail) => {
                let Some(fail) = fail else {
                    return Err(self.unsupported(&span));
                };
                let TypeKey::List(elem) = &value.key else {
                    return Err(self.unsupported(&span));
                };
                let elem = elem.as_ref().clone();
                let ty = self.ensure_type(&value.key, &span)?;
                let source = source.ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("local.get {source}"))?;
                self.line("ref.is_null")?;
                self.line(&format!("br_if {fail}"))?;
                let head_index = 0usize;
                let tail_index = usize::from(elem != TypeKey::Unit);
                if elem == TypeKey::Unit {
                    let unit = Val::unit();
                    self.compile_pattern(head, &unit, env, subst, Some(fail))?;
                } else {
                    let local = self
                        .alloc_temp(&elem, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line(&format!("local.get {source}"))?;
                    self.line("ref.as_non_null")?;
                    self.line(&format!("struct.get {ty} {head_index}"))?;
                    self.line(&format!("local.set {local}"))?;
                    let head_value = Val::owned(elem, local);
                    self.compile_pattern(head, &head_value, env, subst, Some(fail))?;
                    self.release(head_value, &span)?;
                }
                let tail_local = self
                    .alloc_temp(&value.key, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("local.get {source}"))?;
                self.line("ref.as_non_null")?;
                self.line(&format!("struct.get {ty} {tail_index}"))?;
                self.line(&format!("local.set {tail_local}"))?;
                let tail_value = Val::owned(value.key.clone(), tail_local);
                self.compile_pattern(tail, &tail_value, env, subst, Some(fail))?;
                self.release(tail_value, &span)
            }
        }
    }

    fn literal_callable(&mut self, func_expr: Expr<'a>) -> GcResult<CallableInfo<'a>> {
        let span = func_expr.span();
        let Expression::Func(_, body) = func_expr.kind() else {
            return Err(self.unsupported(&span));
        };
        let Some(parameters) = self.analysis.literal_parameters(func_expr) else {
            return Err(self.unsupported(&span));
        };
        let params = parameters
            .iter()
            .map(|fact| ParamInfo {
                binding: fact.binding,
                ty: fact.ty,
            })
            .collect();
        let result_ty = self
            .analysis
            .fact(body)
            .map(|fact| fact.judgment.ty)
            .ok_or_else(|| self.unsupported(&body.span()))?;
        Ok(CallableInfo {
            body,
            params,
            result_ty,
        })
    }

    fn callable_from_expr(&mut self, expr: Expr<'a>) -> GcResult<CallableInfo<'a>> {
        let mut inner = expr;
        while let Expression::Group(child) = inner.kind() {
            inner = child;
        }
        match inner.kind() {
            Expression::Func(..) => self.literal_callable(inner),
            Expression::Name(_) => {
                let span = inner.span();
                let reference = self
                    .analysis
                    .fact(inner)
                    .and_then(|fact| fact.reference)
                    .ok_or_else(|| self.unsupported(&span))?;
                let instance = self
                    .analysis
                    .graph()
                    .instance(reference)
                    .map_err(|e| self.graph_error(e, &span))?;
                let declaration = {
                    let graph = self.analysis.graph();
                    graph
                        .correspondence(instance.id, self.work)
                        .map(|map| map.declaration())
                };
                let declaration = match declaration {
                    Ok(declaration) => declaration,
                    Err(error) => return Err(self.graph_error(error, &span)),
                };
                let info = self
                    .defs
                    .get(&declaration.index)
                    .or_else(|| self.defs.get(&instance.binding.index))
                    .cloned()
                    .ok_or_else(|| self.unsupported(&span))?;
                Ok(CallableInfo {
                    body: info.body,
                    params: info.params,
                    result_ty: info.result_ty,
                })
            }
            _ => Err(self.unsupported(&expr.span())),
        }
    }

    fn invoke_callable(
        &mut self,
        callable: &CallableInfo<'a>,
        args: Vec<Val>,
        result_key: &TypeKey,
        caller_env: &Env,
        caller_subst: &Subst,
        span: &Span,
    ) -> GcResult<Val> {
        if args.len() != callable.params.len() {
            return Err(self.unsupported(span));
        }
        if self.calls >= self.specialization.calls {
            return Err(Failure::Specialization(SpecializationFailure::CallLimit));
        }
        if self.pending >= self.specialization.pending {
            return Err(Failure::Specialization(SpecializationFailure::PendingLimit));
        }
        self.calls += 1;
        let mut subst = self.clone_subst(caller_subst)?;
        for (param, arg) in callable.params.iter().zip(args.iter()) {
            self.unify_declared(param.ty, &arg.key, &mut subst, span)?;
        }
        self.unify_declared(callable.result_ty, result_key, &mut subst, span)?;
        let mut env = self.clone_env(caller_env)?;
        for (param, arg) in callable.params.iter().zip(args.iter()) {
            if let Some(binding) = param.binding {
                self.bind_local(&mut env, binding, arg, span)?;
            }
        }
        for arg in args {
            self.release(arg, span)?;
        }
        self.pending += 1;
        let result = self.compile_expr(callable.body, &env, &subst);
        self.pending -= 1;
        let value = result?;
        if value.key != *result_key {
            return Err(self.unsupported(span));
        }
        Ok(value)
    }

    fn resolve_static_callee(&mut self, callee: Expr<'a>) -> GcResult<Callee<'a>> {
        let mut inner = callee;
        while let Expression::Group(child) = inner.kind() {
            inner = child;
        }
        let span = inner.span();
        match inner.kind() {
            Expression::Func(..) => Ok(Callee::Callable(self.literal_callable(inner)?)),
            Expression::Name(_) => {
                let reference = self
                    .analysis
                    .fact(inner)
                    .and_then(|fact| fact.reference)
                    .ok_or_else(|| self.unsupported(&span))?;
                let instance = self
                    .analysis
                    .graph()
                    .instance(reference)
                    .map_err(|e| self.graph_error(e, &span))?;
                let declaration = {
                    let graph = self.analysis.graph();
                    graph
                        .correspondence(instance.id, self.work)
                        .map(|map| map.declaration())
                };
                let declaration = match declaration {
                    Ok(declaration) => declaration,
                    Err(error) => return Err(self.graph_error(error, &span)),
                };
                if let Some(ordinary) = self.analysis.ordinary(declaration) {
                    return Ok(Callee::Ordinary(ordinary.kind));
                }
                if self.analysis.pinned(declaration).is_some() {
                    return Err(self.unsupported(&span));
                }
                let info = self
                    .defs
                    .get(&declaration.index)
                    .or_else(|| self.defs.get(&instance.binding.index))
                    .cloned()
                    .ok_or_else(|| self.unsupported(&span))?;
                Ok(Callee::Callable(CallableInfo {
                    body: info.body,
                    params: info.params,
                    result_ty: info.result_ty,
                }))
            }
            _ => Err(self.unsupported(&callee.span())),
        }
    }

    fn compile_apply(
        &mut self,
        expr: Expr<'a>,
        callee: Expr<'a>,
        args: crate::syntax::Arguments<'a>,
        env: &Env,
        subst: &Subst,
    ) -> GcResult<Val> {
        let span = expr.span();
        let target = self.resolve_static_callee(callee)?;
        let arg_exprs: Vec<Expr<'a>> = args.iter().collect();
        match target {
            Callee::Ordinary(kind) => {
                self.compile_ordinary_apply(expr, kind, arg_exprs, env, subst)
            }
            Callee::Callable(callable) => {
                if arg_exprs.len() != callable.params.len() {
                    return Err(self.unsupported(&span));
                }
                let mut values = Vec::with_capacity(arg_exprs.len());
                for arg in arg_exprs {
                    values.push(self.compile_expr(arg, env, subst)?);
                }
                let result_ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let result_key = self.resolve_key(result_ty, subst, &span)?;
                self.invoke_callable(&callable, values, &result_key, env, subst, &span)
            }
        }
    }

    fn compile_ordinary_apply(
        &mut self,
        expr: Expr<'a>,
        kind: OrdinaryKind,
        args: Vec<Expr<'a>>,
        env: &Env,
        subst: &Subst,
    ) -> GcResult<Val> {
        let span = expr.span();
        match kind {
            OrdinaryKind::Projection(field) => {
                if args.len() != 1 {
                    return Err(self.unsupported(&span));
                }
                let pair_val = self.compile_expr(args[0], env, subst)?;
                let TypeKey::Pair(left, right) = &pair_val.key else {
                    return Err(self.unsupported(&span));
                };
                let selected = match field {
                    crate::analysis::ProjectionField::First => left.as_ref().clone(),
                    crate::analysis::ProjectionField::Second => right.as_ref().clone(),
                };
                let index = match field {
                    crate::analysis::ProjectionField::First => 0,
                    crate::analysis::ProjectionField::Second => {
                        usize::from(left.as_ref() != &TypeKey::Unit)
                    }
                };
                if selected == TypeKey::Unit {
                    self.release(pair_val, &span)?;
                    return Ok(Val::unit());
                }
                let pair_ty = self.ensure_type(&pair_val.key, &span)?;
                let source = pair_val
                    .local
                    .clone()
                    .ok_or_else(|| self.unsupported(&span))?;
                let result = self
                    .alloc_temp(&selected, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("local.get {source}"))?;
                self.line("ref.as_non_null")?;
                self.line(&format!("struct.get {pair_ty} {index}"))?;
                self.line(&format!("local.set {result}"))?;
                self.release(pair_val, &span)?;
                Ok(Val::owned(selected, result))
            }
            OrdinaryKind::ByteOfI32 => {
                if args.len() != 1 {
                    return Err(self.unsupported(&span));
                }
                let value = self.compile_expr(args[0], env, subst)?;
                if value.key != TypeKey::I32 {
                    return Err(self.unsupported(&span));
                }
                let local = self
                    .alloc_temp(&TypeKey::Option(Box::new(TypeKey::Byte)), &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.load_value(&value, &span)?;
                self.line("i32.const 256")?;
                self.load_value(&value, &span)?;
                self.line("i32.const 256")?;
                self.line("i32.lt_u")?;
                self.line("select")?;
                self.line(&format!("local.set {local}"))?;
                self.release(value, &span)?;
                Ok(Val::owned(TypeKey::Option(Box::new(TypeKey::Byte)), local))
            }
            OrdinaryKind::ByteToI32 => {
                if args.len() != 1 {
                    return Err(self.unsupported(&span));
                }
                let value = self.compile_expr(args[0], env, subst)?;
                if value.key != TypeKey::Byte {
                    return Err(self.unsupported(&span));
                }
                let local = self
                    .alloc_temp(&TypeKey::I32, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.load_value(&value, &span)?;
                self.line(&format!("local.set {local}"))?;
                self.release(value, &span)?;
                Ok(Val::owned(TypeKey::I32, local))
            }
            OrdinaryKind::OptionFold => {
                if args.len() != 3 {
                    return Err(self.unsupported(&span));
                }
                let default = self.compile_expr(args[0], env, subst)?;
                let callable = self.compile_callback_argument(args[1], env, subst, &span, false)?;
                if callable.params.len() != 1 {
                    return Err(self.unsupported(&span));
                }
                let option = self.compile_expr(args[2], env, subst)?;
                let result_key = default.key.clone();
                let result_local = if result_key == TypeKey::Unit {
                    None
                } else {
                    self.alloc_temp(&result_key, &span)?
                };
                if let Some(local) = &result_local {
                    self.copy_to(&default, local, &span)?;
                }
                self.release(default, &span)?;
                let option_source = option
                    .local
                    .clone()
                    .ok_or_else(|| self.unsupported(&span))?;
                if option.key.option_byte() {
                    self.line(&format!("local.get {option_source}"))?;
                    self.line("i32.const 256")?;
                    self.line("i32.ne")?;
                    self.line("if")?;
                    let payload = Val::borrowed(TypeKey::Byte, option_source.clone());
                    let value = self.invoke_callable(
                        &callable,
                        vec![payload],
                        &result_key,
                        env,
                        subst,
                        &span,
                    )?;
                    if let Some(local) = &result_local {
                        self.copy_to(&value, local, &span)?;
                    }
                    self.release(value, &span)?;
                    self.line("end")?;
                } else {
                    let TypeKey::Option(inner) = &option.key else {
                        return Err(self.unsupported(&span));
                    };
                    let inner = inner.as_ref().clone();
                    let option_ty = self.ensure_type(&option.key, &span)?;
                    self.line(&format!("local.get {option_source}"))?;
                    self.line("ref.is_null")?;
                    self.line("i32.eqz")?;
                    self.line("if")?;
                    let payload = if inner == TypeKey::Unit {
                        Val::unit()
                    } else {
                        let local = self
                            .alloc_temp(&inner, &span)?
                            .ok_or_else(|| self.unsupported(&span))?;
                        self.line(&format!("local.get {option_source}"))?;
                        self.line("ref.as_non_null")?;
                        self.line(&format!("struct.get {option_ty} 0"))?;
                        self.line(&format!("local.set {local}"))?;
                        Val::owned(inner, local)
                    };
                    let value = self.invoke_callable(
                        &callable,
                        vec![payload],
                        &result_key,
                        env,
                        subst,
                        &span,
                    )?;
                    if let Some(local) = &result_local {
                        self.copy_to(&value, local, &span)?;
                    }
                    self.release(value, &span)?;
                    self.line("end")?;
                }
                self.release(option, &span)?;
                match result_local {
                    Some(local) => Ok(Val::owned(result_key, local)),
                    None => Ok(Val::unit()),
                }
            }
        }
    }

    fn compile_callback_argument(
        &mut self,
        mut expr: Expr<'a>,
        env: &Env,
        subst: &Subst,
        span: &Span,
        require_closed: bool,
    ) -> GcResult<CallableInfo<'a>> {
        loop {
            while let Expression::Group(child) = expr.kind() {
                expr = child;
            }
            match expr.kind() {
                Expression::Let(def, tail) if def.binder.value.is_none() => {
                    let value = self.compile_expr(def.body, env, subst)?;
                    self.release(value, &def.span)?;
                    expr = tail;
                }
                _ => break,
            }
        }
        if require_closed {
            if let Expression::Name(_) = expr.kind() {
                let reference = self
                    .analysis
                    .fact(expr)
                    .and_then(|fact| fact.reference)
                    .ok_or_else(|| self.unsupported(span))?;
                let instance = self
                    .analysis
                    .graph()
                    .instance(reference)
                    .map_err(|e| self.graph_error(e, span))?;
                let binding = instance.binding;
                if !self.analysis.definitions().any(|(_, b)| b.id == binding) {
                    return Err(self.unsupported(span));
                }
            }
        }
        self.callable_from_expr(expr).map_err(|error| match error {
            Failure::Ir(IrFailure::Unsupported(_)) => self.unsupported(span),
            other => other,
        })
    }

    fn callback_from_schema(
        &mut self,
        callback: &crate::analysis::CallbackSchema<'a>,
    ) -> GcResult<CallableInfo<'a>> {
        match &callback.target {
            CallbackTarget::Literal {
                expression, body, ..
            } => {
                let mut inner = *expression;
                while let Expression::Group(child) = inner.kind() {
                    inner = child;
                }
                let Expression::Func(_, literal_body) = inner.kind() else {
                    return Err(self.unsupported(&callback.span));
                };
                if literal_body.span() != body.span() {
                    return Err(self.unsupported(&callback.span));
                }
                self.literal_callable(inner)
                    .map_err(|_| self.unsupported(&callback.span))
            }
            CallbackTarget::Reference {
                declaration, body, ..
            } => {
                let info = self
                    .defs
                    .get(&declaration.index)
                    .cloned()
                    .ok_or_else(|| self.unsupported(&callback.span))?;
                if let Some(body) = body {
                    if body.span() != info.body.span() {
                        return Err(self.unsupported(&callback.span));
                    }
                }
                Ok(CallableInfo {
                    body: info.body,
                    params: info.params,
                    result_ty: info.result_ty,
                })
            }
            CallbackTarget::Unsupported { .. } => Err(self.unsupported(&callback.span)),
        }
    }

    fn compile_collection_call(
        &mut self,
        expr: Expr<'a>,
        call: CollectionCall<'a>,
        env: &Env,
        subst: &Subst,
    ) -> GcResult<Val> {
        let span = expr.span();
        if call.invocation.is_none() {
            return Err(self.unsupported(&span));
        }
        let kind = call.declaration.kind;
        let callback = call.callback.ok_or_else(|| self.unsupported(&span))?;
        if !callback_schema_supported(&callback) {
            return Err(self.unsupported(&callback.span));
        }
        let count = match kind {
            PinnedKind::ListMap => 2,
            PinnedKind::ListFold => 3,
            _ => return Err(self.unsupported(&span)),
        };
        let mut arg_exprs = Vec::with_capacity(count);
        for index in 0..count {
            let argument = call
                .arguments
                .get(index)
                .ok_or_else(|| self.unsupported(&span))?;
            arg_exprs.push(argument.expression);
        }
        let callable = match &callback.target {
            CallbackTarget::Literal { .. } | CallbackTarget::Reference { .. } => {
                self.callback_from_schema(&callback)?
            }
            CallbackTarget::Unsupported { .. } => {
                self.compile_callback_argument(arg_exprs[0], env, subst, &callback.span, true)?
            }
        };
        match kind {
            PinnedKind::ListMap => {
                if callable.params.len() != 1 {
                    return Err(self.unsupported(&span));
                }
                let list = self.compile_expr(arg_exprs[1], env, subst)?;
                let TypeKey::List(elem) = &list.key else {
                    return Err(self.unsupported(&span));
                };
                let elem = elem.as_ref().clone();
                let result_ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let result_key = self.resolve_key(result_ty, subst, &span)?;
                let TypeKey::List(result_elem) = &result_key else {
                    return Err(self.unsupported(&span));
                };
                let result_elem = result_elem.as_ref().clone();
                let list_ty = self.ensure_type(&list.key, &span)?;
                let out_ty = self.ensure_type(&result_key, &span)?;
                let cur = list.local.clone().ok_or_else(|| self.unsupported(&span))?;
                let rev = self
                    .alloc_temp(&result_key, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("ref.null {out_ty}"))?;
                self.line(&format!("local.set {rev}"))?;
                let done = self.label("map_done");
                let loop_label = self.label("map_loop");
                self.line(&format!("block {done}"))?;
                self.line(&format!("loop {loop_label}"))?;
                self.line(&format!("local.get {cur}"))?;
                self.line("ref.is_null")?;
                self.line(&format!("br_if {done}"))?;
                let head = if elem == TypeKey::Unit {
                    Val::unit()
                } else {
                    let local = self
                        .alloc_temp(&elem, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line(&format!("local.get {cur}"))?;
                    self.line("ref.as_non_null")?;
                    self.line(&format!("struct.get {list_ty} 0"))?;
                    self.line(&format!("local.set {local}"))?;
                    Val::owned(elem.clone(), local)
                };
                let mapped =
                    self.invoke_callable(&callable, vec![head], &result_elem, env, subst, &span)?;
                if result_elem != TypeKey::Unit {
                    self.load_value(&mapped, &span)?;
                }
                self.line(&format!("local.get {rev}"))?;
                self.line(&format!("struct.new {out_ty}"))?;
                self.line(&format!("local.set {rev}"))?;
                self.release(mapped, &span)?;
                let tail_index = usize::from(elem != TypeKey::Unit);
                self.line(&format!("local.get {cur}"))?;
                self.line("ref.as_non_null")?;
                self.line(&format!("struct.get {list_ty} {tail_index}"))?;
                self.line(&format!("local.set {cur}"))?;
                self.line(&format!("br {loop_label}"))?;
                self.line("end")?;
                self.line("end")?;
                let out = self
                    .alloc_temp(&result_key, &span)?
                    .ok_or_else(|| self.unsupported(&span))?;
                self.line(&format!("ref.null {out_ty}"))?;
                self.line(&format!("local.set {out}"))?;
                let reverse_done = self.label("rev_done");
                let reverse_loop = self.label("rev_loop");
                self.line(&format!("block {reverse_done}"))?;
                self.line(&format!("loop {reverse_loop}"))?;
                self.line(&format!("local.get {rev}"))?;
                self.line("ref.is_null")?;
                self.line(&format!("br_if {reverse_done}"))?;
                let head = if result_elem == TypeKey::Unit {
                    Val::unit()
                } else {
                    let local = self
                        .alloc_temp(&result_elem, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line(&format!("local.get {rev}"))?;
                    self.line("ref.as_non_null")?;
                    self.line(&format!("struct.get {out_ty} 0"))?;
                    self.line(&format!("local.set {local}"))?;
                    Val::owned(result_elem.clone(), local)
                };
                if result_elem != TypeKey::Unit {
                    self.load_value(&head, &span)?;
                }
                self.line(&format!("local.get {out}"))?;
                self.line(&format!("struct.new {out_ty}"))?;
                self.line(&format!("local.set {out}"))?;
                self.release(head, &span)?;
                let tail_index = usize::from(result_elem != TypeKey::Unit);
                self.line(&format!("local.get {rev}"))?;
                self.line("ref.as_non_null")?;
                self.line(&format!("struct.get {out_ty} {tail_index}"))?;
                self.line(&format!("local.set {rev}"))?;
                self.line(&format!("br {reverse_loop}"))?;
                self.line("end")?;
                self.line("end")?;
                self.release(list, &span)?;
                let rev_temp = Val::owned(result_key.clone(), rev);
                self.release(rev_temp, &span)?;
                Ok(Val::owned(result_key, out))
            }
            PinnedKind::ListFold => {
                if callable.params.len() != 2 {
                    return Err(self.unsupported(&span));
                }
                let seed = self.compile_expr(arg_exprs[1], env, subst)?;
                let list = self.compile_expr(arg_exprs[2], env, subst)?;
                let TypeKey::List(elem) = &list.key else {
                    return Err(self.unsupported(&span));
                };
                let elem = elem.as_ref().clone();
                let result_ty = self
                    .analysis
                    .fact(expr)
                    .map(|fact| fact.judgment.ty)
                    .ok_or_else(|| self.unsupported(&span))?;
                let resolved_result = self.resolve_key(result_ty, subst, &span)?;
                let acc_key = seed.key.clone();
                if resolved_result != acc_key {
                    return Err(self.unsupported(&span));
                }
                let acc = if acc_key == TypeKey::Unit {
                    None
                } else {
                    let local = self
                        .alloc_temp(&acc_key, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.copy_to(&seed, &local, &span)?;
                    Some(local)
                };
                self.release(seed, &span)?;
                let list_ty = self.ensure_type(&list.key, &span)?;
                let cur = list.local.clone().ok_or_else(|| self.unsupported(&span))?;
                let done = self.label("fold_done");
                let loop_label = self.label("fold_loop");
                self.line(&format!("block {done}"))?;
                self.line(&format!("loop {loop_label}"))?;
                self.line(&format!("local.get {cur}"))?;
                self.line("ref.is_null")?;
                self.line(&format!("br_if {done}"))?;
                let head = if elem == TypeKey::Unit {
                    Val::unit()
                } else {
                    let local = self
                        .alloc_temp(&elem, &span)?
                        .ok_or_else(|| self.unsupported(&span))?;
                    self.line(&format!("local.get {cur}"))?;
                    self.line("ref.as_non_null")?;
                    self.line(&format!("struct.get {list_ty} 0"))?;
                    self.line(&format!("local.set {local}"))?;
                    Val::owned(elem.clone(), local)
                };
                let acc_val = match (&acc, acc_key == TypeKey::Unit) {
                    (Some(local), false) => Val::borrowed(acc_key.clone(), local.clone()),
                    _ => Val::unit(),
                };
                let value = self.invoke_callable(
                    &callable,
                    vec![acc_val, head],
                    &acc_key,
                    env,
                    subst,
                    &span,
                )?;
                if let Some(local) = &acc {
                    self.copy_to(&value, local, &span)?;
                }
                self.release(value, &span)?;
                let tail_index = usize::from(elem != TypeKey::Unit);
                self.line(&format!("local.get {cur}"))?;
                self.line("ref.as_non_null")?;
                self.line(&format!("struct.get {list_ty} {tail_index}"))?;
                self.line(&format!("local.set {cur}"))?;
                self.line(&format!("br {loop_label}"))?;
                self.line("end")?;
                self.line("end")?;
                self.release(list, &span)?;
                match acc {
                    Some(local) => Ok(Val::owned(acc_key, local)),
                    None => Ok(Val::unit()),
                }
            }
            _ => Err(self.unsupported(&span)),
        }
    }
}

fn data_char_len(b: u8) -> usize {
    if (32..=126).contains(&b) && !matches!(b, b'\\' | b'"') {
        1
    } else {
        3
    }
}

fn encoded_len(bytes: &[u8]) -> Option<usize> {
    bytes
        .iter()
        .try_fold(0usize, |total, &b| total.checked_add(data_char_len(b)))
}

fn push_data(dst: &mut String, bytes: &[u8]) {
    const HEX: &[u8] = b"0123456789abcdef";
    for &b in bytes {
        if (32..=126).contains(&b) && !matches!(b, b'\\' | b'"') {
            dst.push(b as char);
        } else {
            dst.push('\\');
            dst.push(HEX[(b >> 4) as usize] as char);
            dst.push(HEX[(b & 15) as usize] as char);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{
        analyze, analyze_with_ordinary, analyze_with_pinned, analyze_with_prelude_and_planning,
        Failure as CheckFailure, PinnedDeclaration, PinnedKind, Prelude, Retention,
    };
    use crate::ir::sites;
    use crate::types::{Origin, Planning};

    const LIMITS: Limits = Limits {
        functions: 4097,
        operations: 65536,
        locals: 8192,
        scratch_bytes: 1 << 20,
        output_bytes: STAGE_LIMIT,
    };
    const SPEC: SpecializationLimits = SpecializationLimits {
        bodies: 4096,
        pending: 16384,
        operations: 65536,
        calls: 32768,
        bytes: 8 << 20,
    };
    const LIST_PRELUDE: &str = concat!(
        include_str!("../../../tests/fixtures/collections/preludes/collections.prelude"),
        "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\n",
        "operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}\n",
        "operation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}\n"
    );
    const SCHEMES: &str =
        include_str!("../../../tests/fixtures/collections/preludes/collections.schemes.tsv");

    fn list_declarations() -> Vec<PinnedDeclaration> {
        [
            (PinnedKind::ListMap, "List::map"),
            (PinnedKind::ListFold, "List::fold"),
        ]
        .into_iter()
        .map(|(kind, name)| {
            let start = SCHEMES.find(name).unwrap();
            PinnedDeclaration {
                kind,
                origin: Origin {
                    source: 7,
                    span: start..start + name.len(),
                },
            }
        })
        .collect()
    }

    fn check<'s>(
        source: &'s str,
        profile: &str,
        planner: Planning,
        revision: u32,
        work: &mut u32,
    ) -> std::result::Result<Analysis<'s>, CheckFailure> {
        match profile {
            "byte" => analyze_with_ordinary(
                source,
                revision,
                Some(sites::OPERATIONS),
                &sites::declarations(),
                work,
                planner,
                Retention::Conservative,
            ),
            "list" => {
                let declarations = list_declarations();
                analyze_with_pinned(
                    source,
                    revision,
                    Some(Prelude {
                        source: LIST_PRELUDE,
                        revision: 9,
                    }),
                    &declarations,
                    work,
                    planner,
                    Retention::Conservative,
                )
            }
            _ => analyze(source, revision, work),
        }
    }

    fn compile_checked(
        source: &str,
        profile: &str,
        planner: Planning,
        revision: u32,
        limits: Limits,
    ) -> std::result::Result<String, Failure> {
        let mut check_work = 1 << 21;
        let analysis = check(source, profile, planner, revision, &mut check_work).unwrap();
        let mut work = 1_000_000;
        core_wat(&analysis, &mut work, SPEC, limits)
    }

    fn compile(source: &str, profile: &str) -> std::result::Result<String, Failure> {
        compile_checked(source, profile, Planning::Guarded, 1, LIMITS)
    }

    fn unsupported(source: &str, profile: &str) -> Origin {
        let mut work = 1 << 21;
        let analysis = check(source, profile, Planning::Guarded, 17, &mut work).unwrap();
        let mut emit = 1_000_000;
        match core_wat(&analysis, &mut emit, SPEC, LIMITS) {
            Err(Failure::Ir(IrFailure::Unsupported(origin))) => origin,
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn managed_sources_emit_one_private_recursive_module() {
        let source = r#"let bump previous =
  match previous {
    case None -> Some 1
    case Some n -> Some (n + 1)
  }
let main () =
  let (a, b) = (1, "bc") in
  let xs = List::map (func x -> x + 1) [1, 2, 3] in
  let total = List::fold (func acc x -> acc + x) 0 xs in
  let _ = match bump (Some 1) {
    case None -> ()
    case Some n ->
      if n == total && a == 1 then perform IO::write_string b else ()
  } in ()"#;
        let mut first = None;
        for planner in [Planning::Full, Planning::Guarded] {
            for revision in [1, 9] {
                let wat = compile_checked(source, "list", planner, revision, LIMITS).unwrap();
                assert_eq!(first.get_or_insert_with(|| wat.clone()), &wat);
                assert!(wat.starts_with("(module\n"));
                assert!(wat.contains("  (rec\n"));
                assert!(wat.contains("(export \"glia_main_v2\") (result i32)"));
                assert_eq!(wat.matches("(export ").count(), 1);
                assert!(wat.ends_with("  )\n)\n"));
            }
        }
    }

    #[test]
    fn non_ground_empty_values_specialize_at_each_ground_use() {
        let source = r#"let empty = []
let none = None
let main () =
  let zero = List::fold (func acc x -> acc + x) 0 (List::map (func x -> x + 1) empty) in
  let truth = List::fold (func acc x -> acc + x) 0 (List::map (func x -> x + 1) empty) in
  let a = match none {
    case Some n -> n
    case None -> 0
  } in
  let b = match none {
    case Some s -> s
    case None -> ""
  } in
  if zero == 0 && truth == 0 && a == 0 && b == "" then perform IO::write_string "Y" else ()"#;
        let wat = compile(source, "list").unwrap();
        assert!(wat.contains("struct.new"));
        assert!(compile(source, "list").unwrap() == wat);
    }

    #[test]
    fn option_byte_keeps_legacy_path_unless_a_managed_form_selects_gc() {
        let legacy = r#"let main () =
  Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 65)"#;
        let wat = compile(legacy, "byte").unwrap();
        assert!(!wat.contains("(rec\n"));
        let forced = r#"let main () =
  let _ = (1, 2) in
  Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 65)"#;
        let wat = compile(forced, "byte").unwrap();
        assert!(wat.contains("(rec\n"));
        assert!(wat.contains("struct.new"));
    }

    #[test]
    fn unsupported_forms_keep_precise_source_spans() {
        let source = "let inc x = x + 1 let p = (inc, ()) let main () = ()";
        let origin = unsupported(source, "plain");
        assert_eq!(origin.source, 17);
        assert_eq!(&source[origin.span], "inc");

        let source = "let main () = let k = 3 in let _ = List::map (func x -> x + k) [1] in ()";
        let origin = unsupported(source, "list");
        assert_eq!(&source[origin.span], "List::map (func x -> x + k) [1]");

        let source = "let main () = let _ = { \"a\": 1 } in ()";
        let origin = unsupported(source, "plain");
        assert_eq!(&source[origin.span], "{ \"a\": 1 }");

        let source = "let main () = let _ = (1, 2) in () let unused x = { \"a\": 1 }";
        let origin = unsupported(source, "plain");
        assert_eq!(&source[origin.span], "{ \"a\": 1 }");
    }

    #[test]
    fn work_and_limits_are_exact_and_retryable() {
        let source = r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2] in
  let s = List::fold (func acc x -> acc + x) 0 xs in
  if s == 5 then perform IO::write_string "Y" else perform IO::write_string "N""#;
        let mut check_work = 1 << 21;
        let analysis = check(source, "list", Planning::Guarded, 1, &mut check_work).unwrap();
        let mut meter = 1_000_000;
        let expected = core_wat(&analysis, &mut meter, SPEC, LIMITS).unwrap();
        let cost = 1_000_000 - meter;
        assert!(cost > 0);

        let mut exact = cost;
        assert_eq!(
            core_wat(&analysis, &mut exact, SPEC, LIMITS).unwrap(),
            expected
        );
        assert_eq!(exact, 0);
        let mut short = cost - 1;
        assert_eq!(
            core_wat(&analysis, &mut short, SPEC, LIMITS),
            Err(Failure::Emission(EmitFailure::WorkLimit))
        );
        assert_eq!(short, 0);
        let mut retry = cost;
        assert_eq!(
            core_wat(&analysis, &mut retry, SPEC, LIMITS).unwrap(),
            expected
        );
        assert_eq!(retry, 0);

        for (limits, error) in [
            (
                Limits {
                    functions: 1,
                    ..LIMITS
                },
                EmitFailure::FunctionLimit,
            ),
            (
                Limits {
                    operations: 1,
                    ..LIMITS
                },
                EmitFailure::OperationLimit,
            ),
            (
                Limits {
                    locals: 1,
                    ..LIMITS
                },
                EmitFailure::LocalLimit,
            ),
            (
                Limits {
                    scratch_bytes: 1,
                    ..LIMITS
                },
                EmitFailure::ScratchLimit,
            ),
            (
                Limits {
                    output_bytes: 1,
                    ..LIMITS
                },
                EmitFailure::OutputLimit,
            ),
            (
                Limits {
                    output_bytes: expected.len() - 1,
                    ..LIMITS
                },
                EmitFailure::OutputLimit,
            ),
        ] {
            let mut work = 1_000_000;
            assert_eq!(
                core_wat(&analysis, &mut work, SPEC, limits),
                Err(Failure::Emission(error))
            );
            let mut retry = 1_000_000;
            assert_eq!(
                core_wat(&analysis, &mut retry, SPEC, LIMITS).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn operation_signatures_and_effects_are_validated() {
        let valid_prelude = "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\noperation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}";
        let source = "let main () = let _ = (1, 2) in match perform IO::read_byte () { case None -> () case Some b -> perform IO::write_byte b }";
        let mut work = 1 << 21;
        let analysis = analyze_with_prelude_and_planning(
            source,
            1,
            Prelude {
                source: valid_prelude,
                revision: 9,
            },
            &mut work,
            Planning::Guarded,
        )
        .unwrap();
        assert!(core_wat(&analysis, &mut 1_000_000, SPEC, LIMITS).is_ok());
        let reordered = "operation IO::read_byte : unit -> Option Byte !{fail(ReadError),input,suspend}\noperation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}";
        let mut work = 1 << 21;
        let analysis = analyze_with_prelude_and_planning(
            "let main () = let _ = (1, 2) in match perform IO::read_byte () { case None -> () case Some b -> perform IO::write_byte b }",
            1,
            Prelude {
                source: reordered,
                revision: 9,
            },
            &mut work,
            Planning::Guarded,
        )
        .unwrap();
        assert!(core_wat(&analysis, &mut 1_000_000, SPEC, LIMITS).is_ok());

        for (prelude, source, rejected) in [
            (
                "operation IO::write_byte : unit -> unit !{output,suspend,fail(WriteError)}",
                "let main () = let _ = (1, 2) in perform IO::write_byte ()",
                "perform IO::write_byte ()",
            ),
            (
                "operation IO::read_byte : unit -> Option Byte !{input,suspend}",
                "let main () = let _ = (1, 2) in let _ = perform IO::read_byte () in ()",
                "perform IO::read_byte ()",
            ),
            (
                "operation IO::read_byte : unit -> Byte !{input,suspend,fail(ReadError)}",
                "let main () = let _ = (1, 2) in let _ = perform IO::read_byte () in ()",
                "perform IO::read_byte ()",
            ),
        ] {
            let mut work = 1 << 21;
            let analysis = analyze_with_prelude_and_planning(
                source,
                1,
                Prelude {
                    source: prelude,
                    revision: 9,
                },
                &mut work,
                Planning::Guarded,
            )
            .unwrap();
            let mut emit = 1_000_000;
            let Err(Failure::Ir(IrFailure::Unsupported(origin))) =
                core_wat(&analysis, &mut emit, SPEC, LIMITS)
            else {
                panic!("expected rejected operation for {prelude}");
            };
            assert_eq!(origin.source, 1);
            assert_eq!(&source[origin.span], rejected);
        }
    }

    #[test]
    fn string_data_growth_is_charged_and_bounded() {
        let mut source = String::from(
            "let text x = \"0123456789012345678901234567890123456789\"\nlet main () =\n  let _ = (1, 2) in\n",
        );
        for _ in 0..20 {
            source.push_str("  let _ = text 0 in\n");
        }
        source.push_str("  ()\n");
        let mut check_work = 1 << 21;
        let analysis = check(&source, "plain", Planning::Guarded, 1, &mut check_work).unwrap();
        let mut work = 10_000_000;
        let text = core_wat(&analysis, &mut work, SPEC, LIMITS).unwrap();
        assert!(text.len() > 800);
        for output_bytes in [200, text.len() - 1] {
            let mut work = 10_000_000;
            assert_eq!(
                core_wat(
                    &analysis,
                    &mut work,
                    SPEC,
                    Limits {
                        output_bytes,
                        ..LIMITS
                    }
                ),
                Err(Failure::Emission(EmitFailure::OutputLimit))
            );
        }
        let mut work = 0;
        assert_eq!(
            core_wat(&analysis, &mut work, SPEC, LIMITS),
            Err(Failure::Emission(EmitFailure::WorkLimit))
        );
        assert_eq!(work, 0);
    }

    #[test]
    fn callback_construction_requires_supported_closed_target() {
        let capture = "let main () = let _ = (1, 2) in let k = 1 in let _ = List::map (let _ = perform IO::write_string \"b\" in func x -> x + k) [1] in ()";
        let origin = unsupported(capture, "list");
        assert_eq!(
            &capture[origin.span],
            "List::map (let _ = perform IO::write_string \"b\" in func x -> x + k) [1]"
        );

        let computed = "let main () = let _ = (1, 2) in let f = if true then (func x -> x + 1) else (func x -> x + 2) in let _ = List::map f [1] in ()";
        let origin = unsupported(computed, "list");
        assert_eq!(&computed[origin.span], "List::map f [1]");

        let local_capture = "let main () = let _ = (1, 2) in let k = 1 in let f x = x + k in let _ = List::map (let _ = perform IO::write_string \"b\" in f) [1] in ()";
        let origin = unsupported(local_capture, "list");
        assert_eq!(
            &local_capture[origin.span],
            "(let _ = perform IO::write_string \"b\" in f)"
        );

        let built = "let visit n = let _ = perform IO::write_string \"c\" in n let main () = let _ = (1, 2) in let xs = List::map (let _ = perform IO::write_string \"b\" in visit) [] in let _ = List::fold (func acc n -> acc + n) 0 xs in ()";
        assert!(compile(built, "list").is_ok());
    }

    #[test]
    fn specialization_limits_bound_gc_lowering() {
        let source = r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2] in
  let s = List::fold (func acc x -> acc + x) 0 xs in
  if s == 5 then perform IO::write_string "Y" else perform IO::write_string "N""#;
        let mut check_work = 1 << 21;
        let analysis = check(source, "list", Planning::Guarded, 1, &mut check_work).unwrap();
        for (spec, error) in [
            (
                SpecializationLimits { bodies: 0, ..SPEC },
                SpecializationFailure::BodyLimit,
            ),
            (
                SpecializationLimits { pending: 0, ..SPEC },
                SpecializationFailure::PendingLimit,
            ),
            (
                SpecializationLimits {
                    operations: 0,
                    ..SPEC
                },
                SpecializationFailure::OperationLimit,
            ),
            (
                SpecializationLimits { calls: 0, ..SPEC },
                SpecializationFailure::CallLimit,
            ),
            (
                SpecializationLimits { bytes: 0, ..SPEC },
                SpecializationFailure::StorageLimit,
            ),
            (
                SpecializationLimits { bytes: 128, ..SPEC },
                SpecializationFailure::StorageLimit,
            ),
        ] {
            let mut work = 10_000_000;
            assert_eq!(
                core_wat(&analysis, &mut work, spec, LIMITS),
                Err(Failure::Specialization(error))
            );
        }
        let mut work = 10_000_000;
        assert!(core_wat(&analysis, &mut work, SPEC, LIMITS).is_ok());

        let mut low = 0usize;
        let mut high = 1 << 20;
        while low < high {
            let mid = low + (high - low) / 2;
            let mut work = 10_000_000;
            if core_wat(
                &analysis,
                &mut work,
                SpecializationLimits { bytes: mid, ..SPEC },
                LIMITS,
            )
            .is_ok()
            {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        assert!(low > 0);
        let mut work = 10_000_000;
        assert!(core_wat(
            &analysis,
            &mut work,
            SpecializationLimits { bytes: low, ..SPEC },
            LIMITS
        )
        .is_ok());
        let mut work = 10_000_000;
        assert_eq!(
            core_wat(
                &analysis,
                &mut work,
                SpecializationLimits {
                    bytes: low - 1,
                    ..SPEC
                },
                LIMITS
            ),
            Err(Failure::Specialization(SpecializationFailure::StorageLimit))
        );

        let chain = "let a = [] let b = a let c = b let main () = let _ = (1, 2) in let x = c in let xs = List::map (func n -> n + 1) x in let _ = List::fold (func acc n -> acc + n) 0 xs in ()";
        let mut check_work = 1 << 21;
        let analysis = check(chain, "list", Planning::Guarded, 1, &mut check_work).unwrap();
        let mut work = 10_000_000;
        assert_eq!(
            core_wat(
                &analysis,
                &mut work,
                SpecializationLimits { pending: 3, ..SPEC },
                LIMITS
            ),
            Err(Failure::Specialization(SpecializationFailure::PendingLimit))
        );
        let mut work = 10_000_000;
        assert!(core_wat(&analysis, &mut work, SPEC, LIMITS).is_ok());
    }
}
