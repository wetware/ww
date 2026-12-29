//! Owned projection of the first-order checked IR. Records are in postorder.
//! A group consumes its child, a binary step consumes the previous result
//! and its right operand, and a call consumes the callee then its argument.
//! A function definition delays the entire body. It has no initializer call.

use super::{reserve, Failure, Handle, Store, MAX_RECORDS};
use glia_frontend::analysis::{session::Checked, ArithmeticOperator, BindingKind, ParameterFact};
use glia_frontend::types::{
    BindingId, Error, Graph, Instance, JoinOperand, JoinSource, Judgment, Origin, Row, Shape, Slot,
    Ty,
};
use glia_frontend::{Expr, Expression, Parameter, Phrase, Span};

type View<'a> = Checked<'a, Handle>;
type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Body {
    pub target: Option<BindingId>,
    pub definition: Option<Definition>,
    pub judgment: Judgment,
    pub effect: JoinOperand,
    pub shape: Shape,
    pub code: Vec<Record>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Definition {
    pub id: BindingId,
    pub binder: Origin,
    pub site: Origin,
    pub parent: Option<BindingId>,
    pub initializer: Initializer,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Initializer {
    Value,
    Alias(BindingId),
    Function { formal: ParameterFact, site: Origin },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub site: Origin,
    pub scope: Option<BindingId>,
    pub judgment: Judgment,
    pub effect: JoinOperand,
    pub op: Op,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Op {
    Unit,
    Integer(i32),
    Reference {
        instance: Instance,
        // None is the exact current formal. Never resolve a spelling at run time.
        prior: Option<Handle>,
        declaration: BindingId,
        // Keep weak, absent, shared and fresh slots distinct. The graph
        // retained by the session owns the full plan for this instance.
        scheme: Option<(Ty, Option<Slot<Ty>>)>,
    },
    Group,
    Arithmetic {
        operator: ArithmeticOperator,
        site: Origin,
        inputs: Option<Inputs>,
    },
    Apply {
        callee: Judgment,
        argument: Judgment,
        latent: Row,
        evaluated: Inputs,
        invoked: Inputs,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Inputs {
    pub left: JoinOperand,
    pub right: JoinOperand,
}

fn inputs(graph: &Graph, effect: JoinOperand, site: &Origin) -> Result<Inputs> {
    let JoinSource::Join { index, .. } = effect.source() else {
        return Err(Error::InvalidHandle.into());
    };
    let join = graph
        .joins()
        .get(index as usize)
        .filter(|j| j.result == effect && j.origin == *site)
        .ok_or(Error::InvalidHandle)?;
    Ok(Inputs {
        left: join.left,
        right: join.right,
    })
}

fn reference<V>(
    view: &View<'_>,
    store: &Store<V>,
    id: glia_frontend::types::InstanceId,
    formal: Option<BindingId>,
    work: &mut u32,
) -> Result<Op> {
    let instance = view.graph.instance(id)?.clone();
    let prior = if Some(instance.binding) == formal {
        None
    } else {
        let binding = view
            .published(instance.binding, work)?
            .ok_or(Error::InvalidHandle)?;
        let handle = *binding.value;
        let (body, _) = store.lookup(handle).ok_or(Error::InvalidHandle)?;
        let definition = body.definition.as_ref().ok_or(Error::InvalidHandle)?;
        let parameters = match &definition.initializer {
            Initializer::Function { formal, .. } => Some(std::slice::from_ref(formal)),
            _ => None,
        };
        if handle.id != instance.binding || binding.parameters != parameters {
            return Err(Error::InvalidHandle.into());
        }
        Some(handle)
    };
    let mut mapping = view.graph.correspondence(id, work)?;
    let scheme = match mapping.root() {
        Some(root) => Some((root, mapping.type_slot(root)?)),
        None => None,
    };
    Ok(Op::Reference {
        instance,
        prior,
        declaration: mapping.declaration(),
        scheme,
    })
}

enum Task<'a> {
    Visit(Expr<'a>),
    Group(Expr<'a>),
    Apply(Expr<'a>),
    Step(Expr<'a>, usize),
}

fn schedule<'a>(tasks: &mut Vec<Task<'a>>, task: Task<'a>, work: &mut u32) -> Result<()> {
    if tasks.len() >= MAX_RECORDS {
        return Err(Failure::Limit);
    }
    reserve(tasks, work)?;
    tasks.push(task);
    Ok(())
}

impl Body {
    // Initializer inputs die with the frame. Only delayed bodies need
    // lexical references after publication.
    pub(super) fn captures(&self) -> impl Iterator<Item = Handle> + '_ {
        let delayed = matches!(
            self.definition.as_ref().map(|d| &d.initializer),
            Some(Initializer::Function { .. })
        );
        self.code.iter().filter_map(move |record| match record.op {
            Op::Reference { prior, .. } if delayed => prior,
            _ => None,
        })
    }

    pub(super) fn admit<V>(view: &View<'_>, store: &Store<V>, work: &mut u32) -> Result<Self> {
        let site = |span: Span| Origin {
            source: view.revision,
            span,
        };
        let shape = view.graph.resolve(view.judgment.ty, work)?.1;
        let (root, definition) = match view.parsed.root() {
            Phrase::Expression(expr) => (expr, None),
            Phrase::Definition(def) => {
                let b = view.definition().ok_or(Error::InvalidHandle)?;
                let (_, binder, alias) = view.graph.initializer(b.id)?;
                let initializer = match (b.kind, def.parameters) {
                    (BindingKind::Function { .. }, [Parameter::Bind(param)]) => {
                        let Some([formal]) = view.parameters(b.id) else {
                            return Err(Error::InvalidHandle.into());
                        };
                        Initializer::Function {
                            formal: *formal,
                            site: site(param.span.clone()),
                        }
                    }
                    (BindingKind::Alias(id), []) if alias == Some(id) => Initializer::Alias(id),
                    (BindingKind::Value, []) => Initializer::Value,
                    _ => return Err(Failure::Unsupported(site(def.span))),
                };
                (
                    def.body,
                    Some(Definition {
                        id: b.id,
                        binder: binder.clone(),
                        site: site(def.span),
                        parent: b.parent,
                        initializer,
                    }),
                )
            }
        };
        match shape {
            Shape::I32 | Shape::Unit => {}
            Shape::Arrow {
                argument, result, ..
            } if view.graph.resolve(argument, work)?.1 == Shape::I32
                && view.graph.resolve(result, work)?.1 == Shape::I32 => {}
            _ => return Err(Failure::Unsupported(site(root.span()))),
        }
        let formal = match definition.as_ref().map(|d| &d.initializer) {
            Some(Initializer::Function { formal, .. }) => formal.binding,
            _ => None,
        };
        let mut tasks = Vec::new();
        let mut code = Vec::new();
        schedule(&mut tasks, Task::Visit(root), work)?;
        while let Some(task) = tasks.pop() {
            let expr = match task {
                Task::Visit(e) | Task::Group(e) | Task::Apply(e) | Task::Step(e, _) => e,
            };
            let fact = view.fact(expr).ok_or(Error::InvalidHandle)?;
            let mut origin = site(expr.span());
            let mut judgment = fact.judgment;
            let mut effect = view.effect(expr).ok_or(Error::InvalidHandle)?;
            let op = match task {
                Task::Visit(e) => match e.kind() {
                    Expression::Unit => Op::Unit,
                    Expression::Integer(i) => Op::Integer(i),
                    Expression::Name(name) if name.module.is_none() => reference(
                        view,
                        store,
                        fact.reference.ok_or(Error::InvalidHandle)?,
                        formal,
                        work,
                    )?,
                    Expression::Group(child) => {
                        schedule(&mut tasks, Task::Group(e), work)?;
                        schedule(&mut tasks, Task::Visit(child), work)?;
                        continue;
                    }
                    Expression::Apply(callee, args) if args.iter().len() == 1 => {
                        let (arg, _) = view
                            .stages(e)
                            .and_then(|mut s| s.next())
                            .ok_or(Error::InvalidHandle)?;
                        schedule(&mut tasks, Task::Apply(e), work)?;
                        schedule(&mut tasks, Task::Visit(arg), work)?;
                        schedule(&mut tasks, Task::Visit(callee), work)?;
                        continue;
                    }
                    Expression::Negate(_, first) | Expression::Infix(first, _) => {
                        // Reverse the flat run on the work stack. This keeps
                        // right operands interleaved with their own operators.
                        let steps = view.arithmetic(e).ok_or(Error::InvalidHandle)?;
                        for (i, step) in steps.enumerate().rev() {
                            schedule(&mut tasks, Task::Step(e, i), work)?;
                            if let Some(right) = step.right {
                                schedule(&mut tasks, Task::Visit(right), work)?;
                            }
                        }
                        schedule(&mut tasks, Task::Visit(first), work)?;
                        continue;
                    }
                    _ => return Err(Failure::Unsupported(origin)),
                },
                Task::Group(_) => Op::Group,
                Task::Apply(e) => {
                    let (_, stage) = view
                        .stages(e)
                        .and_then(|mut s| s.next())
                        .ok_or(Error::InvalidHandle)?;
                    origin = site(stage.span.clone());
                    let invoked = inputs(view.graph, stage.effect, &origin)?;
                    let evaluated = inputs(view.graph, invoked.left, &origin)?;
                    if stage.result != judgment
                        || stage.effect != effect
                        || invoked.right.row() != stage.latent
                    {
                        return Err(Error::InvalidHandle.into());
                    }
                    Op::Apply {
                        callee: stage.callee,
                        argument: stage.argument,
                        latent: stage.latent,
                        evaluated,
                        invoked,
                    }
                }
                Task::Step(e, index) => {
                    let step = view
                        .arithmetic(e)
                        .and_then(|s| s.get(index))
                        .ok_or(Error::InvalidHandle)?;
                    origin = site(step.span);
                    judgment = step.result;
                    effect = step.effect;
                    let inputs = step
                        .right
                        .map(|_| inputs(view.graph, effect, &origin))
                        .transpose()?;
                    Op::Arithmetic {
                        operator: step.operator,
                        site: site(step.operator_span),
                        inputs,
                    }
                }
            };
            if judgment.evaluation != effect.row() {
                return Err(Error::InvalidHandle.into());
            }
            if code.len() == MAX_RECORDS {
                return Err(Failure::Limit);
            }
            reserve(&mut code, work)?;
            if view.target.is_some() && code.capacity() > MAX_RECORDS - store.records {
                return Err(Failure::Limit);
            }
            code.push(Record {
                site: origin,
                scope: fact.scope,
                judgment,
                effect,
                op,
            });
        }
        Ok(Self {
            target: view.target,
            definition,
            judgment: view.judgment,
            effect: view.effect,
            shape,
            code,
        })
    }
}
