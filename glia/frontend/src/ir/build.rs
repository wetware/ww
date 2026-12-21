use super::{Definition, Failure, Id, Initializer, Local, Node, Op, Program};
use crate::analysis::{Analysis, Binding, BindingKind};
use crate::types::{BindingId, Origin};
use crate::{Expr, Expression, Parameter, Span};

fn reserve<T>(count: usize) -> Result<Vec<T>, Failure> {
    let mut table = Vec::new();
    table
        .try_reserve_exact(count)
        .map_err(|_| Failure::Allocation)?;
    Ok(table)
}

impl<'a> Program<'a> {
    pub fn build(analysis: &'a Analysis<'_>, work: &mut u32) -> Result<Self, Failure> {
        // The current checker selects no external bindings. Supply its
        // checked declaration lookup here once selection is supported.
        Self::build_with(analysis, work, |_| None)
    }

    #[cfg(test)]
    pub(crate) fn build_with_external(
        analysis: &'a Analysis<'_>,
        work: &mut u32,
        declaration: (BindingId, &Origin),
    ) -> Result<Self, Failure> {
        Self::build_with(analysis, work, |_| Some(declaration))
    }

    fn build_with<'d>(
        analysis: &'a Analysis<'_>,
        work: &mut u32,
        external: impl Fn(BindingId) -> Option<(BindingId, &'d Origin)>,
    ) -> Result<Self, Failure> {
        let expressions = analysis.file().expressions();
        // Prepay both linear passes, including the binding scan hidden by
        // definitions(). Each definition has a binding, parameters included
        // in the upper bound. All other lookups are constant time.
        let bindings = analysis.bindings().len();
        let cost = bindings + expressions.len();
        if cost > *work as usize {
            *work = 0;
            return Err(Failure::WorkLimit);
        }
        *work -= cost as u32;

        let mut definitions = reserve(bindings)?;
        let mut nodes = reserve(expressions.len())?;
        let revision = analysis.revision();
        let graph = analysis.graph();
        let require_source = |id, span: Span| {
            let site = Origin {
                source: revision,
                span,
            };
            let Ok((_, origin, _)) = graph.initializer(id) else {
                return Err(Failure::InconsistentAnalysis(site));
            };
            // Absence from the source table is not proof of external ownership.
            match analysis.binding(id) {
                Some(b) if origin.source == revision && origin.span == b.span => Ok(()),
                None if external(id) == Some((id, origin)) => Err(Failure::Unsupported(site)),
                _ => Err(Failure::InconsistentAnalysis(site)),
            }
        };
        for (def, binding) in analysis.definitions() {
            definitions.push(definition(analysis, def, binding, &require_source)?);
        }
        let top_level = definitions.len();
        for expr in expressions {
            let site = || Origin {
                source: revision,
                span: expr.span(),
            };
            let inconsistent = || Failure::InconsistentAnalysis(site());
            let fact = analysis.fact(expr).ok_or_else(inconsistent)?;
            let op = match expr.kind() {
                Expression::Unit => Op::Unit,
                Expression::Integer(i) => Op::Integer(i),
                Expression::Name(name) => {
                    let id = fact.reference.ok_or_else(inconsistent)?;
                    let instance = graph.instance(id).map_err(|_| inconsistent())?;
                    require_source(instance.binding, expr.span())?;
                    if name.module.is_some() {
                        return Err(Failure::Unsupported(site()));
                    }
                    Op::Reference(instance)
                }
                Expression::Group(child) => Op::Group(index(child)),
                Expression::Let(def, tail) => {
                    let binding = fact
                        .binding
                        .and_then(|id| analysis.binding(id))
                        .ok_or_else(inconsistent)?;
                    let local = Local(definitions.len());
                    definitions.push(definition(analysis, def, binding, &require_source)?);
                    Op::Let(local, index(tail))
                }
                Expression::Apply(callee, _) => {
                    let mut stages = analysis.stages(expr).ok_or_else(inconsistent)?;
                    let (argument, stage) = stages.next().ok_or_else(inconsistent)?;
                    if stages.len() != 0 {
                        return Err(Failure::Unsupported(site()));
                    }
                    Op::Apply {
                        callee: index(callee),
                        argument: index(argument),
                        latent: &stage.latent,
                        effect: &stage.effect,
                    }
                }
                _ => return Err(Failure::Unsupported(site())),
            };
            nodes.push(Node {
                span: expr.span(),
                scope: fact.scope,
                judgment: fact.judgment,
                op,
            });
        }
        Ok(Self {
            source: analysis.source(),
            revision,
            graph,
            entry: analysis.entry(),
            definitions,
            top_level,
            nodes,
        })
    }
}

fn index(expr: Expr<'_>) -> Id {
    Id(expr.index())
}

fn definition(
    analysis: &Analysis<'_>,
    def: crate::Definition<'_>,
    binding: &Binding,
    require_source: &impl Fn(BindingId, Span) -> Result<(), Failure>,
) -> Result<Definition, Failure> {
    let site = || Origin {
        source: analysis.revision(),
        span: def.span.clone(),
    };
    if def.pure.is_some() || def.parameters.len() > 1 {
        return Err(Failure::Unsupported(site()));
    }
    let kind = match (binding.kind, def.parameters) {
        (BindingKind::Function { .. }, [param]) => {
            let Some([formal]) = analysis.parameters(binding.id) else {
                return Err(Failure::InconsistentAnalysis(site()));
            };
            let span = match (param, formal.binding) {
                (Parameter::Unit(span), None) => span,
                (Parameter::Bind(binder), Some(_)) => &binder.span,
                _ => return Err(Failure::InconsistentAnalysis(site())),
            };
            Initializer::Function {
                parameter: formal.binding,
                span: span.clone(),
            }
        }
        // Direct literals generalize like explicit functions. Groups
        // preserve the literal facts even with no written formals here.
        (BindingKind::Function { .. }, []) if analysis.literal_parameters(def.body).is_some() => {
            return Err(Failure::Unsupported(site()));
        }
        (BindingKind::Alias(target), []) => {
            // Check every immediate edge once, even in unused definitions.
            // Specialization can inspect the target without evaluating the RHS.
            require_source(target, def.body.span())?;
            Initializer::Alias(target)
        }
        (BindingKind::Value, []) => Initializer::Value,
        _ => return Err(Failure::InconsistentAnalysis(site())),
    };
    Ok(Definition {
        binding: binding.id,
        span: def.span,
        discard: def.binder.value.is_none(),
        kind,
        body: index(def.body),
    })
}
