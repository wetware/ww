#[derive(Clone, Copy)]
enum Callable {
    Named(BindingId),
    Literal { node: Id, callback: u32 },
}

impl<'p, 'w> Planner<'p, 'w> {
    fn plan_reference(
        &mut self,
        draft: &mut Draft<'p>,
        node: &'p Node<'p>,
        instance: &'p crate::types::Instance,
        _id: Id,
    ) -> Result<()> {
        let program = self.program;
        let binding = self.canonical_binding(instance.binding)?;
        let span = node.span.clone();
        if let Some(kind) = self.lookup_binding(draft.context, binding) {
            if self.own_binding(draft.context, binding).is_none() {
                self.add_capture(draft, binding, kind, &span)?;
            }
            return self.push_action(draft, Action::Reference { binding, kind });
        }
        if let Some(poly) = self.lookup_poly(draft.context, binding) {
            let actual = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
            let parent = if self.root_polies.iter().any(|root| root.binding == binding) {
                None
            } else {
                let mut context = Some(draft.context);
                let mut found = None;
                while let Some(ctx) = context {
                    if self.contexts[ctx as usize]
                        .polies
                        .iter()
                        .any(|poly| poly.binding == binding)
                    {
                        found = Some(ctx);
                        break;
                    }
                    context = self.contexts[ctx as usize].parent;
                }
                found
            };
            let target = self.intern_poly_body(poly, actual, parent, &span)?;
            self.ensure_target_captures(draft, target, &span)?;
            self.budget.call()?;
            return self.push_action(
                draft,
                Action::Call {
                    node,
                    target,
                    args: CallArgs::Empty,
                },
            );
        }
        if let Some(def) = self.definition(binding) {
            match def.kind {
                DefinitionKind::Function(_) | DefinitionKind::Alias(_) => {
                    return Err(self.unsupported(&span))
                }
                DefinitionKind::Value => {}
            }
        }
        if program.ordinary_kind(binding).is_some() || program.pinned_kind(binding).is_some() {
            return Err(self.unsupported(&span));
        }
        let kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
        self.add_capture(draft, binding, kind, &span)?;
        self.push_action(draft, Action::Reference { binding, kind })
    }

    fn resolve_callable(
        &mut self,
        callee: Id,
        _context: u32,
        span: &Span,
    ) -> Result<Callable> {
        let program = self.program;
        let mut current = callee;
        loop {
            match program.node(current).op {
                Op::Group(child) => current = child,
                Op::Callback(callback) => {
                    return Ok(Callable::Literal {
                        node: current,
                        callback,
                    })
                }
                Op::Reference(instance) => {
                    let binding = self.canonical_binding(instance.binding)?;
                    if let Some(def) = self.definition(binding) {
                        if matches!(def.kind, DefinitionKind::Function(_)) {
                            return Ok(Callable::Named(binding));
                        }
                        return Err(self.unsupported(span));
                    }
                    if program.ordinary_kind(binding).is_some() {
                        return Err(self.unsupported(span));
                    }
                    return Err(self.unsupported(span));
                }
                Op::Ordinary { .. } => return Err(self.unsupported(span)),
                _ => return Err(self.unsupported(span)),
            }
        }
    }

    fn plan_match(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        subject: Id,
        arms_start: u32,
        arms_len: u32,
    ) -> Result<()> {
        let program = self.program;
        let span = node.span.clone();
        let subject_kind =
            self.kind_of_ty(program.node(subject).judgment.ty, &draft.subst, &span)?;
        let result_kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
        let subject_temp = self.alloc_temp(subject_kind)?;
        let mut arms: Vec<(u32, PatternId, Id)> = Vec::new();
        arms.try_reserve_exact(arms_len as usize)
            .map_err(|_| Failure::Allocation)?;
        for (index, arm) in program.match_arms(arms_start, arms_len).iter().enumerate() {
            let pattern = self.build_pattern_plan(arm.pattern, &draft.subst, draft.context)?;
            if self.patterns[pattern.0 as usize].value != subject_kind {
                return Err(self.unsupported(&program.pattern(arm.pattern).span));
            }
            let arm_body_span = program.node(arm.body).span.clone();
            let body_kind = self.kind_of_ty(
                program.node(arm.body).judgment.ty,
                &draft.subst,
                &arm_body_span,
            )?;
            if body_kind != result_kind {
                return Err(self.unsupported(&arm_body_span));
            }
            arms.push((index as u32, pattern, arm.body));
        }
        Planner::push_task(
            tasks,
            Task::Emit(Action::MatchEnd {
                node,
                result: result_kind,
            }),
        )?;
        for (index, pattern, body) in arms.into_iter().rev() {
            Planner::push_task(
                tasks,
                Task::Emit(Action::MatchArmEnd {
                    node,
                    arm: index,
                    result: result_kind,
                }),
            )?;
            Planner::push_task(tasks, Task::Eval(body))?;
            Planner::push_task(
                tasks,
                Task::Emit(Action::MatchArmStart {
                    node,
                    arm: index,
                    pattern,
                    subject: subject_kind,
                }),
            )?;
        }
        Planner::push_task(
            tasks,
            Task::Emit(Action::MatchStart {
                node,
                subject: subject_temp,
                result: result_kind,
            }),
        )?;
        Planner::push_task(tasks, Task::Emit(Action::TempStore(subject_temp)))?;
        Planner::push_task(tasks, Task::Eval(subject))
    }

