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
use glia_frontend::{Comparison, Expr, Expression, Parameter, Phrase, Span};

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
    Compare(Comparison),
    BranchFalse(usize),
    Jump(usize),
    Arithmetic {
        operator: ArithmeticOperator,
        site: Origin,
        inputs: Option<Inputs>,
    },
    Apply {
        tail: bool,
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
    } else if let Some(member) = view.target_position(instance.binding) {
        let binding = view.binding(instance.binding).ok_or(Error::InvalidHandle)?;
        if !binding.recursive {
            return Err(Error::InvalidHandle.into());
        }
        Some(Handle {
            index: store.revisions.len(),
            member,
            id: instance.binding,
        })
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
    Visit(Expr<'a>, bool),
    Compare(Expr<'a>, Comparison),
    Branch(Expr<'a>, Expr<'a>, Expr<'a>, bool),
    Else(Expr<'a>, usize, Expr<'a>, bool),
    End(usize),
    Group(Expr<'a>),
    Apply(Expr<'a>, bool),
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

    pub(super) fn admit<V>(
        view: &View<'_>,
        store: &Store<V>,
        work: &mut u32,
        member_def: Option<glia_frontend::Definition<'_>>,
        member: usize,
        records: usize,
    ) -> Result<Self> {
        let site = |span: Span| Origin {
            source: view.revision,
            span,
        };
        let target = view.target_at(member);
        let (judgment, effect) = if member == 0 {
            (view.judgment, view.effect)
        } else {
            let judgment = view
                .graph
                .initializer(target.ok_or(Error::InvalidHandle)?)?
                .0;
            (judgment, judgment.evaluation.into())
        };
        let shape = view.graph.resolve(judgment.ty, work)?.1;
        let (root, definition) =
            match member_def.map_or_else(|| view.parsed.root(), Phrase::Definition) {
                Phrase::Types(ts) => return Err(Failure::Unsupported(site(ts[0].span.clone()))),
                Phrase::Group(_) => return Err(Error::InvalidHandle.into()),
                Phrase::Expression(expr) => (expr, None),
                Phrase::Definition(def) => {
                    let b = match target {
                        Some(id) => view.binding(id),
                        None => view.definition(),
                    }
                    .ok_or(Error::InvalidHandle)?;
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
        let mut code: Vec<Record> = Vec::new();
        schedule(&mut tasks, Task::Visit(root, formal.is_some()), work)?;
        while let Some(task) = tasks.pop() {
            let expr = match task {
                Task::Visit(e, _)
                | Task::Group(e)
                | Task::Apply(e, _)
                | Task::Step(e, _)
                | Task::Compare(e, _)
                | Task::Branch(e, ..)
                | Task::Else(e, ..) => e,
                Task::End(jump) => {
                    let skip = code.len() - jump - 1;
                    code[jump].op = Op::Jump(skip);
                    continue;
                }
            };
            let fact = view.fact(expr).ok_or(Error::InvalidHandle)?;
            let mut origin = site(expr.span());
            let mut judgment = fact.judgment;
            let mut effect = view.effect(expr).ok_or(Error::InvalidHandle)?;
            let op = match task {
                Task::Visit(e, tail) => match e.kind() {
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
                        // Charge grouping before a tail transfer which has
                        // no continuation. Other groups retain postorder.
                        if !tail {
                            schedule(&mut tasks, Task::Group(e), work)?;
                        }
                        schedule(&mut tasks, Task::Visit(child, tail), work)?;
                        if !tail {
                            continue;
                        }
                        Op::Group
                    }
                    Expression::If(test, yes, no) => {
                        schedule(&mut tasks, Task::Branch(e, yes, no, tail), work)?;
                        schedule(&mut tasks, Task::Visit(test, false), work)?;
                        continue;
                    }
                    Expression::Compare(left, op, right) => {
                        let lhs = view.fact(left).ok_or(Error::InvalidHandle)?;
                        if view.graph.resolve(lhs.judgment.ty, work)?.1 != Shape::I32 {
                            return Err(Failure::Unsupported(origin));
                        }
                        schedule(&mut tasks, Task::Compare(e, op.value), work)?;
                        schedule(&mut tasks, Task::Visit(right, false), work)?;
                        schedule(&mut tasks, Task::Visit(left, false), work)?;
                        continue;
                    }
                    Expression::Apply(callee, args) if args.iter().len() == 1 => {
                        let (arg, _) = view
                            .stages(e)
                            .and_then(|mut s| s.next())
                            .ok_or(Error::InvalidHandle)?;
                        schedule(&mut tasks, Task::Apply(e, tail), work)?;
                        schedule(&mut tasks, Task::Visit(arg, false), work)?;
                        schedule(&mut tasks, Task::Visit(callee, false), work)?;
                        continue;
                    }
                    Expression::Negate(_, first) | Expression::Infix(first, _) => {
                        // Reverse the flat run on the work stack. This keeps
                        // right operands interleaved with their own operators.
                        let steps = view.arithmetic(e).ok_or(Error::InvalidHandle)?;
                        for (i, step) in steps.enumerate().rev() {
                            schedule(&mut tasks, Task::Step(e, i), work)?;
                            if let Some(right) = step.right {
                                schedule(&mut tasks, Task::Visit(right, false), work)?;
                            }
                        }
                        schedule(&mut tasks, Task::Visit(first, false), work)?;
                        continue;
                    }
                    _ => return Err(Failure::Unsupported(origin)),
                },
                Task::Group(_) => Op::Group,
                Task::Compare(_, op) => Op::Compare(op),
                Task::Branch(e, yes, no, tail) => {
                    schedule(&mut tasks, Task::Else(e, code.len(), no, tail), work)?;
                    schedule(&mut tasks, Task::Visit(yes, tail), work)?;
                    Op::BranchFalse(0)
                }
                Task::Else(_, branch, no, tail) => {
                    code[branch].op = Op::BranchFalse(code.len() - branch);
                    schedule(&mut tasks, Task::End(code.len()), work)?;
                    schedule(&mut tasks, Task::Visit(no, tail), work)?;
                    Op::Jump(0)
                }
                Task::End(_) => unreachable!(),
                Task::Apply(e, tail) => {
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
                        tail,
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
            if view.target.is_some() && code.capacity() > MAX_RECORDS - records {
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
            target,
            definition,
            judgment,
            effect,
            shape,
            code,
        })
    }
}
