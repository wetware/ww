use super::{Allocation, Application, Binding, BindingKind, Fact, Problem};
use crate::types::{
    push, BindingId, Declaration, Error, Initializer, JoinOperand, Judgment, Origin, Row, Shape,
    Transaction, Ty,
};
use crate::{Definition, Expr, Expression, File, Parameter, Span};

type Scope = Option<BindingId>;
type Result<T> = std::result::Result<T, Problem>;

enum Rhs<'f> {
    Function(Declaration, Ty, Scope),
    Value(Declaration),
    Alias(Expr<'f>),
}

// Each continuation owns its lexical boundary. Finishing a nested declaration
// cannot change the scope saved for a sibling or enclosing expression.
enum Task<'f> {
    Eval(Expr<'f>, Scope),
    Group(Expr<'f>, Expr<'f>),
    Apply(Expr<'f>, Expr<'f>, Expr<'f>),
    Let(Expr<'f>, Expr<'f>, BindingId, JoinOperand),
    Bind {
        def: Definition<'f>,
        scope: Scope,
        start: Allocation,
        rhs: Rhs<'f>,
        local: Option<(Expr<'f>, Expr<'f>)>,
    },
}

struct Checker<'a, 'f, 'g> {
    tx: &'a mut Transaction<'g>,
    source: &'a str,
    revision: u32,
    span: &'a mut Span,
    empty: Row,
    tasks: Vec<Task<'f>>,
    bindings: Vec<Binding>,
    facts: Vec<Option<Fact>>,
    top: Scope,
    entry: Scope,
}

pub(super) fn command(
    tx: &mut Transaction<'_>,
    file: &File,
    source: &str,
    revision: u32,
    span: &mut Span,
) -> Result<(BindingId, Vec<Binding>, Vec<Option<Fact>>)> {
    let count = file.expression_count();
    tx.charge(count)?;
    let mut facts = Vec::new();
    facts
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation)?;
    facts.resize(count, None);
    let empty = tx.concrete(
        [],
        Origin {
            source: revision,
            span: 0..0,
        },
    )?;
    let mut checker = Checker {
        tx,
        source,
        revision,
        span,
        empty,
        tasks: Vec::new(),
        bindings: Vec::new(),
        facts,
        top: None,
        entry: None,
    };
    for def in file.definitions() {
        checker.define(def, checker.top, None)?;
        while let Some(task) = checker.tasks.pop() {
            checker.tx.charge(1)?;
            checker.step(task)?;
        }
    }
    *checker.span = source.len()..source.len();
    Ok((
        checker.entry.ok_or(Problem::Entry)?,
        checker.bindings,
        checker.facts,
    ))
}

impl Fact {
    fn new(scope: Scope, ty: Ty, effect: impl Into<JoinOperand>) -> Self {
        let effect = effect.into();
        Self {
            scope,
            judgment: Judgment {
                ty,
                evaluation: effect.row(),
            },
            reference: None,
            application: None,
            binding: None,
            effect,
        }
    }
}

impl<'f> Checker<'_, 'f, '_> {
    fn origin(&self, span: Span) -> Origin {
        Origin {
            source: self.revision,
            span,
        }
    }

    fn allocated(&self) -> Allocation {
        Allocation {
            types: self.tx.node_count(),
            rows: self.tx.row_count(),
            equalities: self.tx.constraints().len(),
        }
    }

    fn record(
        &mut self,
        id: BindingId,
        span: Span,
        parent: Scope,
        kind: BindingKind,
        top_level: bool,
        start: Allocation,
    ) -> Result<()> {
        // This fresh graph contains exactly one binding per source binder.
        debug_assert_eq!(id.index as usize, self.bindings.len());
        let end = self.allocated();
        let allocation = Allocation {
            types: end.types - start.types,
            rows: end.rows - start.rows,
            equalities: end.equalities - start.equalities,
        };
        push(
            &mut self.bindings,
            Binding {
                id,
                span,
                parent,
                kind,
                top_level,
                allocation,
            },
        )?;
        Ok(())
    }

    fn lookup(&mut self, mut scope: Scope, name: &str) -> Result<BindingId> {
        while let Some(id) = scope {
            let b = &self.bindings[id.index as usize];
            let candidate = &self.source[b.span.clone()];
            // Charge the link even on a length mismatch, then bound byte comparisons.
            self.tx.charge(1)?;
            if candidate.len() == name.len() {
                self.tx.charge(name.len())?;
                if candidate == name {
                    return Ok(id);
                }
            }
            scope = b.parent;
        }
        Err(Problem::Unresolved)
    }

