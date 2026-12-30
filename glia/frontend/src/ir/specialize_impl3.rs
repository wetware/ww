#[derive(Clone, Copy)]
enum Callable {
    Named(Symbol),
    Published(Id),
    Selected(Id),
    Literal { node: Id, callback: u32 },
}

impl<'p, 'w> Planner<'p, 'w> {
    // Existing pure polymorphic None and [] specializations are closed
    // calls. A synthetic capture would make a closed List callback invalid.
    // Follow containers too: a pair of variants can carry shared subtrees.
    fn contains_algebraic_value(&mut self, kind: ValueKind) -> Result<bool> {
        let ValueKind::Managed(root) = kind else { return Ok(false) };
        let mut pending = Vec::new();
        self.budget.enqueue(&mut pending, root)?;
        while let Some(id) = pending.pop() {
            match self.types.key(id) {
                TypeKey::Nominal(_) | TypeKey::Tuple(_) => return Ok(true),
                TypeKey::List(child) | TypeKey::Option(child) => {
                    self.budget.enqueue(&mut pending, child)?;
                }
                TypeKey::Pair(left, right) => {
                    self.budget.enqueue(&mut pending, right)?;
                    self.budget.enqueue(&mut pending, left)?;
                }
                _ => {}
            }
        }
        Ok(false)
    }

