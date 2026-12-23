//! ABI v2 scalar and byte commands. Only complete core text crosses this boundary.
use super::specialize::{Action, ByteAction, Plan, Scalar, ValueKind};
use super::{ArithmeticOperator, Id, Initializer, Op, Program, Step};
use crate::analysis::Analysis;
use crate::types::BindingId;
use crate::Operator;
use std::io::Write;

pub use super::specialize::{Failure as SpecializationFailure, Limits as SpecializationLimits};
pub use super::Failure as IrFailure;

mod read;
mod strings;
mod write;
use write::{Fold, Phase};

#[cfg(test)]
mod tests;

/// Match the command stage ceiling without a dependency on WASI stdio.
pub const STAGE_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Includes the entry wrapper and any imported function.
    pub functions: usize,
    /// Machine slots per activation, including the argument.
    pub locals: usize,
    /// Planned actions, including erased unit actions.
    pub operations: usize,
    /// Binding table, conditional regions and suspended operands. Output is separate.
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

#[derive(Debug, PartialEq, Eq)]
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
use Scalar::{Unit, I32};
type Result<T> = std::result::Result<T, EmitFailure>;

/// Consume committed judgments. Share the remaining work allowance across all
/// three phases. A failed attempt publishes no text and never refunds work.
pub fn core_wat(
    analysis: &Analysis<'_>,
    work: &mut u32,
    specialization: SpecializationLimits,
    limits: Limits,
) -> std::result::Result<String, Failure> {
    let ir = Program::build(analysis, work).map_err(Failure::Ir)?;
    if let Some(site) = ir.first_pair {
        return Err(Failure::Ir(IrFailure::Unsupported(site.clone())));
    }
    let plan = Plan::build(&ir, work, specialization).map_err(Failure::Specialization)?;
    // The logical plan admits more signatures than the command emitter.
    // Reject even discarded calls before producing any WAT.
    if let Some(span) = plan.first_text_call {
        return Err(Failure::Specialization(SpecializationFailure::Unsupported(
            crate::types::Origin {
                source: ir.revision,
                span: span.clone(),
            },
        )));
    }
    emit(&plan, work, limits).map_err(Failure::Emission)
}

#[derive(Clone, Copy)]
struct Local {
    binding: BindingId,
    owner: usize,
    storage: Storage,
}

#[derive(Clone, Copy)]
enum Storage {
    Slot(ValueKind, u32),
    Text { start: u32, len: u32 },
}

fn machine_value(kind: ValueKind) -> bool {
    !matches!(kind, ValueKind::Scalar(Unit) | ValueKind::TEXT)
}

struct Emitter<'a> {
    work: &'a mut u32,
    limits: Limits,
    locals: Vec<Option<Local>>,
    text: String,
    literal_cursor: Option<usize>,
}

fn charge(work: &mut u32, cost: usize) -> Result<()> {
    if cost > *work as usize {
        *work = 0;
        return Err(WorkLimit);
    }
    *work -= cost as u32;
    Ok(())
}

// Static maxima within one activation. A call replaces only its argument.
// The callee has its own operands. Neither count bounds runtime call depth.
#[derive(Default, Debug)]
struct Requirements {
    suspended: usize,
    logical: usize,
    machine: usize,
    instructions: usize,
    folds: usize,
    read: bool,
    write: bool,
    entry_io: bool,
    literal_bytes: usize,
}

impl Requirements {
    // All function imports precede the private reader and planned bodies.
    fn first_body(&self) -> usize {
        usize::from(self.write) + 2 * usize::from(self.read)
    }
}

