impl<'p, 'w> Planner<'p, 'w> {
    fn plan_eval(&mut self, draft: &mut Draft<'p>, tasks: &mut Vec<Task<'p>>, id: Id) -> Result<()> {
        let program = self.program;
        let node = program.node(id);
        let span = node.span.clone();
        let op = node.op;
        let judgment = node.judgment;
        match op {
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
            Op::Session(_) => self.push_action(draft, Action::Session { reference: node, call: None }),
            Op::Reference(instance) => self.plan_reference(draft, node, instance, id),
            Op::Pinned(_) | Op::Ordinary { .. } | Op::Callback(_) => Err(self.unsupported(&span)),
            Op::Group(child) => self.schedule(tasks, Task::Eval(child)),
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
                self.schedule(tasks, Task::Eval(argument))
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
                self.schedule(tasks, Task::Eval(right))?;
                self.schedule(tasks, Task::Emit(Action::SaveLeft(node)))?;
                self.schedule(tasks, Task::Eval(left))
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
                self.schedule(tasks, Task::Eval(child))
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
                    self.schedule(tasks, Task::Eval(tail))?;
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
                    self.schedule(tasks, Task::Eval(item))?;
                }
                Ok(())
            }
            Op::Match {
                subject,
                arms_start,
                arms_len,
            } => self.plan_match(draft, tasks, node, subject, arms_start, arms_len),
            Op::Destructure {
                pattern,
                value,
                body,
            } => self.plan_destructure(draft, tasks, pattern, value, body, &span),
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
                    ValueKind::Scalar(Scalar::Text) => comparison.is_equality(),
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
                self.schedule(tasks, Task::Eval(right))?;
                self.schedule(tasks, Task::Emit(Action::CompareLeft(node, left_kind)))?;
                self.schedule(tasks, Task::Eval(left))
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
                        self.schedule(tasks, Task::Eval(right))?;
                        self.schedule(
                            tasks,
                            Task::Emit(Action::ShortCircuit(ShortCircuitAction::Begin(node))),
                        )?;
                    }
                    ShortCircuitOperator::Or => {
                        self.schedule(tasks, Task::Eval(right))?;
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
                self.schedule(tasks, Task::Eval(left))
            }
            Op::If { condition, yes, no, .. } => {
                let kind = self.kind_of_ty(judgment.ty, &draft.subst, &span)?;
                self.verify_kind(
                    program.node(condition).judgment.ty,
                    ValueKind::Scalar(Scalar::Bool),
                    &draft.subst,
                    &span,
                )?;
                self.verify_kind(program.node(yes).judgment.ty, kind, &draft.subst, &span)?;
                self.verify_kind(program.node(no).judgment.ty, kind, &draft.subst, &span)?;
                self.schedule(tasks, Task::Emit(Action::If(IfAction::End(node, kind))))?;
                self.schedule(tasks, Task::Eval(no))?;
                self.schedule(tasks, Task::Emit(Action::If(IfAction::Else(node, kind))))?;
                self.schedule(tasks, Task::Eval(yes))?;
                self.schedule(tasks, Task::Emit(Action::If(IfAction::Begin(node, kind))))?;
                self.schedule(tasks, Task::Eval(condition))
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
                self.schedule(tasks, Task::Eval(first))
            }
            Op::Pipe { first, start, end } => self.plan_pipe(draft, tasks, node, id, first, start, end),
            Op::Let(local, tail) => {
                let def = program.local(local);
                match def.kind {
                    DefinitionKind::Function(_) => {
                        self.storage(size_of::<BindingId>() + 8)?;
                        self.budget.push(
                            &mut self.contexts[draft.context as usize].functions,
                            def.binding,
                        )?;
                        self.schedule(tasks, Task::Eval(tail))
                    }
                    DefinitionKind::Alias(_) => self.schedule(tasks, Task::Eval(tail)),
                    DefinitionKind::Value => {
                        let body = program.node(def.body);
                        if self.type_has_variable(body.judgment.ty, &draft.subst, &def.span)? {
                            if !self.row_is_empty(body.judgment.evaluation, &def.span)? {
                                return Err(self.unsupported(&def.span));
                            }
                            if !def.discard {
                                let poly = PolyDef {
                                    binding: def.binding,
                                    body: def.body,
                                    declared_ty: body.judgment.ty,
                                };
                                self.storage(size_of::<PolyDef>() + 32)?;
                                self.budget.push(
                                    &mut self.contexts[draft.context as usize].polies,
                                    poly,
                                )?;
                            }
                            return self.schedule(tasks, Task::Eval(tail));
                        }
                        let kind = self.kind_of_ty(body.judgment.ty, &draft.subst, &def.span)?;
                        self.schedule(tasks, Task::Eval(tail))?;
                        self.schedule(tasks, Task::BindDef(def, kind))?;
                        self.schedule(tasks, Task::Eval(def.body))
                    }
                }
            }
            Op::Apply { callee, start, len } => {
                if let Some((_declaration, kind)) = self.resolve_ordinary(callee)? {
                    self.plan_ordinary_apply(draft, tasks, node, kind, start, len, &span)
                } else {
                    self.plan_apply(draft, tasks, node, callee, start, len, &span)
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
        // Only the command retains its type table for subsequent emission.
        if self.program.entry.is_none() && subst.is_empty() {
            let (_, shape) = self.program.graph.resolve(ty, self.budget.work)?;
            return match (expected, shape) {
                (ValueKind::Scalar(Scalar::I32), Shape::I32)
                | (ValueKind::UNIT, Shape::Unit) => Ok(()),
                _ => Err(self.unsupported(span)),
            };
        }
        let actual = self.kind_of_ty(ty, subst, span)?;
        if actual != expected {
            return Err(self.unsupported(span));
        }
        Ok(())
    }

    fn resolve_ordinary(&mut self, callee: Id) -> Result<Option<(BindingId, OrdinaryKind)>> {
        let program = self.program;
        let mut current = callee;
        loop {
            match program.node(current).op {
                Op::Group(child) => current = child,
                Op::Ordinary { declaration, kind, .. } => return Ok(Some((declaration, kind))),
                Op::Reference(instance) => {
                    let binding = self.canonical_binding(instance.binding)?;
                    return Ok(program.ordinary_kind(binding).map(|kind| (binding, kind)));
                }
                _ => return Ok(None),
            }
        }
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
    ) -> Result<()> {
        let program = self.program;
        let stages = program
            .stages()
            .get(start as usize..(start + len) as usize)
            .ok_or(Failure::InconsistentAnalysis)?;
        let mut actual_params: Vec<ValueKind> = Vec::new();
        if program.entry.is_none() {
            let [stage] = stages else { return Err(self.unsupported(span)) };
            let kind = ValueKind::Scalar(Scalar::I32);
            self.verify_kind(program.node(stage.argument).judgment.ty, kind, &draft.subst, span)?;
            self.verify_kind(node.judgment.ty, kind, &draft.subst, span)?;
        } else {
            actual_params
                .try_reserve_exact(stages.len())
                .map_err(|_| Failure::Allocation)?;
            for stage in stages {
                let arg_ty = program.node(stage.argument).judgment.ty;
                actual_params.push(self.kind_of_ty(arg_ty, &draft.subst, span)?);
            }
        }
        let callable = self.resolve_callable(callee, draft.context, span)?;
        self.budget.call()?;
        if stages.len() == 1 {
            self.schedule(tasks, Task::Apply(node, callable, CallArgs::Stack))?;
            self.schedule(tasks, Task::Eval(stages[0].argument))
        } else {
            let mut temps: Vec<TempId> = Vec::new();
            temps
                .try_reserve_exact(stages.len())
                .map_err(|_| Failure::Allocation)?;
            let start_index = self.call_args.len() as u32;
            for kind in actual_params.iter().copied() {
                let temp = self.alloc_temp(kind)?;
                temps.push(temp);
                self.budget.push(&mut self.call_args, temp)?;
            }
            let count = temps.len() as u32;
            self.schedule(
                tasks,
                Task::Apply(
                    node,
                    callable,
                    CallArgs::Temps {
                        start: start_index,
                        len: count,
                    },
                ),
            )?;
            for (index, stage) in stages.iter().enumerate().rev() {
                self.schedule(tasks, Task::Emit(Action::TempStore(temps[index])))?;
                self.schedule(tasks, Task::Eval(stage.argument))?;
            }
            Ok(())
        }
    }

    fn finish_apply(
        &mut self,
        draft: &mut Draft<'p>,
        node: &'p Node<'p>,
        callable: Callable,
        args: CallArgs,
    ) -> Result<()> {
        let program = self.program;
        let span = node.span.clone();
        // The ordinary argument scheduler has already evaluated the argument.
        // A retained body is addressed by binding, never by a new body index.
        if let Callable::Published(id) = callable {
            return self.push_action(draft, Action::Session {
                reference: program.node(id),
                call: Some(node),
            });
        }
        let Op::Apply { start, len, .. } = node.op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let stages = program
            .stages()
            .get(start as usize..(start + len) as usize)
            .ok_or(Failure::InconsistentAnalysis)?;
        let mut actual_params: Vec<ValueKind> = Vec::new();
        actual_params
            .try_reserve_exact(stages.len())
            .map_err(|_| Failure::Allocation)?;
        for stage in stages {
            let arg_ty = program.node(stage.argument).judgment.ty;
            actual_params.push(self.kind_of_ty(arg_ty, &draft.subst, &span)?);
        }
        let actual_result = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
        let target = match callable {
            Callable::Published(_) => return Err(Failure::InconsistentAnalysis),
            Callable::Named(binding) => self.intern_named_body_in(
                binding,
                &actual_params,
                actual_result,
                draft.context,
                &span,
            )?,
            Callable::Literal {
                node: literal_node,
                callback,
            } => self.intern_literal_body(
                literal_node,
                callback,
                &actual_params,
                actual_result,
                draft.context,
                &span,
            )?,
        };
        self.ensure_target_captures(draft, target, &span)?;
        self.push_action(
            draft,
            Action::Call { target, args },
        )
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
                self.schedule(tasks, Task::Eval(arg))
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
                self.schedule(tasks, Task::Eval(arg))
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
                self.schedule(tasks, Task::Eval(arg))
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
        let payload_params = [payload_kind];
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
        self.schedule(tasks, Task::Eval(option))?;
        self.push_prefix_discards(draft, tasks, &prefixes)?;
        self.schedule(tasks, Task::Emit(Action::TempStore(result_temp)))?;
        self.schedule(tasks, Task::Eval(fallback))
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
            self.schedule(tasks, Task::Eval(id))?;
        }
        Ok(())
    }

    fn plan_callback_target(
        &mut self,
        draft: &mut Draft<'p>,
        argument: Id,
        params: &[ValueKind],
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
        let node = program.node(current);
        let callback_span = program.node(argument).span.clone();
        let target = match node.op {
            Op::Callback(callback) => self.intern_literal_body(
                current,
                callback,
                params,
                result,
                draft.context,
                &callback_span,
            )?,
            Op::Reference(instance) => {
                let binding = self.canonical_binding(instance.binding)?;
                let definition = program
                    .definition(binding)
                    .ok_or_else(|| self.unsupported(&callback_span))?;
                if !matches!(definition.kind, DefinitionKind::Function(_)) {
                    return Err(self.unsupported(&callback_span));
                }
                self.intern_named_body_in(
                    binding,
                    params,
                    result,
                    draft.context,
                    &callback_span,
                )?
            }
            _ => return Err(self.unsupported(error_span)),
        };
        self.ensure_target_captures(draft, target, &callback_span)?;
        if require_closed {
            self.storage(size_of::<ClosedCheck>() + 16)?;
            self.budget.push(
                &mut self.closed_checks,
                ClosedCheck {
                    target,
                    span: callback_span,
                },
            )?;
        }
        Ok((target, prefixes))
    }
}
