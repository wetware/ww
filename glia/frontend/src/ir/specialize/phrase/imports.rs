//! Resolve only checked links. The transient directory indexes declarations
//! in producer order. The owned plan contains only initializers and reachable
//! bodies, with one stable slot per selected (owner, binding).
use super::*;
use crate::analysis::{Analysis, Application, ArithmeticSteps, BindingKind, Fact, ParameterFact};
use crate::Expr;

type Result<T> = std::result::Result<T, Failure>;

/// A producer operation's graph handles are identity evidence local to this
/// producer analysis. Keep the table and declaration origin together. Neither
/// the session graph nor a new check of the same text owns these handles.
#[derive(Debug)]
pub struct Producer {
    /// Together with ordinal, identifies a definition across submissions of
    /// this session. A new generation is provisional until evaluation starts.
    pub generation: crate::source::ModuleGeneration,
    /// Zero-based position in Analysis::definitions(), including discarded
    /// initializers and definitions omitted from this plan.
    pub ordinal: usize,
    /// Source table for diagnostics in this check.
    pub table: u64,
    pub declaration: Declaration,
    pub discard: bool,
    pub body: Block,
}

/// Branch destinations and operation indices are relative to this block.
#[derive(Debug)]
pub struct Block {
    pub types: TypeTable,
    pub results: Vec<Option<TypeId>>,
    pub patterns: Vec<Pattern>,
    pub operations: Vec<Operation>,
    pub calls: Vec<Call>,
    pub controls: Vec<Control>,
}

pub(super) struct Input<'a, V> {
    checked: &'a Checked<'a, V>,
    module: Option<usize>,
    pub graph: &'a Graph,
    pub revision: u32,
    pub range: Range<usize>,
}

impl<'a, V> Input<'a, V> {
    pub fn session(checked: &'a Checked<'a, V>) -> Self {
        Self {
            checked,
            module: None,
            graph: checked.graph,
            revision: checked.revision,
            range: 0..checked.parsed.expression_count(),
        }
    }

    fn analysis(&self) -> Option<&'a Analysis<'a>> {
        self.module.map(|m| &self.checked.dependencies()[m])
    }

    pub fn ordinary(&self, id: BindingId) -> Option<crate::analysis::Ordinary<'_>> {
        if self.module.is_none() {
            self.checked.ordinary(id)
        } else {
            None
        }
    }

    pub fn stages(
        &self,
        e: Expr<'a>,
    ) -> Option<impl ExactSizeIterator<Item = (Expr<'a>, &'a Application)>> {
        if self.module.is_some() {
            return None;
        }
        self.checked.stages(e)
    }

    pub fn parameters(&self, id: BindingId) -> Option<&'a [ParameterFact]> {
        match self.analysis() {
            Some(a) => a.parameters(id),
            None => self.checked.parameters(id),
        }
    }

    pub fn fact(&self, e: Expr<'_>) -> Option<&'a Fact> {
        match self.analysis() {
            Some(a) => a.fact(e),
            None => self.checked.fact(e),
        }
    }

    pub fn effect(&self, e: Expr<'_>) -> Option<JoinOperand> {
        match self.analysis() {
            Some(a) => a.effect(e),
            None => self.checked.effect(e),
        }
    }

    pub fn stage(&self, e: Expr<'a>) -> Option<(Expr<'a>, &'a Application)> {
        fn single<T>(mut stages: impl ExactSizeIterator<Item = T>) -> Option<T> {
            if stages.len() == 1 {
                stages.next()
            } else {
                None
            }
        }
        match self.analysis() {
            Some(a) => single(a.stages(e)?),
            None => single(self.checked.stages(e)?),
        }
    }

    pub fn arithmetic(&self, e: Expr<'a>) -> Option<ArithmeticSteps<'a>> {
        match self.analysis() {
            Some(a) => a.arithmetic(e),
            None => self.checked.arithmetic(e),
        }
    }

    pub fn pattern(&self, p: crate::Pattern<'_>) -> Option<crate::analysis::PatternFact> {
        match self.analysis() {
            Some(a) => a.pattern(p),
            None => self.checked.pattern(p),
        }
    }

    pub fn is_local(&self, id: BindingId) -> bool {
        match self.analysis() {
            Some(a) => a.binding(id),
            None => self.checked.binding(id),
        }
        .is_some_and(|b| !b.top_level && b.kind == BindingKind::Value)
    }

    pub fn peer(&self, id: BindingId) -> Option<usize> {
        if self.module.is_some() {
            None
        } else {
            self.checked.target_position(id)
        }
    }

    pub fn reference(
        &self,
        instance: &'a crate::types::Instance,
        qualified: bool,
        parameter: Option<BindingId>,
        prior: &mut Vec<bindings::Prior<'a>>,
        queue: &mut Queue,
        budget: &mut Budget<'_>,
    ) -> Result<Op<'a>> {
        let binding = instance.binding;
        let edge = if let Some(owner) = self.module {
            let a = &self.checked.dependencies()[owner];
            if let Some(local) = a.binding(binding) {
                if local.kind == BindingKind::Parameter {
                    if Some(binding) != parameter {
                        return Err(Failure::Unsupported(instance.origin.clone()));
                    }
                    return Ok(Op::Session(instance, None));
                }
                // Postorder can visit a lexical use before its unsupported
                // enclosing let or pattern. It has no module slot.
                if !local.top_level {
                    return Err(Failure::Unsupported(instance.origin.clone()));
                }
                let index = queue.select(owner, binding, prior.len(), budget)?;
                return Ok(Op::Session(instance, Some(index)));
            }
            self.checked.resolve_dependency(a, binding, budget.work)
        } else if qualified {
            self.checked.resolve_import(binding, budget.work)
        } else {
            return bindings::reference(self.checked, instance, parameter, prior, budget);
        }
        .map_err(|e| match e {
            crate::analysis::Failure::Resource(error) => Failure::from(error),
            _ => Failure::InconsistentAnalysis,
        })?;
        let hit = edge.ok_or_else(|| Failure::Unsupported(instance.origin.clone()))?;
        let modules = self.checked.dependencies();
        budget.charge(modules.len())?;
        let owner = modules
            .iter()
            .position(|a| std::ptr::eq(a, hit.analysis))
            .ok_or(Failure::InconsistentAnalysis)?;
        let index = queue.select(owner, hit.binding, prior.len(), budget)?;
        Ok(Op::Session(instance, Some(index)))
    }
}