    fn define(
        &mut self,
        def: Definition<'f>,
        scope: Scope,
        local: Option<(Expr<'f>, Expr<'f>)>,
    ) -> Result<()> {
        *self.span = def.binder.span.clone();
        let start = self.allocated();
        if def.parameters.len() > 1 || def.pure.is_some() {
            return Err(Problem::Unsupported);
        }
        if local.is_none() && def.binder.value.as_deref() == Some("main") {
            if self.entry.is_some() {
                return Err(Problem::Unsupported);
            }
            if !matches!(def.parameters, [Parameter::Unit(_)]) {
                return Err(Problem::Entry);
            }
        }
        let mut inner = scope;
        let rhs = if let Some(param) = def.parameters.first() {
            // The argument belongs to the function interval. Its own uses
            // share one monotype even when the enclosing function generalizes.
            let mark = self.tx.declaration()?;
            let mut parameter = None;
            let ty = match param {
                Parameter::Unit(_) => self.tx.alloc(Shape::Unit)?,
                Parameter::Bind(binder) => {
                    let before = self.allocated();
                    let weak = self.tx.declaration()?;
                    let ty = self.tx.alloc(Shape::Variable)?;
                    let id = self.tx.freeze(
                        weak,
                        Initializer::Other,
                        Judgment {
                            ty,
                            evaluation: self.empty,
                        },
                        self.origin(binder.span.clone()),
                    )?;
                    self.record(
                        id,
                        binder.span.clone(),
                        scope,
                        BindingKind::Parameter,
                        false,
                        before,
                    )?;
                    parameter = Some(id);
                    if binder.value.is_some() {
                        inner = parameter;
                    }
                    ty
                }
            };
            Rhs::Function(mark, ty, parameter)
        } else {
            // Parentheses preserve direct references. All other supported
            // value initializers remain monomorphic.
            let mut expr = def.body;
            while let Expression::Group(child) = expr.kind() {
                self.tx.charge(1)?;
                expr = child;
            }
            if matches!(expr.kind(), Expression::Name(_)) && def.binder.value.is_some() {
                Rhs::Alias(expr)
            } else {
                Rhs::Value(self.tx.declaration()?)
            }
        };
        let body = def.body;
        push(
            &mut self.tasks,
            Task::Bind {
                def,
                scope,
                start,
                rhs,
                local,
            },
        )?;
        push(&mut self.tasks, Task::Eval(body, inner))?;
        Ok(())
    }

    fn fact(&self, expr: Expr<'_>) -> Fact {
        self.facts[expr.index()].expect("child checked before its parent")
    }

    fn bind(
        &mut self,
        def: Definition<'f>,
        scope: Scope,
        start: Allocation,
        rhs: Rhs<'f>,
        local: Option<(Expr<'f>, Expr<'f>)>,
    ) -> Result<()> {
        let body = self.fact(def.body);
        let entry = local.is_none() && def.binder.value.as_deref() == Some("main");
        let site = self.origin(def.binder.span.clone());
        *self.span = def.body.span();
        let (id, kind, effect) = match rhs {
            Rhs::Function(mark, argument, parameter) => {
                let result = body.judgment.ty;
                if entry {
                    self.tx
                        .unify(argument, result, self.origin(def.body.span()))?;
                }
                let ty = self.tx.alloc(Shape::Arrow {
                    argument,
                    latent: body.judgment.evaluation,
                    result,
                })?;
                let id = self.tx.freeze(
                    mark,
                    Initializer::Function,
                    Judgment {
                        ty,
                        evaluation: self.empty,
                    },
                    site,
                )?;
                (id, BindingKind::Function { parameter }, self.empty.into())
            }
            Rhs::Value(mark) => {
                let id = self
                    .tx
                    .freeze(mark, Initializer::Other, body.judgment, site)?;
                (id, BindingKind::Value, body.effect)
            }
            Rhs::Alias(name) => {
                let reference = self.fact(name).reference.expect("checked name");
                let target = self.tx.instance_binding(reference)?;
                let id = self.tx.alias(target, site)?;
                (id, BindingKind::Alias(target), body.effect)
            }
        };
        self.record(
            id,
            def.binder.span.clone(),
            scope,
            kind,
            local.is_none(),
            start,
        )?;
        let next = if def.binder.value.is_some() {
            Some(id)
        } else {
            scope
        };
        if let Some((expr, tail)) = local {
            push(&mut self.tasks, Task::Let(expr, tail, id, effect))?;
            push(&mut self.tasks, Task::Eval(tail, next))?;
        } else {
            self.top = next;
            if entry {
                self.entry = Some(id);
            }
        }
        Ok(())
    }

