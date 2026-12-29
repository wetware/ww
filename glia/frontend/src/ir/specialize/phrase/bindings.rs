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

/// A load uses the written binding. Calls retain the same use site, but
/// check the loaded closure against the original declaration, even through an alias.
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
    let Some(binding) = checked.definition() else {
        return Ok(None);
    };
    budget.charge(1)?;
    let (_, origin, alias) = checked.graph.initializer(binding.id)?;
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
            if budget.limits.bodies == 0 {
                return Err(Failure::BodyLimit);
            }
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
            function(checked.graph, checked.judgment.ty, origin, budget)?;
        }
        BindingKind::Value if alias.is_none() => {}
        BindingKind::Alias(target) if alias == Some(target) => {}
        _ => return Err(Failure::InconsistentAnalysis),
    }
    Ok(Some(definition))
}

fn function(graph: &Graph, ty: Ty, site: &Origin, budget: &mut Budget<'_>) -> Result<()> {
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
    for ty in [argument, result] {
        if graph.resolve(ty, budget.work)?.1 != Shape::I32 {
            return Err(unsupported());
        }
    }
    Ok(())
}

pub(super) fn reference<'a, V>(
    checked: &'a Checked<'_, V>,
    instance: &'a Instance,
    parameter: Option<BindingId>,
    dependencies: &mut Vec<Dependency>,
    budget: &mut Budget<'_>,
) -> Result<Op<'a>> {
    let graph = checked.graph;
    let binding = instance.binding;
    if Some(binding) == parameter {
        if !matches!(
            checked.binding(binding).map(|b| b.kind),
            Some(BindingKind::Parameter)
        ) {
            return Err(Failure::InconsistentAnalysis);
        }
        return Ok(Op::Session(instance));
    }
    if checked.binding(binding).is_some() {
        return Err(Failure::Unsupported(instance.origin.clone()));
    }
    // The checker caches the terminal identity. Preserve each immediate edge
    // as well, without resolving names against the current visible scope.
    let original = graph.original(binding)?;
    let mut current = binding;
    loop {
        let prior = checked
            .published(current, budget.work)?
            .ok_or(Failure::InconsistentAnalysis)?;
        let (judgment, origin, alias) = graph.initializer(current)?;
        budget.push(
            dependencies,
            Dependency {
                binding: current,
                original,
                origin: origin.clone(),
                alias,
            },
        )?;
        if let Some(target) = alias {
            current = target;
            continue;
        }
        if current != original {
            return Err(Failure::InconsistentAnalysis);
        }
        match prior.parameters {
            Some([param]) if param.binding.is_some() => {
                function(graph, judgment.ty, &instance.origin, budget)?
            }
            None if matches!(
                graph.resolve(judgment.ty, budget.work)?.1,
                Shape::I32 | Shape::Unit
            ) => {}
            _ => return Err(Failure::Unsupported(instance.origin.clone())),
        }
        return Ok(Op::Session(instance));
    }
}
