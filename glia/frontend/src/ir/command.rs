//! ABI v2 scalar and byte commands. Only complete core text crosses this boundary.
use super::specialize::{
    Action, ByteAction, IfAction, Plan, Scalar, ShortCircuitAction, ValueKind,
};
use super::{ArithmeticOperator, Id, Initializer, Node, Op, PipeStage, Program, Step};
use crate::analysis::Analysis;
use crate::types::BindingId;
use crate::{Comparison, Operator, ShortCircuitOperator};
use std::io::Write;

pub use super::specialize::{Failure as SpecializationFailure, Limits as SpecializationLimits};
pub use super::Failure as IrFailure;

mod equal;
mod gc;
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
    if gc::requires_gc(analysis) {
        return gc::core_wat(analysis, work, specialization, limits);
    }
    let ir = Program::build(analysis, work).map_err(Failure::Ir)?;
    if let Some(site) = ir.first_pair {
        return Err(Failure::Ir(IrFailure::Unsupported(site.clone())));
    }
    let plan = Plan::build(&ir, work, specialization).map_err(Failure::Specialization)?;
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
    /// Legacy static data range, resolved before writing.
    Text {
        start: u32,
        len: u32,
    },
    /// Dynamic offset and length locals for machine-valued text.
    Range {
        offset: u32,
        len: u32,
    },
}

fn operands(kind: ValueKind, text_machine: bool) -> Option<usize> {
    match kind {
        ValueKind::Scalar(Scalar::Unit) => Some(0),
        ValueKind::Scalar(Scalar::Text) => Some(if text_machine { 2 } else { 0 }),
        ValueKind::Scalar(Scalar::I32 | Scalar::Bool) | ValueKind::Byte | ValueKind::OptionByte => {
            Some(1)
        }
        ValueKind::Pair(_) => None,
    }
}

struct Emitter<'a> {
    work: &'a mut u32,
    limits: Limits,
    text_machine: bool,
    if_depth: usize,
    branch_bindings: Vec<BindingId>,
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
    compares: usize,
    ifs: usize,
    short_circuits: usize,
    pipes: usize,
    callbacks: usize,
    branch_bindings: usize,
    logical: usize,
    machine: usize,
    instructions: usize,
    folds: usize,
    read: bool,
    write: bool,
    equal: bool,
    entry_io: bool,
    literal_bytes: usize,
}

impl Requirements {
    // All function imports and private helpers precede the planned bodies.
    fn first_body(&self) -> usize {
        usize::from(self.write) + 2 * usize::from(self.read) + usize::from(self.equal)
    }
}

#[derive(Clone, Copy)]
struct CompareFrame<'p> {
    node: &'p Node<'p>,
    kind: Scalar,
}

#[derive(Clone, Copy)]
struct IfRegion<'p> {
    node: &'p Node<'p>,
    kind: ValueKind,
    bind_start: usize,
    suspended: usize,
    compares: usize,
    folds: usize,
    else_seen: bool,
}

#[derive(Clone, Copy)]
struct ShortCircuitRegion<'p> {
    node: &'p Node<'p>,
    bind_start: usize,
    suspended: usize,
    compares: usize,
    folds: usize,
    pipes: usize,
    callbacks: usize,
    ifs: usize,
    else_seen: bool,
}

#[derive(Clone, Copy)]
struct PipeFrame<'p> {
    stage: &'p PipeStage<'p>,
    input: ValueKind,
}

#[derive(Clone, Copy)]
struct PipeCallbackFrame<'p> {
    stage: &'p PipeStage<'p>,
    outer_scope: usize,
    result: ValueKind,
    suspended: usize,
    compares: usize,
    folds: usize,
    ifs: usize,
    pipes: usize,
}

struct Scratch<'p> {
    suspended: Vec<&'p Step>,
    folds: Vec<Fold>,
    compares: Vec<CompareFrame<'p>>,
    ifs: Vec<IfRegion<'p>>,
    short_circuits: Vec<ShortCircuitRegion<'p>>,
    pipes: Vec<PipeFrame<'p>>,
    callbacks: Vec<PipeCallbackFrame<'p>>,
}

fn compare_plan(node: &Node<'_>, kind: Scalar) -> Option<(usize, Comparison)> {
    let Op::Compare { comparison, .. } = node.op else {
        return None;
    };
    let width = operands(ValueKind::Scalar(kind), true)?;
    let valid = matches!(
        (comparison.is_equality(), kind),
        (true, Scalar::I32 | Scalar::Text) | (false, Scalar::I32)
    );
    valid.then_some((width, comparison))
}

