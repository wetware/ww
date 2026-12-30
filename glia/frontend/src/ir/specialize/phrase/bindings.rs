use super::*;
use crate::analysis::BindingKind;
use crate::types::{Instance, Shape};

type Result<T> = std::result::Result<T, Failure>;

/// A named value can be published only at Evaluation::target(). A parameter
/// denotes a deferred unary body. A discard still has a declaration identity.
#[derive(Debug)]
pub struct Declaration {
    pub binding: BindingId,
    pub origin: Origin,
    pub alias: Option<BindingId>,
    pub parameter: Option<BindingId>,
    pub parameter_origin: Option<Origin>,
}

/// A load uses the written binding. The original is the terminal checked
/// declaration. For a stored selection this identifies the value slot, while
/// its runtime handle identifies the function chosen during initialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reference {
    pub binding: BindingId,
    pub original: BindingId,
    pub instance: InstanceId,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Dependency {
    pub binding: BindingId,
    pub original: BindingId,
    pub origin: Origin,
    pub alias: Option<BindingId>,
}

/// Indexed by the corresponding position in operations(), in invocation order.
#[derive(Debug, PartialEq, Eq)]
pub struct Call {
    pub operation: usize,
    pub tail: bool,
    /// The named reference or, for Kind::Apply, the selecting conditional.
    /// Each selected operand keeps its own reference and origin on its load.
    pub reference_origin: Origin,
    pub callee: Judgment,
    pub argument: Judgment,
    pub evaluated: JoinOperand,
    pub latent: JoinOperand,
    pub effect: JoinOperand,
}

pub(super) fn declaration<V>(
    checked: &Checked<'_, V>,
    budget: &mut Budget<'_>,
) -> Result<Option<Declaration>> {
    checked
        .definition()
        .map(|binding| describe(&Input::session(checked), binding, budget))
        .transpose()
}

pub(super) fn describe<V>(
    checked: &Input<'_, V>,
    binding: &crate::analysis::Binding,
    budget: &mut Budget<'_>,
) -> Result<Declaration> {
    budget.charge(1)?;
    let (judgment, origin, alias) = checked.graph.initializer(binding.id)?;
    if origin.source != checked.revision || origin.span != binding.span {
        return Err(Failure::InconsistentAnalysis);
    }
    let unsupported = || Failure::Unsupported(origin.clone());
    let mut definition = Declaration {
        binding: binding.id,
        origin: origin.clone(),
        alias,
        parameter: None,
        parameter_origin: None,
    };
    match binding.kind {
        BindingKind::Function { .. } => {
            let [param] = checked
                .parameters(binding.id)
                .ok_or(Failure::InconsistentAnalysis)?
            else {
                return Err(unsupported());
            };
            let id = param.binding.ok_or_else(unsupported)?;
            let (_, site, _) = checked.graph.initializer(id)?;
            definition.parameter = Some(id);
            definition.parameter_origin = Some(site.clone());
            function(checked.graph, judgment.ty, origin, 0, budget)?;
        }
        BindingKind::Value if alias.is_none() => {}
        BindingKind::Alias(target) if alias == Some(target) => {}
        _ => return Err(Failure::InconsistentAnalysis),
    }
    Ok(definition)
}

pub(super) fn member<V>(
    checked: &Checked<'_, V>,
    def: crate::Definition<'_>,
    members: &mut Vec<Member>,
    budget: &mut Budget<'_>,
) -> Result<()> {
    if members.len() >= budget.limits.bodies {
        return Err(Failure::BodyLimit);
    }
    let id = checked
        .target_at(members.len())
        .ok_or(Failure::InconsistentAnalysis)?;
    let binding = checked.binding(id).ok_or(Failure::InconsistentAnalysis)?;
    if !def.recursive
        || !binding.recursive
        || binding.span != def.binder.span
        || binding.group != checked.target
    {
        return Err(Failure::InconsistentAnalysis);
    }
    let declaration = describe(&Input::session(checked), binding, budget)?;
    if declaration.parameter.is_none() {
        return Err(Failure::InconsistentAnalysis);
    }
    budget.push(
        members,
        Member {
            declaration,
            root: Id(def.body.index()),
            operations: 0..0,
            calls: 0..0,
        },
    )
}

pub(in crate::ir::specialize) fn function(
    graph: &Graph,
    ty: Ty,
    site: &Origin,
    suspended: usize,
    budget: &mut Budget<'_>,
) -> Result<()> {
    let unsupported = || Failure::Unsupported(site.clone());
    let (
        _,
        Shape::Arrow {
            argument, result, ..
        },
    ) = graph.resolve(ty, budget.work)?
    else {
        return Err(unsupported());
    };
    if !budget.algebraic {
        for ty in [argument, result] {
            if graph.resolve(ty, budget.work)?.1 != Shape::I32 {
                return Err(unsupported());
            }
        }
        return Ok(());
    }

    // Check the whole signature, including unused parameters and phantom
    // arguments. Follow type arguments without unfolding recursive families.
    let mut pending = Vec::new();
    let enqueue = |budget: &mut Budget<'_>, pending: &mut Vec<Ty>, ty| {
        budget.pending(suspended, pending.len())?;
        budget.push(pending, ty)
    };
    enqueue(budget, &mut pending, result)?;
    enqueue(budget, &mut pending, argument)?;
    while let Some(ty) = pending.pop() {
        match graph.resolve(ty, budget.work)?.1 {
            Shape::I32 | Shape::Unit | Shape::Bool => {}
            Shape::Pair(left, right) => {
                enqueue(budget, &mut pending, right)?;
                enqueue(budget, &mut pending, left)?;
            }
            Shape::Tuple(args)
            | Shape::Nominal {
                arguments: args, ..
            } => {
                let children = graph.arguments(args).ok_or(Failure::InconsistentAnalysis)?;
                for &child in children.iter().rev() {
                    enqueue(budget, &mut pending, child)?;
                }
            }
            _ => return Err(unsupported()),
        }
    }
    Ok(())
}