fn requirements(plan: &Plan<'_>, work: &mut u32) -> Result<Requirements> {
    charge(work, plan.ops.len())?;
    // One entry call and one success tag. An effectful entry supplies that
    // tag itself so the wrapper can forward failure unchanged.
    let mut need = Requirements {
        instructions: 2,
        machine: 1,
        ..Default::default()
    };
    let mut depth = 0usize;
    let mut regions = 0usize;
    let mut string_output = false;
    let entry = plan
        .bodies
        .get(plan.entry)
        .ok_or(InvalidPlan { action: 0 })?;
    for (i, &action) in plan.ops.iter().enumerate() {
        let invalid = InvalidPlan { action: i };
        // Logical unit has no machine payload. Byte and Option Byte
        // each occupy one i32. Include transient operands within each action.
        let (current, instructions) = match action {
            Action::Declare(_) => (None, 0),
            Action::Value(_, ValueKind::Pair(_))
            | Action::Bind(_, ValueKind::Pair(_))
            | Action::SaveLeft(_)
            | Action::FinishPair(..) => return Err(invalid),
            Action::Value(node, ValueKind::TEXT) => {
                if let Op::String(text) = node.op {
                    need.literal_bytes = need
                        .literal_bytes
                        .checked_add(text.len())
                        .ok_or(OutputLimit)?;
                }
                (Some(ValueKind::TEXT), 0)
            }
            Action::Value(_, kind) => (Some(kind), usize::from(machine_value(kind))),
            Action::Bind(_, kind) => (None, usize::from(machine_value(kind))),
            Action::Byte(op) => match op {
                ByteAction::OfI32 { .. } => {
                    need.machine = need.machine.max(depth + 4);
                    (Some(ValueKind::OptionByte), 6)
                }
                ByteAction::Fallback(_) => {
                    regions += 1;
                    need.folds = need.folds.max(regions);
                    (None, 0)
                }
                ByteAction::Callback(_) => (None, 0),
                ByteAction::IfSome { .. } => {
                    need.machine = need.machine.max(depth + 2);
                    (None, 4)
                }
                ByteAction::End(_) => {
                    regions = regions.checked_sub(1).ok_or(invalid)?;
                    (Some(ValueKind::Scalar(Unit)), 1)
                }
                ByteAction::ReadOrFail(_)
                | ByteAction::WriteOrFail(_)
                | ByteAction::WriteStringOrFail(_) => {
                    if entry.ops.contains(&i) {
                        need.entry_io = true;
                    } else if !plan.init.contains(&i) {
                        return Err(invalid);
                    }
                    need.machine = need.machine.max(depth + 2);
                    if matches!(op, ByteAction::ReadOrFail(_)) {
                        need.read = true;
                        (Some(ValueKind::OptionByte), 9)
                    } else if let ByteAction::WriteStringOrFail(_) = op {
                        need.write = true;
                        string_output = true;
                        (Some(ValueKind::Scalar(Unit)), 7)
                    } else {
                        need.write = true;
                        (Some(ValueKind::Scalar(Unit)), 11)
                    }
                }
            },
            Action::Call { target, .. } => (
                Some(ValueKind::Scalar(
                    plan.bodies.get(target).ok_or(invalid)?.key.result,
                )),
                1,
            ),
            Action::BeginRhs(_) => {
                depth += 1;
                need.suspended = need.suspended.max(depth);
                (None, 0)
            }
            Action::Arithmetic(step) => match step.operator {
                ArithmeticOperator::Negate => {
                    // The temporary -1 is live above the current operand.
                    need.machine = need.machine.max(depth + 2);
                    (Some(ValueKind::Scalar(I32)), 2)
                }
                ArithmeticOperator::Infix(_) => {
                    depth = depth.checked_sub(1).ok_or(invalid)?;
                    (Some(ValueKind::Scalar(I32)), 1)
                }
            },
        };
        need.logical = need.logical.max(depth + usize::from(current.is_some()));
        need.machine = need
            .machine
            .max(depth + usize::from(current.is_some_and(machine_value)));
        need.instructions = need
            .instructions
            .checked_add(instructions)
            .ok_or(OperationLimit)?;
    }
    if depth != 0 || regions != 0 {
        return Err(InvalidPlan {
            action: plan.ops.len(),
        });
    }
    if !string_output {
        need.literal_bytes = 0;
    }
    if need.read {
        // One refill helper and one cursor reset per command, regardless
        // of the number of source operations. The helper has its own stack.
        need.instructions = need
            .instructions
            .checked_add(read::INSTRUCTIONS)
            .ok_or(OperationLimit)?;
        need.machine = need.machine.max(3);
    }
    Ok(need)
}