struct Slot {
    owner: usize,
    ordinal: usize,
    binding: BindingId,
    range: Range<usize>,
    discard: bool,
    selected: Option<usize>,
}

#[derive(Default)]
pub(super) struct Queue {
    slots: Vec<Slot>,
    jobs: Vec<usize>,
}

impl Queue {
    pub fn new<V>(checked: &Checked<'_, V>, budget: &mut Budget<'_>) -> Result<Self> {
        let mut queue = Self::default();
        for (owner, a) in checked.dependencies().iter().enumerate() {
            budget.charge(1 + a.bindings().len())?;
            let mut start = 0;
            for (ordinal, (def, binding)) in a.definitions().enumerate() {
                let end = def.body.index() + 1;
                if queue
                    .slots
                    .last()
                    .is_some_and(|s| s.owner == owner && s.binding.index >= binding.id.index)
                    || end <= start
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                let slot = Slot {
                    owner,
                    ordinal,
                    binding: binding.id,
                    range: start..end,
                    discard: def.binder.value.is_none(),
                    selected: None,
                };
                budget.push(&mut queue.slots, slot)?;
                start = end;
                if binding.kind == BindingKind::Value {
                    queue.enqueue(queue.slots.len() - 1, 0, budget)?;
                }
            }
        }
        Ok(queue)
    }

    fn enqueue(&mut self, index: usize, live: usize, budget: &mut Budget<'_>) -> Result<usize> {
        let slot = &mut self.slots[index];
        if let Some(id) = slot.selected {
            return Ok(id);
        }
        let id = self.jobs.len();
        if budget.limits.bodies == 0 {
            return Err(Failure::BodyLimit);
        }
        budget.limits.bodies -= 1;
        // Reserve a pending slot until this producer becomes active. This
        // leaves only the remaining allowance for the ordinary planner.
        budget.pending(0, live)?;
        budget.limits.pending -= 1;
        budget.push(&mut self.jobs, index)?;
        slot.selected = Some(id);
        Ok(id)
    }

    fn select(
        &mut self,
        owner: usize,
        id: BindingId,
        live: usize,
        budget: &mut Budget<'_>,
    ) -> Result<usize> {
        budget.charge(1 + (usize::BITS - self.slots.len().leading_zeros()) as usize)?;
        let index = self
            .slots
            .binary_search_by_key(&(owner, id.index), |s| (s.owner, s.binding.index))
            .map_err(|_| Failure::InconsistentAnalysis)?;
        if self.slots[index].binding != id {
            return Err(Failure::InconsistentAnalysis);
        }
        self.enqueue(index, live, budget)
    }

    pub fn finish<V>(
        mut self,
        checked: &Checked<'_, V>,
        budget: &mut Budget<'_>,
    ) -> Result<(Vec<Producer>, Vec<usize>)> {
        let mut producers = Vec::new();
        while let Some(&next) = self.jobs.get(producers.len()) {
            budget.limits.pending += 1;
            let slot = &self.slots[next];
            let a = &checked.dependencies()[slot.owner];
            let input = Input {
                checked,
                module: Some(slot.owner),
                revision: a.origin_source(),
                graph: a.graph(),
                range: slot.range.clone(),
            };
            let binding = a
                .binding(slot.binding)
                .ok_or(Failure::InconsistentAnalysis)?;
            let discard = slot.discard;
            let ordinal = slot.ordinal;
            let root = a
                .file()
                .expressions()
                .nth(slot.range.end - 1)
                .ok_or(Failure::InconsistentAnalysis)?;
            let declaration = bindings::describe(&input, binding, budget)?;
            let parameter = declaration.parameter;
            let (program, root) = build(
                &input,
                budget,
                root,
                parameter,
                &[],
                &mut Vec::new(),
                &mut self,
            )?;
            let body = lower(&input, &program, root, parameter, &mut [], budget)?;
            let table = a.sources().ok_or(Failure::InconsistentAnalysis)?.identity();
            budget.push(
                &mut producers,
                Producer {
                    generation: a
                        .module_identity()
                        .ok_or(Failure::InconsistentAnalysis)?
                        .generation(),
                    ordinal,
                    table,
                    declaration,
                    discard,
                    body,
                },
            )?;
        }
        let mut initializers = Vec::new();
        budget.charge(self.slots.len())?;
        for slot in self.slots {
            if let Some(id) = slot.selected {
                if producers[id].declaration.parameter.is_none() {
                    budget.push(&mut initializers, id)?;
                }
            }
        }
        Ok((producers, initializers))
    }
}