    fn plan_destructure(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        pattern: u32,
        value: Id,
        body: Id,
        span: &Span,
    ) -> Result<()> {
        let program = self.program;
        let value_kind =
            self.kind_of_ty(program.node(value).judgment.ty, &draft.subst, span)?;
        let pattern_id = self.build_pattern_plan(pattern, &draft.subst, draft.context)?;
        if self.patterns[pattern_id.0 as usize].value != value_kind {
            return Err(self.unsupported(&program.pattern(pattern).span));
        }
        if !self.irrefutable(pattern_id) {
            return Err(self.unsupported(&program.pattern(pattern).span));
        }
        let subject = self.alloc_temp(value_kind)?;
        Planner::push_task(tasks, Task::Eval(body))?;
        Planner::push_task(
            tasks,
            Task::Emit(Action::PatternBind {
                pattern: pattern_id,
                subject,
                kind: value_kind,
            }),
        )?;
        Planner::push_task(tasks, Task::Emit(Action::TempStore(subject)))?;
        Planner::push_task(tasks, Task::Eval(value))
    }

    fn irrefutable(&self, pattern: PatternId) -> bool {
        match self.patterns[pattern.0 as usize].kind {
            PatternPlanKind::Bind { .. } => true,
            PatternPlanKind::Pair(left, right) => {
                self.irrefutable(left) && self.irrefutable(right)
            }
            _ => false,
        }
    }

    fn build_pattern_plan(
        &mut self,
        pattern: u32,
        subst: &[(Ty, ValueKind)],
        context: u32,
    ) -> Result<PatternId> {
        let program = self.program;
        let ir = program.pattern(pattern).clone();
        let value = self.kind_of_ty(ir.ty, subst, &ir.span)?;
        let kind = match ir.kind {
            super::PatternKindIr::Bind { named } => {
                if named {
                    if let Some(binding) = ir.binding {
                        self.bind_context(context, binding, value)?;
                    }
                }
                PatternPlanKind::Bind { named }
            }
            super::PatternKindIr::Bool(expected) => {
                self.verify_kind(ir.ty, ValueKind::Scalar(Scalar::Bool), subst, &ir.span)?;
                PatternPlanKind::Bool(expected)
            }
            super::PatternKindIr::None => {
                match value {
                    ValueKind::OptionByte => {}
                    ValueKind::Managed(type_id)
                        if matches!(self.types.key(type_id), TypeKey::Option(_)) => {}
                    _ => return Err(self.unsupported(&ir.span)),
                }
                PatternPlanKind::None
            }
            super::PatternKindIr::Some(child) => {
                let child_id = self.build_pattern_plan(child, subst, context)?;
                let expected = match value {
                    ValueKind::OptionByte => ValueKind::Byte,
                    ValueKind::Managed(type_id) => match self.types.key(type_id).clone() {
                        TypeKey::Option(inner) => self.types.kind_of_id(inner),
                        _ => return Err(self.unsupported(&ir.span)),
                    },
                    _ => return Err(self.unsupported(&ir.span)),
                };
                if self.patterns[child_id.0 as usize].value != expected {
                    return Err(self.unsupported(&ir.span));
                }
                PatternPlanKind::Some(child_id)
            }
            super::PatternKindIr::Pair(left, right) => {
                let left_id = self.build_pattern_plan(left, subst, context)?;
                let right_id = self.build_pattern_plan(right, subst, context)?;
                let ValueKind::Managed(type_id) = value else {
                    return Err(self.unsupported(&ir.span));
                };
                let TypeKey::Pair(left_key, right_key) = self.types.key(type_id).clone() else {
                    return Err(self.unsupported(&ir.span));
                };
                let left_expected = self.types.kind_of_id(left_key);
                let right_expected = self.types.kind_of_id(right_key);
                if self.patterns[left_id.0 as usize].value != left_expected
                    || self.patterns[right_id.0 as usize].value != right_expected
                {
                    return Err(self.unsupported(&ir.span));
                }
                PatternPlanKind::Pair(left_id, right_id)
            }
            super::PatternKindIr::EmptyList => {
                if !matches!(
                    value,
                    ValueKind::Managed(type_id)
                        if matches!(self.types.key(type_id), TypeKey::List(_))
                ) {
                    return Err(self.unsupported(&ir.span));
                }
                PatternPlanKind::EmptyList
            }
            super::PatternKindIr::Cons(head, tail) => {
                let head_id = self.build_pattern_plan(head, subst, context)?;
                let tail_id = self.build_pattern_plan(tail, subst, context)?;
                let ValueKind::Managed(type_id) = value else {
                    return Err(self.unsupported(&ir.span));
                };
                let TypeKey::List(elem_key) = self.types.key(type_id).clone() else {
                    return Err(self.unsupported(&ir.span));
                };
                let elem_kind = self.types.kind_of_id(elem_key);
                if self.patterns[head_id.0 as usize].value != elem_kind
                    || self.patterns[tail_id.0 as usize].value != value
                {
                    return Err(self.unsupported(&ir.span));
                }
                PatternPlanKind::Cons(head_id, tail_id)
            }
        };
        let plan = PatternPlan {
            kind,
            value,
            binding: ir.binding,
        };
        self.push_pattern(plan)
    }