fn stored_value(
    graph: &Graph,
    ty: Ty,
    site: &Origin,
    suspended: usize,
    budget: &mut Budget<'_>,
) -> Result<()> {
    match graph.resolve(ty, budget.work)?.1 {
        Shape::Arrow { .. } => function(graph, ty, site, suspended, budget),
        Shape::I32 | Shape::Unit => Ok(()),
        Shape::Bool | Shape::Pair(..) | Shape::Tuple(_) | Shape::Nominal { .. }
            if budget.algebraic =>
        {
            Ok(())
        }
        _ => Err(Failure::Unsupported(site.clone())),
    }
}

pub(super) fn reference<'a, V>(
    checked: &'a Checked<'_, V>,
    instance: &'a Instance,
    parameter: Option<BindingId>,
    prior: &mut Vec<Prior<'a>>,
    budget: &mut Budget<'_>,
) -> Result<Op<'a>> {
    let binding = instance.binding;
    if Some(binding) == parameter {
        if !matches!(
            checked.binding(binding).map(|b| b.kind),
            Some(BindingKind::Parameter)
        ) {
            return Err(Failure::InconsistentAnalysis);
        }
        return Ok(Op::Session(instance, None));
    }
    if checked.target_position(binding).is_some()
        && checked.binding(binding).is_some_and(|b| b.recursive)
    {
        return Ok(Op::Session(instance, None));
    }
    if checked.binding(binding).is_some() {
        return Err(Failure::Unsupported(instance.origin.clone()));
    }
    budget.pending(0, prior.len())?;
    budget.push(
        prior,
        Prior {
            binding,
            site: &instance.origin,
        },
    )?;
    // A direct alias can name a function body or a stored selection.
    // Consult the full checked original. The dependency pass separately
    // verifies every alias edge, including imported scheme roots.
    if matches!(
        checked.graph.resolve(instance.ty, budget.work)?.1,
        Shape::Arrow { .. }
    ) {
        let root = checked.graph.original(binding)?;
        if checked
            .published(root, budget.work)?
            .is_some_and(|p| p.parameters.is_none())
        {
            return Ok(Op::StoredFunction(instance));
        }
    }
    Ok(Op::Session(instance, None))
}

// Within one graph, an alias always points to an earlier declaration. Process
// newest first so every use of a shared suffix meets at its first edge. Index
// orders the queue only. Publication and deduplication check the complete ID.
pub(super) struct Prior<'a> {
    binding: BindingId,
    site: &'a Origin,
}
impl Ord for Prior<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.binding.index.cmp(&other.binding.index)
    }
}
impl PartialOrd for Prior<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Prior<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Prior<'_> {}

pub(super) fn dependencies<V>(
    checked: &Checked<'_, V>,
    prior: Vec<Prior<'_>>,
    budget: &mut Budget<'_>,
) -> Result<Vec<Dependency>> {
    let graph = checked.graph;
    let mut result: Vec<Dependency> = Vec::new();
    budget.charge(prior.len().saturating_mul(2))?;
    let mut queue = std::collections::BinaryHeap::from(prior);
    while !queue.is_empty() {
        let height = (usize::BITS - queue.len().leading_zeros()) as usize;
        budget.charge(height * 3)?;
        let Prior { binding, site } = queue.pop().ok_or(Failure::InconsistentAnalysis)?;
        if result.last().is_some_and(|last| last.binding == binding) {
            continue;
        }
        let (published, import_alias) = checked
            .published_with_import(binding, budget.work)?
            .ok_or(Failure::InconsistentAnalysis)?;
        let original = graph.original(binding)?;
        let (judgment, origin, alias) = graph.initializer(binding)?;
        budget.push(
            &mut result,
            Dependency {
                binding,
                original,
                origin: origin.clone(),
                alias,
            },
        )?;
        if let Some(target) = alias {
            if target.index >= binding.index || graph.original(target)? != original {
                return Err(Failure::InconsistentAnalysis);
            }
            if import_alias {
                if target != original {
                    return Err(Failure::InconsistentAnalysis);
                }
                // The published alias owns the value. Its imported target is
                // a scheme in this graph, never a published session name.
                stored_value(graph, judgment.ty, site, queue.len(), budget)?;
                continue;
            }
            // Reuse the slot just popped. No growth or additional live task.
            queue.push(Prior {
                binding: target,
                site,
            });
            continue;
        }
        if binding != original {
            return Err(Failure::InconsistentAnalysis);
        }
        match published.parameters {
            Some([param]) if param.binding.is_some() => {
                function(graph, judgment.ty, site, queue.len(), budget)?
            }
            None => stored_value(graph, judgment.ty, site, queue.len(), budget)?,
            _ => return Err(Failure::Unsupported(site.clone())),
        }
    }
    budget.charge(result.len())?;
    result.reverse();
    Ok(result)
}