fn emit(plan: &Plan<'_>, work: &mut u32, limits: Limits) -> Result<String> {
    let count = plan.bodies.len();
    if count >= limits.functions || count >= u32::MAX as usize {
        return Err(FunctionLimit);
    }
    if plan.ops.len() > limits.operations {
        return Err(OperationLimit);
    }
    // The declaration follows its formal in the dense command binding table.
    charge(work, plan.program.definitions.len())?;
    let slots = plan
        .program
        .definitions
        .iter()
        .map(|d| d.binding.index as usize)
        .max()
        .and_then(|i| i.checked_add(1))
        .ok_or(InvalidPlan { action: 0 })?;
    let bytes = slots
        .checked_mul(size_of::<Option<Local>>())
        .ok_or(ScratchLimit)?;
    let remaining = limits
        .scratch_bytes
        .checked_sub(bytes)
        .ok_or(ScratchLimit)?;
    let mut suspended = Vec::new();
    let mut folds = Vec::new();
    let mut need = Requirements::default();
    if !plan.program.steps.is_empty() || plan.program.first_byte.is_some() {
        need = requirements(plan, work)?;
        let functions = count
            .checked_add(1 + need.first_body())
            .ok_or(FunctionLimit)?;
        if functions > limits.functions || functions > u32::MAX as usize {
            return Err(FunctionLimit);
        }
        let remaining = remaining
            .checked_sub(
                need.folds
                    .checked_mul(size_of::<Fold>())
                    .ok_or(ScratchLimit)?,
            )
            .ok_or(ScratchLimit)?;
        if need.suspended > remaining / size_of::<&Step>() {
            return Err(ScratchLimit);
        }
        // Account for emitted instructions and both peak operand counts
        // separately from the space reserved for validation references.
        charge(work, need.instructions)?;
        charge(work, need.logical)?;
        charge(work, need.machine)?;
        charge(work, need.suspended)?;
        charge(work, need.folds)?;
        folds
            .try_reserve_exact(need.folds)
            .map_err(|_| Allocation)?;
        suspended
            .try_reserve_exact(need.suspended)
            .map_err(|_| Allocation)?;
    }
    charge(work, slots)?;
    let mut locals = Vec::new();
    locals.try_reserve_exact(slots).map_err(|_| Allocation)?;
    locals.resize(slots, None);
    let mut e = Emitter {
        work,
        limits,
        locals,
        text: String::new(),
        literal_cursor: (need.literal_bytes != 0).then_some(strings::START),
    };
    e.put("(module\n")?;
    if need.write {
        e.put(write::WRITE)?;
    }
    if need.read {
        e.put(read::IMPORT)?;
    }
    if need.read || need.write {
        e.memory(plan, need.literal_bytes)?;
    }
    if need.read {
        charge(e.work, 1)?;
        e.put(read::READER)?;
    }
    let mut next = plan.init.end;
    if plan.init.start != 0
        || !plan.bodies.get(plan.entry).is_some_and(|body| {
            body.key.declaration == plan.program.entry
                && body.key.argument == Unit
                && body.key.result == Unit
        })
    {
        return Err(InvalidPlan { action: 0 });
    }
    for (number, body) in plan.bodies.iter().enumerate() {
        if body.ops.start != next || body.key.declaration != body.def.binding {
            return Err(InvalidPlan { action: next });
        }
        next = body.ops.end;
        e.function(plan, number, &mut suspended, &mut folds, &need)?;
    }
    if next != plan.ops.len() {
        return Err(InvalidPlan { action: next });
    }
    e.function(plan, count, &mut suspended, &mut folds, &need)?;
    if e.literal_cursor.unwrap_or(strings::START) - strings::START != need.literal_bytes {
        return Err(InvalidPlan { action: next });
    }
    e.put(")\n")?;
    Ok(e.text)
}