    fn plan_collection(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        index: u32,
    ) -> Result<()> {
        let program = self.program;
        let call = program.collection(index);
        let span = node.span.clone();
        let callback_arg = call
            .arguments
            .get(0)
            .map(|arg| Id(arg.expression.index()))
            .ok_or_else(|| self.unsupported(&span))?;
        match call.declaration.kind {
            PinnedKind::ListMap => {
                let list_arg = call
                    .arguments
                    .get(1)
                    .map(|arg| Id(arg.expression.index()))
                    .ok_or_else(|| self.unsupported(&span))?;
                let input_kind = self.kind_of_ty(
                    program.node(list_arg).judgment.ty,
                    &draft.subst,
                    &span,
                )?;
                let ValueKind::Managed(input_id) = input_kind else {
                    return Err(self.unsupported(&span));
                };
                let TypeKey::List(elem_key) = self.types.key(input_id).clone() else {
                    return Err(self.unsupported(&span));
                };
                let elem_kind = self.types.kind_of_id(elem_key);
                let result_kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
                let ValueKind::Managed(result_id) = result_kind else {
                    return Err(self.unsupported(&span));
                };
                let TypeKey::List(out_key) = self.types.key(result_id).clone() else {
                    return Err(self.unsupported(&span));
                };
                let out_elem = self.types.kind_of_id(out_key);
                let elem_params = [elem_kind];
                let (target, prefixes) = self.plan_callback_target(
                    draft,
                    callback_arg,
                    &elem_params,
                    out_elem,
                    &span,
                    true,
                )?;
                let cur = self.alloc_temp(input_kind)?;
                let rev = self.alloc_temp(result_kind)?;
                let out = self.alloc_temp(result_kind)?;
                let call_temp = self.alloc_temp(out_elem)?;
                self.budget.call()?;
                Planner::push_task(
                    tasks,
                    Task::Emit(Action::ListMap {
                        node,
                        target,
                        cur,
                        rev,
                        out,
                        call: call_temp,
                        input: input_kind,
                        result: result_kind,
                    }),
                )?;
                Planner::push_task(tasks, Task::Emit(Action::TempStore(cur)))?;
                Planner::push_task(tasks, Task::Eval(list_arg))?;
                self.push_prefix_discards(draft, tasks, &prefixes)
            }
            PinnedKind::ListFold => {
                let seed_arg = call
                    .arguments
                    .get(1)
                    .map(|arg| Id(arg.expression.index()))
                    .ok_or_else(|| self.unsupported(&span))?;
                let list_arg = call
                    .arguments
                    .get(2)
                    .map(|arg| Id(arg.expression.index()))
                    .ok_or_else(|| self.unsupported(&span))?;
                let acc_kind =
                    self.kind_of_ty(program.node(seed_arg).judgment.ty, &draft.subst, &span)?;
                let result_kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
                if acc_kind != result_kind {
                    return Err(self.unsupported(&span));
                }
                let input_kind = self.kind_of_ty(
                    program.node(list_arg).judgment.ty,
                    &draft.subst,
                    &span,
                )?;
                let ValueKind::Managed(input_id) = input_kind else {
                    return Err(self.unsupported(&span));
                };
                let TypeKey::List(elem_key) = self.types.key(input_id).clone() else {
                    return Err(self.unsupported(&span));
                };
                let elem_kind = self.types.kind_of_id(elem_key);
                let fold_params = [acc_kind, elem_kind];
                let (target, prefixes) = self.plan_callback_target(
                    draft,
                    callback_arg,
                    &fold_params,
                    result_kind,
                    &span,
                    true,
                )?;
                let acc = self.alloc_temp(acc_kind)?;
                let cur = self.alloc_temp(input_kind)?;
                let call_temp = self.alloc_temp(result_kind)?;
                self.budget.call()?;
                Planner::push_task(
                    tasks,
                    Task::Emit(Action::ListFold {
                        node,
                        target,
                        acc,
                        cur,
                        call: call_temp,
                        result: result_kind,
                    }),
                )?;
                Planner::push_task(tasks, Task::Emit(Action::TempStore(cur)))?;
                Planner::push_task(tasks, Task::Eval(list_arg))?;
                Planner::push_task(tasks, Task::Emit(Action::TempStore(acc)))?;
                Planner::push_task(tasks, Task::Eval(seed_arg))?;
                self.push_prefix_discards(draft, tasks, &prefixes)
            }
            _ => Err(self.unsupported(&span)),
        }
    }