    fn step(&mut self, task: Task<'f>) -> Result<()> {
        let (expr, fact) = match task {
            Task::Bind {
                def,
                scope,
                start,
                rhs,
                local,
            } => {
                return self.bind(def, scope, start, rhs, local);
            }
            Task::Eval(expr, scope) => {
                *self.span = expr.span();
                let fact = match expr.kind() {
                    Expression::Unit => Fact::new(scope, self.tx.alloc(Shape::Unit)?, self.empty),
                    Expression::Integer(_) => {
                        Fact::new(scope, self.tx.alloc(Shape::I32)?, self.empty)
                    }
                    Expression::Name(name) if name.module.is_none() => {
                        let id = self.lookup(scope, &name.member.value)?;
                        let instance = self.tx.instantiate(id, self.origin(expr.span()))?;
                        let mut fact = Fact::new(scope, instance.ty, self.empty);
                        fact.reference = Some(instance.id);
                        fact
                    }
                    Expression::Group(child) => {
                        push(&mut self.tasks, Task::Group(expr, child))?;
                        push(&mut self.tasks, Task::Eval(child, scope))?;
                        return Ok(());
                    }
                    Expression::Apply(callee, args) if args.iter().len() == 1 => {
                        let arg = args.iter().next().unwrap();
                        push(&mut self.tasks, Task::Apply(expr, callee, arg))?;
                        push(&mut self.tasks, Task::Eval(arg, scope))?;
                        push(&mut self.tasks, Task::Eval(callee, scope))?;
                        return Ok(());
                    }
                    Expression::Let(def, tail) => {
                        return self.define(def, scope, Some((expr, tail)))
                    }
                    _ => return Err(Problem::Unsupported),
                };
                (expr, fact)
            }
            Task::Group(expr, child) => {
                let child = self.fact(child);
                let mut group = Fact::new(child.scope, child.judgment.ty, child.effect);
                // Parentheses preserve the callee occurrence without creating a use.
                group.reference = child.reference;
                (expr, group)
            }
            Task::Let(expr, tail, id, initializer) => {
                let tail = self.fact(tail);
                *self.span = expr.span();
                let effect = self
                    .tx
                    .join(initializer, tail.effect, self.origin(expr.span()))?;
                let mut fact = Fact::new(
                    self.bindings[id.index as usize].parent,
                    tail.judgment.ty,
                    effect,
                );
                fact.binding = Some(id);
                (expr, fact)
            }
            Task::Apply(expr, callee, arg) => (expr, self.apply(expr, callee, arg)?),
        };
        self.facts[expr.index()] = Some(fact);
        Ok(())
    }

    fn apply(&mut self, expr: Expr<'_>, callee: Expr<'_>, arg: Expr<'_>) -> Result<Fact> {
        let f = self.fact(callee);
        let x = self.fact(arg);
        *self.span = callee.span();
        let (root, shape) = self.tx.resolve(f.judgment.ty)?;
        let (latent, result) = match shape {
            Shape::Arrow {
                argument,
                latent,
                result,
            } => {
                *self.span = arg.span();
                self.tx
                    .unify(argument, x.judgment.ty, self.origin(arg.span()))?;
                (latent, result)
            }
            Shape::Variable => {
                let latent = self.tx.unknown()?;
                let result = self.tx.alloc(Shape::Variable)?;
                let arrow = self.tx.alloc(Shape::Arrow {
                    argument: x.judgment.ty,
                    latent,
                    result,
                })?;
                self.tx.unify(root, arrow, self.origin(expr.span()))?;
                (latent, result)
            }
            _ => return Err(Problem::NotCallable),
        };
        *self.span = expr.span();
        let site = self.origin(expr.span());
        let evaluated = self.tx.join(f.effect, x.effect, site.clone())?;
        let call = match f.reference {
            Some(id) => self.tx.call_operand(id, Some(latent))?,
            None => latent.into(),
        };
        let effect = self.tx.join(evaluated, call, site)?;
        let mut fact = Fact::new(f.scope, result, effect);
        fact.application = Some(Application {
            callee: f.judgment,
            argument: x.judgment,
            latent: call.row(),
        });
        Ok(fact)
    }
}
