//! Logical byte operations. Only an inline, closed callback can introduce
//! conditional control flow. Every ID refers to the original checked site.
use super::*;
use crate::analysis::{Ordinary, OrdinaryKind};
use crate::ir::ByteOperation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ByteAction {
    /// Consume i32. Produce Some(byte) for 0..=255 and None otherwise.
    OfI32 { site: Id, declaration: BindingId },
    /// Consume the strictly evaluated unit fallback.
    Fallback(Id),
    /// Evaluate the closed literal without entering its body.
    Callback(Id),
    /// Consume Option Byte. None skips to the matching End with unit.
    /// Some binds the payload to the original formal and enters once.
    IfSome { fold: Id, callback: Id },
    /// Join the fallback and callback results, leaving one unit.
    End(Id),
    /// Consume unit. EOF produces None. ReadError escapes at this site.
    ReadOrFail(Id),
    /// Consume Byte. Success produces unit. WriteError exits immediately
    /// at this occurrence, including from inside a nested callback.
    WriteOrFail(Id),
    /// A closed, pure literal needs no runtime argument evaluation.
    /// Keep both syntax occurrences, independent of physical storage.
    WriteStringOrFail { site: Id, literal: Id },
}

// Reject unsupported declarations even in dormant bodies and unused aliases.
// The IR has already checked their registration, revision and complete IDs.
pub(super) fn check_inventory(program: &Program<'_>, budget: &mut Budget<'_>) -> Result<()> {
    budget.charge(program.nodes.len())?;
    for node in &program.nodes {
        if let Op::Ordinary {
            declaration:
                Ordinary {
                    kind: OrdinaryKind::ByteToI32,
                    ..
                },
            ..
        } = node.op
        {
            return Err(Failure::Unsupported(Origin {
                source: program.revision,
                span: node.span.clone(),
            }));
        }
    }
    Ok(())
}

// Checker and plan visit nested callbacks in different orders. Keep one
// scratch index for the attempt. The graph bounds equality slots by 2^17.
pub(super) fn equality_index(program: &Program<'_>, budget: &mut Budget<'_>) -> Result<Vec<u32>> {
    if program.folds.is_empty() {
        return Ok(Vec::new());
    }
    let constraints = program.graph.constraints();
    let n = constraints.len();
    let levels = n.max(1).ilog2() as usize + 1;
    budget.charge(n * (1 + levels))?;
    let mut index = budget.table(n, 0u32)?;
    for (i, slot) in index.iter_mut().enumerate() {
        *slot = i as u32;
    }
    index.sort_unstable_by_key(|&i| origin_key(&constraints[i as usize].origin));
    Ok(index)
}

fn origin_key(site: &Origin) -> (u32, usize, usize) {
    (site.source, site.span.start, site.span.end)
}