    fn plan_reference(
        &mut self,
        draft: &mut Draft<'p>,
        node: &'p Node<'p>,
        instance: &'p crate::types::Instance,
        _id: Id,
    ) -> Result<()> {
        let binding = self.canonical_binding(instance.binding)?;
        let program = self.root.unit(binding.owner);
        let span = node.span.clone();
        if let Some(kind) = self.lookup_binding(draft.context, binding)? {
            if self.own_binding(draft.context, binding).is_none() {
                self.add_capture(draft, binding, kind, &span)?;
            }
            return self.push_action(draft, Action::Reference { binding, kind });
        }
        if let Some((poly, parent)) = self.lookup_poly(draft.context, binding)? {
            let actual = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
            let site = poly.site;
            let target = self.intern_poly_body(poly, actual, parent, &span)?;
            if self.contains_algebraic_value(actual)? {
                let slot = Self::specialized_slot(target)?;
                if self.own_binding(site.context, slot).is_none() {
                    let available = self.contexts[site.context as usize].bindings.len();
                    self.bind_context(site.context, slot, actual)?;
                    self.capture_edge(site.caller, available, target, &span)?;
                    self.budget.call()?;
                    self.action_count = self.action_count.checked_add(2)
                        .filter(|&n| n <= self.budget.limits.operations)
                        .ok_or(Failure::OperationLimit)?;
                    self.budget.push(&mut self.specializations, (site, target))?;
                }
                self.add_capture(draft, slot, actual, &span)?;
                return self.push_action(draft, Action::Reference { binding: slot, kind: actual });
            }
            self.ensure_target_captures(draft, target, &span)?;
            self.budget.call()?;
            return self.push_action(
                draft,
                Action::Call {
                    target,
                    args: CallArgs::Empty,
                    tail: false,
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

    fn resolve_callable(&mut self, callee: Id, context: u32, span: &Span) -> Result<Callable> {
        let program = self.program;
        let mut current = callee;
        loop {
            match program.node(current).op {
                Op::Group(child) => current = child,
                Op::Session(..) => return Ok(Callable::Published(current)),
                Op::If { .. } | Op::StoredFunction(_) if self.root.entry.is_none() => {
                    return Ok(Callable::Selected(current));
                }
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
                    if self.callback_parameter(context, binding)?.is_some() {
                        return Ok(Callable::Named(binding));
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
        in_tail: bool,
    ) -> Result<()> {
        let Op::Match { subject, arms_start, arms_len } = node.op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let program = self.program;
        let span = node.span.clone();
        let subject_kind =
            self.kind_of_ty(program.node(subject).judgment.ty, &draft.subst, &span)?;
        let result_kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
        let subject_temp = self.alloc_temp(subject_kind)?;
        let mut arms: Vec<(u32, PatternId, Id)> = Vec::new();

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
            self.budget.push(&mut arms, (index as u32, pattern, arm.body))?;
        }
        self.schedule(
            tasks,
            Task::Emit(Action::MatchEnd {
                node,
                result: result_kind,
            }),
        )?;
        for (index, pattern, body) in arms.into_iter().rev() {
            self.schedule(
                tasks,
                Task::Emit(Action::MatchArmEnd {
                    node,
                    arm: index,
                    result: result_kind,
                }),
            )?;
            self.schedule(tasks, Task::Eval(body, in_tail))?;
            self.schedule(
                tasks,
                Task::Emit(Action::MatchArmStart {
                    node,
                    arm: index,
                    pattern,
                    subject: subject_kind,
                }),
            )?;
        }
        self.schedule(
            tasks,
            Task::Emit(Action::MatchStart {
                node,
                subject: subject_temp,
                result: result_kind,
            }),
        )?;
        self.schedule(tasks, Task::Emit(Action::TempStore(subject_temp)))?;
        self.schedule(tasks, Task::Eval(subject, false))
    }

    fn plan_destructure(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        in_tail: bool,
    ) -> Result<()> {
        let Op::Destructure { pattern, value, body } = node.op else {
            return Err(Failure::InconsistentAnalysis);
        };
        let span = &node.span;
        let program = self.program;
        let value_kind =
            self.kind_of_ty(program.node(value).judgment.ty, &draft.subst, span)?;
        let pattern_id = self.build_pattern_plan(pattern, &draft.subst, draft.context)?;
        if self.patterns[pattern_id.0 as usize].value != value_kind {
            return Err(self.unsupported(&program.pattern(pattern).span));
        }
        if !self.irrefutable(pattern_id)? {
            return Err(self.unsupported(&program.pattern(pattern).span));
        }
        let subject = self.alloc_temp(value_kind)?;
        self.schedule(tasks, Task::Eval(body, in_tail))?;
        self.schedule(
            tasks,
            Task::Emit(Action::PatternBind {
                node,
                pattern: pattern_id,
                subject,
                kind: value_kind,
            }),
        )?;
        self.schedule(tasks, Task::Emit(Action::TempStore(subject)))?;
        self.schedule(tasks, Task::Eval(value, false))
    }

    fn irrefutable(&mut self, pattern: PatternId) -> Result<bool> {
        let mut pending: Vec<PatternId> = Vec::new();
        self.budget.enqueue(&mut pending, pattern)?;
        while let Some(pattern) = pending.pop() {
            self.charge(1)?;
            let plan = self
                .patterns
                .get(pattern.0 as usize)
                .ok_or(Failure::InconsistentAnalysis)?;
            match plan.kind {
                PatternPlanKind::Bind { .. } => {}
                PatternPlanKind::Pair(left, right) => {
                    self.budget.enqueue(&mut pending, right)?;
                    self.budget.enqueue(&mut pending, left)?;
                }
                PatternPlanKind::Tuple { start, len } => {
                    for &child in &self.pattern_fields[start as usize..][..len as usize] {
                        self.budget.enqueue(&mut pending, child)?;
                    }
                }
                // The checker admits constructor destructuring only for a
                // single-constructor family. Nested tests still need checking.
                PatternPlanKind::Constructor(_, child) => {
                    if let Some(child) = child {
                        self.budget.enqueue(&mut pending, child)?;
                    }
                }
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    fn build_pattern_plan(
        &mut self,
        pattern: u32,
        subst: &[(Ty, ValueKind)],
        context: u32,
    ) -> Result<PatternId> {
        #[derive(Clone, Copy)]
        enum PatternTask {
            Visit(u32),
            Finish(u32, ValueKind),
        }
        let program = self.program;
        let mut tasks: Vec<PatternTask> = Vec::new();
        let mut results: Vec<PatternId> = Vec::new();
        self.budget.enqueue(&mut tasks, PatternTask::Visit(pattern))?;
        while let Some(task) = tasks.pop() {
            self.charge(1)?;
            match task {
                PatternTask::Visit(pattern) => {
                    let ir = program.pattern(pattern).clone();
                    let value = self.kind_of_ty(ir.ty, subst, &ir.span)?;
                    let leaf = match ir.kind {
                        super::PatternKindIr::Tuple { start, len } => {
                            self.budget.enqueue(&mut tasks, PatternTask::Finish(pattern, value))?;
                            for &child in program.algebraic.patterns[start as usize..][..len as usize].iter().rev() {
                                self.budget.enqueue(&mut tasks, PatternTask::Visit(child))?;
                            }
                            None
                        }
                        super::PatternKindIr::Constructor { site, payload } => {
                            let id = self.checked_constructor(site, value)?;
                            if let Some(child) = payload {
                                self.budget.enqueue(&mut tasks, PatternTask::Finish(pattern, value))?;
                                self.budget.enqueue(&mut tasks, PatternTask::Visit(child))?;
                                None
                            } else {
                                Some(PatternPlanKind::Constructor(id, None))
                            }
                        }
                        super::PatternKindIr::Bind { named } => {
                            if named && self.root.entry.is_some() {
                                if let Some(binding) = ir.binding {
                                    self.bind_context(context, program.symbol(binding), value)?;
                                }
                            }
                            Some(PatternPlanKind::Bind { named })
                        }
                        super::PatternKindIr::Bool(expected) => {
                            self.verify_kind(ir.ty, ValueKind::Scalar(Scalar::Bool), subst, &ir.span)?;
                            Some(PatternPlanKind::Bool(expected))
                        }
                        super::PatternKindIr::None => {
                            match value {
                                ValueKind::OptionByte => {}
                                ValueKind::Managed(type_id)
                                    if matches!(self.types.key(type_id), TypeKey::Option(_)) => {}
                                _ => return Err(self.unsupported(&ir.span)),
                            }
                            Some(PatternPlanKind::None)
                        }
                        super::PatternKindIr::EmptyList => {
                            if !matches!(
                                value,
                                ValueKind::Managed(type_id)
                                    if matches!(self.types.key(type_id), TypeKey::List(_))
                            ) {
                                return Err(self.unsupported(&ir.span));
                            }
                            Some(PatternPlanKind::EmptyList)
                        }
                        super::PatternKindIr::Some(child) => {
                            self.budget.enqueue(&mut tasks, PatternTask::Finish(pattern, value))?;
                            self.budget.enqueue(&mut tasks, PatternTask::Visit(child))?;
                            None
                        }
                        super::PatternKindIr::Pair(left, right) => {
                            self.budget.enqueue(&mut tasks, PatternTask::Finish(pattern, value))?;
                            self.budget.enqueue(&mut tasks, PatternTask::Visit(right))?;
                            self.budget.enqueue(&mut tasks, PatternTask::Visit(left))?;
                            None
                        }
                        super::PatternKindIr::Cons(head, tail) => {
                            self.budget.enqueue(&mut tasks, PatternTask::Finish(pattern, value))?;
                            self.budget.enqueue(&mut tasks, PatternTask::Visit(tail))?;
                            self.budget.enqueue(&mut tasks, PatternTask::Visit(head))?;
                            None
                        }
                    };
                    if let Some(kind) = leaf {
                        let plan = PatternPlan {
                            source: pattern,
                            kind,
                            value,
                            binding: ir.binding.map(|id| program.symbol(id)),
                        };
                        let id = self.push_pattern(plan)?;
                        self.budget.push(&mut results, id)?;
                    }
                }
                PatternTask::Finish(pattern, value) => {
                    let ir = program.pattern(pattern).clone();
                    let kind = match ir.kind {
                        super::PatternKindIr::Constructor { site, payload: Some(_) } => {
                            let id = self.checked_constructor(site, value)?;
                            let child = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                            PatternPlanKind::Constructor(id, Some(child))
                        }
                        super::PatternKindIr::Tuple { len, .. } => {
                            let TypeKey::Tuple(seq) = value.key(&self.types) else {
                                return Err(Failure::InconsistentAnalysis);
                            };
                            let ids = self.types.sequence(seq);
                            if ids.len() != len as usize {
                                return Err(Failure::InconsistentAnalysis);
                            }
                            let start = u32::try_from(self.pattern_fields.len()).map_err(|_| Failure::StorageLimit)?;
                            let first = results.len().checked_sub(ids.len()).ok_or(Failure::InconsistentAnalysis)?;
                            for (child, &id) in results.drain(first..).zip(ids) {
                                if self.patterns[child.0 as usize].value != self.types.kind_of_id(id) {
                                    return Err(Failure::InconsistentAnalysis);
                                }
                                self.budget.push(&mut self.pattern_fields, child)?;
                            }
                            PatternPlanKind::Tuple { start, len }
                        }
                        super::PatternKindIr::Some(_) => {
                            let child_id = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                            let expected = match value {
                                ValueKind::OptionByte => ValueKind::Byte,
                                ValueKind::Managed(type_id) => match self.types.key(type_id) {
                                    TypeKey::Option(inner) => self.types.kind_of_id(inner),
                                    _ => return Err(self.unsupported(&ir.span)),
                                },
                                _ => return Err(self.unsupported(&ir.span)),
                            };
                            if self
                                .patterns
                                .get(child_id.0 as usize)
                                .ok_or(Failure::InconsistentAnalysis)?
                                .value
                                != expected
                            {
                                return Err(self.unsupported(&ir.span));
                            }
                            PatternPlanKind::Some(child_id)
                        }
                        super::PatternKindIr::Pair(..) => {
                            let right_id = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                            let left_id = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                            let ValueKind::Managed(type_id) = value else {
                                return Err(self.unsupported(&ir.span));
                            };
                            let TypeKey::Pair(left_key, right_key) = self.types.key(type_id) else {
                                return Err(self.unsupported(&ir.span));
                            };
                            let left_expected = self.types.kind_of_id(left_key);
                            let right_expected = self.types.kind_of_id(right_key);
                            if self
                                .patterns
                                .get(left_id.0 as usize)
                                .ok_or(Failure::InconsistentAnalysis)?
                                .value
                                != left_expected
                                || self
                                    .patterns
                                    .get(right_id.0 as usize)
                                    .ok_or(Failure::InconsistentAnalysis)?
                                    .value
                                    != right_expected
                            {
                                return Err(self.unsupported(&ir.span));
                            }
                            PatternPlanKind::Pair(left_id, right_id)
                        }
                        super::PatternKindIr::Cons(..) => {
                            let tail_id = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                            let head_id = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                            let ValueKind::Managed(type_id) = value else {
                                return Err(self.unsupported(&ir.span));
                            };
                            let TypeKey::List(elem_key) = self.types.key(type_id) else {
                                return Err(self.unsupported(&ir.span));
                            };
                            let elem_kind = self.types.kind_of_id(elem_key);
                            if self
                                .patterns
                                .get(head_id.0 as usize)
                                .ok_or(Failure::InconsistentAnalysis)?
                                .value
                                != elem_kind
                                || self
                                    .patterns
                                    .get(tail_id.0 as usize)
                                    .ok_or(Failure::InconsistentAnalysis)?
                                    .value
                                    != value
                            {
                                return Err(self.unsupported(&ir.span));
                            }
                            PatternPlanKind::Cons(head_id, tail_id)
                        }
                        _ => return Err(Failure::InconsistentAnalysis),
                    };
                    let plan = PatternPlan {
                            source: pattern,
                        kind,
                        value,
                        binding: ir.binding.map(|id| program.symbol(id)),
                    };
                    let id = self.push_pattern(plan)?;
                    self.budget.push(&mut results, id)?;
                }
            }
        }
        let root = results.pop().ok_or(Failure::InconsistentAnalysis)?;
        if !tasks.is_empty() || !results.is_empty() {
            return Err(Failure::InconsistentAnalysis);
        }
        Ok(root)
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
                let TypeKey::List(elem_key) = self.types.key(input_id) else {
                    return Err(self.unsupported(&span));
                };
                let elem_kind = self.types.kind_of_id(elem_key);
                let result_kind = self.kind_of_ty(node.judgment.ty, &draft.subst, &span)?;
                let ValueKind::Managed(result_id) = result_kind else {
                    return Err(self.unsupported(&span));
                };
                let TypeKey::List(out_key) = self.types.key(result_id) else {
                    return Err(self.unsupported(&span));
                };
                let out_elem = self.types.kind_of_id(out_key);
                let elem_params = [Argument::Value(elem_kind)];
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
                self.schedule(
                    tasks,
                    Task::Emit(Action::ListMap {
                        target,
                        cur,
                        rev,
                        out,
                        call: call_temp,
                        input: input_kind,
                        result: result_kind,
                    }),
                )?;
                self.schedule(tasks, Task::Emit(Action::TempStore(cur)))?;
                self.schedule(tasks, Task::Eval(list_arg, false))?;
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
                let TypeKey::List(elem_key) = self.types.key(input_id) else {
                    return Err(self.unsupported(&span));
                };
                let elem_kind = self.types.kind_of_id(elem_key);
                let fold_params = [Argument::Value(acc_kind), Argument::Value(elem_kind)];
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
                self.schedule(
                    tasks,
                    Task::Emit(Action::ListFold {
                        target,
                        acc,
                        cur,
                        call: call_temp,
                        result: result_kind,
                    }),
                )?;
                self.schedule(tasks, Task::Emit(Action::TempStore(cur)))?;
                self.schedule(tasks, Task::Eval(list_arg, false))?;
                self.schedule(tasks, Task::Emit(Action::TempStore(acc)))?;
                self.schedule(tasks, Task::Eval(seed_arg, false))?;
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
            self.schedule(tasks, Task::Step(rest))?;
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
                self.schedule(tasks, Task::Emit(Action::BeginRhs(step)))?;
                self.schedule(tasks, Task::Combine(step))?;
                self.schedule(tasks, Task::Eval(rhs, false))
            }
            _ => Err(Failure::InconsistentAnalysis),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_pipe(
        &mut self,
        _draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: &'p Node<'p>,
        node_id: Id,
        first: Id,
        start: u32,
        end: u32,
        in_tail: bool,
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
        self.schedule(tasks, Task::PipeStage(node_id, 0, in_tail))?;
        self.schedule(tasks, Task::Eval(first, false))
    }

    fn plan_pipe_stage(
        &mut self,
        draft: &mut Draft<'p>,
        tasks: &mut Vec<Task<'p>>,
        node: Id,
        index: usize,
        in_tail: bool,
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
        self.push_action(draft, Action::PipeSuspend { input })?;
        self.schedule(tasks, Task::PipeInvoke(node, index, in_tail))?;
        self.schedule(tasks, Task::PipeConstruct(stage.stage))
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
            Op::Group(child) => self.schedule(tasks, Task::PipeConstruct(child)),
            Op::Let(local, tail) => {
                let def = program.local(local);
                match def.kind {
                    DefinitionKind::Function(_) => {
                        self.bind_local_functions(draft.context, local)?;
                        self.schedule(tasks, Task::PipeConstruct(tail))
                    }
                    DefinitionKind::Alias(_) => {
                        self.schedule(tasks, Task::PipeConstruct(tail))
                    }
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
                            return self.schedule(tasks, Task::PipeConstruct(tail));
                        }
                        let kind = self.kind_of_ty(body.judgment.ty, &draft.subst, &def.span)?;
                        self.schedule(tasks, Task::PipeConstruct(tail))?;
                        self.schedule(tasks, Task::BindDef(def, kind))?;
                        self.schedule(tasks, Task::Eval(def.body, false))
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
        in_tail: bool,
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
        while let Op::Group(next) | Op::Let(_, next) = program.node(callable_id).op {
            callable_id = next;
        }
        let callable = program.node(callable_id);
        let target = match callable.op {
            Op::Reference(instance) => {
                let binding = self.canonical_binding(instance.binding)?;
                self.intern_named_body_in(
                    binding,
                    &[Argument::Value(input)],
                    result,
                    draft.context,
                    &stage.span,
                )?
            }
            Op::Callback(callback) => {
                let target = self.intern_literal_body(
                    callable_id,
                    callback,
                    &[Argument::Value(input)],
                    result,
                    Some(draft.context),
                    &stage.span,
                )?;
                self.require_closed(target, &stage.span)?;
                target
            }
            _ => return Err(self.unsupported(&stage.span)),
        };
        self.ensure_target_captures(draft, target, &stage.span)?;
        self.budget.call()?;
        self.push_action(
            draft,
            Action::PipeCall {
                target,
                tail: in_tail && index + 1 == count,
                input,
                result,
            },
        )?;
        if index + 1 < count {
            self.schedule(tasks, Task::PipeStage(node_id, index + 1, in_tail))?;
        }
        Ok(())
    }
}
