//! Import-free ABI v2 commands. Only complete core text crosses this boundary.
use super::specialize::{Action, Plan, Scalar};
use super::{Initializer, Op, Program};
use crate::analysis::Analysis;
use crate::types::BindingId;
use std::io::Write;

pub use super::specialize::{Failure as SpecializationFailure, Limits as SpecializationLimits};
pub use super::Failure as IrFailure;

#[cfg(test)]
mod tests;

/// Match the command stage ceiling without a dependency on WASI stdio.
pub const STAGE_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Includes the entry wrapper.
    pub functions: usize,
    /// Machine slots per activation, including the argument.
    pub locals: usize,
    /// Planned actions, including erased unit actions.
    pub operations: usize,
    /// Binding table only. The output buffer has a separate allowance.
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
    // Until the emitter supports arithmetic, reject even dormant bodies.
    if let Some(step) = ir.steps.first() {
        return Err(Failure::Ir(IrFailure::Unsupported(crate::types::Origin {
            source: ir.revision,
            span: ir.node(step.owner).span.clone(),
        })));
    }
    let plan = Plan::build(&ir, work, specialization).map_err(Failure::Specialization)?;
    emit(&plan, work, limits).map_err(Failure::Emission)
}

#[derive(Clone, Copy)]
struct Local {
    binding: BindingId,
    owner: usize,
    repr: Scalar,
    index: u32,
}

struct Emitter<'a> {
    work: &'a mut u32,
    limits: Limits,
    locals: Vec<Option<Local>>,
    text: String,
}

fn charge(work: &mut u32, cost: usize) -> Result<()> {
    if cost > *work as usize {
        *work = 0;
        return Err(WorkLimit);
    }
    *work -= cost as u32;
    Ok(())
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
    if slots > limits.scratch_bytes / size_of::<Option<Local>>() {
        return Err(ScratchLimit);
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
    };
    e.put("(module\n")?;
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
        e.function(plan, number)?;
    }
    if next != plan.ops.len() {
        return Err(InvalidPlan { action: next });
    }
    e.function(plan, count)?;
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
        self.put(op)?;
        // Even i64::MIN fits with its sign and a trailing newline.
        const WIDTH: usize = 21;
        let mut buf = [0; WIDTH];
        let mut dst = &mut buf[..];
        writeln!(dst, "{value}").expect("bounded decimal operand");
        let len = WIDTH - dst.len();
        self.put(std::str::from_utf8(&buf[..len]).unwrap())
    }

    fn bind(
        &mut self,
        owner: usize,
        binding: BindingId,
        repr: Scalar,
        index: u32,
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
            repr,
            index,
        });
        Ok(())
    }

    fn function(&mut self, plan: &Plan<'_>, owner: usize) -> Result<()> {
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
                self.bind(owner, id, b.key.argument, 0, range.start)?;
            }
            if b.key.result == I32 {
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
        let mut index = slots;
        for action in actions {
            if matches!(action, Action::Bind(d, I32) if !d.discard) {
                if slots as usize >= self.limits.locals {
                    return Err(LocalLimit);
                }
                slots = slots.checked_add(1).ok_or(LocalLimit)?;
                self.put(" (local i32)")?;
            }
        }
        self.put("\n")?;
        // Unary straight-line expressions have at most one pending value.
        // None is an empty stack, distinct from a logical unit.
        let mut top = None;
        for (i, &action) in range.clone().zip(actions) {
            charge(self.work, 1)?;
            let invalid = || InvalidPlan { action: i };
            match action {
                Action::Declare(d) if top.is_none() && !matches!(d.kind, Initializer::Value) => {}
                Action::Value(node, repr) if top.is_none() => {
                    match node.op {
                        Op::Integer(n) if repr == I32 => {
                            self.instruction("    i32.const ", n.into())?
                        }
                        Op::Unit if repr == Unit => {}
                        Op::Reference(r) => {
                            let local = self
                                .locals
                                .get(r.binding.index as usize)
                                .copied()
                                .flatten()
                                .filter(|l| {
                                    l.owner == owner && l.binding == r.binding && l.repr == repr
                                })
                                .ok_or_else(invalid)?;
                            if repr == I32 {
                                self.instruction("    local.get ", local.index.into())?;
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
                    if !def.discard {
                        self.bind(owner, def.binding, repr, index, i)?;
                        if repr == I32 {
                            self.instruction("    local.set ", index.into())?;
                            index += 1;
                        }
                    } else if repr == I32 {
                        self.put("    drop\n")?;
                    }
                }
                Action::Call { target, .. } => {
                    let callee = plan.bodies.get(target).ok_or_else(invalid)?;
                    if top != Some(callee.key.argument) {
                        return Err(invalid());
                    }
                    self.instruction("    call ", target as i64)?;
                    top = Some(callee.key.result);
                }
                _ => return Err(invalid()),
            }
        }
        if top != body.map(|b| b.key.result) || slots != index {
            return Err(InvalidPlan { action: range.end });
        }
        if body.is_none() {
            self.instruction("    call ", plan.entry as i64)?;
            self.put("    i32.const 0\n")?;
        }
        self.put("  )\n")
    }
}