    fn plan_step(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        steps: &'p [Step],
    ) -> Result<()> {
        let (step, rest) = steps.split_first().ok_or(Failure::InconsistentAnalysis)?;
        if !rest.is_empty() {
            Planner::push_task(tasks, Task::Step(rest))?;
        }
        match (step.operator, step.right) {
            (ArithmeticOperator::Negate, None) => {
                self.push_action(draft, Action::Arithmetic(step))
            }
            (ArithmeticOperator::Infix(_), Some(rhs)) => {
                self.verify_kind(
                    self.program.node(rhs).judgment.ty,
                    ValueKind::Scalar(Scalar::I32),
                    &draft.subst,
                    &step.span,
                )?;
                Planner::push_task(tasks, Task::Emit(Action::BeginRhs(step)))?;
                Planner::push_task(tasks, Task::Combine(step))?;
                Planner::push_task(tasks, Task::Eval(rhs))
            }
            _ => Err(Failure::InconsistentAnalysis),
        }
    }

    fn plan_pipe(
        &mut self,
        _draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        node_id: Id,
        first: Id,
        start: u32,
        end: u32,
    ) -> Result<()> {
        let program = self.program;
        let stages = program
            .pipes()
            .get(start as usize..end as usize)
            .ok_or(Failure::InconsistentAnalysis)?;
        if stages.is_empty() || first.0 >= node_id.0 {
            return Err(Failure::InconsistentAnalysis);
        }
        let mut previous: Option<&'p crate::analysis::Application> = None;
        for (index, stage) in stages.iter().enumerate() {
            if stage.owner != node_id
                || stage.stage.0 >= node_id.0
                || stage.application.span != stage.span
                || stage.pipe.start >= stage.pipe.end
            {
                return Err(Failure::InconsistentAnalysis);
            }
            match (index, stage.input) {
                (0, PipeInput::First(source)) if source == first => {}
                (i, PipeInput::Previous(prev)) if i > 0 && prev + 1 == i => {}
                _ => return Err(Failure::InconsistentAnalysis),
            }
            if stage.application.callee != program.node(stage.stage).judgment {
                return Err(Failure::InconsistentAnalysis);
            }
            let input_judgment = if index == 0 {
                program.node(first).judgment
            } else {
                previous.ok_or(Failure::InconsistentAnalysis)?.result
            };
            if stage.application.argument != input_judgment
                || stage.application.result.evaluation != stage.application.effect.row()
            {
                return Err(Failure::InconsistentAnalysis);
            }
            previous = Some(stage.application);
        }
        if previous.ok_or(Failure::InconsistentAnalysis)?.result != node.judgment {
            return Err(Failure::InconsistentAnalysis);
        }
        let _ = node;
        Planner::push_task(tasks, Task::PipeStage(node_id, 0))?;
        Planner::push_task(tasks, Task::Eval(first))
    }