impl<'p> Builder<'p, '_> {
    pub(super) fn io_scope(&self) -> bool {
        self.program.first_byte.is_some()
            && self
                .frame
                .as_ref()
                .is_none_or(|f| f.key.declaration == self.program.entry)
    }

    fn bare(&mut self, mut id: Id) -> Result<Id> {
        loop {
            self.budget.charge(1)?;
            match self.program.node(id).op {
                Op::Group(next) => id = next,
                _ => return Ok(id),
            }
        }
    }

    // Only unwrap groups and static direct aliases. Never skip computation
    // of a callee. Each earlier alias already holds its exact declaration.
    pub(super) fn ordinary(&mut self, id: Id) -> Result<Option<(BindingId, Ordinary<'p>)>> {
        let id = self.bare(id)?;
        let (instance, d) = match self.program.node(id).op {
            Op::Ordinary {
                instance,
                declaration,
            } => {
                if instance.binding != declaration.id {
                    return Err(Failure::InconsistentAnalysis);
                }
                (instance, declaration)
            }
            Op::Reference(instance) => {
                let Some(Binding::Ordinary(alias, d)) =
                    self.bindings.get(instance.binding.index as usize)
                else {
                    return Ok(None);
                };
                if *alias != instance.binding {
                    return Err(Failure::InconsistentAnalysis);
                }
                (instance, *d)
            }
            _ => return Ok(None),
        };
        let original = self
            .program
            .graph
            .correspondence(instance.id, self.budget.work)?
            .declaration();
        if original != d.id {
            return Err(Failure::InconsistentAnalysis);
        }
        Ok(Some((instance.binding, d)))
    }

    pub(super) fn ordinary_alias(&mut self, def: &Definition, target: BindingId) -> Result<bool> {
        let Some((binding, declaration)) = self.ordinary(def.body)? else {
            return Ok(false);
        };
        if binding != target {
            return Err(Failure::InconsistentAnalysis);
        }
        self.bindings[def.binding.index as usize] = Binding::Ordinary(def.binding, declaration);
        Ok(true)
    }

    pub(super) fn convert(
        &mut self,
        site: Id,
        d: Ordinary<'p>,
        argument: Id,
        latent: Row,
    ) -> Result<()> {
        let node = self.program.node(site);
        if d.kind != OrdinaryKind::ByteOfI32 {
            return Err(self.unsupported(&node.span));
        }
        self.pure(latent, &node.span)?;
        if self.value_kind(self.program.node(argument))? != ValueKind::Scalar(Scalar::I32)
            || self.value_kind(node)? != ValueKind::OptionByte
        {
            return Err(Failure::InconsistentAnalysis);
        }
        self.schedule(Task::Byte(ByteAction::OfI32 {
            site,
            declaration: d.id,
        }))?;
        self.schedule(Task::Eval(argument))
    }

    pub(super) fn perform(&mut self, site: Id, node: &Node<'_>) -> Result<()> {
        let Op::Perform {
            operation,
            occurrence,
            argument,
            ..
        } = node.op
        else {
            return Err(self.unsupported(&node.span));
        };
        let unit = ValueKind::Scalar(Scalar::Unit);
        let (output, effect, failure, action) = match operation {
            ByteOperation::Read => {
                if self.value_kind(self.program.node(argument))? != unit {
                    return Err(Failure::InconsistentAnalysis);
                }
                (
                    ValueKind::OptionByte,
                    "input",
                    "ReadError",
                    ByteAction::ReadOrFail(site),
                )
            }
            ByteOperation::Write => {
                if self.value_kind(self.program.node(argument))? != ValueKind::Byte {
                    return Err(Failure::InconsistentAnalysis);
                }
                (unit, "output", "WriteError", ByteAction::WriteOrFail(site))
            }
            ByteOperation::WriteString => {
                // Unwrap parentheses only. A computed argument may perform
                // effects even when its final value is a known literal.
                let literal = self.bare(argument)?;
                let text = self.program.node(literal);
                if !matches!(text.op, Op::String(_)) {
                    return Err(self.unsupported(&text.span));
                }
                if self.resolve(text.judgment.ty)?.1 != Shape::String {
                    return Err(Failure::InconsistentAnalysis);
                }
                self.pure(text.judgment.evaluation, &text.span)?;
                (
                    unit,
                    "output",
                    "WriteError",
                    ByteAction::WriteStringOrFail { site, literal },
                )
            }
        };
        if self.value_kind(node)? != output {
            return Err(Failure::InconsistentAnalysis);
        }
        let RowExpr::Fixed(labels, origin) = self
            .program
            .graph
            .inspect(occurrence.declared, self.budget.work)?
        else {
            return Err(Failure::InconsistentAnalysis);
        };
        let mut flags = 0;
        for label in labels {
            flags |= match (label.name(), label.argument()) {
                (name, None) if name == effect => 1,
                ("suspend", None) => 2,
                ("fail", Some(name)) if name == failure => 4,
                _ => return Err(self.unsupported(&node.span)),
            };
        }
        if flags != 7 || origin.source != self.program.revision || origin.span != node.span {
            return Err(Failure::InconsistentAnalysis);
        }
        self.schedule(Task::Byte(action))?;
        if operation != ByteOperation::WriteString {
            self.schedule(Task::Eval(argument))?;
        }
        Ok(())
    }

    // A reference to the callback arrow can win a type merge. Require the
    // actual body row or an explicit checker equality, never an assignment.
    // The site narrows the search. Only exact row identities prove the link.
    fn callback_effect(&mut self, latent: Row, body: Row, span: &Span) -> Result<()> {
        if latent == body {
            return Ok(());
        }
        let constraints = self.program.graph.constraints();
        let key = (self.program.revision, span.start, span.end);
        self.budget
            .charge(self.equalities.len().max(1).ilog2() as usize + 2)?;
        let start = self
            .equalities
            .partition_point(|&i| origin_key(&constraints[i as usize].origin) < key);
        for &i in &self.equalities[start..] {
            self.budget.charge(1)?;
            let eq = &constraints[i as usize];
            if origin_key(&eq.origin) != key {
                break;
            }
            if eq.left == latent && eq.right == body {
                return Ok(());
            }
        }
        Err(self.unsupported(span))
    }

    pub(super) fn fold(&mut self, id: Id, node: &Node<'_>) -> Result<()> {
        let Op::Fold {
            callee,
            declaration,
            stages,
        } = node.op
        else {
            return Err(Failure::InconsistentAnalysis);
        };
        let Some((_, d)) = self.ordinary(callee)? else {
            return Err(Failure::InconsistentAnalysis);
        };
        if d.id != declaration || d.kind != OrdinaryKind::OptionFold {
            return Err(Failure::InconsistentAnalysis);
        }
        let [fallback, literal, option] = self.program.folds[stages];
        let callback = self.bare(literal.argument)?;
        let value = self.program.node(literal.argument);
        let Op::Callback { formal, body, .. } = self.program.node(callback).op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let result = self.program.node(body);
        let unit = ValueKind::Scalar(Scalar::Unit);
        if self.value_kind(node)? != unit
            || self.value_kind(self.program.node(fallback.argument))? != unit
            || self.value_kind(result)? != unit
            || self.resolve(formal.ty)?.1 != Shape::Byte
            || self.value_kind(self.program.node(option.argument))? != ValueKind::OptionByte
        {
            return Err(self.unsupported(&node.span));
        }
        self.pure(fallback.call.latent, &node.span)?;
        self.pure(literal.call.latent, &node.span)?;
        self.pure(value.judgment.evaluation, &value.span)?;
        self.callback_effect(option.call.latent, result.judgment.evaluation, &value.span)?;

        // LIFO. The callback's parameter does not enter scope until after
        // evaluating the option. None still executes the first two stages.
        self.schedule(Task::EndFold(id, self.callback))?;
        self.schedule(Task::Eval(body))?;
        self.schedule(Task::Byte(ByteAction::IfSome { fold: id, callback }))?;
        self.schedule(Task::Eval(option.argument))?;
        self.schedule(Task::Byte(ByteAction::Callback(id)))?;
        self.schedule(Task::Byte(ByteAction::Fallback(id)))?;
        self.schedule(Task::Eval(fallback.argument))
    }

    pub(super) fn byte(&mut self, action: ByteAction) -> Result<()> {
        // Count each stage, operation, conversion and potential callback.
        if !matches!(action, ByteAction::End(_)) {
            self.budget.call()?;
        }
        if let ByteAction::IfSome { callback, .. } = action {
            self.budget.call()?;
            self.callback = Some(callback);
            let Op::Callback { formal, .. } = self.program.node(callback).op else {
                return Err(Failure::InconsistentAnalysis);
            };
            let id = formal.binding.ok_or(Failure::InconsistentAnalysis)?;
            let slot = self
                .bindings
                .get_mut(id.index as usize)
                .ok_or(Failure::InconsistentAnalysis)?;
            *slot = Binding::Data {
                id,
                owner: self.frame.as_ref().map(|f| f.number),
                callback: self.callback,
                kind: ValueKind::Byte,
            };
        }
        self.emit(Action::Byte(action))
    }
}
