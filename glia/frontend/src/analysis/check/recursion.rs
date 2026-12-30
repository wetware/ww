use super::*;

struct Member<'f> {
    def: Definition<'f>,
    id: BindingId,
    ty: Ty,
    result: Ty,
    latent: Row,
}

pub(super) struct Group<'f> {
    numbers: usize,
    mark: Declaration,
    members: Vec<Member<'f>>,
    local: Option<(Expr<'f>, Expr<'f>)>,
    entry: Scope,
    start: Allocation,
    parameters: std::ops::Range<usize>,
}

impl<'f> Checker<'_, 'f, '_> {
    pub(super) fn define_recursive_members(
        &mut self,
        defs: impl Iterator<Item = Definition<'f>>,
        mut scope: Scope,
        local: Option<(Expr<'f>, Expr<'f>)>,
    ) -> Result<()> {
        let start = self.allocated();
        let mark = self.tx.declaration()?;
        let mut members: Vec<Member> = Vec::new();
        let mut entry = None;
        for def in defs {
            *self.span = def.binder.span.clone();
            let name = def.binder.value.as_deref().ok_or(Problem::Unsupported)?;
            if def.parameters.is_empty() {
                return Err(Problem::Unsupported);
            }
            for prior in &members {
                self.tx
                    .charge(1 + name.len().min(prior.def.binder.span.len()))?;
                if prior.def.binder.value.as_deref() == Some(name) {
                    return Err(Problem::DuplicateBinder);
                }
            }
            let ty = self.tx.alloc(Shape::Variable)?;
            let result = self.tx.alloc(Shape::Variable)?;
            let latent = self.tx.unknown()?;
            let id =
                self.tx
                    .declare_recursive(ty, self.empty, self.origin(def.binder.span.clone()))?;
            if self.context.is_command() && local.is_none() && name == "main" {
                if self.entry.is_some() {
                    return Err(Problem::Unsupported);
                }
                if !matches!(def.parameters, [Parameter::Unit(_)]) {
                    return Err(Problem::Entry);
                }
                entry = Some(id);
            }
            // No lookup can occur before all member signatures are installed.
            self.record(
                id,
                def.binder,
                scope,
                BindingKind::Value,
                local.is_none(),
                start,
            )?;
            scope = Some(id);
            push(
                &mut members,
                Member {
                    def,
                    id,
                    ty,
                    result,
                    latent,
                },
            )?;
        }
        let first = members.first().ok_or(Error::InvalidHandle)?.id;
        let mut bodies = Vec::new();
        let param_start = self.tables.parameters.len();
        for m in &members {
            let mut inner = scope;
            let parameters = self.parameters(m.def.parameters, &mut inner)?;
            let function = self.function(
                parameters,
                Judgment {
                    ty: m.result,
                    evaluation: m.latent,
                },
            )?;
            let site = self.origin(m.def.binder.span.clone());
            self.tx.unify(m.ty, function.ty, site.clone())?;
            if entry == Some(m.id) {
                self.tx
                    .unify(self.tables.parameters[parameters.start].ty, m.result, site)?;
            }
            let binding =
                &mut self.tables.bindings[m.id.index as usize - self.tables.first_binding];
            binding.kind = BindingKind::Function { parameters };
            binding.recursive = true;
            binding.group = Some(first);
            let position = if m.def.pure.is_some() {
                Position::PinnedBody
            } else {
                Position::Ordinary
            };
            push(&mut bodies, Task::Eval(m.def.body, inner, position))?;
        }
        push(
            &mut self.tasks,
            Task::BindGroup(Group {
                numbers: self.numbers.mark(),
                mark,
                members,
                local,
                entry,
                start,
                parameters: param_start..self.tables.parameters.len(),
            }),
        )?;
        for task in bodies.into_iter().rev() {
            push(&mut self.tasks, task)?;
        }
        Ok(())
    }

    pub(super) fn bind_group(&mut self, group: Group<'f>) -> Result<()> {
        let mut equations = Vec::new();
        let mut entries = Vec::new();
        for m in &group.members {
            *self.span = m.def.body.span();
            let body = self.fact(m.def.body).judgment;
            let site = self.origin(m.def.body.span());
            self.tx.unify(m.result, body.ty, site.clone())?;
            // Recursive calls can constrain the result before its body is known.
            self.equality()?;
            push(&mut equations, (m.latent, body.evaluation, site))?;
            if let Some(pin) = &m.def.pure {
                self.tx.pure(body.evaluation, self.origin(pin.clone()))?;
            }
            push(
                &mut entries,
                (
                    m.id,
                    Initializer::Function,
                    Judgment {
                        ty: m.ty,
                        evaluation: self.empty,
                    },
                    self.origin(m.def.binder.span.clone()),
                ),
            )?;
        }
        self.finish_numbers(group.numbers)?;
        self.tx.recursive_effects(
            &equations,
            group.start.equalities,
            group.start.types,
            self.tables.parameters[group.parameters]
                .iter()
                .map(|p| p.ty),
            self.empty,
        )?;
        self.tx.freeze_group(group.mark, entries)?;
        let end = self.allocated();
        for m in &group.members {
            self.tables.bindings[m.id.index as usize - self.tables.first_binding].allocation =
                Allocation {
                    types: end.types - group.start.types,
                    rows: end.rows - group.start.rows,
                    equalities: end.equalities - group.start.equalities,
                };
        }
        let last = group.members.last().ok_or(Error::InvalidHandle)?.id;
        if let Some((expr, tail)) = group.local {
            if group.members.len() == 1 {
                push(
                    &mut self.tasks,
                    Task::Let(expr, tail, last, self.empty.into()),
                )?;
            } else {
                let start = self.tables.group_bindings.len();
                for m in &group.members {
                    push(&mut self.tables.group_bindings, m.id)?;
                }
                push(
                    &mut self.tasks,
                    Task::LetGroup(expr, tail, start, group.members.len()),
                )?;
            }
            push(
                &mut self.tasks,
                Task::Eval(tail, Some(last), Position::Ordinary),
            )?;
        } else {
            self.top = Some(last);
            if self.context.is_module() {
                self.entry = Some(last);
            } else if group.entry.is_some() {
                self.entry = group.entry;
            }
        }
        Ok(())
    }
}