fn requirements<'p>(plan: &Plan<'p>, work: &mut u32) -> Result<Requirements> {
    let text_machine = plan.text_calls || plan.branching || plan.pipeline;
    charge(work, plan.ops.len())?;
    // One entry call and one success tag. An effectful entry supplies that
    // tag itself so the wrapper can forward failure unchanged.
    let mut need = Requirements {
        instructions: 2,
        machine: 1,
        ..Default::default()
    };
    let if_width = |kind: ValueKind| {
        if kind == ValueKind::TEXT && !text_machine {
            None
        } else {
            operands(kind, text_machine)
        }
    };
    let mut current: Option<ValueKind> = None;
    let mut logical_depth = 0usize;
    let mut machine_depth = 0usize;
    let mut suspended_depth = 0usize;
    let mut regions = 0usize;
    let mut string_output = false;
    let mut open_i32 = 0usize;
    let mut open_text = 0usize;
    let mut if_depth = 0usize;
    let mut short_depth = 0usize;
    let mut pipe_depth = 0usize;
    let mut callback_depth = 0usize;
    let mut binds = 0usize;
    let entry = plan
        .bodies
        .get(plan.entry)
        .ok_or(InvalidPlan { action: 0 })?;
    for (i, &action) in plan.ops.iter().enumerate() {
        let invalid = InvalidPlan { action: i };
        let (next, instructions) = match action {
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
                let width = operands(ValueKind::TEXT, text_machine).ok_or(invalid)?;
                (Some(ValueKind::TEXT), width)
            }
            Action::Value(_, kind) => {
                let width = operands(kind, text_machine).ok_or(invalid)?;
                (Some(kind), width)
            }
            Action::Bind(_, kind) => {
                let width = operands(kind, text_machine).ok_or(invalid)?;
                binds += 1;
                (None, width)
            }
            Action::Byte(op) => match op {
                ByteAction::OfI32 { .. } => {
                    need.machine = need.machine.max(machine_depth + 4);
                    (Some(ValueKind::OptionByte), 6)
                }
                ByteAction::Fallback(_) => {
                    regions += 1;
                    need.folds = need.folds.max(regions);
                    (None, 0)
                }
                ByteAction::Callback(_) => (None, 0),
                ByteAction::IfSome { .. } => {
                    need.machine = need.machine.max(machine_depth + 2);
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
                    need.machine = need.machine.max(machine_depth + 2);
                    if matches!(op, ByteAction::ReadOrFail(_)) {
                        need.read = true;
                        (Some(ValueKind::OptionByte), 9)
                    } else if matches!(op, ByteAction::WriteStringOrFail(_)) {
                        need.write = true;
                        string_output = true;
                        (
                            Some(ValueKind::Scalar(Unit)),
                            if text_machine { 5 } else { 7 },
                        )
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
            Action::CompareLeft(node, kind) => {
                let Some((width, _)) = compare_plan(node, kind) else {
                    return Err(invalid);
                };
                if current != Some(ValueKind::Scalar(kind)) {
                    return Err(invalid);
                }
                match kind {
                    Scalar::I32 => open_i32 += 1,
                    Scalar::Text => open_text += 1,
                    _ => return Err(invalid),
                }
                need.compares = need.compares.max(open_i32 + open_text);
                logical_depth = logical_depth.checked_add(1).ok_or(invalid)?;
                machine_depth = machine_depth.checked_add(width).ok_or(invalid)?;
                (None, 0)
            }
            Action::Compare(node, kind) => {
                let Some((width, comparison)) = compare_plan(node, kind) else {
                    return Err(invalid);
                };
                if current != Some(ValueKind::Scalar(kind)) {
                    return Err(invalid);
                }
                let instructions = match kind {
                    Scalar::I32 => {
                        let Some(open) = open_i32.checked_sub(1) else {
                            return Err(invalid);
                        };
                        open_i32 = open;
                        1
                    }
                    Scalar::Text => {
                        let Some(open) = open_text.checked_sub(1) else {
                            return Err(invalid);
                        };
                        open_text = open;
                        need.equal = true;
                        if comparison == Comparison::NotEqual {
                            2
                        } else {
                            1
                        }
                    }
                    _ => return Err(invalid),
                };
                logical_depth = logical_depth.checked_sub(1).ok_or(invalid)?;
                machine_depth = machine_depth.checked_sub(width).ok_or(invalid)?;
                (Some(ValueKind::Scalar(Scalar::Bool)), instructions)
            }
            Action::If(IfAction::Begin(node, kind)) => {
                if !matches!(node.op, Op::If { .. })
                    || if_width(kind).is_none()
                    || current != Some(ValueKind::Scalar(Scalar::Bool))
                {
                    return Err(invalid);
                }
                if_depth += 1;
                need.ifs = need.ifs.max(if_depth);
                (None, 1)
            }
            Action::If(IfAction::Else(_, kind)) => {
                if if_depth == 0 || if_width(kind).is_none() || current != Some(kind) {
                    return Err(invalid);
                }
                (None, 1)
            }
            Action::If(IfAction::End(_, kind)) => {
                let Some(depth) = if_depth.checked_sub(1) else {
                    return Err(invalid);
                };
                if if_width(kind).is_none() || current != Some(kind) {
                    return Err(invalid);
                }
                if_depth = depth;
                (Some(kind), 1)
            }
            Action::ShortCircuit(ShortCircuitAction::Begin(node)) => {
                if !matches!(node.op, Op::ShortCircuit { .. })
                    || current != Some(ValueKind::Scalar(Scalar::Bool))
                {
                    return Err(invalid);
                }
                short_depth += 1;
                need.short_circuits = need.short_circuits.max(short_depth);
                (None, 1)
            }
            Action::ShortCircuit(ShortCircuitAction::Value(node, value)) => {
                let Op::ShortCircuit { operator, .. } = node.op else {
                    return Err(invalid);
                };
                if current.is_some()
                    || short_depth == 0
                    || !matches!(
                        (operator, value),
                        (ShortCircuitOperator::And, false) | (ShortCircuitOperator::Or, true)
                    )
                {
                    return Err(invalid);
                }
                (Some(ValueKind::Scalar(Scalar::Bool)), 1)
            }
            Action::ShortCircuit(ShortCircuitAction::Else(node)) => {
                if !matches!(node.op, Op::ShortCircuit { .. })
                    || short_depth == 0
                    || current != Some(ValueKind::Scalar(Scalar::Bool))
                {
                    return Err(invalid);
                }
                (None, 1)
            }
            Action::ShortCircuit(ShortCircuitAction::End(node)) => {
                if !matches!(node.op, Op::ShortCircuit { .. })
                    || current != Some(ValueKind::Scalar(Scalar::Bool))
                {
                    return Err(invalid);
                }
                let Some(depth) = short_depth.checked_sub(1) else {
                    return Err(invalid);
                };
                short_depth = depth;
                (Some(ValueKind::Scalar(Scalar::Bool)), 1)
            }
            Action::PipeSuspend { stage: _, input } => {
                let width = operands(input, text_machine).ok_or(invalid)?;
                if matches!(input, ValueKind::Pair(_)) || current != Some(input) {
                    return Err(invalid);
                }
                pipe_depth += 1;
                need.pipes = need.pipes.max(pipe_depth);
                logical_depth = logical_depth.checked_add(1).ok_or(invalid)?;
                machine_depth = machine_depth.checked_add(width).ok_or(invalid)?;
                (None, 0)
            }
            Action::PipeCall {
                stage: _,
                instance: _,
                target,
                input,
                result,
            } => {
                let in_width = operands(input, text_machine).ok_or(invalid)?;
                if operands(result, text_machine).is_none()
                    || matches!(input, ValueKind::Pair(_))
                    || matches!(result, ValueKind::Pair(_))
                    || current.is_some()
                {
                    return Err(invalid);
                }
                let Some(depth) = pipe_depth.checked_sub(1) else {
                    return Err(invalid);
                };
                pipe_depth = depth;
                logical_depth = logical_depth.checked_sub(1).ok_or(invalid)?;
                machine_depth = machine_depth.checked_sub(in_width).ok_or(invalid)?;
                let body = plan.bodies.get(target).ok_or(invalid)?;
                if ValueKind::Scalar(body.key.argument) != input
                    || ValueKind::Scalar(body.key.result) != result
                {
                    return Err(invalid);
                }
                (Some(result), 1)
            }
            Action::PipeCallbackBegin {
                stage: _,
                callback: _,
                formal,
                input,
                result,
            } => {
                let in_width = operands(input, text_machine).ok_or(invalid)?;
                if operands(result, text_machine).is_none()
                    || matches!(input, ValueKind::Pair(_))
                    || matches!(result, ValueKind::Pair(_))
                    || current.is_some()
                    || (formal.is_none() && input != ValueKind::Scalar(Scalar::Unit))
                {
                    return Err(invalid);
                }
                let Some(depth) = pipe_depth.checked_sub(1) else {
                    return Err(invalid);
                };
                pipe_depth = depth;
                logical_depth = logical_depth.checked_sub(1).ok_or(invalid)?;
                machine_depth = machine_depth.checked_sub(in_width).ok_or(invalid)?;
                callback_depth += 1;
                need.callbacks = need.callbacks.max(callback_depth);
                if formal.is_some() {
                    binds += 1;
                }
                (None, if formal.is_some() { in_width } else { 0 })
            }
            Action::PipeCallbackEnd { stage: _, result } => {
                let Some(depth) = callback_depth.checked_sub(1) else {
                    return Err(invalid);
                };
                callback_depth = depth;
                if current != Some(result) || matches!(result, ValueKind::Pair(_)) {
                    return Err(invalid);
                }
                (Some(result), 0)
            }
            Action::BeginRhs(_) => {
                suspended_depth += 1;
                logical_depth += 1;
                machine_depth += 1;
                need.suspended = need.suspended.max(suspended_depth);
                (None, 0)
            }
            Action::Arithmetic(step) => match step.operator {
                ArithmeticOperator::Negate => {
                    // The temporary -1 is live above the current operand.
                    need.machine = need.machine.max(machine_depth + 2);
                    (Some(ValueKind::Scalar(I32)), 2)
                }
                ArithmeticOperator::Infix(_) => {
                    let Some(suspended) = suspended_depth.checked_sub(1) else {
                        return Err(invalid);
                    };
                    let Some(logical) = logical_depth.checked_sub(1) else {
                        return Err(invalid);
                    };
                    let Some(machine) = machine_depth.checked_sub(1) else {
                        return Err(invalid);
                    };
                    suspended_depth = suspended;
                    logical_depth = logical;
                    machine_depth = machine;
                    (Some(ValueKind::Scalar(I32)), 1)
                }
            },
        };
        need.logical = need
            .logical
            .max(logical_depth + usize::from(next.is_some()));
        need.machine = need
            .machine
            .max(machine_depth + next.map_or(0, |kind| operands(kind, text_machine).unwrap_or(0)));
        need.instructions = need
            .instructions
            .checked_add(instructions)
            .ok_or(OperationLimit)?;
        current = next;
    }
    if logical_depth != 0
        || machine_depth != 0
        || suspended_depth != 0
        || regions != 0
        || open_i32 != 0
        || open_text != 0
        || if_depth != 0
        || short_depth != 0
        || pipe_depth != 0
        || callback_depth != 0
    {
        return Err(InvalidPlan {
            action: plan.ops.len(),
        });
    }
    if need.ifs != 0 || need.short_circuits != 0 {
        need.branch_bindings = binds;
    }
    if !text_machine && !string_output {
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
    if need.equal {
        need.instructions = need
            .instructions
            .checked_add(equal::INSTRUCTIONS)
            .ok_or(OperationLimit)?;
        need.machine = need.machine.max(equal::MACHINE);
    }
    Ok(need)
}

fn emit<'p>(plan: &Plan<'p>, work: &mut u32, limits: Limits) -> Result<String> {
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
    let text_machine = plan.text_calls || plan.branching || plan.pipeline;
    let mut scratch = Scratch {
        suspended: Vec::new(),
        folds: Vec::new(),
        compares: Vec::new(),
        ifs: Vec::new(),
        short_circuits: Vec::new(),
        pipes: Vec::new(),
        callbacks: Vec::new(),
    };
    let mut branch_bindings: Vec<BindingId> = Vec::new();
    let mut need = Requirements::default();
    if !plan.program.steps.is_empty()
        || plan.program.first_byte.is_some()
        || plan.text_calls
        || plan.branching
        || plan.pipeline
    {
        need = requirements(plan, work)?;
        let functions = count
            .checked_add(1 + need.first_body())
            .ok_or(FunctionLimit)?;
        if functions > limits.functions || functions > u32::MAX as usize {
            return Err(FunctionLimit);
        }
        let fixed = need
            .folds
            .checked_mul(size_of::<Fold>())
            .and_then(|v| {
                need.ifs
                    .checked_mul(size_of::<IfRegion<'_>>())
                    .and_then(|i| v.checked_add(i))
            })
            .and_then(|v| {
                need.short_circuits
                    .checked_mul(size_of::<ShortCircuitRegion<'_>>())
                    .and_then(|s| v.checked_add(s))
            })
            .and_then(|v| {
                need.compares
                    .checked_mul(size_of::<CompareFrame<'_>>())
                    .and_then(|c| v.checked_add(c))
            })
            .and_then(|v| {
                need.pipes
                    .checked_mul(size_of::<PipeFrame<'_>>())
                    .and_then(|p| v.checked_add(p))
            })
            .and_then(|v| {
                need.callbacks
                    .checked_mul(size_of::<PipeCallbackFrame<'_>>())
                    .and_then(|c| v.checked_add(c))
            })
            .and_then(|v| {
                need.branch_bindings
                    .checked_mul(size_of::<BindingId>())
                    .and_then(|b| v.checked_add(b))
            })
            .ok_or(ScratchLimit)?;
        let remaining = remaining.checked_sub(fixed).ok_or(ScratchLimit)?;
        if need.suspended > remaining / size_of::<&Step>() {
            return Err(ScratchLimit);
        }
        // Account for emitted instructions and both peak operand counts
        // separately from the space reserved for validation references.
        charge(work, need.instructions)?;
        charge(work, need.logical)?;
        charge(work, need.machine)?;
        charge(work, need.suspended)?;
        charge(work, need.compares)?;
        charge(work, need.folds)?;
        charge(work, need.ifs)?;
        charge(work, need.short_circuits)?;
        charge(work, need.pipes)?;
        charge(work, need.callbacks)?;
        charge(work, need.branch_bindings)?;
        scratch
            .folds
            .try_reserve_exact(need.folds)
            .map_err(|_| Allocation)?;
        scratch
            .suspended
            .try_reserve_exact(need.suspended)
            .map_err(|_| Allocation)?;
        scratch
            .compares
            .try_reserve_exact(need.compares)
            .map_err(|_| Allocation)?;
        scratch
            .ifs
            .try_reserve_exact(need.ifs)
            .map_err(|_| Allocation)?;
        scratch
            .short_circuits
            .try_reserve_exact(need.short_circuits)
            .map_err(|_| Allocation)?;
        scratch
            .pipes
            .try_reserve_exact(need.pipes)
            .map_err(|_| Allocation)?;
        scratch
            .callbacks
            .try_reserve_exact(need.callbacks)
            .map_err(|_| Allocation)?;
        branch_bindings
            .try_reserve_exact(need.branch_bindings)
            .map_err(|_| Allocation)?;
    }
    charge(work, slots)?;
    let mut locals = Vec::new();
    locals.try_reserve_exact(slots).map_err(|_| Allocation)?;
    locals.resize(slots, None);
    let mut e = Emitter {
        work,
        limits,
        text_machine,
        if_depth: 0,
        branch_bindings,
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
        e.memory(plan, need.literal_bytes, true)?;
    } else if need.equal {
        e.memory(plan, need.literal_bytes, false)?;
    }
    if need.read {
        charge(e.work, 1)?;
        e.put(read::READER)?;
    }
    if need.equal {
        charge(e.work, 1)?;
        e.put(equal::HELPER)?;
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
        e.function(plan, number, &mut scratch, &need)?;
    }
    if next != plan.ops.len() {
        return Err(InvalidPlan { action: next });
    }
    e.function(plan, count, &mut scratch, &need)?;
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
        if self.if_depth != 0 {
            if self.branch_bindings.len() >= self.branch_bindings.capacity() {
                return Err(InvalidPlan { action });
            }
            self.branch_bindings.push(binding);
        }
        Ok(())
    }

    fn rollback(&mut self, start: usize) {
        for i in start..self.branch_bindings.len() {
            let binding = self.branch_bindings[i];
            if let Some(slot) = self.locals.get_mut(binding.index as usize) {
                *slot = None;
            }
        }
        self.branch_bindings.truncate(start);
    }

    fn function<'p>(
        &mut self,
        plan: &Plan<'p>,
        owner: usize,
        scratch: &mut Scratch<'p>,
        need: &Requirements,
    ) -> Result<()> {
        let Scratch {
            suspended,
            folds,
            compares,
            ifs,
            short_circuits,
            pipes,
            callbacks,
        } = &mut *scratch;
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
            let argument = ValueKind::Scalar(b.key.argument);
            let width = operands(argument, self.text_machine).ok_or(InvalidPlan {
                action: range.start,
            })?;
            if width != 0 && parameter.is_none() {
                return Err(InvalidPlan {
                    action: range.start,
                });
            }
            match width {
                0 => {}
                1 => self.put(" (param i32)")?,
                2 => self.put(" (param i32 i32)")?,
                _ => {
                    return Err(InvalidPlan {
                        action: range.start,
                    })
                }
            }
            slots = width as u32;
            if let Some(id) = parameter {
                let storage = if width == 2 {
                    Storage::Range { offset: 0, len: 1 }
                } else {
                    Storage::Slot(argument, 0)
                };
                self.bind(owner, id, storage, range.start)?;
            }
            let result = ValueKind::Scalar(b.key.result);
            let result_width = operands(result, self.text_machine).ok_or(InvalidPlan {
                action: range.start,
            })?;
            match result_width {
                0 if need.entry_io && owner == plan.entry => self.put(" (result i32)")?,
                0 => {}
                1 => self.put(" (result i32)")?,
                2 => self.put(" (result i32 i32)")?,
                _ => {
                    return Err(InvalidPlan {
                        action: range.start,
                    })
                }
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
            let count = match action {
                Action::Byte(
                    ByteAction::OfI32 { .. }
                    | ByteAction::WriteOrFail(_)
                    | ByteAction::ReadOrFail(_),
                ) if !temporary => {
                    temporary = true;
                    1
                }
                Action::Byte(ByteAction::IfSome { .. }) => 1,
                Action::PipeCallbackBegin { formal, input, .. } if formal.is_some() => {
                    operands(*input, self.text_machine).unwrap_or(0)
                }
                Action::Bind(d, kind) if !d.discard => {
                    // Logical products cannot reach emission. Keep their old
                    // reservation so the action loop reports their exact site.
                    operands(*kind, self.text_machine).unwrap_or(1)
                }
                _ => 0,
            };
            for _ in 0..count {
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
                Action::CompareLeft(node, kind)
                    if top == Some(ValueKind::Scalar(kind))
                        && compare_plan(node, kind).is_some()
                        && compares.len() < compares.capacity() =>
                {
                    compares.push(CompareFrame { node, kind });
                    top = None;
                }
                Action::Compare(node, kind) if top == Some(ValueKind::Scalar(kind)) => {
                    let Some((_, comparison)) = compare_plan(node, kind) else {
                        return Err(invalid());
                    };
                    let Some(frame) = compares.pop() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.node, node) || frame.kind != kind {
                        return Err(invalid());
                    }
                    match (kind, comparison) {
                        (Scalar::I32, Comparison::Equal) => self.put("    i32.eq\n")?,
                        (Scalar::I32, Comparison::NotEqual) => self.put("    i32.ne\n")?,
                        (Scalar::I32, Comparison::Less) => self.put("    i32.lt_s\n")?,
                        (Scalar::I32, Comparison::LessEqual) => self.put("    i32.le_s\n")?,
                        (Scalar::I32, Comparison::Greater) => self.put("    i32.gt_s\n")?,
                        (Scalar::I32, Comparison::GreaterEqual) => self.put("    i32.ge_s\n")?,
                        (Scalar::Text, Comparison::Equal) => self.put("    call $bytes_equal\n")?,
                        (Scalar::Text, Comparison::NotEqual) => {
                            self.put("    call $bytes_equal\n    i32.eqz\n")?
                        }
                        _ => return Err(invalid()),
                    }
                    top = Some(ValueKind::Scalar(Scalar::Bool));
                }
                Action::If(IfAction::Begin(node, kind))
                    if top == Some(ValueKind::Scalar(Scalar::Bool)) =>
                {
                    if !matches!(node.op, Op::If { .. })
                        || (kind == ValueKind::TEXT && !self.text_machine)
                    {
                        return Err(invalid());
                    }
                    let width = operands(kind, self.text_machine).ok_or_else(invalid)?;
                    let result = match width {
                        0 => "",
                        1 => " (result i32)",
                        2 => " (result i32 i32)",
                        _ => return Err(invalid()),
                    };
                    self.put("    if")?;
                    self.put(result)?;
                    self.put("\n")?;
                    if ifs.len() >= ifs.capacity() {
                        return Err(invalid());
                    }
                    ifs.push(IfRegion {
                        node,
                        kind,
                        bind_start: self.branch_bindings.len(),
                        suspended: suspended.len(),
                        compares: compares.len(),
                        folds: folds.len(),
                        else_seen: false,
                    });
                    self.if_depth = self.if_depth.checked_add(1).ok_or_else(invalid)?;
                    top = None;
                }
                Action::If(IfAction::Else(node, kind)) => {
                    let Some(&frame) = ifs.last() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.node, node)
                        || frame.kind != kind
                        || frame.else_seen
                        || top != Some(kind)
                        || suspended.len() != frame.suspended
                        || compares.len() != frame.compares
                        || folds.len() != frame.folds
                    {
                        return Err(invalid());
                    }
                    self.put("    else\n")?;
                    self.rollback(frame.bind_start);
                    let Some(frame) = ifs.last_mut() else {
                        return Err(invalid());
                    };
                    frame.else_seen = true;
                    top = None;
                }
                Action::If(IfAction::End(node, kind)) => {
                    let Some(&frame) = ifs.last() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.node, node)
                        || frame.kind != kind
                        || !frame.else_seen
                        || top != Some(kind)
                        || suspended.len() != frame.suspended
                        || compares.len() != frame.compares
                        || folds.len() != frame.folds
                    {
                        return Err(invalid());
                    }
                    self.put("    end\n")?;
                    self.rollback(frame.bind_start);
                    ifs.pop();
                    self.if_depth = self.if_depth.checked_sub(1).ok_or_else(invalid)?;
                    top = Some(kind);
                }
                Action::ShortCircuit(ShortCircuitAction::Begin(node))
                    if top == Some(ValueKind::Scalar(Scalar::Bool)) =>
                {
                    if !matches!(node.op, Op::ShortCircuit { .. }) {
                        return Err(invalid());
                    }
                    self.put("    if (result i32)\n")?;
                    if short_circuits.len() >= short_circuits.capacity() {
                        return Err(invalid());
                    }
                    short_circuits.push(ShortCircuitRegion {
                        node,
                        bind_start: self.branch_bindings.len(),
                        suspended: suspended.len(),
                        compares: compares.len(),
                        folds: folds.len(),
                        pipes: pipes.len(),
                        callbacks: callbacks.len(),
                        ifs: ifs.len(),
                        else_seen: false,
                    });
                    self.if_depth = self.if_depth.checked_add(1).ok_or_else(invalid)?;
                    top = None;
                }
                Action::ShortCircuit(ShortCircuitAction::Value(node, value)) if top.is_none() => {
                    let Op::ShortCircuit { operator, .. } = node.op else {
                        return Err(invalid());
                    };
                    let Some(&frame) = short_circuits.last() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.node, node) {
                        return Err(invalid());
                    }
                    let expected = match operator {
                        ShortCircuitOperator::And if frame.else_seen => false,
                        ShortCircuitOperator::Or if !frame.else_seen => true,
                        _ => return Err(invalid()),
                    };
                    if value != expected {
                        return Err(invalid());
                    }
                    self.instruction("    i32.const ", if value { 1 } else { 0 })?;
                    top = Some(ValueKind::Scalar(Scalar::Bool));
                }
                Action::ShortCircuit(ShortCircuitAction::Else(node)) => {
                    let Some(&frame) = short_circuits.last() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.node, node)
                        || frame.else_seen
                        || top != Some(ValueKind::Scalar(Scalar::Bool))
                        || suspended.len() != frame.suspended
                        || compares.len() != frame.compares
                        || folds.len() != frame.folds
                        || pipes.len() != frame.pipes
                        || callbacks.len() != frame.callbacks
                        || ifs.len() != frame.ifs
                    {
                        return Err(invalid());
                    }
                    self.put("    else\n")?;
                    self.rollback(frame.bind_start);
                    let Some(frame) = short_circuits.last_mut() else {
                        return Err(invalid());
                    };
                    frame.else_seen = true;
                    top = None;
                }
                Action::ShortCircuit(ShortCircuitAction::End(node)) => {
                    let Some(&frame) = short_circuits.last() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.node, node)
                        || !frame.else_seen
                        || top != Some(ValueKind::Scalar(Scalar::Bool))
                        || suspended.len() != frame.suspended
                        || compares.len() != frame.compares
                        || folds.len() != frame.folds
                        || pipes.len() != frame.pipes
                        || callbacks.len() != frame.callbacks
                        || ifs.len() != frame.ifs
                    {
                        return Err(invalid());
                    }
                    self.put("    end\n")?;
                    self.rollback(frame.bind_start);
                    short_circuits.pop();
                    self.if_depth = self.if_depth.checked_sub(1).ok_or_else(invalid)?;
                    top = Some(ValueKind::Scalar(Scalar::Bool));
                }
                Action::PipeSuspend { stage, input } if top == Some(input) => {
                    if matches!(input, ValueKind::Pair(_)) || pipes.len() >= pipes.capacity() {
                        return Err(invalid());
                    }
                    pipes.push(PipeFrame { stage, input });
                    top = None;
                }
                Action::PipeCall {
                    stage,
                    instance: _,
                    target,
                    input,
                    result,
                } => {
                    if top.is_some() {
                        return Err(invalid());
                    }
                    let Some(frame) = pipes.pop() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.stage, stage) || frame.input != input {
                        return Err(invalid());
                    }
                    let callee = plan.bodies.get(target).ok_or_else(invalid)?;
                    if ValueKind::Scalar(callee.key.argument) != input
                        || ValueKind::Scalar(callee.key.result) != result
                    {
                        return Err(invalid());
                    }
                    self.instruction("    call ", target as i64 + offset)?;
                    top = Some(result);
                }
                Action::PipeCallbackBegin {
                    stage,
                    callback,
                    formal,
                    input,
                    result,
                } => {
                    if top.is_some() {
                        return Err(invalid());
                    }
                    let Some(frame) = pipes.pop() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.stage, stage) || frame.input != input {
                        return Err(invalid());
                    }
                    let Op::Callback {
                        formal: expected, ..
                    } = callback.op
                    else {
                        return Err(invalid());
                    };
                    if expected.binding != formal
                        || matches!(input, ValueKind::Pair(_))
                        || matches!(result, ValueKind::Pair(_))
                    {
                        return Err(invalid());
                    }
                    let width = operands(input, self.text_machine).ok_or_else(invalid)?;
                    let new_scope = plan
                        .bodies
                        .len()
                        .checked_add(1)
                        .and_then(|v| v.checked_add(i))
                        .ok_or_else(invalid)?;
                    if let Some(id) = formal {
                        match width {
                            2 => {
                                let offset = index;
                                let len = offset.checked_add(1).ok_or_else(invalid)?;
                                index = len.checked_add(1).ok_or_else(invalid)?;
                                self.instruction("    local.set ", len.into())?;
                                self.instruction("    local.set ", offset.into())?;
                                self.bind(new_scope, id, Storage::Range { offset, len }, i)?;
                            }
                            1 => {
                                let slot = index;
                                index = slot.checked_add(1).ok_or_else(invalid)?;
                                self.instruction("    local.set ", slot.into())?;
                                self.bind(new_scope, id, Storage::Slot(input, slot), i)?;
                            }
                            0 => {
                                self.bind(new_scope, id, Storage::Slot(input, 0), i)?;
                            }
                            _ => return Err(invalid()),
                        }
                    } else if width != 0 {
                        return Err(invalid());
                    }
                    if callbacks.len() >= callbacks.capacity() {
                        return Err(invalid());
                    }
                    callbacks.push(PipeCallbackFrame {
                        stage,
                        outer_scope: scope,
                        result,
                        suspended: suspended.len(),
                        compares: compares.len(),
                        folds: folds.len(),
                        ifs: ifs.len(),
                        pipes: pipes.len(),
                    });
                    scope = new_scope;
                    top = None;
                }
                Action::PipeCallbackEnd { stage, result } => {
                    let Some(&frame) = callbacks.last() else {
                        return Err(invalid());
                    };
                    if !std::ptr::eq(frame.stage, stage)
                        || frame.result != result
                        || top != Some(result)
                        || suspended.len() != frame.suspended
                        || compares.len() != frame.compares
                        || folds.len() != frame.folds
                        || ifs.len() != frame.ifs
                        || pipes.len() != frame.pipes
                    {
                        return Err(invalid());
                    }
                    callbacks.pop();
                    scope = frame.outer_scope;
                }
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
                // Legacy string values use static ranges and no Wasm operands.
                // Machine-valued text pushes or loads its offset and length.
                Action::Value(node, ValueKind::TEXT) if top.is_none() => {
                    if self.text_machine {
                        match node.op {
                            Op::String(text) => {
                                let (start, len) = self.literal_range(text, i)?;
                                self.instruction("    i32.const ", start.into())?;
                                self.instruction("    i32.const ", len.into())?;
                            }
                            Op::Reference(r) => {
                                let Storage::Range { offset, len } =
                                    self.lookup(scope, r.binding, i)?
                                else {
                                    return Err(invalid());
                                };
                                self.instruction("    local.get ", offset.into())?;
                                self.instruction("    local.get ", len.into())?;
                            }
                            _ => return Err(invalid()),
                        }
                    }
                    top = Some(ValueKind::TEXT);
                }
                Action::Value(node, repr)
                    if top.is_none() && !matches!(repr, ValueKind::Pair(_)) =>
                {
                    match node.op {
                        Op::Integer(n) if repr == ValueKind::Scalar(I32) => {
                            self.instruction("    i32.const ", n.into())?
                        }
                        Op::Bool(value) if repr == ValueKind::Scalar(Scalar::Bool) => {
                            self.instruction("    i32.const ", if value { 1 } else { 0 })?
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
                        if self.text_machine {
                            if def.discard {
                                self.put("    drop\n    drop\n")?;
                            } else {
                                let offset = index;
                                let len = offset.checked_add(1).ok_or(invalid())?;
                                index = len.checked_add(1).ok_or(invalid())?;
                                self.instruction("    local.set ", len.into())?;
                                self.instruction("    local.set ", offset.into())?;
                                self.bind(scope, def.binding, Storage::Range { offset, len }, i)?;
                            }
                        } else {
                            let value = self.string_value(plan, scope, def.body, i)?;
                            if !def.discard {
                                self.bind(scope, def.binding, value, i)?;
                            }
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
            || !compares.is_empty()
            || !ifs.is_empty()
            || !short_circuits.is_empty()
            || !pipes.is_empty()
            || !callbacks.is_empty()
            || self.if_depth != 0
            || !self.branch_bindings.is_empty()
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