    fn plan_pipe_stage(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: Id,
        index: usize,
    ) -> Result<()> {
        let program = self.program;
        let Op::Pipe { start, end, .. } = program.node(node).op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let count = (end - start) as usize;
        if index >= count {
            return Err(Failure::InconsistentAnalysis);
        }
        let stage = program
            .pipes()
            .get(start as usize + index)
            .ok_or(Failure::InconsistentAnalysis)?;
        let input = self.kind_of_ty(stage.application.argument.ty, &draft.subst, &stage.span)?;
        self.push_action(draft, Action::PipeSuspend { stage, input })?;
        Planner::push_task(tasks, Task::PipeInvoke(node, index))?;
        Planner::push_task(tasks, Task::PipeConstruct(stage.stage))
    }

    fn plan_pipe_construct(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        id: Id,
    ) -> Result<()> {
        let program = self.program;
        let node = program.node(id);
        match node.op {
            Op::Group(child) => Planner::push_task(tasks, Task::PipeConstruct(child)),
            Op::Let(local, tail) => {
                let def = program.local(local);
                match def.kind {
                    DefinitionKind::Function(_) => {
                        self.storage(size_of::<BindingId>() + 8)?;
                        self.budget.push(
                            &mut self.contexts[draft.context as usize].functions,
                            def.binding,
                        )?;
                        Planner::push_task(tasks, Task::PipeConstruct(tail))
                    }
                    DefinitionKind::Alias(_) => {
                        Planner::push_task(tasks, Task::PipeConstruct(tail))
                    }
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
                            return Planner::push_task(tasks, Task::PipeConstruct(tail));
                        }
                        let kind = self.kind_of_ty(body.judgment.ty, &draft.subst, &def.span)?;
                        Planner::push_task(tasks, Task::PipeConstruct(tail))?;
                        Planner::push_task(tasks, Task::BindDef(def, kind))?;
                        Planner::push_task(tasks, Task::Eval(def.body))
                    }
                }
            }
            Op::Reference(_) | Op::Callback(_) => Ok(()),
            _ => Err(self.unsupported(&node.span)),
        }
    }

    fn plan_pipe_invoke(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node_id: Id,
        index: usize,
    ) -> Result<()> {
        let program = self.program;
        let Op::Pipe { start, end, .. } = program.node(node_id).op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let count = (end - start) as usize;
        if index >= count {
            return Err(Failure::InconsistentAnalysis);
        }
        let stage = program
            .pipes()
            .get(start as usize + index)
            .ok_or(Failure::InconsistentAnalysis)?;
        let input = self.kind_of_ty(stage.application.argument.ty, &draft.subst, &stage.span)?;
        let result = self.kind_of_ty(stage.application.result.ty, &draft.subst, &stage.span)?;
        let mut callable_id = stage.stage;
        loop {
            match program.node(callable_id).op {
                Op::Group(next) | Op::Let(_, next) => callable_id = next,
                _ => break,
            }
        }
        let callable = program.node(callable_id);
        let target = match callable.op {
            Op::Reference(instance) => {
                let binding = self.canonical_binding(instance.binding)?;
                let definition = program
                    .definition(binding)
                    .ok_or_else(|| self.unsupported(&stage.span))?;
                if !matches!(definition.kind, DefinitionKind::Function(_)) {
                    return Err(self.unsupported(&stage.span));
                }
                self.intern_named_body_in(
                    binding,
                    &[input],
                    result,
                    draft.context,
                    &stage.span,
                )?
            }
            Op::Callback(callback) => {
                let target = self.intern_literal_body(
                    callable_id,
                    callback,
                    &[input],
                    result,
                    draft.context,
                    &stage.span,
                )?;
                self.storage(size_of::<ClosedCheck>() + 16)?;
                self.budget.push(
                    &mut self.closed_checks,
                    ClosedCheck {
                        target,
                        span: stage.span.clone(),
                    },
                )?;
                target
            }
            _ => return Err(self.unsupported(&stage.span)),
        };
        self.ensure_target_captures(draft, target, &stage.span)?;
        self.budget.call()?;
        self.push_action(
            draft,
            Action::PipeCall {
                stage,
                target,
                input,
                result,
            },
        )?;
        if index + 1 < count {
            Planner::push_task(tasks, Task::PipeStage(node_id, index + 1))?;
        }
        Ok(())
    }
}
