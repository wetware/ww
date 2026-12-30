//! ABI v2 core command emission from the shared typed compilation plan.
//! One pipeline handles scalar, byte, string, control-flow and managed values
//! through type-directed layouts; there is no whole-program backend router.
pub use super::specialize::Failure as SpecializationFailure;
pub use super::specialize::Limits as SpecializationLimits;
use super::specialize::{
    Action, BranchResult, ByteAction, CallArgs, IfAction, PatternPlanKind, Plan,
    ShortCircuitAction, TempId, TypedFailure,
};
pub use super::Failure as IrFailure;
use super::Symbol;
use super::{Machine, Node, Op, Program, TypeId, TypeKey, ValueKind};
use crate::analysis::{Analysis, ProjectionField};
use crate::Comparison;
use std::collections::HashMap;
use std::fmt;

mod adt;
mod equal;
mod ranges;
mod read;

/// Match the command stage ceiling without a dependency on WASI stdio.
pub const STAGE_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Includes the entry wrapper and any imported/helper function.
    pub functions: usize,
    /// Machine slots per activation, including arguments and locals.
    pub locals: usize,
    /// Planned actions, including erased unit actions.
    pub operations: usize,
    /// Binding/temporary locals and control scratch. Output is separate.
    pub scratch_bytes: usize,
    /// Maximum core text bytes, capped at STAGE_LIMIT even for larger values.
    pub output_bytes: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Ir(IrFailure),
    Specialization(SpecializationFailure),
    Emission(EmitFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmitFailure {
    WorkLimit,
    FunctionLimit,
    LocalLimit,
    OperationLimit,
    ScratchLimit,
    OutputLimit,
    Allocation,
    InvalidPlan { action: usize },
}

use EmitFailure::*;

const STRING_START: usize = 32 + 4096;
const SCRATCH_ENTRY: usize = 16;

type EmitResult<T> = std::result::Result<T, EmitFailure>;

/// Consume committed judgments and lower them once through the shared checked
/// IR and typed plan, then emit representation-specific core WAT.
pub fn core_wat(
    analysis: &Analysis<'_>,
    work: &mut u32,
    specialization: SpecializationLimits,
    limits: Limits,
) -> std::result::Result<String, Failure> {
    let ir = Program::build(analysis, work).map_err(Failure::Ir)?;
    let plan = Plan::build(&ir, work, specialization).map_err(Failure::Specialization)?;
    emit(&plan, work, limits).map_err(Failure::Emission)
}

pub(crate) fn emit(plan: &Plan<'_>, work: &mut u32, limits: Limits) -> EmitResult<String> {
    Emitter::new(plan, work, limits).run()
}

#[derive(Clone, Copy)]
struct Storage {
    kind: ValueKind,
    locals: [usize; 2],
    len: u8,
}

#[derive(Clone, Copy)]
enum Frame {
    If {
        node: usize,
        base: usize,
        kind: ValueKind,
        else_seen: bool,
    },
    ShortCircuit {
        node: usize,
        base: usize,
        else_seen: bool,
    },
    Match {
        node: usize,
        base: usize,
        result: ValueKind,
        done: usize,
        subject: TempId,
        next_arm: u32,
    },
    Arm {
        node: usize,
        arm: u32,
        base: usize,
    },
}

fn node_key(node: &Node<'_>) -> usize {
    node as *const Node<'_> as usize
}

struct FunctionCtx {
    params: Vec<Machine>,
    locals: Vec<Machine>,
    next_local: usize,
    body: String,
    bindings: HashMap<Symbol, Storage>,
    temps: HashMap<TempId, Storage>,
    stack: Vec<ValueKind>,
    frames: Vec<Frame>,
    byte_temp: Option<Storage>,
    shift_temps: Option<[Storage; 2]>,
    scratch_limit: usize,
    scratch_live: usize,
    wrapper: bool,
    result: ValueKind,
    current_action: usize,
    next_label: usize,
}

impl FunctionCtx {
    fn claim(&mut self, units: usize) -> EmitResult<()> {
        let bytes = units.checked_mul(SCRATCH_ENTRY).ok_or(ScratchLimit)?;
        let live = self.scratch_live.checked_add(bytes).ok_or(ScratchLimit)?;
        if live > self.scratch_limit {
            return Err(ScratchLimit);
        }
        self.scratch_live = live;
        Ok(())
    }

    fn release(&mut self, units: usize) {
        let bytes = units.saturating_mul(SCRATCH_ENTRY);
        self.scratch_live = self.scratch_live.saturating_sub(bytes);
    }

    fn push_stack(&mut self, kind: ValueKind) -> EmitResult<()> {
        self.claim(1)?;
        if self.stack.len() == self.stack.capacity() {
            self.stack.try_reserve(1).map_err(|_| Allocation)?;
        }
        self.stack.push(kind);
        Ok(())
    }

    fn pop_stack(&mut self) -> Option<ValueKind> {
        let kind = self.stack.pop()?;
        self.release(1);
        Some(kind)
    }

    fn truncate_stack(&mut self, len: usize) {
        if len < self.stack.len() {
            let removed = self.stack.len() - len;
            self.stack.truncate(len);
            self.release(removed);
        }
    }

    fn push_frame(&mut self, frame: Frame) -> EmitResult<()> {
        self.claim(1)?;
        if self.frames.len() == self.frames.capacity() {
            self.frames.try_reserve(1).map_err(|_| Allocation)?;
        }
        self.frames.push(frame);
        Ok(())
    }

    fn pop_frame(&mut self) -> Option<Frame> {
        let frame = self.frames.pop()?;
        self.release(1);
        Some(frame)
    }
}

struct StackBuf<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl fmt::Write for StackBuf<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let bytes = text.as_bytes();
        if self.len + bytes.len() > self.buf.len() {
            return Err(fmt::Error);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

struct Emitter<'p, 'w> {
    plan: &'p Plan<'p>,
    work: &'w mut u32,
    limits: Limits,
    data: Vec<u8>,
    uses_read: bool,
    uses_write: bool,
    uses_equal: bool,
    ranges: ranges::Helpers,
    uses_memory: bool,
}

impl<'p, 'w> Emitter<'p, 'w> {
    fn new(plan: &'p Plan<'p>, work: &'w mut u32, limits: Limits) -> Self {
        Self {
            plan,
            work,
            limits,
            data: Vec::new(),
            uses_read: false,
            uses_write: false,
            uses_equal: false,
            ranges: ranges::Helpers::default(),
            uses_memory: false,
        }
    }

    fn charge(&mut self, units: usize) -> EmitResult<()> {
        if units > *self.work as usize {
            *self.work = 0;
            return Err(WorkLimit);
        }
        *self.work -= units as u32;
        Ok(())
    }

    fn append_str(&mut self, target: &mut String, text: &str) -> EmitResult<()> {
        let cap = self.limits.output_bytes.min(STAGE_LIMIT);
        let needed = target.len().checked_add(text.len()).ok_or(OutputLimit)?;
        if needed > cap {
            return Err(OutputLimit);
        }
        self.charge(text.len())?;
        if needed > target.capacity() {
            let desired = needed
                .max(target.capacity().saturating_mul(2))
                .min(cap)
                .max(needed);
            target
                .try_reserve(desired.saturating_sub(target.len()))
                .map_err(|_| Allocation)?;
        }
        target.push_str(text);
        Ok(())
    }

    fn fmt_append(&mut self, target: &mut String, args: fmt::Arguments<'_>) -> EmitResult<()> {
        let mut buffer = [0u8; 512];
        let mut writer = StackBuf {
            buf: &mut buffer,
            len: 0,
        };
        if fmt::Write::write_fmt(&mut writer, args).is_err() {
            return Err(OutputLimit);
        }
        let len = writer.len;
        let text = std::str::from_utf8(&buffer[..len]).map_err(|_| OutputLimit)?;
        self.append_str(target, text)
    }

    fn fmt_line(&mut self, target: &mut String, args: fmt::Arguments<'_>) -> EmitResult<()> {
        self.fmt_append(target, args)?;
        self.append_str(target, "\n")
    }

    fn instr(&mut self, ctx: &mut FunctionCtx, args: fmt::Arguments<'_>) -> EmitResult<()> {
        self.append_str(&mut ctx.body, "    ")?;
        self.fmt_line(&mut ctx.body, args)
    }

    fn invalid(&self, ctx: &FunctionCtx) -> EmitFailure {
        InvalidPlan {
            action: ctx.current_action,
        }
    }

    fn width(&self, kind: ValueKind) -> usize {
        kind.width(&self.plan.types)
    }

    fn function_offset(&self) -> usize {
        usize::from(self.uses_write)
            + 2 * usize::from(self.uses_read)
            + self.ranges.count()
            + usize::from(self.uses_equal)
    }

    fn machine_slot(&self, kind: ValueKind, index: usize) -> Machine {
        match kind {
            ValueKind::Scalar(crate::ir::Scalar::Unit) => unreachable!("unit has no slots"),
            ValueKind::Scalar(crate::ir::Scalar::Text | crate::ir::Scalar::Bytes) => {
                debug_assert!(index < 2);
                Machine::I32
            }
            ValueKind::Scalar(crate::ir::Scalar::I32 | crate::ir::Scalar::Bool)
            | ValueKind::Byte
            | ValueKind::OptionByte => {
                debug_assert_eq!(index, 0);
                Machine::I32
            }
            ValueKind::Managed(type_id) => {
                debug_assert_eq!(index, 0);
                Machine::Ref(type_id)
            }
        }
    }

    fn append_machine_type(&mut self, target: &mut String, machine: Machine) -> EmitResult<()> {
        match machine {
            Machine::I32 => self.append_str(target, "i32"),
            Machine::Ref(type_id) => {
                self.fmt_append(target, format_args!("(ref null $t{})", type_id.0))
            }
        }
    }

    fn append_result_header(&mut self, target: &mut String, kind: ValueKind) -> EmitResult<()> {
        let width = self.width(kind);
        if width == 0 {
            return Ok(());
        }
        self.append_str(target, " (result")?;
        for index in 0..width {
            self.append_str(target, " ")?;
            let machine = self.machine_slot(kind, index);
            self.append_machine_type(target, machine)?;
        }
        self.append_str(target, ")")
    }

    fn alloc_storage(&mut self, ctx: &mut FunctionCtx, kind: ValueKind) -> EmitResult<Storage> {
        let width = self.width(kind);
        let needed = ctx.next_local.checked_add(width).ok_or(LocalLimit)?;
        if needed > self.limits.locals {
            return Err(LocalLimit);
        }
        ctx.claim(width)?;
        let mut locals = [0usize; 2];
        for (index, slot) in locals[..width].iter_mut().enumerate() {
            let id = ctx.next_local;
            ctx.next_local += 1;
            *slot = id;
            let machine = self.machine_slot(kind, index);
            ctx.locals.try_reserve(1).map_err(|_| Allocation)?;
            ctx.locals.push(machine);
        }
        self.charge(width + 1)?;
        Ok(Storage {
            kind,
            locals,
            len: width as u8,
        })
    }

    fn alloc_param_storage(
        &mut self,
        ctx: &mut FunctionCtx,
        kind: ValueKind,
    ) -> EmitResult<Storage> {
        let width = self.width(kind);
        let needed = ctx.next_local.checked_add(width).ok_or(LocalLimit)?;
        // wasmparser's MAX_WASM_FUNCTION_PARAMS counts machine slots,
        // including hidden captures and both halves of a string.
        const MAX_WASM_FUNCTION_PARAMS: usize = 1_000;
        if needed > self.limits.locals.min(MAX_WASM_FUNCTION_PARAMS) {
            return Err(LocalLimit);
        }
        ctx.claim(width)?;
        let mut locals = [0usize; 2];
        for (index, slot) in locals[..width].iter_mut().enumerate() {
            let id = ctx.next_local;
            ctx.next_local += 1;
            *slot = id;
            let machine = self.machine_slot(kind, index);
            ctx.params.try_reserve(1).map_err(|_| Allocation)?;
            ctx.params.push(machine);
        }
        self.charge(width + 1)?;
        Ok(Storage {
            kind,
            locals,
            len: width as u8,
        })
    }

    fn bind_storage(
        &mut self,
        ctx: &mut FunctionCtx,
        binding: Symbol,
        kind: ValueKind,
    ) -> EmitResult<Storage> {
        if let Some(storage) = ctx.bindings.get(&binding).copied() {
            if storage.kind != kind {
                return Err(self.invalid(ctx));
            }
            return Ok(storage);
        }
        let storage = self.alloc_storage(ctx, kind)?;
        ctx.claim(1)?;
        ctx.bindings.try_reserve(1).map_err(|_| Allocation)?;
        ctx.bindings.insert(binding, storage);
        Ok(storage)
    }

    fn lookup_binding_storage(&self, ctx: &FunctionCtx, binding: Symbol) -> EmitResult<Storage> {
        ctx.bindings
            .get(&binding)
            .copied()
            .ok_or_else(|| self.invalid(ctx))
    }

    fn ensure_temp(&mut self, ctx: &mut FunctionCtx, temp: TempId) -> EmitResult<Storage> {
        if let Some(storage) = ctx.temps.get(&temp).copied() {
            return Ok(storage);
        }
        let kind = *self
            .plan
            .temps
            .get(temp.0 as usize)
            .ok_or_else(|| self.invalid(ctx))?;
        let storage = self.alloc_storage(ctx, kind)?;
        ctx.claim(1)?;
        ctx.temps.try_reserve(1).map_err(|_| Allocation)?;
        ctx.temps.insert(temp, storage);
        Ok(storage)
    }

    fn load_storage(&mut self, ctx: &mut FunctionCtx, storage: Storage) -> EmitResult<()> {
        for index in 0..storage.len as usize {
            let local = storage.locals[index];
            self.instr(ctx, format_args!("local.get {local}"))?;
        }
        Ok(())
    }

    fn store_storage(&mut self, ctx: &mut FunctionCtx, storage: Storage) -> EmitResult<()> {
        for index in (0..storage.len as usize).rev() {
            let local = storage.locals[index];
            self.instr(ctx, format_args!("local.set {local}"))?;
        }
        Ok(())
    }

    fn drop_kind(&mut self, ctx: &mut FunctionCtx, kind: ValueKind) -> EmitResult<()> {
        for _ in 0..self.width(kind) {
            self.instr(ctx, format_args!("drop"))?;
        }
        Ok(())
    }

    fn pop(&self, ctx: &mut FunctionCtx) -> EmitResult<ValueKind> {
        ctx.pop_stack().ok_or_else(|| self.invalid(ctx))
    }

    fn pop_expect(&self, ctx: &mut FunctionCtx, expected: ValueKind) -> EmitResult<ValueKind> {
        let actual = self.pop(ctx)?;
        if actual != expected {
            return Err(self.invalid(ctx));
        }
        Ok(actual)
    }

    fn default_values(&mut self, ctx: &mut FunctionCtx, kind: ValueKind) -> EmitResult<()> {
        match kind {
            ValueKind::Scalar(crate::ir::Scalar::Unit) => {}
            ValueKind::Scalar(crate::ir::Scalar::Text | crate::ir::Scalar::Bytes) => {
                self.instr(ctx, format_args!("i32.const 0"))?;
                self.instr(ctx, format_args!("i32.const 0"))?;
            }
            ValueKind::Scalar(crate::ir::Scalar::I32 | crate::ir::Scalar::Bool)
            | ValueKind::Byte
            | ValueKind::OptionByte => {
                self.instr(ctx, format_args!("i32.const 0"))?;
            }
            ValueKind::Managed(type_id) => {
                self.instr(ctx, format_args!("ref.null $t{}", type_id.0))?;
            }
        }
        Ok(())
    }

    // The host returns a status, not a language failure ID. Keep the
    // selected alternative across calls. Only the wrapper erases it.
    fn fail_if(&mut self, ctx: &mut FunctionCtx, action: ByteAction) -> EmitResult<()> {
        let tag = match action.failure().ok_or_else(|| self.invalid(ctx))? {
            TypedFailure::ReadError => 1,
            TypedFailure::WriteError => 2,
        };
        self.instr(ctx, format_args!("if"))?;
        self.instr(ctx, format_args!("i32.const {tag}"))?;
        self.instr(ctx, format_args!("global.set $exit"))?;
        self.instr(ctx, format_args!("end"))?;
        self.failure_check(ctx)
    }

    fn failure_check(&mut self, ctx: &mut FunctionCtx) -> EmitResult<()> {
        if !self.plan.needs_failure {
            return Ok(());
        }
        self.instr(ctx, format_args!("global.get $exit"))?;
        self.instr(ctx, format_args!("if"))?;
        if ctx.wrapper {
            self.instr(ctx, format_args!("i32.const 1"))?;
        } else {
            self.default_values(ctx, ctx.result)?;
        }
        self.instr(ctx, format_args!("return"))?;
        self.instr(ctx, format_args!("end"))?;
        Ok(())
    }

    fn literal_range(&mut self, text: &[u8]) -> EmitResult<(usize, usize)> {
        self.uses_memory = true;
        let offset = STRING_START
            .checked_add(self.data.len())
            .ok_or(OutputLimit)?;
        let needed = self.data.len().checked_add(text.len()).ok_or(OutputLimit)?;
        let encoded = encoded_len(text).ok_or(OutputLimit)?;
        if needed > self.limits.output_bytes.min(STAGE_LIMIT) {
            return Err(OutputLimit);
        }
        self.charge(text.len() + encoded)?;
        if needed > self.data.capacity() {
            let limit = self.limits.output_bytes.min(STAGE_LIMIT);
            let desired = needed
                .max(self.data.capacity().saturating_mul(2))
                .min(limit)
                .max(needed);
            self.data
                .try_reserve(desired.saturating_sub(self.data.len()))
                .map_err(|_| Allocation)?;
        }
        self.data.extend_from_slice(text);
        Ok((offset, text.len()))
    }

    fn new_function_ctx(&mut self, body: &super::specialize::Body<'p>) -> EmitResult<FunctionCtx> {
        let mut ctx = FunctionCtx {
            params: Vec::new(),
            locals: Vec::new(),
            next_local: 0,
            body: String::new(),
            bindings: HashMap::new(),
            temps: HashMap::new(),
            stack: Vec::new(),
            frames: Vec::new(),
            byte_temp: None,
            shift_temps: None,
            scratch_limit: self.limits.scratch_bytes,
            scratch_live: 0,
            wrapper: false,
            result: body.result,
            current_action: 0,
            next_label: 0,
        };
        ctx.params
            .try_reserve_exact(body.params.len() + body.captures.len())
            .map_err(|_| Allocation)?;
        ctx.bindings
            .try_reserve(body.params.len() + body.captures.len())
            .map_err(|_| Allocation)?;
        for param in &body.params {
            let storage = self.alloc_param_storage(&mut ctx, param.kind)?;
            if let Some(binding) = param.binding {
                ctx.claim(1)?;
                ctx.bindings.insert(binding, storage);
            }
        }
        for capture in &body.captures {
            let storage = self.alloc_param_storage(&mut ctx, capture.kind)?;
            ctx.claim(1)?;
            ctx.bindings.insert(capture.binding, storage);
        }
        Ok(ctx)
    }

    fn finish_ctx(
        &mut self,
        ctx: &mut FunctionCtx,
        export: Option<&str>,
        index: Option<usize>,
    ) -> EmitResult<String> {
        let mut out = String::new();
        if let Some(name) = export {
            self.fmt_append(
                &mut out,
                format_args!("  (func (export \"{name}\") (result i32)"),
            )?;
        } else {
            let _ = index.ok_or_else(|| self.invalid(ctx))?;
            self.append_str(&mut out, "  (func")?;
            if !ctx.params.is_empty() {
                self.append_str(&mut out, " (param")?;
                for machine in &ctx.params {
                    self.append_str(&mut out, " ")?;
                    self.append_machine_type(&mut out, *machine)?;
                }
                self.append_str(&mut out, ")")?;
            }
            self.append_result_header(&mut out, ctx.result)?;
        }
        for machine in &ctx.locals {
            self.append_str(&mut out, " (local ")?;
            self.append_machine_type(&mut out, *machine)?;
            self.append_str(&mut out, ")")?;
        }
        self.append_str(&mut out, "\n")?;
        self.append_str(&mut out, &ctx.body)?;
        self.append_str(&mut out, "  )\n")?;
        Ok(out)
    }

    fn load_target_captures(&mut self, ctx: &mut FunctionCtx, target: usize) -> EmitResult<()> {
        let count = self.plan.bodies[target].captures.len();
        for index in 0..count {
            let capture = self.plan.bodies[target].captures[index];
            let storage = self.lookup_binding_storage(ctx, capture.binding)?;
            if storage.kind != capture.kind {
                return Err(self.invalid(ctx));
            }
            self.load_storage(ctx, storage)?;
        }
        Ok(())
    }

    fn invoke_target(
        &mut self,
        ctx: &mut FunctionCtx,
        target: usize,
        tail: bool,
    ) -> EmitResult<ValueKind> {
        let body = self
            .plan
            .bodies
            .get(target)
            .ok_or_else(|| self.invalid(ctx))?;
        let result = body.result;
        let fallible = body.fallible;
        self.load_target_captures(ctx, target)?;
        let index = target + self.function_offset();
        if tail {
            if ctx.wrapper || ctx.result != result || !ctx.stack.is_empty() {
                return Err(self.invalid(ctx));
            }
            // The callee already returns the same default value on failure.
            // Leave $exit set for the nearest non-tail caller or wrapper.
            self.instr(ctx, format_args!("return_call {index}"))?;
            return Ok(result);
        }
        self.instr(ctx, format_args!("call {index}"))?;
        if fallible {
            let temp = self.alloc_storage(ctx, result)?;
            if result != ValueKind::UNIT {
                self.store_storage(ctx, temp)?;
            }
            self.failure_check(ctx)?;
            if result != ValueKind::UNIT {
                self.load_storage(ctx, temp)?;
            }
        }
        Ok(result)
    }

    fn note_requirements(&mut self, action: &Action<'_>) -> EmitResult<()> {
        self.charge(1)?;
        match action {
            Action::Value(node, kind)
                if kind.is_byte_range() && matches!(node.op, Op::String(_) | Op::Bytes(_)) =>
            {
                self.uses_memory = true;
            }
            Action::Range(op) => self.ranges.require(*op),
            Action::Byte(ByteAction::ReadOrFail) => {
                self.uses_read = true;
                self.uses_memory = true;
            }
            Action::Byte(ByteAction::WriteOrFail | ByteAction::WriteStringOrFail) => {
                self.uses_write = true;
                self.uses_memory = true;
            }
            Action::Compare(node, kind) if kind.is_byte_range() => {
                if let Op::Compare { comparison, .. } = node.op {
                    if matches!(
                        comparison,
                        crate::Comparison::Equal | crate::Comparison::NotEqual
                    ) {
                        self.uses_equal = true;
                        self.uses_memory = true;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn run(mut self) -> EmitResult<String> {
        for action in &self.plan.init {
            self.note_requirements(action)?;
        }
        for body in &self.plan.bodies {
            for action in &body.actions {
                self.note_requirements(action)?;
            }
        }
        if self.plan.bodies.len() + 1 > self.limits.functions {
            return Err(FunctionLimit);
        }
        let total_actions = self
            .plan
            .bodies
            .iter()
            .map(|body| body.actions.len())
            .sum::<usize>()
            .checked_add(self.plan.init.len())
            .ok_or(OperationLimit)?;
        if total_actions > self.limits.operations {
            return Err(OperationLimit);
        }
        let mut bodies: Vec<String> = Vec::new();
        bodies
            .try_reserve_exact(self.plan.bodies.len())
            .map_err(|_| Allocation)?;
        for (index, body) in self.plan.bodies.iter().enumerate() {
            let mut ctx = self.new_function_ctx(body)?;
            for (action_index, action) in body.actions.iter().enumerate() {
                ctx.current_action = action_index;
                self.emit_action(&mut ctx, action)?;
            }
            if !ctx.frames.is_empty() || ctx.stack.len() != 1 || ctx.stack[0] != body.result {
                return Err(InvalidPlan {
                    action: body.actions.len(),
                });
            }
            let text = self.finish_ctx(&mut ctx, None, Some(index))?;
            bodies.push(text);
        }
        let wrapper = self.emit_wrapper()?;

        let functions = 1 + self.plan.bodies.len() + self.function_offset();
        if functions > self.limits.functions {
            return Err(FunctionLimit);
        }
        let pages = ((STRING_START + self.data.len()).div_ceil(65536)).max(1);
        let memory =
            self.uses_read || self.uses_write || self.uses_equal || self.ranges.count() != 0;
        let mut out = String::new();
        self.append_str(&mut out, "(module\n")?;
        if self.uses_write {
            self.append_str(
                &mut out,
                "  (import \"glia.command.v2\" \"write\" (func (param i32 i32) (result i32)))\n",
            )?;
        }
        if self.uses_read {
            self.append_str(&mut out, read::IMPORT)?;
        }
        if self.uses_read || self.uses_write {
            self.fmt_append(
                &mut out,
                format_args!("  (import \"glia.data.v2\" \"memory\" (memory {pages}))\n"),
            )?;
        } else if memory {
            self.fmt_append(&mut out, format_args!("  (memory {pages})\n"))?;
        }
        if memory && !self.data.is_empty() {
            self.fmt_append(
                &mut out,
                format_args!("  (data (i32.const {STRING_START}) \""),
            )?;
            let data_len = self.data.len();
            for index in 0..data_len {
                let byte = self.data[index];
                match byte {
                    32..=126 if !matches!(byte, b'\\' | b'"') => {
                        let ch = [byte];
                        let text = std::str::from_utf8(&ch).map_err(|_| OutputLimit)?;
                        self.append_str(&mut out, text)?;
                    }
                    _ => {
                        const HEX: &[u8; 16] = b"0123456789abcdef";
                        let escape = [b'\\', HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]];
                        let text = std::str::from_utf8(&escape).map_err(|_| OutputLimit)?;
                        self.append_str(&mut out, text)?;
                    }
                }
            }
            self.append_str(&mut out, "\")\n")?;
        }
        if self.plan.types.managed_ids().next().is_some() {
            self.append_str(&mut out, "  (rec\n")?;
            let mut types: Vec<TypeId> = Vec::new();
            types
                .try_reserve(self.plan.types.len())
                .map_err(|_| Allocation)?;
            for id in self.plan.types.managed_ids() {
                types.push(id);
            }
            if types.iter().any(|&id| {
                matches!(
                    self.plan.types.key(id),
                    TypeKey::Tuple(_) | TypeKey::Nominal(..)
                )
            }) {
                self.append_str(&mut out, adt::FIELD)?;
            }
            for id in types {
                match self.plan.types.key(id) {
                    TypeKey::Tuple(_) => {
                        self.fmt_line(
                            &mut out,
                            format_args!("    (type $t{} (array (mut (ref null $field))))", id.0),
                        )?;
                        continue;
                    }
                    TypeKey::Nominal(..) => {
                        self.fmt_line(
                            &mut out,
                            format_args!(
                                "    (type $t{} (struct (field (ref null $field)) (field i32)))",
                                id.0
                            ),
                        )?;
                        continue;
                    }
                    _ => {}
                }
                let count = self.plan.types.managed_field_count(id);
                if count == 0 {
                    self.fmt_append(&mut out, format_args!("    (type $t{} (struct))\n", id.0))?;
                } else {
                    self.fmt_append(&mut out, format_args!("    (type $t{} (struct", id.0))?;
                    for index in 0..count {
                        let machine = self.plan.types.managed_field_machine(id, index);
                        self.append_str(&mut out, " (field ")?;
                        self.append_machine_type(&mut out, machine)?;
                        self.append_str(&mut out, ")")?;
                    }
                    self.append_str(&mut out, "))\n")?;
                }
            }
            self.append_str(&mut out, "  )\n")?;
        }
        if self.plan.needs_failure {
            self.append_str(&mut out, "  (global $exit (mut i32) (i32.const 0))\n")?;
        }
        if self.uses_read {
            self.append_str(&mut out, read::READER)?;
        }
        if self.uses_equal {
            self.append_str(&mut out, equal::HELPER)?;
        }
        self.range_helpers(&mut out)?;
        for text in bodies {
            self.append_str(&mut out, &text)?;
        }
        self.append_str(&mut out, &wrapper)?;
        self.append_str(&mut out, ")\n")?;
        Ok(out)
    }

    fn emit_wrapper(&mut self) -> EmitResult<String> {
        let mut ctx = FunctionCtx {
            params: Vec::new(),
            locals: Vec::new(),
            next_local: 0,
            body: String::new(),
            bindings: HashMap::new(),
            temps: HashMap::new(),
            stack: Vec::new(),
            frames: Vec::new(),
            byte_temp: None,
            shift_temps: None,
            scratch_limit: self.limits.scratch_bytes,
            scratch_live: 0,
            wrapper: true,
            result: ValueKind::UNIT,
            current_action: 0,
            next_label: 0,
        };
        if self.uses_read {
            self.append_str(&mut ctx.body, read::RESET)?;
        }
        if self.plan.needs_failure {
            self.instr(&mut ctx, format_args!("i32.const 0"))?;
            self.instr(&mut ctx, format_args!("global.set $exit"))?;
        }
        for (index, action) in self.plan.init.iter().enumerate() {
            ctx.current_action = index;
            self.emit_action(&mut ctx, action)?;
        }
        if !ctx.frames.is_empty() || !ctx.stack.is_empty() {
            return Err(InvalidPlan {
                action: self.plan.init.len(),
            });
        }
        ctx.current_action = self.plan.init.len();
        let entry = self.plan.entry;
        let body = self
            .plan
            .bodies
            .get(entry)
            .ok_or_else(|| self.invalid(&ctx))?;
        let entry_params = body.params.len();
        let entry_result = body.result;
        let entry_captures = body.captures.len();
        if entry_params != 1
            || body.params[0].kind != ValueKind::UNIT
            || entry_result != ValueKind::UNIT
        {
            return Err(InvalidPlan {
                action: self.plan.init.len(),
            });
        }
        for index in 0..entry_captures {
            let capture = self.plan.bodies[entry].captures[index];
            let storage = self.lookup_binding_storage(&ctx, capture.binding)?;
            if storage.kind != capture.kind {
                return Err(self.invalid(&ctx));
            }
            self.load_storage(&mut ctx, storage)?;
        }
        let index = entry + self.function_offset();
        self.instr(&mut ctx, format_args!("call {index}"))?;
        if self.plan.needs_failure {
            self.failure_check(&mut ctx)?;
        }
        self.instr(&mut ctx, format_args!("i32.const 0"))?;
        self.finish_ctx(&mut ctx, Some("glia_main_v2"), None)
    }
}

fn encoded_len(bytes: &[u8]) -> Option<usize> {
    let mut len = 0usize;
    for &byte in bytes {
        len = len.checked_add(
            if (32..=126).contains(&byte) && !matches!(byte, b'\\' | b'"') {
                1
            } else {
                3
            },
        )?;
    }
    Some(len)
}

include!("command_emit.rs");

#[cfg(test)]
mod ceiling_tests {
    use super::*;
    use crate::types::Planning;

    #[test]
    fn output_ceiling_applies_with_unlimited_caller_allowance() {
        let mut work = 1_000_000;
        let analysis = crate::analysis::analyze_with_planning(
            "let main () = ()",
            1,
            &mut work,
            Planning::Guarded,
        )
        .unwrap();
        let program = super::super::Program::build(&analysis, &mut work).unwrap();
        let plan = super::super::specialize::Plan::build(
            &program,
            &mut work,
            super::super::specialize::Limits::default(),
        )
        .unwrap();
        let mut work = u32::MAX;
        let mut emitter = Emitter::new(
            &plan,
            &mut work,
            Limits {
                functions: 16,
                locals: 16,
                operations: 100,
                scratch_bytes: 1 << 16,
                output_bytes: usize::MAX,
            },
        );
        let chunk = " ".repeat(8192);
        let mut target = String::new();
        for _ in 0..STAGE_LIMIT / chunk.len() {
            emitter.append_str(&mut target, &chunk).unwrap();
        }
        assert_eq!(target.len(), STAGE_LIMIT);
        assert_eq!(emitter.append_str(&mut target, " "), Err(OutputLimit));
        assert_eq!(target.len(), STAGE_LIMIT);
    }
}
