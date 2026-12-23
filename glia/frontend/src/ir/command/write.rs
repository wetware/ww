//! Private Option Byte representation. The ABI sees only a pointer, a length
//! and a status. Each reached write has its own completion and failure edge.
use super::*;
use crate::ir::ByteOperation;

pub(super) const WRITE: &str = r#"  (import "glia.command.v2" "write" (func (param i32 i32) (result i32)))
"#;
pub(super) const MEMORY: &str = r#"  (import "glia.data.v2" "memory" (memory 1))
"#;

#[derive(PartialEq)]
pub(super) enum Phase {
    Fallback,
    Callback,
    Body,
}

pub(super) struct Fold {
    id: Id,
    outer: usize,
    depth: usize,
    pub(super) phase: Phase,
}

pub(super) struct Region<'a> {
    pub(super) temp: u32,
    pub(super) index: &'a mut u32,
    pub(super) scope: &'a mut usize,
    pub(super) folds: &'a mut Vec<Fold>,
    pub(super) depth: usize,
}

impl Emitter<'_> {
    pub(super) fn byte_action(
        &mut self,
        plan: &Plan<'_>,
        op: ByteAction,
        i: usize,
        top: &mut Option<ValueKind>,
        region: Region<'_>,
    ) -> Result<()> {
        use ByteAction::*;
        use ValueKind::*;
        let Region {
            temp,
            index,
            scope,
            folds,
            depth,
        } = region;
        let invalid = || InvalidPlan { action: i };
        let node = |id: Id| {
            plan.program
                .nodes
                .get(id.0)
                .map(|n| n.op)
                .ok_or_else(invalid)
        };
        let unit = Some(Scalar(Unit));
        *top = match op {
            OfI32 { site, .. }
                if *top == Some(Scalar(I32)) && matches!(node(site)?, Op::Apply { .. }) =>
            {
                // Keep the original value only if its unsigned interpretation
                // is below 256. All negative inputs also select None (256).
                self.instruction("    local.tee ", temp.into())?;
                self.put("    i32.const 256\n")?;
                self.instruction("    local.get ", temp.into())?;
                self.put("    i32.const 256\n    i32.lt_u\n    select\n")?;
                Some(OptionByte)
            }
            Fallback(id)
                if *top == unit
                    && folds.len() < folds.capacity()
                    && matches!(node(id)?, Op::Fold { .. }) =>
            {
                folds.push(Fold {
                    id,
                    outer: *scope,
                    depth,
                    phase: Phase::Fallback,
                });
                None
            }
            Callback(id) if top.is_none() => {
                let frame = folds.last_mut().ok_or_else(invalid)?;
                if frame.id != id || frame.phase != Phase::Fallback {
                    return Err(invalid());
                }
                frame.phase = Phase::Callback;
                None
            }
            IfSome { fold, callback } if *top == Some(OptionByte) => {
                let frame = folds.last_mut().ok_or_else(invalid)?;
                if frame.id != fold || frame.phase != Phase::Callback || frame.depth != depth {
                    return Err(invalid());
                }
                let Op::Fold { stages, .. } = node(fold)? else {
                    return Err(invalid());
                };
                let mut literal = plan.program.folds.get(stages).ok_or_else(invalid)?[1].argument;
                while let Op::Group(next) = node(literal)? {
                    charge(self.work, 1)?;
                    if next.0 >= literal.0 {
                        return Err(invalid());
                    }
                    literal = next;
                }
                let Op::Callback { formal, .. } = node(callback)? else {
                    return Err(invalid());
                };
                if literal != callback {
                    return Err(invalid());
                }
                frame.phase = Phase::Body;
                // Body numbers and the initializer occupy 0..=bodies.len().
                *scope = plan.bodies.len() + 1 + i;
                self.bind(*scope, formal.binding.ok_or_else(invalid)?, Byte, *index, i)?;
                self.instruction("    local.tee ", (*index).into())?;
                *index += 1;
                self.put("    i32.const 256\n    i32.ne\n    if\n")?;
                None
            }
            End(id) if *top == unit => {
                let frame = folds.pop().ok_or_else(invalid)?;
                if frame.id != id || frame.phase != Phase::Body || frame.depth != depth {
                    return Err(invalid());
                }
                self.put("    end\n")?;
                *scope = frame.outer;
                unit
            }
            ReadOrFail(id)
                if *top == unit
                    && matches!(
                        node(id)?,
                        Op::Perform {
                            operation: ByteOperation::Read,
                            ..
                        }
                    ) =>
            {
                // -1 is an uncaught ReadError here, never a missing byte.
                self.put("    call $byte\n")?;
                self.instruction("    local.tee ", temp.into())?;
                self.put("    i32.const -1\n    i32.eq\n    if\n      i32.const 1\n      return\n    end\n")?;
                self.instruction("    local.get ", temp.into())?;
                Some(OptionByte)
            }
            WriteStringOrFail { site, literal } if top.is_none() => {
                let Op::Perform {
                    operation: ByteOperation::WriteString,
                    mut argument,
                    ..
                } = node(site)?
                else {
                    return Err(invalid());
                };
                // A different literal of the same length would pass all
                // size checks. Verify the original argument occurrence.
                while let Op::Group(next) = node(argument)? {
                    charge(self.work, 1)?;
                    if next.0 >= argument.0 {
                        return Err(invalid());
                    }
                    argument = next;
                }
                if argument != literal {
                    return Err(invalid());
                }
                let len = strings::literal(plan, literal, i)?.len();
                self.instruction("    i32.const ", self.literal_cursor as i64)?;
                self.instruction("    i32.const ", len as i64)?;
                self.literal_cursor = self.literal_cursor.checked_add(len).ok_or(OutputLimit)?;
                self.put("    call 0\n    if\n      i32.const 1\n      return\n    end\n")?;
                unit
            }
            WriteOrFail(id)
                if *top == Some(Byte)
                    && matches!(
                        node(id)?,
                        Op::Perform {
                            operation: ByteOperation::Write,
                            ..
                        }
                    ) =>
            {
                // [0,16) belongs to the adapter. The synchronous core import
                // completes before another operation can reuse byte 16.
                self.instruction("    local.set ", temp.into())?;
                self.put("    i32.const 16\n")?;
                self.instruction("    local.get ", temp.into())?;
                self.put("    i32.store8\n    i32.const 16\n    i32.const 1\n    call 0\n    if\n      i32.const 1\n      return\n    end\n")?;
                unit
            }
            _ => return Err(invalid()),
        };
        Ok(())
    }
}
