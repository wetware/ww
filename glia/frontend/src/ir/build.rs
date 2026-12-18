use super::{Definition, Failure, Id, Initializer, Local, Node, Op, Program};
use crate::analysis::{Analysis, Application, Binding, BindingKind};
use crate::types::Origin;
use crate::{Arguments, Expr, Expression, Parameter};

fn reserve<T>(count: usize) -> Result<Vec<T>, Failure> {
    let mut table = Vec::new();
    table
        .try_reserve_exact(count)
        .map_err(|_| Failure::Allocation)?;
    Ok(table)
}

impl<'a> Program<'a> {
    pub fn build(analysis: &'a Analysis<'_>, work: &mut u32) -> Result<Self, Failure> {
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
        for (def, binding) in analysis.definitions() {
            definitions.push(definition(def, binding, revision)?);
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
                Expression::Name(name) if name.module.is_none() => {
                    let id = fact.reference.ok_or_else(inconsistent)?;
                    Op::Reference(graph.instance(id).map_err(|_| inconsistent())?)
                }
                Expression::Group(child) => Op::Group(index(child)),
                Expression::Let(def, tail) => {
                    let binding = fact
                        .binding
                        .and_then(|id| analysis.binding(id))
                        .ok_or_else(inconsistent)?;
                    let local = Local(definitions.len());
                    definitions.push(definition(def, binding, revision)?);
                    Op::Let(local, index(tail))
                }
                Expression::Apply(callee, args) => {
                    application(callee, args, fact.application, site())?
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

// Only unary calls have committed judgments today. Never flatten extra
// arguments or reconstruct intermediate stages from the final type.
fn application<'a>(
    callee: Expr<'a>,
    args: Arguments<'a>,
    call: Option<Application>,
    site: Origin,
) -> Result<Op<'a>, Failure> {
    let mut args = args.iter();
    let (Some(argument), None) = (args.next(), args.next()) else {
        return Err(Failure::Unsupported(site));
    };
    Ok(Op::Apply {
        callee: index(callee),
        argument: index(argument),
        latent: call.ok_or(Failure::InconsistentAnalysis(site))?.latent,
    })
}

fn definition(
    def: crate::Definition<'_>,
    binding: &Binding,
    revision: u32,
) -> Result<Definition, Failure> {
    let site = || Origin {
        source: revision,
        span: def.span.clone(),
    };
    if def.pure.is_some() || def.parameters.len() > 1 {
        return Err(Failure::Unsupported(site()));
    }
    let kind = match (binding.kind, def.parameters) {
        (BindingKind::Function { parameter: None }, [Parameter::Unit(span)]) => {
            Initializer::Function {
                parameter: None,
                span: span.clone(),
            }
        }
        (
            BindingKind::Function {
                parameter: Some(id),
            },
            [Parameter::Bind(b)],
        ) => Initializer::Function {
            parameter: Some(id),
            span: b.span.clone(),
        },
        (BindingKind::Alias(target), []) => Initializer::Alias(target),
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

#[cfg(test)]
#[test]
fn unsupported_stages_are_distinct_from_missing_call_facts() {
    // The merged checker rejects multiple arguments before IR construction.
    // Exercise the adapter directly with parser output at that boundary.
    for (source, unsupported) in [
        ("let main () = f () ()", true),
        ("let main () = f ()", false),
    ] {
        let file = crate::parse_file(source).unwrap();
        let body = file.definitions().next().unwrap().body;
        let Expression::Apply(callee, args) = body.kind() else {
            panic!()
        };
        let site = Origin {
            source: 8,
            span: body.span(),
        };
        let error = application(callee, args, None, site.clone()).unwrap_err();
        assert_eq!(
            error,
            if unsupported {
                Failure::Unsupported(site)
            } else {
                Failure::InconsistentAnalysis(site)
            }
        );
    }
}
