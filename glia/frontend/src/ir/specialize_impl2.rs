impl<'p, 'w> Planner<'p, 'w> {
    fn construct(
        &mut self,
        draft: &Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        site: u32,
        payload: Option<Id>,
    ) -> Result<()> {
        let kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &node.span)?;
        self.checked_constructor(site, kind)?;
        let constructor = &self.program.algebraic.constructors[site as usize].id;
        let child = payload.map(|id| {
            let child = self.program.node(id);
            self.kind_of_ty(child.judgment.ty, &draft.subst, &child.span)
        }).transpose()?;
        self.schedule(tasks, Task::Emit(Action::Constructor(node, kind, constructor, child)))?;
        if let Some(id) = payload {
            self.schedule(tasks, Task::Eval(id, false))?;
        }
        Ok(())
    }

    fn checked_constructor(&self, site: u32, kind: ValueKind) -> Result<crate::types::ConstructorId> {
        let usage = self.program.algebraic.constructors.get(site as usize)
            .ok_or(Failure::InconsistentAnalysis)?;
        let TypeKey::Nominal(args) = kind.key(&self.types) else {
            return Err(Failure::InconsistentAnalysis);
        };
        if self.types.declaration(args) != Some(usage.id.declaration()) ||
            self.program.graph.arguments(usage.arguments).map(<[_]>::len) != Some(self.types.sequence(args).len()) {
            return Err(Failure::InconsistentAnalysis);
        }
        Ok(usage.id)
    }

    fn plan_eval(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        id: Id,
        in_tail: bool,
    ) -> Result<()> {
        let program = self.program;
        let node = program.node(id);
        let span = node.span.clone();
        let op = node.op;
        let judgment = node.judgment;
        match op {
            Op::Constructor { site, payload } => self.construct(draft, tasks, node, site, payload),
            Op::Tuple { start, len } => {
                let kind = self.kind_of_ty(judgment.ty, &draft.subst, &span)?;
                let TypeKey::Tuple(seq) = kind.key(&self.types) else {
                    return Err(Failure::InconsistentAnalysis);
                };
                if self.types.sequence(seq).len() != len as usize {
                    return Err(Failure::InconsistentAnalysis);
                }
                self.schedule(tasks, Task::Emit(Action::Tuple(node, kind)))?;
                let fields = &program.algebraic.fields[start as usize..][..len as usize];
                for (i, field) in fields.iter().enumerate().rev() {
                    let child = program.node(field.expr);
                    let expected = self.types.kind_of_id(self.types.sequence(seq)[i]);
                    self.verify_kind(child.judgment.ty, expected, &draft.subst, &child.span)?;
                    self.schedule(tasks, Task::Eval(field.expr, false))?;
                }
                Ok(())
            }
            Op::Unit => {
                self.verify_kind(judgment.ty, ValueKind::UNIT, &draft.subst, &span)?;
                self.push_action(draft, Action::Value(node, ValueKind::UNIT))
            }
            Op::Integer(_) => {
                let kind = ValueKind::Scalar(Scalar::I32);
                self.verify_kind(judgment.ty, kind, &draft.subst, &span)?;
                self.push_action(draft, Action::Value(node, kind))
            }
            Op::Bool(_) => {
                let kind = ValueKind::Scalar(Scalar::Bool);
                self.verify_kind(judgment.ty, kind, &draft.subst, &span)?;
                self.push_action(draft, Action::Value(node, kind))
            }
            Op::String(_) => {
                let kind = ValueKind::Scalar(Scalar::Text);
                self.verify_kind(judgment.ty, kind, &draft.subst, &span)?;
                self.push_action(draft, Action::Value(node, kind))
            }
            Op::Bytes(_) => {
                let kind = ValueKind::Scalar(Scalar::Bytes);
                self.verify_kind(judgment.ty, kind, &draft.subst, &span)?;
                self.push_action(draft, Action::Value(node, kind))
            }
            Op::Session(..) | Op::StoredFunction(_) => self.push_action(draft, Action::Session { reference: node, call: None }),
            Op::Reference(instance) => self.plan_reference(draft, node, instance, id),
            Op::Pinned(_) | Op::Ordinary { .. } | Op::Callback(_) => Err(self.unsupported(&span)),
            Op::Group(child) => self.schedule(tasks, Task::Eval(child, in_tail)),
            Op::Perform {
                argument,
                operation,
                ..
            } => {
                let (arg_expected, result_expected) = match operation {
                    crate::analysis::OperationKind::ReadByte => (ValueKind::UNIT, ValueKind::OptionByte),
                    crate::analysis::OperationKind::WriteByte => (ValueKind::Byte, ValueKind::UNIT),
                    crate::analysis::OperationKind::WriteString => {
                        (ValueKind::Scalar(Scalar::Text), ValueKind::UNIT)
                    }
                };
                self.verify_kind(
                    program.node(argument).judgment.ty,
                    arg_expected,
                    &draft.subst,
                    &span,
                )?;
                self.verify_kind(judgment.ty, result_expected, &draft.subst, &span)?;
                let action = match operation {
                    crate::analysis::OperationKind::ReadByte => ByteAction::ReadOrFail,
                    crate::analysis::OperationKind::WriteByte => ByteAction::WriteOrFail,
                    crate::analysis::OperationKind::WriteString => ByteAction::WriteStringOrFail,
                };
                self.budget.call()?;
                self.schedule(tasks, Task::Emit(Action::Byte(action)))?;
                self.schedule(tasks, Task::Eval(argument, false))
            }
            Op::Pair { left, right, .. } => {
                let pair_kind = self.kind_of_ty(judgment.ty, &draft.subst, &span)?;
                let ValueKind::Managed(type_id) = pair_kind else {
                    return Err(self.unsupported(&span));
                };
                let TypeKey::Pair(left_key, right_key) = self.types.key(type_id) else {
                    return Err(self.unsupported(&span));
                };
                let left_kind = self.types.kind_of_id(left_key);
                let right_kind = self.types.kind_of_id(right_key);
                self.verify_kind(
                    program.node(left).judgment.ty,
                    left_kind,
                    &draft.subst,
                    &span,
                )?;
                self.verify_kind(
                    program.node(right).judgment.ty,
                    right_kind,
                    &draft.subst,
                    &span,
                )?;
                self.schedule(tasks, Task::Emit(Action::FinishPair(node, pair_kind)))?;
                self.schedule(tasks, Task::Eval(right, false))?;
                self.schedule(tasks, Task::Emit(Action::SaveLeft(node)))?;
                self.schedule(tasks, Task::Eval(left, false))
            }
            Op::OptionSome(child) => {
                let result_kind = self.kind_of_ty(judgment.ty, &draft.subst, &span)?;
                let child_kind =
                    self.kind_of_ty(program.node(child).judgment.ty, &draft.subst, &span)?;
                match result_kind {
                    ValueKind::OptionByte if child_kind == ValueKind::Byte => {}
                    ValueKind::Managed(type_id) => match self.types.key(type_id) {
                        TypeKey::Option(inner) => {
                            let expected = self.types.kind_of_id(inner);
                            if child_kind != expected {
                                return Err(self.unsupported(&span));
                            }
                        }
                        _ => return Err(self.unsupported(&span)),
                    },
                    _ => return Err(self.unsupported(&span)),
                }
                self.schedule(tasks, Task::Emit(Action::OptionSome(result_kind)))?;
                self.schedule(tasks, Task::Eval(child, false))
            }
            Op::OptionNone => {
                let result_kind = self.kind_of_ty(judgment.ty, &draft.subst, &span)?;
                match result_kind {
                    ValueKind::OptionByte => {}
                    ValueKind::Managed(type_id)
                        if matches!(self.types.key(type_id), TypeKey::Option(_)) => {}
                    _ => return Err(self.unsupported(&span)),
                }
                self.push_action(draft, Action::OptionNone(result_kind))
            }
            Op::List { start, len, tail } => {
                let result_kind = self.kind_of_ty(judgment.ty, &draft.subst, &span)?;
                let ValueKind::Managed(list_id) = result_kind else {
                    return Err(self.unsupported(&span));
                };
                let TypeKey::List(elem_key) = self.types.key(list_id) else {
                    return Err(self.unsupported(&span));
                };
                let elem_kind = self.types.kind_of_id(elem_key);
                let mut item_temps: Vec<TempId> = Vec::new();
                item_temps
                    .try_reserve_exact(len as usize)
                    .map_err(|_| Failure::Allocation)?;
                for item in program.list_items(start, len) {
                    self.verify_kind(
                        program.node(*item).judgment.ty,
                        elem_kind,
                        &draft.subst,
                        &span,
                    )?;
                    item_temps.push(self.alloc_temp(elem_kind)?);
                }
                let tail_temp = match tail {
                    Some(tail) => {
                        self.verify_kind(
                            program.node(tail).judgment.ty,
                            result_kind,
                            &draft.subst,
                            &span,
                        )?;
                        let temp = self.alloc_temp(result_kind)?;
                        Some((tail, temp))
                    }
                    None => None,
                };
                let acc = self.alloc_temp(result_kind)?;
                let items_start = item_temps.first().map_or(0, |temp| temp.0);
                self.schedule(
                    tasks,
                    Task::Emit(Action::ListBuild {
                        start: items_start,
                        len,
                        tail: tail_temp.map(|(_, temp)| temp),
                        acc,
                        kind: result_kind,
                    }),
                )?;
                if let Some((tail, temp)) = tail_temp {
                    self.schedule(tasks, Task::Emit(Action::TempStore(temp)))?;
                    self.schedule(tasks, Task::Eval(tail, false))?;
                }
                for (index, item) in program
                    .list_items(start, len)
                    .iter()
                    .copied()
                    .enumerate()
                    .rev()
                {
                    let temp = item_temps[index];
                    self.schedule(tasks, Task::Emit(Action::TempStore(temp)))?;
                    self.schedule(tasks, Task::Eval(item, false))?;
                }
                Ok(())
            }
            Op::Match { .. } => self.plan_match(draft, tasks, node, in_tail),
            Op::Destructure { .. } => self.plan_destructure(draft, tasks, node, in_tail),
            Op::Collection { index } => self.plan_collection(draft, tasks, node, index),
            Op::Compare {
                left,
                right,
                comparison,
                ..
            } => {
                let left_kind =
                    self.kind_of_ty(program.node(left).judgment.ty, &draft.subst, &span)?;
                let right_kind =
                    self.kind_of_ty(program.node(right).judgment.ty, &draft.subst, &span)?;
                if left_kind != right_kind {
                    return Err(self.unsupported(&span));
                }
                let valid = match left_kind {
                    ValueKind::Scalar(Scalar::I32) => true,
                    ValueKind::Byte | ValueKind::Scalar(Scalar::Bool) => comparison.is_equality(),
                    ValueKind::Scalar(Scalar::Text | Scalar::Bytes) => comparison.is_equality(),
                    ValueKind::Scalar(Scalar::Unit)
                        if self.budget.algebraic || self.root.entry.is_some() => comparison.is_equality(),
                    ValueKind::OptionByte if self.root.entry.is_some() => comparison.is_equality(),
                    ValueKind::Managed(_) if self.budget.algebraic => comparison.is_equality(),
                    _ => false,
                };
                if !valid {
                    return Err(self.unsupported(&span));
                }
                self.verify_kind(
                    judgment.ty,
                    ValueKind::Scalar(Scalar::Bool),
                    &draft.subst,
                    &span,
                )?;
                self.schedule(tasks, Task::Emit(Action::Compare(node, left_kind)))?;
                self.schedule(tasks, Task::Eval(right, false))?;
                self.schedule(tasks, Task::Emit(Action::CompareLeft(node, left_kind)))?;
                self.schedule(tasks, Task::Eval(left, false))
            }
            Op::ShortCircuit {
                left,
                right,
                operator,
                ..
            } => {
                let boolean = ValueKind::Scalar(Scalar::Bool);
                self.verify_kind(judgment.ty, boolean, &draft.subst, &span)?;
                self.verify_kind(
                    program.node(left).judgment.ty,
                    boolean,
                    &draft.subst,
                    &span,
                )?;
                self.verify_kind(
                    program.node(right).judgment.ty,
                    boolean,
                    &draft.subst,
                    &span,
                )?;
                self.schedule(
                    tasks,
                    Task::Emit(Action::ShortCircuit(ShortCircuitAction::End(node))),
                )?;
                match operator {
                    ShortCircuitOperator::And => {
                        self.schedule(
                            tasks,
                            Task::Emit(Action::ShortCircuit(ShortCircuitAction::Value(node, false))),
                        )?;
                        self.schedule(
                            tasks,
                            Task::Emit(Action::ShortCircuit(ShortCircuitAction::Else(node))),
                        )?;
                        self.schedule(tasks, Task::Eval(right, in_tail))?;
                        self.schedule(
                            tasks,
                            Task::Emit(Action::ShortCircuit(ShortCircuitAction::Begin(node))),
                        )?;
                    }
                    ShortCircuitOperator::Or => {
                        self.schedule(tasks, Task::Eval(right, in_tail))?;
                        self.schedule(
                            tasks,
                            Task::Emit(Action::ShortCircuit(ShortCircuitAction::Else(node))),
                        )?;
                        self.schedule(
                            tasks,
                            Task::Emit(Action::ShortCircuit(ShortCircuitAction::Value(node, true))),
                        )?;
                        self.schedule(
                            tasks,
                            Task::Emit(Action::ShortCircuit(ShortCircuitAction::Begin(node))),
                        )?;
                    }
                }
                self.schedule(tasks, Task::Eval(left, false))
            }
            Op::If { condition, yes, no, .. } => {
                self.verify_kind(
                    program.node(condition).judgment.ty,
                    ValueKind::Scalar(Scalar::Bool),
                    &draft.subst,
                    &span,
                )?;
                let kind = if self.root.entry.is_none()
                    && matches!(program.graph.resolve(judgment.ty, self.budget.work)?.1, Shape::Arrow { .. })
                {
                    let site = self.origin(&span);
                    for ty in [judgment.ty, program.node(yes).judgment.ty, program.node(no).judgment.ty] {
                        phrase::check_function(program.graph, ty, &site, tasks.len(), &mut self.budget)?;
                    }
                    BranchResult::Function
                } else {
                    let kind = self.kind_of_ty(judgment.ty, &draft.subst, &span)?;
                    self.verify_kind(program.node(yes).judgment.ty, kind, &draft.subst, &span)?;
                    self.verify_kind(program.node(no).judgment.ty, kind, &draft.subst, &span)?;
                    BranchResult::Value(kind)
                };
                self.schedule(tasks, Task::Emit(Action::If(IfAction::End(node, kind))))?;
                self.schedule(tasks, Task::Eval(no, in_tail))?;
                self.schedule(tasks, Task::Emit(Action::If(IfAction::Else(node, kind))))?;
                self.schedule(tasks, Task::Eval(yes, in_tail))?;
                self.schedule(tasks, Task::Emit(Action::If(IfAction::Begin(node, kind))))?;
                self.schedule(tasks, Task::Eval(condition, false))
            }
            Op::Arithmetic { first, start, end } => {
                self.verify_kind(
                    judgment.ty,
                    ValueKind::Scalar(Scalar::I32),
                    &draft.subst,
                    &span,
                )?;
                let steps = program
                    .steps()
                    .get(start as usize..end as usize)
                    .ok_or(Failure::InconsistentAnalysis)?;
                if steps.is_empty() {
                    return Err(Failure::InconsistentAnalysis);
                }
                self.schedule(tasks, Task::Step(steps))?;
                self.schedule(tasks, Task::Eval(first, false))
            }
            Op::Pipe { first, start, end } => {
                self.plan_pipe(draft, tasks, node, id, first, start, end, in_tail)
            }
            Op::Let(local, tail) => {
                let def = program.local(local);
                match def.kind {
                    DefinitionKind::Function(_) => {
                        self.bind_local_functions(draft.context, local)?;
                        self.schedule(tasks, Task::Eval(tail, in_tail))
                    }
                    DefinitionKind::Alias(_) => self.schedule(tasks, Task::Eval(tail, in_tail)),
                    DefinitionKind::Value => {
                        let body = program.node(def.body);
                        if self.type_has_variable(body.judgment.ty, &draft.subst, &def.span)? {
                            if !self.row_is_empty(body.judgment.evaluation, &def.span)? {
                                return Err(self.unsupported(&def.span));
                            }
                            if !def.discard {
                                self.value_order += 1;
                                let poly = PolyDef {
                                    site: draft.value_site(self.value_order),
                                    binding: program.symbol(def.binding),
                                    body: def.body,
                                    declared_ty: body.judgment.ty,
                                };
                                self.storage(size_of::<PolyDef>() + 32)?;
                                self.budget.push(
                                    &mut self.contexts[draft.context as usize].polies,
                                    poly,
                                )?;
                            }
                            return self.schedule(tasks, Task::Eval(tail, in_tail));
                        }
                        let kind = self.kind_of_ty(body.judgment.ty, &draft.subst, &def.span)?;
                        self.schedule(tasks, Task::Eval(tail, in_tail))?;
                        self.schedule(tasks, Task::BindDef(def, kind))?;
                        self.schedule(tasks, Task::Eval(def.body, false))
                    }
                }
            }
            Op::Apply { callee, start, len } => {
                if let Some((_declaration, kind)) = self.resolve_ordinary(callee)? {
                    self.plan_ordinary_apply(draft, tasks, node, kind, start, len, &span)
                } else {
                    self.plan_apply(draft, tasks, node, callee, start, len, &span, in_tail)
                }
            }
        }
    }

    fn verify_kind(
        &mut self,
        ty: Ty,
        expected: ValueKind,
        subst: &[(Ty, ValueKind)],
        span: &Span,
    ) -> Result<()> {
        let actual = self.kind_of_ty(ty, subst, span)?;
        if actual != expected {
            return Err(self.unsupported(span));
        }
        Ok(())
    }

    fn resolve_ordinary(&mut self, callee: Id) -> Result<Option<(Symbol, OrdinaryKind)>> {
        let program = self.program;
        let mut current = callee;
        loop {
            match program.node(current).op {
                Op::Group(child) => current = child,
                Op::Ordinary {
                    declaration, kind, ..
                } => return Ok(Some((program.symbol(declaration), kind))),
                Op::Reference(instance) => {
                    let binding = self.canonical_binding(instance.binding)?;
                    return Ok(self
                        .root
                        .unit(binding.owner)
                        .ordinary_kind(binding)
                        .map(|kind| (binding, kind)));
                }
                _ => return Ok(None),
            }
        }
    }

    fn bind_local_functions(&mut self, context: u32, local: Local) -> Result<()> {
        for def in self.program.locals(local) {
            self.storage(size_of::<Symbol>() + 8)?;
            self.budget.push(
                &mut self.contexts[context as usize].functions,
                self.program.symbol(def.binding),
            )?;
        }
        Ok(())
    }

    fn callback_parameter(&mut self, context: u32, binding: Symbol) -> Result<Option<usize>> {
        let mut current = Some(context);
        while let Some(id) = current {
            self.charge(1)?;
            if let Some(&target) = self.callbacks.get(&(id, binding)) {
                return Ok(Some(target));
            }
            current = self.contexts[id as usize].parent;
        }
        Ok(None)
    }

    fn call_target(
        &mut self,
        callable: Callable,
        params: &[Argument],
        result: ValueKind,
        context: u32,
        span: &Span,
    ) -> Result<usize> {
        match callable {
            Callable::Published(_) | Callable::Selected(_) => Err(Failure::InconsistentAnalysis),
            Callable::Named(binding) => {
                self.intern_named_body_in(binding, params, result, context, span)
            }
            Callable::Literal { node, callback } => {
                self.intern_literal_body(node, callback, params, result, Some(context), span)
            }
        }
    }

    // Return the receiving declaration when a callback can specialize it.
    fn callback_receiver(
        &mut self,
        callable: Callable,
        argument: Id,
        span: &Span,
    ) -> Result<Option<&'p Definition>> {
        let Callable::Named(binding) = callable else {
            return Ok(None);
        };
        let Some(def) = self.definition(binding) else {
            return Ok(None);
        };
        if !def.recursive {
            // Ordinary wrappers can erase a named target or a forwarded
            // parameter. Never skip evaluation of a computed callback.
            let mut node = self.program.node(argument);
            while let Op::Group(child) = node.op {
                self.charge(1)?;
                node = self.program.node(child);
            }
            let Op::Reference(instance) = node.op else {
                return Ok(None);
            };
            // Avoid an extra type walk for ordinary values and parameters
            // when no static callback has been bound.
            match self.definition(self.program.symbol(instance.binding)) {
                Some(target) if matches!(target.kind, DefinitionKind::Value) => return Ok(None),
                None if self.callbacks.is_empty() => return Ok(None),
                _ => {}
            }
        }
        let ty = self.program.node(argument).judgment.ty;
        let (_, shape) = self
            .program
            .graph
            .resolve(ty, self.budget.work)
            .map_err(|error| self.graph_failure(error, span))?;
        Ok(matches!(shape, Shape::Arrow { .. }).then_some(def))
    }

    // The parser appends a literal after its body. A reference anywhere
    // inside it (including a nested definition) can depend on the caller's
    // specialization. Check binding origins, not names or runtime captures:
    // a forwarded static callback has no runtime storage.
    fn closed_literal(&mut self, literal: Id) -> Result<bool> {
        let span = &self.program.node(literal).span;
        for node in self.program.nodes()[..self.program.position(literal)]
            .iter()
            .rev()
        {
            self.charge(1)?;
            if node.span.start < span.start {
                break;
            }
            if let Op::Reference(instance) = node.op {
                // A top-level function always resolves in the same lexical
                // environment, including any transitive global captures.
                let target = self.canonical_binding(instance.binding)?;
                if self.definition_map.get(&target).is_some_and(|&index| {
                    let unit = self.root.unit(target.owner);
                    index < unit.roots().len()
                        && matches!(unit.definitions[index].kind, DefinitionKind::Function(_))
                }) {
                    continue;
                }
                let (_, origin, _) = self.program.graph.initializer(instance.binding)?;
                if origin.source != self.program.revision
                    || origin.span.start < span.start
                    || origin.span.end > span.end
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    // Only names and literals (possibly grouped) can be erased. Any other
    // expression could have construction effects or require a runtime closure.
    fn callback_argument(
        &mut self,
        draft: &Draft<'p>,
        argument: Id,
        mut ty: Ty,
        span: &Span,
        require_closed: bool,
    ) -> Result<Argument> {
        let callable = self.resolve_callable(argument, draft.context, span)?;
        let mut params = Vec::new();
        loop {
            let (_, shape) = self
                .program
                .graph
                .resolve(ty, self.budget.work)
                .map_err(|error| self.graph_failure(error, span))?;
            let Shape::Arrow {
                argument, result, ..
            } = shape
            else {
                break;
            };
            let kind = self.kind_of_ty(argument, &draft.subst, span)?;
            self.budget.push(&mut params, Argument::Value(kind))?;
            ty = result;
        }
        let result = self.kind_of_ty(ty, &draft.subst, span)?;
        // The enclosing recursive body itself specializes on this target.
        // Keeping its context in a closed literal's key would produce a new
        // target, then a new enclosing body, on every recursive edge.
        let target = match callable {
            Callable::Literal { node, callback } if self.closed_literal(node)? => {
                self.intern_literal_body(node, callback, &params, result, None, span)?
            }
            _ => self.call_target(callable, &params, result, draft.context, span)?,
        };
        if require_closed {
            // Transitive captures are known only after planning all bodies.
            self.require_closed(target, span)?;
        }
        Ok(Argument::Callback(
            u32::try_from(target).map_err(|_| Failure::BodyLimit)?,
        ))
    }

    // A provider can ignore a policy callback. Its checked parameter then
    // remains polymorphic, with no arrow to unify. Do not retain an unused
    // body or import the capabilities required by its latent effects.
    fn ignores_callback(
        &mut self,
        receiver: Callable,
        def: &Definition,
        index: usize,
        span: &Span,
    ) -> Result<bool> {
        let (Callable::Named(symbol), DefinitionKind::Function(range)) = (receiver, def.kind) else {
            return Ok(false);
        };
        let unit = self.root.unit(symbol.owner);
        let Some(param) = unit.params(range).get(index) else {
            return Err(self.unsupported(span));
        };
        let (_, shape) = unit.graph.resolve(param.ty, self.budget.work)
            .map_err(|error| self.graph_failure(error, span))?;
        if !matches!(shape, Shape::Variable) {
            return Ok(false);
        }
        let Some(binding) = param.binding else {
            return Ok(true);
        };
        // Include nested definitions and captures. The producer's arena
        // places all children before the body, even in a dense import.
        let start = unit.node(def.body).span.start;
        for node in unit.nodes()[..=unit.position(def.body)].iter().rev() {
            self.charge(1)?;
            if node.span.start < start {
                break;
            }
            if matches!(node.op, Op::Reference(instance) if instance.binding == binding) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn unify_callback(
        &mut self,
        mut ty: Ty,
        target: usize,
        subst: &mut Vec<(Ty, ValueKind)>,
        span: &Span,
    ) -> Result<()> {
        for index in 0..self.bodies[target].params.len() {
            let (_, shape) = self
                .program
                .graph
                .resolve(ty, self.budget.work)
                .map_err(|error| self.graph_failure(error, span))?;
            let Shape::Arrow {
                argument, result, ..
            } = shape
            else {
                return Err(self.unsupported(span));
            };
            let kind = self.bodies[target].params[index].kind;
            self.unify(argument, kind, subst, span)?;
            ty = result;
        }
        self.unify(ty, self.bodies[target].result, subst, span)
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_apply(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        callee: Id,
        start: u32,
        len: u32,
        span: &Span,
        tail: bool,
    ) -> Result<()> {
        let program = self.program;
        let stages = program
            .stages()
            .get(start as usize..(start + len) as usize)
            .ok_or(Failure::InconsistentAnalysis)?;
        let mut head = program.node(callee);
        while let Op::Group(child) = head.op {
            self.charge(1)?;
            head = program.node(child);
        }
        if let Op::Constructor { site, payload: None } = head.op {
            let [stage] = stages else { return Err(self.unsupported(span)) };
            return self.construct(draft, tasks, node, site, Some(stage.argument));
        }
        let callable = self.resolve_callable(callee, draft.context, span)?;
        self.budget.call()?;
        if stages.len() == 1
            && self.callback_receiver(callable, stages[0].argument, span)?.is_none()
        {
            // Validate representation at the application site before scheduling
            // the operand, including unsupported function-valued arguments.
            let argument = program.node(stages[0].argument).judgment.ty;
            if matches!(callable, Callable::Published(_) | Callable::Selected(_)) {
                if self.budget.algebraic {
                    let site = self.origin(span);
                    phrase::check_function(
                        program.graph,
                        stages[0].call.callee.ty,
                        &site,
                        tasks.len(),
                        &mut self.budget,
                    )?;
                } else {
                    let kind = ValueKind::Scalar(Scalar::I32);
                    self.verify_kind(argument, kind, &draft.subst, span)?;
                    self.verify_kind(node.judgment.ty, kind, &draft.subst, span)?;
                }
            } else {
                self.kind_of_ty(argument, &draft.subst, span)?;
            }
            self.schedule(tasks, Task::Apply(node, callable, CallArgs::Stack, tail))?;
            self.schedule(tasks, Task::Eval(stages[0].argument, false))?;
            // A selected function is a runtime operand. Evaluate it exactly
            // once before the argument and defer any tail transfer until Apply.
            if let Callable::Selected(id) = callable {
                self.schedule(tasks, Task::Eval(id, false))?;
            }
            return Ok(());
        }
        let start = self.call_args.len() as u32;
        let mut values = Vec::new();
        for stage in stages {
            if self.callback_receiver(callable, stage.argument, span)?.is_some() {
                continue;
            }
            let ty = program.node(stage.argument).judgment.ty;
            let kind = self.kind_of_ty(ty, &draft.subst, span)?;
            let temp = self.alloc_temp(kind)?;
            self.budget.push(&mut values, (stage.argument, temp))?;
            self.budget.push(&mut self.call_args, temp)?;
        }
        let args = CallArgs::Temps {
            start,
            len: values.len() as u32,
        };
        self.schedule(tasks, Task::Apply(node, callable, args, tail))?;
        for (argument, temp) in values.into_iter().rev() {
            self.schedule(tasks, Task::Emit(Action::TempStore(temp)))?;
            self.schedule(tasks, Task::Eval(argument, false))?;
        }
        Ok(())
    }

    fn finish_apply(
        &mut self,
        draft: &mut Draft<'p>,
        node: &'p Node<'p>,
        callable: Callable,
        args: CallArgs,
        tail: bool,
    ) -> Result<()> {
        let program = self.program;
        let span = node.span.clone();
        // Both cases share the checked stage. Only a selected callee has
        // a function handle suspended underneath the argument.
        if let Callable::Published(id) | Callable::Selected(id) = callable {
            return self.push_action(draft, Action::Session {
                reference: program.node(id),
                call: Some((node, tail)),
            });
        }
        let Op::Apply { start, len, .. } = node.op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let stages = program
            .stages()
            .get(start as usize..(start + len) as usize)
            .ok_or(Failure::InconsistentAnalysis)?;
        let mut actual_params: Vec<Argument> = Vec::new();
        actual_params
            .try_reserve_exact(stages.len())
            .map_err(|_| Failure::Allocation)?;
        for stage in stages {
            let arg_ty = program.node(stage.argument).judgment.ty;
            let receiver = self.callback_receiver(callable, stage.argument, &span)?;
            let argument = if let Some(def) = receiver {
                if !def.recursive && self.ignores_callback(callable, def, actual_params.len(), &span)? {
                    // Require a static name even when the target is never invoked.
                    self.resolve_callable(stage.argument, draft.context, &span)?;
                    Argument::UnusedCallback
                } else {
                    self.callback_argument(draft, stage.argument, arg_ty, &span, !def.recursive)?
                }
            } else {
                Argument::Value(self.kind_of_ty(arg_ty, &draft.subst, &span)?)
            };
            actual_params.push(argument);
        }
        let actual_result = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
        let target = self.call_target(
            callable,
            &actual_params,
            actual_result,
            draft.context,
            &span,
        )?;
        self.ensure_target_captures(draft, target, &span)?;
        self.push_action(draft, Action::Call { target, args, tail })
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_ordinary_apply(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        kind: OrdinaryKind,
        start: u32,
        len: u32,
        span: &Span,
    ) -> Result<()> {
        let program = self.program;
        let stages = program
            .stages()
            .get(start as usize..(start + len) as usize)
            .ok_or(Failure::InconsistentAnalysis)?;
        match kind {
            OrdinaryKind::I32Bit(op) if self.budget.phrase_bits || self.root.entry.is_some() => {
                let Op::Apply { callee, .. } = node.op else {
                    return Err(Failure::InconsistentAnalysis);
                };
                let reference = program.node(callee);
                let arity = phrase::NumericOp::I32Bit(op).arity();
                if !matches!(reference.op, Op::Ordinary { .. }) || stages.len() != arity {
                    return Err(self.unsupported(span));
                }
                let word = ValueKind::Scalar(Scalar::I32);
                self.verify_kind(node.judgment.ty, word, &draft.subst, span)?;
                let action = if self.budget.phrase_bits {
                    Action::Session {
                        reference,
                        call: Some((node, false)),
                    }
                } else {
                    Action::I32Bit(op)
                };
                self.schedule(tasks, Task::Emit(action))?;
                for stage in stages.iter().rev() {
                    self.verify_kind(
                        program.node(stage.argument).judgment.ty,
                        word,
                        &draft.subst,
                        span,
                    )?;
                    self.schedule(tasks, Task::Eval(stage.argument, false))?;
                }
                Ok(())
            }
            OrdinaryKind::I32Bit(_) | OrdinaryKind::U32Bit(_) | OrdinaryKind::Integer(..) => {
                Err(self.unsupported(span))
            }
            OrdinaryKind::OptionFold => {
                if stages.len() != 3 {
                    return Err(self.unsupported(span));
                }
                self.plan_option_fold(draft, tasks, node, stages, span)
            }
            OrdinaryKind::Projection(field) => {
                if stages.len() != 1 {
                    return Err(self.unsupported(span));
                }
                let arg = stages[0].argument;
                let pair_kind =
                    self.kind_of_ty(program.node(arg).judgment.ty, &draft.subst, span)?;
                let ValueKind::Managed(type_id) = pair_kind else {
                    return Err(self.unsupported(span));
                };
                let TypeKey::Pair(left, right) = self.types.key(type_id) else {
                    return Err(self.unsupported(span));
                };
                let selected = match field {
                    ProjectionField::First => self.types.kind_of_id(left),
                    ProjectionField::Second => self.types.kind_of_id(right),
                };
                let result = self.kind_of_ty(node.judgment.ty, &draft.subst, span)?;
                if result != selected {
                    return Err(self.unsupported(span));
                }
                self.schedule(
                    tasks,
                    Task::Emit(Action::PairProject {
                        field,
                        pair: pair_kind,
                        result,
                    }),
                )?;
                self.schedule(tasks, Task::Eval(arg, false))
            }
            OrdinaryKind::Range(op) => {
                let (input, indexed, output) = op.layout();
                if stages.len() != 1 + usize::from(indexed) {
                    return Err(self.unsupported(span));
                }
                self.verify_kind(node.judgment.ty, output, &draft.subst, span)?;
                self.schedule(tasks, Task::Emit(Action::Range(op)))?;
                for (i, stage) in stages.iter().enumerate().rev() {
                    let expected = if i == 0 { input } else { ValueKind::Scalar(Scalar::I32) };
                    self.verify_kind(program.node(stage.argument).judgment.ty, expected, &draft.subst, span)?;
                    self.schedule(tasks, Task::Eval(stage.argument, false))?;
                }
                Ok(())
            }
            OrdinaryKind::ByteOfI32 => {
                if stages.len() != 1 {
                    return Err(self.unsupported(span));
                }
                let arg = stages[0].argument;
                self.verify_kind(
                    program.node(arg).judgment.ty,
                    ValueKind::Scalar(Scalar::I32),
                    &draft.subst,
                    span,
                )?;
                self.verify_kind(node.judgment.ty, ValueKind::OptionByte, &draft.subst, span)?;
                self.schedule(
                    tasks,
                    Task::Emit(Action::Byte(ByteAction::OfI32)),
                )?;
                self.schedule(tasks, Task::Eval(arg, false))
            }
            OrdinaryKind::ByteToI32 => {
                if stages.len() != 1 {
                    return Err(self.unsupported(span));
                }
                let arg = stages[0].argument;
                self.verify_kind(
                    program.node(arg).judgment.ty,
                    ValueKind::Byte,
                    &draft.subst,
                    span,
                )?;
                self.verify_kind(
                    node.judgment.ty,
                    ValueKind::Scalar(Scalar::I32),
                    &draft.subst,
                    span,
                )?;
                self.schedule(
                    tasks,
                    Task::Emit(Action::Byte(ByteAction::ByteToI32)),
                )?;
                self.schedule(tasks, Task::Eval(arg, false))
            }
        }
    }

    fn plan_option_fold(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        stages: &[super::Stage<'p>],
        span: &Span,
    ) -> Result<()> {
        let program = self.program;
        let fallback = stages[0].argument;
        let callback = stages[1].argument;
        let option = stages[2].argument;
        let fallback_kind =
            self.kind_of_ty(program.node(fallback).judgment.ty, &draft.subst, span)?;
        let result_kind = self.kind_of_ty(node.judgment.ty, &draft.subst, span)?;
        if fallback_kind != result_kind {
            return Err(self.unsupported(span));
        }
        let option_kind = self.kind_of_ty(program.node(option).judgment.ty, &draft.subst, span)?;
        let payload_kind = match option_kind {
            ValueKind::OptionByte => ValueKind::Byte,
            ValueKind::Managed(type_id) => {
                let TypeKey::Option(inner) = self.types.key(type_id) else {
                    return Err(self.unsupported(span));
                };
                self.types.kind_of_id(inner)
            }
            _ => return Err(self.unsupported(span)),
        };
        let payload_params = [Argument::Value(payload_kind)];
        let (target, prefixes) = self.plan_callback_target(
            draft,
            callback,
            &payload_params,
            result_kind,
            span,
            false,
        )?;
        let result_temp = self.alloc_temp(result_kind)?;
        let option_temp = self.alloc_temp(option_kind)?;
        self.budget.call()?;
        self.schedule(
            tasks,
            Task::Emit(Action::OptionFold {
                target,
                result: result_temp,
                option: option_temp,
                option_kind,
                result_kind,
            }),
        )?;
        self.schedule(tasks, Task::Emit(Action::TempStore(option_temp)))?;
        self.schedule(tasks, Task::Eval(option, false))?;
        self.push_prefix_discards(draft, tasks, &prefixes)?;
        self.schedule(tasks, Task::Emit(Action::TempStore(result_temp)))?;
        self.schedule(tasks, Task::Eval(fallback, false))
    }

    fn push_prefix_discards(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        prefixes: &[Id],
    ) -> Result<()> {
        for &id in prefixes.iter().rev() {
            let node = self.program.node(id);
            let kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &node.span)?;
            self.schedule(tasks, Task::Emit(Action::Discard(kind)))?;
            self.schedule(tasks, Task::Eval(id, false))?;
        }
        Ok(())
    }

    fn require_closed(&mut self, target: usize, span: &Span) -> Result<()> {
        self.storage(size_of::<ClosedCheck>() + 16)?;
        let origin = self.origin(span);
        self.budget
            .push(&mut self.closed_checks, ClosedCheck { target, origin })
    }

    fn plan_callback_target(
        &mut self,
        draft: &mut Draft<'p>,
        argument: Id,
        params: &[Argument],
        result: ValueKind,
        error_span: &Span,
        require_closed: bool,
    ) -> Result<(usize, Vec<Id>)> {
        let program = self.program;
        let mut current = argument;
        let mut prefixes: Vec<Id> = Vec::new();
        loop {
            match program.node(current).op {
                Op::Group(child) => current = child,
                Op::Let(local, tail) => {
                    let def = program.local(local);
                    if def.discard && matches!(def.kind, DefinitionKind::Value) {
                        if prefixes.len() == prefixes.capacity() {
                            prefixes.try_reserve(1).map_err(|_| Failure::Allocation)?;
                        }
                        prefixes.push(def.body);
                        current = tail;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        let callback_span = program.node(argument).span.clone();
        let callable = self.resolve_callable(current, draft.context, error_span)?;
        let target = self.call_target(callable, params, result, draft.context, &callback_span)?;
        self.ensure_target_captures(draft, target, &callback_span)?;
        if require_closed {
            self.require_closed(target, &callback_span)?;
        }
        Ok((target, prefixes))
    }
}
