use super::modules::{LinkedExport, LinkedModule, LinkedModuleSpec};

type LinkedModules = Option<Vec<LinkedModule>>;
use super::{
    operations::{signature_type, OperationDeclaration, Operations},
    Allocation, Application, Binding, BindingKind, Detail, Fact, OperationId, OperationUse,
    ParameterFact, Parameters, Problem, Retention, Tables,
};
use crate::types::{
    push, BindingId, Declaration, Error, Initializer, JoinOperand, JoinSource, Judgment, Origin,
    Row, Shape, Transaction, Ty,
};
use crate::{Definition, Expr, Expression, File, Parameter, Span};

mod adt;
mod integer;
use adt::ResolvedConstructor;
mod patterns;
mod recursion;

type Scope = Option<BindingId>;
type Result<T> = std::result::Result<T, Problem>;

#[derive(Clone, Copy)]
enum Position {
    Ordinary,
    PinnedBody,
}

enum Joins {
    Ordinary,
    Binary,
    SharedEmpty,
}

enum Rhs<'f> {
    Function(Declaration, Parameters),
    Literal(Declaration),
    Value(Declaration),
    Alias(Expr<'f>),
}

// Each continuation owns its lexical boundary. Finishing a nested declaration
// cannot change the scope saved for a sibling or enclosing expression.
enum Task<'f> {
    Eval(Expr<'f>, Scope, Position),
    List {
        expr: Expr<'f>,
        index: usize,
        start: usize,
        // The first item establishes the element type and the initial effect.
        prefix: Option<(Ty, JoinOperand, bool)>,
    },
    OptionSome(Expr<'f>),
    Destructure(Expr<'f>, Vec<Declaration>, usize),
    Tail(Expr<'f>, Option<crate::types::ConstructorId>),
    Match(Expr<'f>, usize, Option<JoinOperand>),
    Group(Expr<'f>, Expr<'f>),
    Condition(Expr<'f>),
    Branches(Expr<'f>),
    CompareLeft(Expr<'f>),
    CompareRight(Expr<'f>),
    ShortCircuitLeft(Expr<'f>),
    ShortCircuitRight(Expr<'f>, Ty),
    Pair(Expr<'f>),
    Tuple(Expr<'f>),
    Apply(Expr<'f>, usize),
    Map {
        expr: Expr<'f>,
        // Even slots are keys. Each odd slot holds the following value.
        slot: usize,
        start: usize,
        scope: Scope,
        effect: Option<JoinOperand>,
        nonexpansive: bool,
    },
    Pipe {
        expr: Expr<'f>,
        index: usize,
        start: usize,
        scope: Scope,
    },
    PipeInvoke {
        expr: Expr<'f>,
        index: usize,
        start: usize,
        scope: Scope,
    },
    Arithmetic(Expr<'f>),
    Infix {
        expr: Expr<'f>,
        index: usize,
        start: usize,
        ty: Ty,
        effect: JoinOperand,
    },
    Perform(Expr<'f>, Expr<'f>, OperationId),
    Func(Expr<'f>, Scope, Parameters, Position),
    Let(Expr<'f>, Expr<'f>, BindingId, JoinOperand),
    LetGroup(Expr<'f>, Expr<'f>, usize, usize),
    BindGroup(recursion::Group<'f>),
    Bind {
        mark: usize,
        def: Definition<'f>,
        scope: Scope,
        start: Allocation,
        rhs: Rhs<'f>,
        local: Option<(Expr<'f>, Expr<'f>)>,
    },
}

enum Context<'a, 'f> {
    Command(&'a str),
    CommandLinked {
        source: &'a str,
        linked: LinkedModules,
    },
    Phrase {
        previous: super::session::History<'a>,
        linked: LinkedModules,
        // Borrow spellings from the parsed binders. Never slice a different revision.
        names: Vec<&'f str>,
    },
    Module {
        names: Vec<&'f str>,
        linked: LinkedModules,
    },
}

impl Context<'_, '_> {
    fn linked(&self) -> Option<&[LinkedModule]> {
        match self {
            Self::CommandLinked { linked, .. }
            | Self::Phrase { linked, .. }
            | Self::Module { linked, .. } => linked.as_deref(),
            _ => None,
        }
    }
    fn is_command(&self) -> bool {
        matches!(self, Self::Command(_) | Self::CommandLinked { .. })
    }
    fn is_module(&self) -> bool {
        matches!(self, Self::Module { .. })
    }
}

struct Checker<'a, 'f, 'g> {
    tx: &'a mut Transaction<'g>,
    context: Context<'a, 'f>,
    source: u32,
    span: &'a mut Span,
    empty: Row,
    joins: Joins,
    numbers: integer::Constraints,
    tasks: Vec<Task<'f>>,
    tables: Tables,
    top: Scope,
    entry: Scope,
}

#[derive(Default)]
pub(super) struct Declarations<'a> {
    pub operations: Option<(u32, Vec<crate::Operation>)>,
    pub contracts: &'a [OperationDeclaration],
    pub selection: super::Selection<'a>,
}

pub(super) fn command(
    tx: &mut Transaction<'_>,
    file: &File,
    source: &str,
    revision: u32,
    span: &mut Span,
    declarations: Declarations<'_>,
    retention: Retention,
) -> Result<(BindingId, Tables)> {
    let operations = match declarations.operations {
        Some((source, ops)) => Some(Operations::select(tx, source, ops, declarations.contracts)?),
        None => None,
    };
    let before = tx.remaining();
    let closed = if file.arena.has_pure && retention == Retention::ClosedFirstOrder {
        super::retention::classify(tx, file)?
    } else {
        Vec::new()
    };
    let retention_work = before - tx.remaining();
    let mut checker = start(
        tx,
        Context::Command(source),
        (file.expression_count(), file.arena.pattern_count as usize),
        revision,
        span,
        declarations.selection,
    )?;
    checker.declare_types(file.types(), None)?;
    checker.tables.operations = operations;
    checker.tables.retention_work = retention_work;
    checker.check_file(file, &closed)?;
    checker.finish_numbers(0)?;
    let entry = checker.entry.ok_or(Problem::Entry)?;
    if let Some(anchor) = file.expressions().next() {
        checker
            .tables
            .finish_collection_sites(checker.tx, anchor, revision)?;
    }
    *checker.span = source.len()..source.len();
    Ok((entry, checker.tables))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn command_with_links(
    tx: &mut Transaction<'_>,
    file: &File,
    source: &str,
    origin_source: u32,
    revision: u32,
    span: &mut Span,
    declarations: Declarations<'_>,
    retention: Retention,
    links: &[LinkedModuleSpec<'_>],
) -> Result<(BindingId, Tables, LinkedModules)> {
    let operations = match declarations.operations {
        Some((source, ops)) => Some(Operations::select(tx, source, ops, declarations.contracts)?),
        None => None,
    };
    let before = tx.remaining();
    let closed = if file.arena.has_pure && retention == Retention::ClosedFirstOrder {
        super::retention::classify(tx, file)?
    } else {
        Vec::new()
    };
    let retention_work = before - tx.remaining();
    let mut checker = start_with_links(
        tx,
        Context::CommandLinked {
            source,
            linked: None,
        },
        (file.expression_count(), file.arena.pattern_count as usize),
        origin_source,
        span,
        declarations.selection,
        links,
    )?;
    checker.declare_types(file.types(), None)?;
    checker.tables.operations = operations;
    checker.tables.retention_work = retention_work;
    checker.check_file(file, &closed)?;
    checker.finish_numbers(0)?;
    let entry = checker.entry.ok_or(Problem::Entry)?;
    if let Some(anchor) = file.expressions().next() {
        checker
            .tables
            .finish_collection_sites(checker.tx, anchor, origin_source)?;
    }
    *checker.span = source.len()..source.len();
    let _ = revision;
    let linked = match &mut checker.context {
        Context::CommandLinked { linked, .. } | Context::Module { linked, .. } => linked.take(),
        _ => None,
    };
    Ok((entry, checker.tables, linked))
}

/// Check a complete module in library mode. No `main` definition is required.
#[allow(clippy::too_many_arguments)]
pub(super) fn module_at(
    generation: crate::source::ModuleGeneration,
    tx: &mut Transaction<'_>,
    file: &File,
    source: &str,
    origin_source: u32,
    span: &mut Span,
    declarations: Declarations<'_>,
    retention: Retention,
    links: &[LinkedModuleSpec<'_>],
) -> Result<(BindingId, Tables, LinkedModules)> {
    let operations = match declarations.operations {
        Some((source, ops)) => Some(Operations::select(tx, source, ops, declarations.contracts)?),
        None => None,
    };
    let before = tx.remaining();
    let closed = if file.arena.has_pure && retention == Retention::ClosedFirstOrder {
        super::retention::classify(tx, file)?
    } else {
        Vec::new()
    };
    let retention_work = before - tx.remaining();
    let mut checker = start_with_links(
        tx,
        Context::Module {
            names: Vec::new(),
            linked: None,
        },
        (file.expression_count(), file.arena.pattern_count as usize),
        origin_source,
        span,
        declarations.selection,
        links,
    )?;
    checker.declare_types(file.types(), Some(generation))?;
    checker.tables.operations = operations;
    checker.tables.retention_work = retention_work;
    checker.check_file(file, &closed)?;
    checker.finish_numbers(0)?;
    // A type-only module has no value initializer. Keep a private unit
    // judgment as the analysis root, outside the value and export tables.
    let entry = match checker.entry {
        Some(id) => id,
        None if !file.types().is_empty() => {
            let mark = checker.tx.declaration()?;
            let ty = checker.tx.alloc(Shape::Unit)?;
            checker.tx.freeze(
                mark,
                Initializer::Other,
                Judgment {
                    ty,
                    evaluation: checker.empty,
                },
                checker.origin(0..0),
            )?
        }
        None => return Err(Problem::Entry),
    };
    if let Some(anchor) = file.expressions().next() {
        checker
            .tables
            .finish_collection_sites(checker.tx, anchor, origin_source)?;
    }
    *checker.span = source.len()..source.len();
    let linked = match &mut checker.context {
        Context::CommandLinked { linked, .. } | Context::Module { linked, .. } => linked.take(),
        _ => None,
    };
    Ok((entry, checker.tables, linked))
}

fn start<'a, 'f, 'g>(
    tx: &'a mut Transaction<'g>,
    context: Context<'a, 'f>,
    (count, pattern_count): (usize, usize),
    source: u32,
    span: &'a mut Span,
    selection: super::Selection<'_>,
) -> Result<Checker<'a, 'f, 'g>> {
    start_impl(
        tx,
        context,
        (count, pattern_count),
        source,
        span,
        selection,
        None,
    )
}

fn start_with_links<'a, 'f, 'g>(
    tx: &'a mut Transaction<'g>,
    context: Context<'a, 'f>,
    (count, pattern_count): (usize, usize),
    source: u32,
    span: &'a mut Span,
    selection: super::Selection<'_>,
    links: &[LinkedModuleSpec<'_>],
) -> Result<Checker<'a, 'f, 'g>> {
    start_impl(
        tx,
        context,
        (count, pattern_count),
        source,
        span,
        selection,
        Some(links),
    )
}

fn start_impl<'a, 'f, 'g>(
    tx: &'a mut Transaction<'g>,
    mut context: Context<'a, 'f>,
    (count, pattern_count): (usize, usize),
    source: u32,
    span: &'a mut Span,
    selection: super::Selection<'_>,
    links: Option<&[LinkedModuleSpec<'_>]>,
) -> Result<Checker<'a, 'f, 'g>> {
    tx.charge(count + pattern_count)?;
    let mut patterns = Vec::new();
    patterns
        .try_reserve_exact(pattern_count)
        .map_err(|_| Error::Allocation)?;
    patterns.resize(pattern_count, None);
    let mut facts = Vec::new();
    facts
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation)?;
    facts.resize(count, None);
    let empty = tx.concrete([], Origin { source, span: 0..0 })?;
    let installed = selection.install(tx, empty)?;
    if let Some(links) = links {
        let linked = install_links(tx, links)?;
        match &mut context {
            Context::CommandLinked { linked: slot, .. }
            | Context::Phrase { linked: slot, .. }
            | Context::Module { linked: slot, .. } => {
                *slot = linked;
            }
            _ => {}
        }
    }
    let first_binding = tx.binding_count();
    let top = match &context {
        Context::Command(_) | Context::CommandLinked { .. } | Context::Module { .. } => None,
        Context::Phrase { previous, .. } => previous.head(),
    };
    Ok(Checker {
        tx,
        context,
        source,
        span,
        empty,
        joins: Joins::Binary,
        numbers: integer::Constraints::new(),
        tasks: Vec::new(),
        tables: Tables {
            facts,
            patterns,
            first_binding,
            ordinary: installed.ordinary,
            pinned: installed.pinned,
            ..Tables::default()
        },
        top,
        entry: None,
    })
}

pub(super) fn phrase_at(
    tx: &mut Transaction<'_>,
    parsed: &crate::ParsedPhrase,
    revision: u32,
    span: &mut Span,
    previous: super::session::History<'_>,
    links: &[LinkedModuleSpec<'_>],
) -> Result<(Tables, LinkedModules)> {
    // A later submission can introduce a pin. Keep binary joins from the start.
    let mut checker = start_with_links(
        tx,
        Context::Phrase {
            previous,
            linked: None,
            names: Vec::new(),
        },
        (
            parsed.expression_count(),
            parsed.arena().pattern_count as usize,
        ),
        revision,
        span,
        super::Selection::Empty,
        links,
    )?;
    match parsed.root() {
        crate::Phrase::Types(types) => {
            checker.declare_types(types, None)?;
            let Context::Phrase { linked, .. } = checker.context else {
                unreachable!()
            };
            return Ok((checker.tables, linked));
        }
        crate::Phrase::Definition(def) => checker.define(def, checker.top, None)?,
        crate::Phrase::Group(group) => {
            checker.define_recursive_members(group.definitions(), checker.top, None)?
        }
        crate::Phrase::Expression(expr) => push(
            &mut checker.tasks,
            Task::Eval(expr, checker.top, Position::Ordinary),
        )?,
    }
    checker.drain()?;
    checker.finish_numbers(0)?;
    let anchor = match parsed.root() {
        crate::Phrase::Expression(expr) => expr,
        crate::Phrase::Definition(def) => def.body,
        crate::Phrase::Types(_) => unreachable!(),
        crate::Phrase::Group(group) => group
            .definitions()
            .last()
            .map(|def| def.body)
            .ok_or(Problem::Unsupported)?,
    };
    checker
        .tables
        .finish_collection_sites(checker.tx, anchor, revision)?;
    let Context::Phrase { linked, .. } = checker.context else {
        unreachable!()
    };
    Ok((checker.tables, linked))
}

fn install_links(
    tx: &mut Transaction<'_>,
    links: &[LinkedModuleSpec<'_>],
) -> std::result::Result<LinkedModules, Error> {
    if links.is_empty() {
        return Ok(None);
    }
    let mut modules = Vec::new();
    modules
        .try_reserve_exact(links.len())
        .map_err(|_| Error::Allocation)?;
    for link in links {
        tx.charge(1 + link.module.len())?;
        let mut name = String::new();
        name.try_reserve_exact(link.module.len())
            .map_err(|_| Error::Allocation)?;
        name.push_str(&link.module);
        let mut requests = Vec::new();
        requests
            .try_reserve_exact(link.exports.len())
            .map_err(|_| Error::Allocation)?;
        for export in &link.exports {
            let origin = match link.session_sites {
                Some((source, sites)) => {
                    let probes = 1 + (usize::BITS - sites.len().leading_zeros()) as usize;
                    tx.charge(probes.saturating_mul(1 + export.name.len()))?;
                    sites.get(&export.name).map(|span| Origin {
                        source,
                        span: span.clone(),
                    })
                }
                None => Some(export.origin.clone()),
            };
            requests.push((export.binding, origin));
        }
        let bindings = tx.import_schemes(link.source, &requests, link.session_sites.is_some())?;
        let selected = link
            .exports
            .iter()
            .zip(requests)
            .filter_map(|(export, (_, site))| site.map(|_| export));
        let mut exports = Vec::new();
        exports
            .try_reserve_exact(bindings.len())
            .map_err(|_| Error::Allocation)?;
        for (export, binding) in selected.zip(bindings) {
            tx.charge(1 + export.name.len())?;
            let mut export_name = String::new();
            export_name
                .try_reserve_exact(export.name.len())
                .map_err(|_| Error::Allocation)?;
            export_name.push_str(&export.name);
            exports.push(LinkedExport {
                producer: export.binding,
                name: export_name,
                binding,
                origin: export.origin.clone(),
            });
        }
        modules.push(LinkedModule {
            types: link.types.clone(),
            module: name,
            exports,
        });
    }
    Ok(Some(modules))
}

impl Fact {
    // Eligibility is syntactic. In particular a pure application can still
    // carry a weak variable shared by every subsequent use of its result.
    fn nonexpansive(&self) -> bool {
        matches!(
            self.detail,
            Detail::Atom
                | Detail::Literal(_)
                | Detail::NonexpansiveProduct
                | Detail::Map {
                    nonexpansive: true,
                    ..
                }
                | Detail::List {
                    nonexpansive: true,
                    ..
                }
                | Detail::NonexpansiveConstructor
        )
    }

    fn new(scope: Scope, ty: Ty, effect: impl Into<JoinOperand>) -> Self {
        let effect = effect.into();
        Self {
            scope,
            judgment: Judgment {
                ty,
                evaluation: effect.row(),
            },
            constructor: None,
            reference: None,
            stage: None,
            detail: Detail::Ordinary,
            binding: None,
            effect,
        }
    }
}

impl<'f> Checker<'_, 'f, '_> {
    fn check_file(&mut self, file: &'f File, closed: &[bool]) -> Result<()> {
        let mut index = 0;
        for group in file.groups() {
            let first = group.definitions().next().ok_or(Problem::Unsupported)?;
            self.joins = if !file.arena.has_pure {
                Joins::Ordinary
            } else if !first.recursive && first.pure.is_none() && closed.get(index) == Some(&true) {
                Joins::SharedEmpty
            } else {
                Joins::Binary
            };
            if first.recursive {
                self.define_recursive_members(group.definitions(), self.top, None)?;
            } else {
                self.define(first, self.top, None)?;
            }
            self.drain()?;
            index += group.len();
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<()> {
        while let Some(task) = self.tasks.pop() {
            self.tx.charge(1)?;
            // Dispatch evaluation and continuations as siblings. In debug
            // builds their match temporaries otherwise share the native stack.
            match task {
                Task::Eval(expr, scope, position) => {
                    if let Some((expr, fact)) = self.eval_step(expr, scope, position)? {
                        self.tables.facts[expr.index()] = Some(fact);
                    }
                }
                Task::Bind {
                    mark,
                    def,
                    scope,
                    start,
                    rhs,
                    local,
                } => {
                    self.finish_numbers(mark)?;
                    self.bind(def, scope, start, rhs, local)?;
                }
                Task::BindGroup(group) => self.bind_group(group)?,
                other => self.step(other)?,
            }
            self.equality()?;
        }
        Ok(())
    }

    fn origin(&self, span: Span) -> Origin {
        Origin {
            source: self.source,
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
        binder: &'f crate::Binder,
        parent: Scope,
        kind: BindingKind,
        top_level: bool,
        start: Allocation,
    ) -> Result<()> {
        if id.index as usize != self.tables.first_binding + self.tables.bindings.len() {
            return Err(Error::InvalidHandle.into());
        }
        if let Context::Phrase { names, .. } | Context::Module { names, .. } = &mut self.context {
            self.tx.charge(1)?;
            push(names, binder.value.as_deref().unwrap_or_default())?;
        }
        let end = self.allocated();
        let allocation = Allocation {
            types: end.types - start.types,
            rows: end.rows - start.rows,
            equalities: end.equalities - start.equalities,
        };
        push(
            &mut self.tables.bindings,
            Binding {
                id,
                span: binder.span.clone(),
                parent,
                kind,
                top_level,
                allocation,
                recursive: false,
                group: None,
            },
        )?;
        Ok(())
    }

    fn lookup(&mut self, mut scope: Scope, name: &str) -> Result<BindingId> {
        while let Some(id) = scope {
            let Some(binding) = self.tables.binding(id) else {
                let Context::Phrase { previous, .. } = &self.context else {
                    return Err(Error::InvalidHandle.into());
                };
                return previous
                    .lookup(self.tx, id, name)?
                    .ok_or(Problem::Unresolved);
            };
            let candidate = match &self.context {
                Context::Command(source) | Context::CommandLinked { source, .. } => {
                    &source[binding.span.clone()]
                }
                Context::Phrase { names, .. } | Context::Module { names, .. } => {
                    names[id.index as usize - self.tables.first_binding]
                }
            };
            // Charge the link even on a length mismatch, then bound byte comparisons.
            self.tx.charge(1)?;
            if candidate.len() == name.len() {
                self.tx.charge(name.len())?;
                if candidate == name {
                    return Ok(id);
                }
            }
            scope = binding.parent;
        }
        Err(Problem::Unresolved)
    }

    fn parameters(&mut self, params: &'f [Parameter], scope: &mut Scope) -> Result<Parameters> {
        let start = self.tables.parameters.len();
        for param in params {
            // The enclosing mark includes every parameter. Each parameter
            // itself has one shared monotype, including inside nested literals.
            let before = self.allocated();
            let fact = match param {
                Parameter::Unit(_) => ParameterFact {
                    ty: self.tx.alloc(Shape::Unit)?,
                    binding: None,
                },
                Parameter::Bind(binder) => {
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
                    self.record(id, binder, *scope, BindingKind::Parameter, false, before)?;
                    if binder.value.is_some() {
                        *scope = Some(id);
                    }
                    ParameterFact {
                        ty,
                        binding: Some(id),
                    }
                }
            };
            push(&mut self.tables.parameters, fact)?;
        }
        Ok(Parameters {
            start,
            len: params.len(),
        })
    }

    fn function(&mut self, params: Parameters, body: Judgment) -> Result<Judgment> {
        let mut result = body.ty;
        let mut latent = body.evaluation;
        for param in self.tables.parameters[params.range()].iter().rev() {
            result = self.tx.alloc(Shape::Arrow {
                argument: param.ty,
                latent,
                result,
            })?;
            // Earlier stages only construct a function over the remaining parameters.
            latent = self.empty;
        }
        Ok(Judgment {
            ty: result,
            evaluation: self.empty,
        })
    }

    fn define(
        &mut self,
        def: Definition<'f>,
        scope: Scope,
        local: Option<(Expr<'f>, Expr<'f>)>,
    ) -> Result<()> {
        if def.recursive {
            return self.define_recursive_members(std::iter::once(def), scope, local);
        }
        *self.span = def.binder.span.clone();
        let start = self.allocated();
        if self.context.is_command()
            && local.is_none()
            && def.binder.value.as_deref() == Some("main")
        {
            if self.entry.is_some() {
                return Err(Problem::Unsupported);
            }
            if !matches!(def.parameters, [Parameter::Unit(_)]) {
                return Err(Problem::Entry);
            }
        }
        let mut inner = scope;
        let rhs = if !def.parameters.is_empty() {
            let mark = self.tx.declaration()?;
            Rhs::Function(mark, self.parameters(def.parameters, &mut inner)?)
        } else {
            // Parentheses preserve the value restriction and direct aliases.
            let mut expr = def.body;
            while let Expression::Group(child) = expr.kind() {
                self.tx.charge(1)?;
                expr = child;
            }
            match expr.kind() {
                Expression::Name(n) if def.binder.value.is_some() && !self.is_constructor(n)? => {
                    Rhs::Alias(expr)
                }
                Expression::Func(..) => Rhs::Literal(self.tx.declaration()?),
                _ => Rhs::Value(self.tx.declaration()?),
            }
        };
        let body = def.body;
        let position = if def.pure.is_some() {
            Position::PinnedBody
        } else {
            Position::Ordinary
        };
        push(
            &mut self.tasks,
            Task::Bind {
                mark: self.numbers.mark(),
                def,
                scope,
                start,
                rhs,
                local,
            },
        )?;
        push(&mut self.tasks, Task::Eval(body, inner, position))?;
        Ok(())
    }

    fn fact(&self, expr: Expr<'_>) -> Fact {
        self.tables.facts[expr.index()].expect("child checked before its parent")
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
        let entry = self.context.is_command()
            && local.is_none()
            && def.binder.value.as_deref() == Some("main");
        let site = self.origin(def.binder.span.clone());
        *self.span = def.body.span();
        let (id, kind, effect) = match rhs {
            Rhs::Function(mark, parameters) => {
                if entry {
                    let unit = self.tables.parameters[parameters.start].ty;
                    self.tx
                        .unify(unit, body.judgment.ty, self.origin(def.body.span()))?;
                }
                if let Some(span) = def.pure {
                    // Freeze the equation with the body. The earlier arrows
                    // construct functions and the returned value keeps its own type.
                    self.tx
                        .pure(body.judgment.evaluation, self.origin(span.clone()))?;
                }
                self.equality()?;
                let function = self.function(parameters, body.judgment)?;
                let id = self
                    .tx
                    .freeze(mark, Initializer::Function, function, site)?;
                (id, BindingKind::Function { parameters }, self.empty.into())
            }
            Rhs::Literal(mark) => {
                let Detail::Literal(parameters) = body.detail else {
                    unreachable!()
                };
                let id = self
                    .tx
                    .freeze(mark, Initializer::Function, body.judgment, site)?;
                (id, BindingKind::Function { parameters }, body.effect)
            }
            Rhs::Value(mark) => {
                let kind = match body.detail {
                    Detail::NonexpansiveProduct => Initializer::NonexpansiveProduct,
                    Detail::Map {
                        nonexpansive: true, ..
                    } => Initializer::NonexpansiveMap,
                    Detail::NonexpansiveConstructor
                    | Detail::List {
                        nonexpansive: true, ..
                    } => Initializer::NonexpansivePattern,
                    _ => Initializer::Other,
                };
                let id = self.tx.freeze(mark, kind, body.judgment, site)?;
                (id, BindingKind::Value, body.effect)
            }
            Rhs::Alias(name) => {
                let reference = self.fact(name).reference.expect("checked name");
                let target = self.tx.instance_binding(reference)?;
                let id = self.tx.alias(target, site)?;
                (id, BindingKind::Alias(target), body.effect)
            }
        };
        self.record(id, def.binder, scope, kind, local.is_none(), start)?;
        let next = if def.binder.value.is_some() {
            Some(id)
        } else {
            scope
        };
        if let Some((expr, tail)) = local {
            push(&mut self.tasks, Task::Let(expr, tail, id, effect))?;
            push(&mut self.tasks, Task::Eval(tail, next, Position::Ordinary))?;
        } else {
            self.top = next;
            if entry || self.context.is_module() {
                self.entry = Some(id);
            }
        }
        Ok(())
    }

    fn constructor_fact(
        &mut self,
        scope: Scope,
        id: crate::types::ConstructorId,
        ty: Ty,
        payload: Option<Ty>,
    ) -> Result<Fact> {
        let value = if let Some(argument) = payload {
            self.tx.alloc(Shape::Arrow {
                argument,
                latent: self.empty,
                result: ty,
            })?
        } else {
            ty
        };
        let mut fact = Fact::new(scope, value, self.empty);
        fact.constructor = Some(id);
        Ok(fact)
    }
    #[inline(never)]
    fn eval_step(
        &mut self,
        expr: Expr<'f>,
        scope: Scope,
        position: Position,
    ) -> Result<Option<(Expr<'f>, Fact)>> {
        *self.span = expr.span();
        let fact = match expr.kind() {
            Expression::List(elements, tail) => {
                let count = elements.iter().len() + usize::from(tail.is_some());
                if let Some(first) = elements.get(0) {
                    let start = self.reserve_joins(count - 1)?;
                    push(
                        &mut self.tasks,
                        Task::List {
                            expr,
                            index: 0,
                            start,
                            prefix: None,
                        },
                    )?;
                    // With one item the child supplies the only pin endpoint.
                    let child_position = if count == 1 {
                        position
                    } else {
                        Position::Ordinary
                    };
                    push(&mut self.tasks, Task::Eval(first, scope, child_position))?;
                    return Ok(None);
                }
                let element = self.tx.alloc(Shape::Variable)?;
                Fact::new(scope, self.tx.alloc(Shape::List(element))?, self.empty)
            }
            Expression::OptionNone
                if let Some(ResolvedConstructor {
                    id, ty, payload, ..
                }) = self.constructor(None, "None")? =>
            {
                self.constructor_fact(scope, id, ty, payload)?
            }
            Expression::OptionNone => {
                let inner = self.tx.alloc(Shape::Variable)?;
                Fact::new(scope, self.tx.alloc(Shape::Option(inner))?, self.empty)
            }
            Expression::OptionSome(child) => {
                push(&mut self.tasks, Task::OptionSome(expr))?;
                push(&mut self.tasks, Task::Eval(child, scope, position))?;
                return Ok(None);
            }
            Expression::Match(value, _) => {
                push(&mut self.tasks, Task::Match(expr, 0, None))?;
                push(
                    &mut self.tasks,
                    Task::Eval(value, scope, Position::Ordinary),
                )?;
                return Ok(None);
            }
            Expression::Destructure(pattern, rhs, _) => {
                let marks = self.pattern_marks(pattern)?;
                push(
                    &mut self.tasks,
                    Task::Destructure(expr, marks, self.numbers.mark()),
                )?;
                push(&mut self.tasks, Task::Eval(rhs, scope, Position::Ordinary))?;
                return Ok(None);
            }
            Expression::Bool(_) => Fact::new(scope, self.tx.alloc(Shape::Bool)?, self.empty),
            Expression::If(condition, _, _) => {
                push(&mut self.tasks, Task::Condition(expr))?;
                push(
                    &mut self.tasks,
                    Task::Eval(condition, scope, Position::Ordinary),
                )?;
                return Ok(None);
            }
            Expression::Compare(left, _, _) => {
                push(&mut self.tasks, Task::CompareLeft(expr))?;
                push(&mut self.tasks, Task::Eval(left, scope, Position::Ordinary))?;
                return Ok(None);
            }
            Expression::ShortCircuit(left, _, _) => {
                push(&mut self.tasks, Task::ShortCircuitLeft(expr))?;
                push(&mut self.tasks, Task::Eval(left, scope, Position::Ordinary))?;
                return Ok(None);
            }
            Expression::Unit => Fact::new(scope, self.tx.alloc(Shape::Unit)?, self.empty),
            Expression::String(_) => {
                self.tx.charge(expr.span().len())?;
                Fact::new(scope, self.tx.alloc(Shape::String)?, self.empty)
            }
            Expression::Bytes(_) => {
                self.tx.charge(expr.span().len())?;
                Fact::new(scope, self.tx.alloc(Shape::Bytes)?, self.empty)
            }
            Expression::Integer(value) => {
                let negative = value < 0;
                let magnitude = Some(u64::from(value.unsigned_abs()));
                Fact::new(
                    scope,
                    self.literal(expr.span(), negative, magnitude)?,
                    self.empty,
                )
            }
            Expression::Magnitude {
                negative,
                magnitude,
            } => Fact::new(
                scope,
                self.literal(expr.span(), negative, magnitude)?,
                self.empty,
            ),
            Expression::Name(name)
                if let Some(ResolvedConstructor {
                    id, ty, payload, ..
                }) = self.constructor(
                    name.module.as_ref().map(|m| m.value.as_str()),
                    &name.member.value,
                )? =>
            {
                self.constructor_fact(scope, id, ty, payload)?
            }
            Expression::Name(name) => {
                let id = match &name.module {
                    Some(module) => {
                        let linked = self.context.linked();
                        let ordinary = match &self.context {
                            Context::Phrase { previous, .. } => previous.ordinary,
                            _ => &self.tables.ordinary,
                        };
                        self.tables.qualified(
                            self.tx,
                            &module.value,
                            &name.member.value,
                            linked,
                            ordinary,
                        )?
                    }
                    None => self.lookup(scope, &name.member.value)?,
                };
                let instance = self.tx.instantiate(id, self.origin(expr.span()))?;
                let mut fact = Fact::new(scope, instance.ty, self.empty);
                fact.reference = Some(instance.id);
                fact
            }
            Expression::Group(child) => {
                push(&mut self.tasks, Task::Group(expr, child))?;
                push(&mut self.tasks, Task::Eval(child, scope, position))?;
                return Ok(None);
            }
            Expression::Tuple(args) => {
                push(&mut self.tasks, Task::Tuple(expr))?;
                for child in args.iter().rev() {
                    self.tx.charge(1)?;
                    push(
                        &mut self.tasks,
                        Task::Eval(child, scope, Position::Ordinary),
                    )?;
                }
                return Ok(None);
            }
            Expression::Pair(left, right) => {
                // LIFO. Both fields see the same incoming scope. The
                // parent join supplies the endpoint of a pinned body.
                push(&mut self.tasks, Task::Pair(expr))?;
                push(
                    &mut self.tasks,
                    Task::Eval(right, scope, Position::Ordinary),
                )?;
                push(&mut self.tasks, Task::Eval(left, scope, Position::Ordinary))?;
                return Ok(None);
            }
            Expression::Func(params, body) => {
                let mut inner = scope;
                let parameters = self.parameters(params, &mut inner)?;
                push(
                    &mut self.tasks,
                    Task::Func(expr, scope, parameters, position),
                )?;
                push(&mut self.tasks, Task::Eval(body, inner, Position::Ordinary))?;
                return Ok(None);
            }
            Expression::Perform(name, arg) => {
                let id = self
                    .tables
                    .operations
                    .as_ref()
                    .ok_or(Problem::Unsupported)?
                    .lookup(self.tx, name, self.span)?;
                push(&mut self.tasks, Task::Perform(expr, arg, id))?;
                push(&mut self.tasks, Task::Eval(arg, scope, Position::Ordinary))?;
                return Ok(None);
            }
            Expression::Negate(_, child) => {
                // Negation adds no effect. Pass the pinned position through
                // just as for grouping, without replacing an effectful child.
                push(&mut self.tasks, Task::Arithmetic(expr))?;
                push(&mut self.tasks, Task::Eval(child, scope, position))?;
                return Ok(None);
            }
            Expression::Infix(first, _) => {
                push(&mut self.tasks, Task::Arithmetic(expr))?;
                push(
                    &mut self.tasks,
                    Task::Eval(first, scope, Position::Ordinary),
                )?;
                return Ok(None);
            }
            Expression::Apply(callee, args) => {
                push(&mut self.tasks, Task::Apply(expr, 0))?;
                push(
                    &mut self.tasks,
                    Task::Eval(args.get(0).unwrap(), scope, Position::Ordinary),
                )?;
                push(
                    &mut self.tasks,
                    Task::Eval(callee, scope, Position::Ordinary),
                )?;
                return Ok(None);
            }
            Expression::Map(_) => {
                self.start_map(expr, scope, position)?;
                return Ok(None);
            }
            Expression::Pipe(first, links) => {
                self.start_pipe(expr, scope, first, links.len())?;
                return Ok(None);
            }
            Expression::LetGroup(group, tail) => {
                self.define_recursive_members(group.definitions(), scope, Some((expr, tail)))?;
                return Ok(None);
            }
            Expression::Let(def, tail) => {
                if let Some(pattern) = expr.let_pattern() {
                    let crate::PatternKind::Constructor(name, _) = pattern.kind() else {
                        unreachable!()
                    };
                    if self.is_constructor(name)? {
                        let marks = self.pattern_marks(pattern)?;
                        push(
                            &mut self.tasks,
                            Task::Destructure(expr, marks, self.numbers.mark()),
                        )?;
                        push(
                            &mut self.tasks,
                            Task::Eval(def.body, scope, Position::Ordinary),
                        )?;
                        return Ok(None);
                    }
                }
                self.define(def, scope, Some((expr, tail)))?;
                return Ok(None);
            }
        };
        // Only literals and resolved names finish here.
        let mut atom = self.leaf(expr, fact, position)?;
        atom.detail = match expr.kind() {
            _ if atom.constructor.is_some() => Detail::NonexpansiveConstructor,
            Expression::OptionNone => Detail::NonexpansiveConstructor,
            Expression::List(..) => Detail::List {
                start: 0,
                nonexpansive: true,
            },
            _ => Detail::Atom,
        };
        Ok(Some((expr, atom)))
    }

    fn step(&mut self, task: Task<'f>) -> Result<()> {
        let (expr, fact) = match task {
            Task::Eval(..) | Task::Bind { .. } | Task::BindGroup(_) => unreachable!(),
            Task::List {
                expr,
                index,
                start,
                prefix,
            } => {
                let Expression::List(elements, tail) = expr.kind() else {
                    unreachable!()
                };
                let n = elements.iter().len();
                let child = elements.get(index).or(tail).unwrap();
                let next =
                    elements
                        .get(index + 1)
                        .or_else(|| if index + 1 == n { tail } else { None });
                let first = self.fact(elements.get(0).unwrap());
                let (ty, effect, nonexpansive) = if let Some((list, previous, value)) = prefix {
                    let expected = if index == n { list } else { first.judgment.ty };
                    let item = self.operand(child, expected)?;
                    let end = if next.is_none() {
                        expr.span().end
                    } else {
                        child.span().end
                    };
                    *self.span = expr.span().start..end;
                    let joined =
                        self.join(previous, item.effect, self.origin(self.span.clone()))?;
                    let JoinSource::Join { index: join, .. } = joined.source() else {
                        unreachable!()
                    };
                    self.tables.join_indices[start + index - 1] = join;
                    (list, joined, value && item.nonexpansive())
                } else {
                    (
                        self.tx.alloc(Shape::List(first.judgment.ty))?,
                        first.effect,
                        first.nonexpansive(),
                    )
                };
                if let Some(next) = next {
                    push(
                        &mut self.tasks,
                        Task::List {
                            expr,
                            index: index + 1,
                            start,
                            prefix: Some((ty, effect, nonexpansive)),
                        },
                    )?;
                    push(
                        &mut self.tasks,
                        Task::Eval(next, first.scope, Position::Ordinary),
                    )?;
                    return Ok(());
                }
                let mut fact = Fact::new(first.scope, ty, effect);
                fact.detail = Detail::List {
                    start,
                    nonexpansive,
                };
                (expr, fact)
            }
            Task::OptionSome(expr) => {
                let Expression::OptionSome(child) = expr.kind() else {
                    unreachable!()
                };
                let payload = self.fact(child);
                *self.span = expr.span();
                let (ty, constructor) = if let Some(ResolvedConstructor {
                    id,
                    ty,
                    payload: expected,
                    ..
                }) = self.constructor(None, "Some")?
                {
                    self.operand(child, expected.ok_or(Problem::Unsupported)?)?;
                    (ty, Some(id))
                } else {
                    (self.tx.alloc(Shape::Option(payload.judgment.ty))?, None)
                };
                let mut fact = Fact::new(payload.scope, ty, payload.effect);
                fact.constructor = constructor;
                if payload.nonexpansive() {
                    fact.detail = Detail::NonexpansiveConstructor;
                }
                (expr, fact)
            }
            Task::Destructure(expr, marks, start) => {
                let (pattern, rhs, tail) = match expr.kind() {
                    Expression::Destructure(p, rhs, tail) => (p, rhs, tail),
                    Expression::Let(def, tail) => (
                        expr.let_pattern().ok_or(Error::InvalidHandle)?,
                        def.body,
                        tail,
                    ),
                    _ => unreachable!(),
                };
                let scope = self.bind_pattern(pattern, self.fact(rhs), Some(marks), Some(start))?;
                // Ordinary destructuring retains the constructor at its pattern
                // span. A syntactic let also needs to identify the chosen reading.
                let ctor = if expr.let_pattern().is_some() {
                    self.tables.patterns[pattern.index()]
                        .ok_or(Error::InvalidHandle)?
                        .constructor
                } else {
                    None
                };
                push(&mut self.tasks, Task::Tail(expr, ctor))?;
                push(&mut self.tasks, Task::Eval(tail, scope, Position::Ordinary))?;
                return Ok(());
            }
            Task::Tail(expr, ctor) => {
                let (rhs, tail) = match expr.kind() {
                    Expression::Destructure(_, rhs, tail) => (rhs, tail),
                    Expression::Let(def, tail) => (def.body, tail),
                    _ => unreachable!(),
                };
                let value = self.fact(rhs);
                let body = self.fact(tail);
                *self.span = expr.span();
                let effect = self.join(value.effect, body.effect, self.origin(expr.span()))?;
                let mut fact = Fact::new(value.scope, body.judgment.ty, effect);
                fact.constructor = ctor;
                (expr, fact)
            }
            Task::Match(expr, index, prefix) => {
                let Some(fact) = self.match_arm(expr, index, prefix)? else {
                    return Ok(());
                };
                (expr, fact)
            }
            Task::Group(expr, child) => {
                let child = self.fact(child);
                let mut group = Fact::new(child.scope, child.judgment.ty, child.effect);
                // Parentheses preserve the callee occurrence without creating a use.
                group.reference = child.reference;
                group.constructor = child.constructor;
                if child.nonexpansive() {
                    group.detail = child.detail;
                }
                (expr, group)
            }
            Task::Condition(expr) => {
                let Expression::If(condition, yes, no) = expr.kind() else {
                    unreachable!()
                };
                let boolean = self.tx.alloc(Shape::Bool)?;
                let scope = self.operand(condition, boolean)?.scope;
                // Both arms start in the incoming scope. Check even a statically
                // unselected arm for type errors and explicit purity obligations.
                push(&mut self.tasks, Task::Branches(expr))?;
                push(&mut self.tasks, Task::Eval(no, scope, Position::Ordinary))?;
                push(&mut self.tasks, Task::Eval(yes, scope, Position::Ordinary))?;
                return Ok(());
            }
            Task::Branches(expr) => {
                let Expression::If(condition, yes, no) = expr.kind() else {
                    unreachable!()
                };
                let c = self.fact(condition);
                let t = self.fact(yes);
                let f = self.operand(no, t.judgment.ty)?;
                *self.span = expr.span();
                // Static may-effects in source order. The two arms are alternatives.
                let prefix = self.join(
                    c.effect,
                    t.effect,
                    self.origin(expr.span().start..yes.span().end),
                )?;
                let effect = self.join(prefix, f.effect, self.origin(expr.span()))?;
                (expr, Fact::new(c.scope, t.judgment.ty, effect))
            }
            Task::ShortCircuitLeft(expr) => {
                let Expression::ShortCircuit(left, _, right) = expr.kind() else {
                    unreachable!()
                };
                let boolean = self.tx.alloc(Shape::Bool)?;
                let x = self.operand(left, boolean)?;
                push(&mut self.tasks, Task::ShortCircuitRight(expr, boolean))?;
                push(
                    &mut self.tasks,
                    Task::Eval(right, x.scope, Position::Ordinary),
                )?;
                return Ok(());
            }
            Task::ShortCircuitRight(expr, boolean) => {
                let Expression::ShortCircuit(left, _, right) = expr.kind() else {
                    unreachable!()
                };
                let x = self.fact(left);
                let y = self.operand(right, boolean)?;
                *self.span = expr.span();
                let effect = self.join(x.effect, y.effect, self.origin(expr.span()))?;
                let mut fact = Fact::new(x.scope, boolean, effect);
                fact.detail = Detail::ShortCircuit;
                (expr, fact)
            }
            Task::CompareLeft(expr) => {
                let Expression::Compare(left, op, right) = expr.kind() else {
                    unreachable!()
                };
                if !op.value.is_equality() {
                    let integer = self.integer(op.span.clone())?;
                    self.operand(left, integer)?;
                }
                let scope = self.fact(left).scope;
                push(&mut self.tasks, Task::CompareRight(expr))?;
                push(
                    &mut self.tasks,
                    Task::Eval(right, scope, Position::Ordinary),
                )?;
                return Ok(());
            }
            Task::CompareRight(expr) => {
                let Expression::Compare(left, op, right) = expr.kind() else {
                    unreachable!()
                };
                let x = self.fact(left);
                if op.value.is_equality() {
                    *self.span = op.span.clone();
                    self.tx.require_equality(x.judgment.ty)?;
                    self.equality()?;
                }
                // Type mismatches belong to the right operand. A failure
                // of structural equality belongs to the operator.
                let y = self.unify_operand(right, x.judgment.ty)?;
                if op.value.is_equality() {
                    *self.span = op.span;
                    self.equality()?;
                }
                *self.span = expr.span();
                let ty = self.tx.alloc(Shape::Bool)?;
                let effect = self.join(x.effect, y.effect, self.origin(expr.span()))?;
                (expr, Fact::new(x.scope, ty, effect))
            }
            Task::Tuple(expr) => {
                let Expression::Tuple(args) = expr.kind() else {
                    unreachable!()
                };
                let mut fields = args.iter();
                let first = self.fact(fields.next().ok_or(Error::InvalidHandle)?);
                let mut types = Vec::new();
                push(&mut types, first.judgment.ty)?;
                let mut effect = first.effect;
                let mut nonexpansive = first.nonexpansive();
                for child in fields {
                    self.tx.charge(1)?;
                    let field = self.fact(child);
                    push(&mut types, field.judgment.ty)?;
                    effect = self.join(
                        effect,
                        field.effect,
                        self.origin(expr.span().start..child.span().end),
                    )?;
                    nonexpansive &= field.nonexpansive();
                }
                *self.span = expr.span();
                let mut fact = Fact::new(first.scope, self.tx.alloc_tuple(&types)?, effect);
                if nonexpansive {
                    fact.detail = Detail::NonexpansiveProduct
                }
                (expr, fact)
            }
            Task::Pair(expr) => {
                let Expression::Pair(left, right) = expr.kind() else {
                    unreachable!()
                };
                let (left, right) = (self.fact(left), self.fact(right));
                *self.span = expr.span();
                let ty = self
                    .tx
                    .alloc(Shape::Pair(left.judgment.ty, right.judgment.ty))?;
                let effect = self.join(left.effect, right.effect, self.origin(expr.span()))?;
                let mut fact = Fact::new(left.scope, ty, effect);
                if left.nonexpansive() && right.nonexpansive() {
                    fact.detail = Detail::NonexpansiveProduct;
                }
                (expr, fact)
            }
            Task::LetGroup(expr, tail, start, len) => {
                let id = self.tables.group_bindings[start];
                let tail = self.fact(tail);
                let effect = self.join(self.empty.into(), tail.effect, self.origin(expr.span()))?;
                let mut fact = Fact::new(
                    self.tables.binding(id).ok_or(Error::InvalidHandle)?.parent,
                    tail.judgment.ty,
                    effect,
                );
                fact.detail = Detail::LetGroup { start, len };
                (expr, fact)
            }
            Task::Let(expr, tail, id, initializer) => {
                let tail = self.fact(tail);
                *self.span = expr.span();
                let effect = self.join(initializer, tail.effect, self.origin(expr.span()))?;
                let mut fact = Fact::new(
                    self.tables.binding(id).ok_or(Error::InvalidHandle)?.parent,
                    tail.judgment.ty,
                    effect,
                );
                fact.binding = Some(id);
                (expr, fact)
            }
            Task::Func(expr, scope, parameters, position) => {
                let Expression::Func(_, body) = expr.kind() else {
                    unreachable!()
                };
                let function = self.function(parameters, self.fact(body).judgment)?;
                let mut fact = Fact::new(scope, function.ty, function.evaluation);
                fact.detail = Detail::Literal(parameters);
                (expr, self.leaf(expr, fact, position)?)
            }
            Task::Perform(expr, arg, declaration) => (expr, self.perform(expr, arg, declaration)?),
            Task::Arithmetic(expr) => {
                let ty = if matches!(expr.kind(), Expression::Negate(..)) {
                    self.negated(expr.span())?
                } else {
                    self.integer(expr.span())?
                };
                match expr.kind() {
                    Expression::Negate(signs, child) => {
                        self.tx.charge(signs.len())?;
                        let x = self.operand(child, ty)?;
                        (expr, Fact::new(x.scope, ty, x.effect))
                    }
                    Expression::Infix(first, terms) => {
                        // Check the left operand before visiting even the first RHS.
                        let x = self.operand(first, ty)?;
                        let count = terms.iter().len();
                        let start = self.reserve_joins(count)?;
                        push(
                            &mut self.tasks,
                            Task::Infix {
                                expr,
                                index: 0,
                                start,
                                ty,
                                effect: x.effect,
                            },
                        )?;
                        let (_, right) = terms.get(0).expect("nonempty infix");
                        push(
                            &mut self.tasks,
                            Task::Eval(right, x.scope, Position::Ordinary),
                        )?;
                        return Ok(());
                    }
                    _ => unreachable!(),
                }
            }
            Task::Infix {
                expr,
                index,
                start,
                ty,
                effect,
            } => {
                let Expression::Infix(_, terms) = expr.kind() else {
                    unreachable!()
                };
                let (_, right) = terms.get(index).unwrap();
                let x = self.operand(right, ty)?;
                *self.span = expr.span().start..right.span().end;
                let effect = self.join(effect, x.effect, self.origin(self.span.clone()))?;
                let JoinSource::Join { index: join, .. } = effect.source() else {
                    unreachable!()
                };
                self.tables.join_indices[start + index] = join;
                if let Some((_, next)) = terms.get(index + 1) {
                    push(
                        &mut self.tasks,
                        Task::Infix {
                            expr,
                            index: index + 1,
                            start,
                            ty,
                            effect,
                        },
                    )?;
                    push(
                        &mut self.tasks,
                        Task::Eval(next, x.scope, Position::Ordinary),
                    )?;
                    return Ok(());
                }
                let mut fact = Fact::new(x.scope, ty, effect);
                fact.detail = Detail::Infix(start);
                (expr, fact)
            }
            Task::Map {
                expr,
                slot,
                start,
                scope,
                effect,
                nonexpansive,
            } => match self.step_map(expr, slot, start, scope, effect, nonexpansive)? {
                Some(result) => result,
                None => return Ok(()),
            },
            Task::Apply(expr, index) => {
                let Expression::Apply(callee, args) = expr.kind() else {
                    unreachable!()
                };
                let arg = args.get(index).unwrap();
                let mut f = self.fact(callee);
                let mut prefix = callee.span();
                if index > 0 {
                    let prev = self.fact(args.get(index - 1).unwrap()).stage.unwrap();
                    let stage = &self.tables.stages[prev];
                    // Only the first arrow belongs to the callee reference.
                    f = Fact::new(f.scope, stage.result.ty, stage.effect);
                    prefix = stage.span.clone();
                }
                let mut result = self.apply(f, prefix, arg)?;
                if f.constructor.is_some() && f.nonexpansive() {
                    result.constructor = f.constructor;
                    if self.fact(arg).nonexpansive() {
                        result.detail = Detail::NonexpansiveConstructor
                    }
                }
                if let Some(next) = args.get(index + 1) {
                    push(&mut self.tasks, Task::Apply(expr, index + 1))?;
                    push(
                        &mut self.tasks,
                        Task::Eval(next, f.scope, Position::Ordinary),
                    )?;
                    return Ok(());
                }
                (expr, result)
            }
            Task::Pipe {
                expr,
                index,
                start,
                scope,
            } => {
                self.step_pipe(expr, index, start, scope)?;
                return Ok(());
            }
            Task::PipeInvoke {
                expr,
                index,
                start,
                scope,
            } => match self.step_pipe_invoke(expr, index, start, scope)? {
                Some(result) => result,
                None => return Ok(()),
            },
        };
        self.tables.facts[expr.index()] = Some(fact);
        Ok(())
    }

    #[inline(never)]
    fn start_map(&mut self, expr: Expr<'f>, scope: Scope, position: Position) -> Result<()> {
        let Expression::Map(entries) = expr.kind() else {
            unreachable!()
        };
        let count = entries.len();
        if count == 0 {
            let key = self.tx.fresh_key()?;
            let value = self.tx.alloc(Shape::Variable)?;
            let map = self.tx.alloc_validated(Shape::Map(key, value))?;
            let mut fact = self.leaf(expr, Fact::new(scope, map, self.empty), position)?;
            fact.detail = Detail::Map {
                start: 0,
                nonexpansive: true,
            };
            self.tables.facts[expr.index()] = Some(fact);
            return Ok(());
        }
        let joins = count
            .checked_mul(2)
            .and_then(|count| count.checked_sub(1))
            .ok_or(Error::InvalidHandle)?;
        let start = self.reserve_joins(joins)?;
        let entry = entries.get(0).expect("map entry");
        push(
            &mut self.tasks,
            Task::Map {
                expr,
                slot: 0,
                start,
                scope,
                effect: None,
                nonexpansive: true,
            },
        )?;
        push(
            &mut self.tasks,
            Task::Eval(entry.key_expr, scope, Position::Ordinary),
        )?;
        Ok(())
    }

    #[inline(never)]
    fn step_map(
        &mut self,
        expr: Expr<'f>,
        slot: usize,
        start: usize,
        scope: Scope,
        previous: Option<JoinOperand>,
        nonexpansive: bool,
    ) -> Result<Option<(Expr<'f>, Fact)>> {
        let Expression::Map(entries) = expr.kind() else {
            unreachable!()
        };
        let index = slot / 2;
        let key = slot.is_multiple_of(2);
        let entry = entries.get(index).expect("map entry");
        let first = entries.get(0).expect("nonempty map");
        let part = if key { entry.key_expr } else { entry.value };
        let fact = self.fact(part);
        *self.span = part.span();
        if slot == 0 {
            // A nested literal already checked its own keys in this scope.
            // Rechecking them at every outer level makes a chain quadratic.
            // An imported map may have been built under different visibility.
            let required = if matches!(fact.detail, Detail::Map { .. }) {
                let (_, Shape::Map(_, value)) = self.tx.resolve(fact.judgment.ty)? else {
                    return Err(Error::InvalidHandle.into());
                };
                value
            } else {
                fact.judgment.ty
            };
            self.tx.require_key(required)?;
        } else if index > 0 {
            let initial = if key { first.key_expr } else { first.value };
            let ty = self.fact(initial).judgment.ty;
            self.tx
                .unify(ty, fact.judgment.ty, self.origin(part.span()))?;
        }
        self.equality()?;
        let next = if key {
            Some(entry.value)
        } else {
            entries.get(index + 1).map(|e| e.key_expr)
        };
        let effect = if let Some(previous) = previous {
            let end = if next.is_none() {
                expr.span().end
            } else {
                part.span().end
            };
            *self.span = expr.span().start..end;
            let joined = self.join(previous, fact.effect, self.origin(self.span.clone()))?;
            let JoinSource::Join { index: join, .. } = joined.source() else {
                unreachable!()
            };
            self.tables.join_indices[start + slot - 1] = join;
            joined
        } else {
            fact.effect
        };
        let nonexpansive = nonexpansive && fact.nonexpansive();
        if let Some(next) = next {
            push(
                &mut self.tasks,
                Task::Map {
                    expr,
                    slot: slot + 1,
                    start,
                    scope,
                    effect: Some(effect),
                    nonexpansive,
                },
            )?;
            push(&mut self.tasks, Task::Eval(next, scope, Position::Ordinary))?;
            return Ok(None);
        }
        let key = self.fact(first.key_expr).judgment.ty;
        let value = self.fact(first.value).judgment.ty;
        let map = self.tx.alloc_validated(Shape::Map(key, value))?;
        let mut fact = Fact::new(scope, map, effect);
        fact.detail = Detail::Map {
            start,
            nonexpansive,
        };
        Ok(Some((expr, fact)))
    }

    #[inline(never)]
    fn start_pipe(
        &mut self,
        expr: Expr<'f>,
        scope: Scope,
        first: Expr<'f>,
        count: usize,
    ) -> Result<()> {
        let start = self.reserve_pipes(count)?;
        push(
            &mut self.tasks,
            Task::Pipe {
                expr,
                index: 0,
                start,
                scope,
            },
        )?;
        push(
            &mut self.tasks,
            Task::Eval(first, scope, Position::Ordinary),
        )?;
        Ok(())
    }

    #[inline(never)]
    fn step_pipe(
        &mut self,
        expr: Expr<'f>,
        index: usize,
        start: usize,
        scope: Scope,
    ) -> Result<()> {
        let Expression::Pipe(_, links) = expr.kind() else {
            unreachable!()
        };
        let (_, stage) = links.get(index).expect("pipeline stage");
        push(
            &mut self.tasks,
            Task::PipeInvoke {
                expr,
                index,
                start,
                scope,
            },
        )?;
        push(
            &mut self.tasks,
            Task::Eval(stage, scope, Position::Ordinary),
        )?;
        Ok(())
    }

    #[inline(never)]
    fn step_pipe_invoke(
        &mut self,
        expr: Expr<'f>,
        index: usize,
        start: usize,
        scope: Scope,
    ) -> Result<Option<(Expr<'f>, Fact)>> {
        let Expression::Pipe(first, links) = expr.kind() else {
            unreachable!()
        };
        let (_, stage_expr) = links.get(index).expect("pipeline stage");
        let stage = self.fact(stage_expr);
        let input = if index == 0 {
            self.fact(first)
        } else {
            let prior = self.tables.pipes[start + index - 1] as usize;
            let application = &self.tables.stages[prior];
            Fact::new(scope, application.result.ty, application.effect)
        };
        let result = self.pipe_stage(expr, stage_expr, input, stage, index, start)?;
        if index + 1 < links.len() {
            push(
                &mut self.tasks,
                Task::Pipe {
                    expr,
                    index: index + 1,
                    start,
                    scope,
                },
            )?;
            return Ok(None);
        }
        let mut fact = result;
        fact.detail = Detail::Pipe(start);
        Ok(Some((expr, fact)))
    }

    // Nested operands may record their own joins. Reserve this expression's
    // complete key and value interval before descending into a map literal,
    // even when some physical rows will be reused.
    fn reserve_joins(&mut self, count: usize) -> Result<usize> {
        self.tx.charge(count)?;
        let indices = &mut self.tables.join_indices;
        let start = indices.len();
        indices.try_reserve(count).map_err(|_| Error::Allocation)?;
        indices.resize(start + count, 0);
        Ok(start)
    }

    fn unify_operand(&mut self, expr: Expr<'_>, ty: Ty) -> Result<Fact> {
        let fact = self.fact(expr);
        *self.span = expr.span();
        self.tx
            .unify(ty, fact.judgment.ty, self.origin(expr.span()))?;
        Ok(fact)
    }

    fn operand(&mut self, expr: Expr<'_>, ty: Ty) -> Result<Fact> {
        let fact = self.unify_operand(expr, ty)?;
        // A refinement can expose a forbidden key under a function type.
        // Check before the enclosing branch, arm or list widens the span.
        self.equality()?;
        Ok(fact)
    }

    // Nested operands may record their own applications. Reserve this
    // expression's complete stage interval before descending into a pipe.
    fn reserve_pipes(&mut self, count: usize) -> Result<usize> {
        self.tx.charge(count)?;
        let indices = &mut self.tables.pipes;
        let start = indices.len();
        indices.try_reserve(count).map_err(|_| Error::Allocation)?;
        indices.resize(start + count, 0);
        Ok(start)
    }

    fn leaf(&mut self, expr: Expr<'_>, mut fact: Fact, position: Position) -> Result<Fact> {
        if matches!(position, Position::PinnedBody) {
            // A shared fixed empty row can seed absence before the explicit
            // pin, hiding its instance on a subsequent arrow match. This is
            // a physical endpoint only. No operation or call occurred here.
            let row = self
                .tx
                .union(self.empty, self.empty, self.origin(expr.span()))?;
            fact.judgment.evaluation = row;
            fact.effect = row.into();
        }
        Ok(fact)
    }

    fn join(&mut self, left: JoinOperand, right: JoinOperand, site: Origin) -> Result<JoinOperand> {
        let simplify = match self.joins {
            Joins::Ordinary => true,
            Joins::Binary => false,
            Joins::SharedEmpty => left.row() == self.empty && right.row() == self.empty,
        };
        Ok(if simplify {
            self.tx.join(left, right, site)?
        } else {
            self.tx.join_constraint(left, right, site)?
        })
    }

    fn perform(&mut self, expr: Expr<'_>, arg: Expr<'_>, declaration: OperationId) -> Result<Fact> {
        let argument = self.fact(arg);
        let input_site = self.origin(arg.span());
        let site = self.origin(expr.span());
        let ops = self.tables.operations.as_ref().expect("selected prelude");
        let op = ops.get(declaration);
        *self.span = arg.span();
        let input = signature_type(self.tx, &op.input)?;
        self.tx.unify(input, argument.judgment.ty, input_site)?;
        let output = signature_type(self.tx, &op.output)?;
        // A conflict must point to the requiring occurrence, even if
        // the transaction rolls back and discards all source facts.
        *self.span = expr.span();
        let declared = self.tx.declared_at(op, site.clone())?;
        let effect = self.join(argument.effect, declared.into(), site)?;
        let ops = self.tables.operations.as_mut().unwrap();
        let mut fact = Fact::new(argument.scope, output, effect);
        fact.detail = Detail::Perform(ops.uses.len());
        push(
            &mut ops.uses,
            OperationUse {
                declaration,
                span: expr.span(),
                argument: argument.judgment,
                result: fact.judgment,
                declared,
                effect,
            },
        )?;
        Ok(fact)
    }

    fn apply(&mut self, f: Fact, prefix: Span, arg: Expr<'_>) -> Result<Fact> {
        let x = self.fact(arg);
        let span = prefix.start..arg.span().end;
        *self.span = prefix;
        let (root, shape) = self.tx.resolve_callee(f.judgment.ty)?;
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
                self.tx.unify(root, arrow, self.origin(span.clone()))?;
                (latent, result)
            }
            other => return Err(Problem::NotCallable(other.constructor())),
        };
        self.equality()?;
        *self.span = span.clone();
        let site = self.origin(span.clone());
        let evaluated = self.join(f.effect, x.effect, site.clone())?;
        let call = match f.reference {
            Some(id) => self.tx.call_operand(id, Some(latent))?,
            None => latent.into(),
        };
        let effect = self.join(evaluated, call, site)?;
        let fact = Fact::new(f.scope, result, effect);
        let stage = self.tables.stages.len();
        push(
            &mut self.tables.stages,
            Application {
                span,
                result: fact.judgment,
                effect,
                callee: f.judgment,
                argument: x.judgment,
                latent: call.row(),
            },
        )?;
        self.tables.facts[arg.index()].as_mut().unwrap().stage = Some(stage);
        Ok(fact)
    }

    fn pipe_stage(
        &mut self,
        expr: Expr<'_>,
        stage_expr: Expr<'_>,
        input: Fact,
        stage: Fact,
        index: usize,
        start: usize,
    ) -> Result<Fact> {
        let stage_span = stage_expr.span();
        let span = expr.span().start..stage_span.end;
        *self.span = stage_span.clone();
        let (root, shape) = self.tx.resolve_callee(stage.judgment.ty)?;
        let (latent, result) = match shape {
            Shape::Arrow {
                argument,
                latent,
                result,
            } => {
                *self.span = stage_span.clone();
                self.tx
                    .unify(argument, input.judgment.ty, self.origin(stage_span.clone()))?;
                (latent, result)
            }
            Shape::Variable => {
                let latent = self.tx.unknown()?;
                let result = self.tx.alloc(Shape::Variable)?;
                let arrow = self.tx.alloc(Shape::Arrow {
                    argument: input.judgment.ty,
                    latent,
                    result,
                })?;
                self.tx
                    .unify(root, arrow, self.origin(stage_span.clone()))?;
                (latent, result)
            }
            other => return Err(Problem::NotCallable(other.constructor())),
        };
        self.equality()?;
        *self.span = span.clone();
        let site = self.origin(span.clone());
        // Forward evaluation is input first, then stage construction, then
        // the resulting invocation. Keep both joins distinct and ordered.
        let evaluated = self.join(input.effect, stage.effect, site.clone())?;
        let call = match stage.reference {
            Some(id) => self.tx.call_operand(id, Some(latent))?,
            None => latent.into(),
        };
        let effect = self.join(evaluated, call, site)?;
        let fact = Fact::new(input.scope, result, effect);
        let stage_index = self.tables.stages.len();
        push(
            &mut self.tables.stages,
            Application {
                span,
                result: fact.judgment,
                effect,
                callee: stage.judgment,
                argument: input.judgment,
                latent: call.row(),
            },
        )?;
        self.tables.pipes[start + index] = stage_index as u32;
        Ok(fact)
    }
}