impl Emitter<'_> {
    // At most two output buffers overlap. Charge every byte appended and
    // every byte potentially copied, even if the allocator grows in place.
    fn put(&mut self, s: &str) -> Result<()> {
        let needed = self.text.len().checked_add(s.len()).ok_or(OutputLimit)?;
        let limit = self.limits.output_bytes.min(STAGE_LIMIT);
        if needed > limit {
            return Err(OutputLimit);
        }
        charge(self.work, s.len())?;
        if needed > self.text.capacity() {
            charge(self.work, self.text.len())?;
            let capacity = self
                .text
                .capacity()
                .saturating_mul(2)
                .max(128)
                .max(needed)
                .min(limit);
            self.text
                .try_reserve_exact(capacity - self.text.len())
                .map_err(|_| Allocation)?;
        }
        self.text.push_str(s);
        Ok(())
    }

    fn instruction(&mut self, op: &str, value: i64) -> Result<()> {
        self.number(op, value, "\n")
    }

    fn number(&mut self, op: &str, value: i64, suffix: &str) -> Result<()> {
        self.put(op)?;
        // Even i64::MIN fits with its sign and the longest static suffix.
        const WIDTH: usize = 24;
        let mut buf = [0; WIDTH];
        let mut dst = &mut buf[..];
        write!(dst, "{value}{suffix}").expect("bounded decimal operand");
        let len = WIDTH - dst.len();
        self.put(std::str::from_utf8(&buf[..len]).unwrap())
    }

    fn lookup(&self, owner: usize, binding: BindingId, action: usize) -> Result<Storage> {
        self.locals
            .get(binding.index as usize)
            .copied()
            .flatten()
            .filter(|l| l.owner == owner && l.binding == binding)
            .map(|l| l.storage)
            .ok_or(InvalidPlan { action })
    }

    fn bind(
        &mut self,
        owner: usize,
        binding: BindingId,
        storage: Storage,
        action: usize,
    ) -> Result<()> {
        let slot = self
            .locals
            .get_mut(binding.index as usize)
            .ok_or(InvalidPlan { action })?;
        if slot.is_some_and(|l| l.owner == owner) {
            return Err(InvalidPlan { action });
        }
        *slot = Some(Local {
            binding,
            owner,
            storage,
        });
        Ok(())
    }

    fn function<'p>(
        &mut self,
        plan: &Plan<'p>,
        owner: usize,
        suspended: &mut Vec<&'p Step>,
        folds: &mut Vec<Fold>,
        need: &Requirements,
    ) -> Result<()> {
        charge(self.work, 1)?;
        let body = plan.bodies.get(owner);
        let range = body.map_or_else(|| plan.init.clone(), |b| b.ops.clone());
        let invalid = InvalidPlan {
            action: range.start,
        };
        let actions = plan.ops.get(range.clone()).ok_or(invalid)?;
        let mut slots = 0u32;
        self.put("  (func")?;
        if let Some(b) = body {
            let Initializer::Function { parameter, .. } = b.def.kind else {
                return Err(InvalidPlan {
                    action: range.start,
                });
            };
            if b.key.argument == I32 {
                if parameter.is_none() {
                    return Err(InvalidPlan {
                        action: range.start,
                    });
                }
                self.put(" (param i32)")?;
                slots = 1;
            }
            if let Some(id) = parameter {
                self.bind(
                    owner,
                    id,
                    Storage::Slot(ValueKind::Scalar(b.key.argument), 0),
                    range.start,
                )?;
            }
            if b.key.result == I32 || (need.entry_io && owner == plan.entry) {
                self.put(" (result i32)")?;
            }
        } else {
            self.put(" (export \"glia_main_v2\") (result i32)")?;
        }
        // Declare all machine locals before any instruction. Install bindings
        // only at the subsequent store, so forward reads cannot see zeroes.
        charge(self.work, actions.len())?;
        if slots as usize > self.limits.locals {
            return Err(LocalLimit);
        }
        let mut temporary = false;
        let mut index = slots;
        for action in actions {
            let reserve = match action {
                Action::Byte(
                    ByteAction::OfI32 { .. }
                    | ByteAction::WriteOrFail(_)
                    | ByteAction::ReadOrFail(_),
                ) if !temporary => {
                    temporary = true;
                    true
                }
                Action::Byte(ByteAction::IfSome { .. }) => true,
                Action::Bind(d, kind) => !d.discard && machine_value(*kind),
                _ => false,
            };
            if reserve {
                if slots as usize >= self.limits.locals {
                    return Err(LocalLimit);
                }
                slots = slots.checked_add(1).ok_or(LocalLimit)?;
                self.put(" (local i32)")?;
            }
        }
        // All declared machine locals have the same type. Use the first
        // after any formal for conversion, read status and stores.
        let temp = index;
        index += u32::from(temporary);
        let mut scope = owner;
        self.put("\n")?;
        if body.is_none() && need.read {
            self.put(read::RESET)?;
        }
        let offset = need.first_body() as i64;
        // None is an empty current slot, distinct from logical unit. Saved
        // left operands stay below it on the Wasm stack, even across calls.
        let mut top = None;
        for (i, &action) in range.clone().zip(actions) {
            charge(self.work, 1)?;
            let invalid = || InvalidPlan { action: i };
            if folds.last().is_some_and(|f| f.phase == Phase::Fallback)
                && !matches!(action, Action::Byte(ByteAction::Callback(_)))
            {
                return Err(invalid());
            }
            match action {
                Action::Byte(op) => {
                    self.byte_action(
                        plan,
                        op,
                        i,
                        &mut top,
                        write::Region {
                            temp,
                            index: &mut index,
                            scope: &mut scope,
                            folds,
                            depth: suspended.len(),
                        },
                    )?;
                }
                Action::Declare(d) if top.is_none() && !matches!(d.kind, Initializer::Value) => {}
                Action::BeginRhs(step)
                    if top == Some(ValueKind::Scalar(I32))
                        && matches!(step.operator, ArithmeticOperator::Infix(_))
                        && step.right.is_some()
                        && suspended.len() < suspended.capacity() =>
                {
                    suspended.push(step);
                    top = None;
                }
                Action::Arithmetic(step) if top == Some(ValueKind::Scalar(I32)) => {
                    match step.operator {
                        ArithmeticOperator::Negate if step.right.is_none() => {
                            self.put("    i32.const -1\n    i32.mul\n")?;
                        }
                        ArithmeticOperator::Infix(op)
                            if suspended.pop().is_some_and(|s| std::ptr::eq(s, step)) =>
                        {
                            self.put(match op {
                                Operator::Add => "    i32.add\n",
                                Operator::Subtract => "    i32.sub\n",
                                Operator::Multiply => "    i32.mul\n",
                            })?;
                        }
                        _ => return Err(invalid()),
                    }
                }
                // The consumer checks the exact producer and resolves its
                // static range. String values use no Wasm operands or locals.
                Action::Value(_, ValueKind::TEXT) if top.is_none() => {
                    top = Some(ValueKind::TEXT);
                }
                Action::Value(node, repr)
                    if top.is_none() && !matches!(repr, ValueKind::Pair(_)) =>
                {
                    match node.op {
                        Op::Integer(n) if repr == ValueKind::Scalar(I32) => {
                            self.instruction("    i32.const ", n.into())?
                        }
                        Op::Unit if repr == ValueKind::Scalar(Unit) => {}
                        Op::Reference(r) => {
                            let Storage::Slot(kind, slot) = self.lookup(scope, r.binding, i)?
                            else {
                                return Err(invalid());
                            };
                            if kind != repr {
                                return Err(invalid());
                            }
                            if repr != ValueKind::Scalar(Unit) {
                                self.instruction("    local.get ", slot.into())?;
                            }
                        }
                        _ => return Err(invalid()),
                    }
                    top = Some(repr);
                }
                Action::Bind(def, repr)
                    if top == Some(repr) && !matches!(def.kind, Initializer::Function { .. }) =>
                {
                    top = None;
                    if repr == ValueKind::TEXT {
                        let value = self.string_value(plan, scope, def.body, i)?;
                        if !def.discard {
                            self.bind(scope, def.binding, value, i)?;
                        }
                    } else if !def.discard {
                        self.bind(scope, def.binding, Storage::Slot(repr, index), i)?;
                        if repr != ValueKind::Scalar(Unit) {
                            self.instruction("    local.set ", index.into())?;
                            index += 1;
                        }
                    } else if repr != ValueKind::Scalar(Unit) {
                        self.put("    drop\n")?;
                    }
                }
                Action::Call { target, .. } => {
                    let callee = plan.bodies.get(target).ok_or_else(invalid)?;
                    if top != Some(ValueKind::Scalar(callee.key.argument))
                        || (target == plan.entry && need.entry_io)
                    {
                        return Err(invalid());
                    }
                    self.instruction("    call ", target as i64 + offset)?;
                    top = Some(ValueKind::Scalar(callee.key.result));
                }
                _ => return Err(invalid()),
            }
        }
        if !suspended.is_empty()
            || !folds.is_empty()
            || scope != owner
            || top != body.map(|b| ValueKind::Scalar(b.key.result))
            || slots != index
        {
            return Err(InvalidPlan { action: range.end });
        }
        if body.is_none() {
            self.instruction("    call ", plan.entry as i64 + offset)?;
        }
        // For an effectful entry, forward the status without overwriting
        // an uncaught ReadError or WriteError with success.
        if (body.is_none() && !need.entry_io) || (owner == plan.entry && need.entry_io) {
            self.put("    i32.const 0\n")?;
        }
        self.put("  )\n")
    }
}
