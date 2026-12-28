#[derive(Clone, Copy)]
enum TypeTask {
    Resolve(Ty),
    Option,
    List,
    Pair,
}

impl<'p, 'w> Planner<'p, 'w> {
    fn new(program: &'p Program<'p>, work: &'w mut u32, limits: Limits) -> Self {
        Self {
            program,
            budget: Budget::new(work, limits),
            types: TypeTable::new(),
            patterns: Vec::new(),
            temps: Vec::new(),
            bodies: Vec::new(),
            body_cache: std::collections::HashMap::new(),
            definition_map: std::collections::HashMap::new(),
            contexts: Vec::new(),
            call_args: Vec::new(),
            root_polies: Vec::new(),
            jobs: Vec::new(),
            next_job: 0,
            edges: Vec::new(),
            closed_checks: Vec::new(),
            action_count: 0,
        }
    }

    fn definition(&self, binding: BindingId) -> Option<&'p Definition> {
        let index = *self.definition_map.get(&binding)?;
        self.program.definitions.get(index)
    }

    fn index_definitions(&mut self) -> Result<()> {
        let count = self.program.definitions.len();
        self.budget
            .storage(count.saturating_mul(size_of::<(BindingId, usize)>() + 32))?;
        self.definition_map
            .try_reserve(count)
            .map_err(|_| Failure::Allocation)?;
        for (index, definition) in self.program.definitions.iter().enumerate() {
            self.definition_map.insert(definition.binding, index);
        }
        Ok(())
    }

    fn origin(&self, span: &Span) -> Origin {
        Origin {
            source: self.program.revision,
            span: span.clone(),
        }
    }

    fn unsupported(&self, span: &Span) -> Failure {
        Failure::Unsupported(self.origin(span))
    }

    fn graph_failure(&self, error: Error, span: &Span) -> Failure {
        match error {
            Error::WorkLimit => Failure::WorkLimit,
            Error::Allocation => Failure::Allocation,
            _ => Failure::Unsupported(self.origin(span)),
        }
    }

    fn charge(&mut self, units: usize) -> Result<()> {
        self.budget.charge(units)
    }

    fn storage(&mut self, bytes: usize) -> Result<()> {
        self.budget.storage(bytes)
    }

    fn intern_key_checked(&mut self, key: TypeKey) -> Result<TypeId> {
        let before = self.types.len();
        let id = self
            .types
            .intern_key(key)
            .map_err(|_| Failure::Allocation)?;
        let added = self.types.len() - before;
        if added > 0 {
            self.storage(added.saturating_mul(size_of::<TypeKey>() + 32))?;
        }
        Ok(id)
    }

    fn kind_of_id(&mut self, id: TypeId) -> ValueKind {
        self.types.kind_of_id(id)
    }

    fn type_id(
        &mut self,
        ty: Ty,
        subst: &[(Ty, ValueKind)],
        span: &Span,
    ) -> Result<TypeId> {
        fn push<T>(values: &mut Vec<T>, value: T) -> Result<()> {
            if values.len() == values.capacity() {
                values.try_reserve(1).map_err(|_| Failure::Allocation)?;
            }
            values.push(value);
            Ok(())
        }
        let mut tasks: Vec<TypeTask> = Vec::new();
        push(&mut tasks, TypeTask::Resolve(ty))?;
        let mut results: Vec<TypeId> = Vec::new();
        while let Some(task) = tasks.pop() {
            match task {
                TypeTask::Resolve(ty) => {
                    let (root, shape) = self
                        .program
                        .graph
                        .resolve(ty, self.budget.work)
                        .map_err(|error| self.graph_failure(error, span))?;
                    if let Some((_, kind)) =
                        subst.iter().rev().find(|(declared, _)| *declared == root)
                    {
                        let key = kind.key(&self.types);
                        let id = self.intern_key_checked(key)?;
                        push(&mut results, id)?;
                        continue;
                    }
                    match shape {
                        Shape::Unit => {
                            let id = self.intern_key_checked(TypeKey::Unit)?;
                            push(&mut results, id)?;
                        }
                        Shape::I32 => {
                            let id = self.intern_key_checked(TypeKey::I32)?;
                            push(&mut results, id)?;
                        }
                        Shape::Bool => {
                            let id = self.intern_key_checked(TypeKey::Bool)?;
                            push(&mut results, id)?;
                        }
                        Shape::Byte => {
                            let id = self.intern_key_checked(TypeKey::Byte)?;
                            push(&mut results, id)?;
                        }
                        Shape::String => {
                            let id = self.intern_key_checked(TypeKey::String)?;
                            push(&mut results, id)?;
                        }
                        Shape::Option(inner) => {
                            push(&mut tasks, TypeTask::Option)?;
                            push(&mut tasks, TypeTask::Resolve(inner))?;
                        }
                        Shape::List(inner) => {
                            push(&mut tasks, TypeTask::List)?;
                            push(&mut tasks, TypeTask::Resolve(inner))?;
                        }
                        Shape::Pair(left, right) => {
                            push(&mut tasks, TypeTask::Pair)?;
                            push(&mut tasks, TypeTask::Resolve(right))?;
                            push(&mut tasks, TypeTask::Resolve(left))?;
                        }
                        Shape::Variable | Shape::Map(_) | Shape::Arrow { .. } => {
                            return Err(self.unsupported(span))
                        }
                    }
                }
                TypeTask::Option => {
                    let inner = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                    let key = if self.types.key(inner) == TypeKey::Byte {
                        TypeKey::OptionByte
                    } else {
                        TypeKey::Option(inner)
                    };
                    let id = self.intern_key_checked(key)?;
                    push(&mut results, id)?;
                }
                TypeTask::List => {
                    let inner = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                    let id = self.intern_key_checked(TypeKey::List(inner))?;
                    push(&mut results, id)?;
                }
                TypeTask::Pair => {
                    let right = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                    let left = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                    let id = self.intern_key_checked(TypeKey::Pair(left, right))?;
                    push(&mut results, id)?;
                }
            }
        }
        let id = results.pop().ok_or(Failure::InconsistentAnalysis)?;
        if !results.is_empty() || !tasks.is_empty() {
            return Err(Failure::InconsistentAnalysis);
        }
        Ok(id)
    }

    fn kind_of_ty(&mut self, ty: Ty, subst: &[(Ty, ValueKind)], span: &Span) -> Result<ValueKind> {
        let id = self.type_id(ty, subst, span)?;
        Ok(self.kind_of_id(id))
    }

    fn unify(
        &mut self,
        declared: Ty,
        actual: ValueKind,
        subst: &mut Vec<(Ty, ValueKind)>,
        span: &Span,
    ) -> Result<()> {
        let (root, shape) = self
            .program
            .graph
            .resolve(declared, self.budget.work)
            .map_err(|error| self.graph_failure(error, span))?;
        if let Some((_, kind)) = subst.iter().rev().find(|(entry, _)| *entry == root) {
            if *kind != actual {
                return Err(self.unsupported(span));
            }
            return Ok(());
        }
        match shape {
            Shape::Variable => {
                self.storage(size_of::<(Ty, ValueKind)>() + 16)?;
                subst.try_reserve(1).map_err(|_| Failure::Allocation)?;
                subst.push((root, actual));
                Ok(())
            }
            Shape::Unit if actual == ValueKind::UNIT => Ok(()),
            Shape::I32 if actual == ValueKind::Scalar(Scalar::I32) => Ok(()),
            Shape::Bool if actual == ValueKind::Scalar(Scalar::Bool) => Ok(()),
            Shape::Byte if actual == ValueKind::Byte => Ok(()),
            Shape::String if actual == ValueKind::Scalar(Scalar::Text) => Ok(()),
            Shape::Option(inner) => {
                let actual_inner = match actual.key(&self.types) {
                    TypeKey::OptionByte => ValueKind::Byte,
                    TypeKey::Option(child) => self.kind_of_id(child),
                    _ => return Err(self.unsupported(span)),
                };
                self.unify(inner, actual_inner, subst, span)
            }
            Shape::List(inner) => {
                let TypeKey::List(child) = actual.key(&self.types) else {
                    return Err(self.unsupported(span));
                };
                let actual_inner = self.kind_of_id(child);
                self.unify(inner, actual_inner, subst, span)
            }
            Shape::Pair(left, right) => {
                let TypeKey::Pair(actual_left, actual_right) = actual.key(&self.types) else {
                    return Err(self.unsupported(span));
                };
                let left_kind = self.kind_of_id(actual_left);
                let right_kind = self.kind_of_id(actual_right);
                self.unify(left, left_kind, subst, span)?;
                self.unify(right, right_kind, subst, span)
            }
            _ => Err(self.unsupported(span)),
        }
    }

    fn type_has_variable(
        &mut self,
        ty: Ty,
        subst: &[(Ty, ValueKind)],
        span: &Span,
    ) -> Result<bool> {
        fn push(values: &mut Vec<Ty>, value: Ty) -> Result<()> {
            if values.len() == values.capacity() {
                values.try_reserve(1).map_err(|_| Failure::Allocation)?;
            }
            values.push(value);
            Ok(())
        }
        let mut stack: Vec<Ty> = Vec::new();
        push(&mut stack, ty)?;
        while let Some(ty) = stack.pop() {
            let (root, shape) = self
                .program
                .graph
                .resolve(ty, self.budget.work)
                .map_err(|error| self.graph_failure(error, span))?;
            if subst.iter().rev().any(|(declared, _)| *declared == root) {
                continue;
            }
            match shape {
                Shape::Variable => return Ok(true),
                Shape::Option(inner) | Shape::List(inner) => push(&mut stack, inner)?,
                Shape::Pair(left, right) => {
                    push(&mut stack, left)?;
                    push(&mut stack, right)?;
                }
                _ => {}
            }
        }
        Ok(false)
    }

    fn row_is_empty(&mut self, row: Row, span: &Span) -> Result<bool> {
        match self.program.graph.inspect(row, self.budget.work) {
            Ok(RowExpr::Fixed(mut labels, _)) => Ok(labels.next().is_none()),
            Ok(RowExpr::Unknown) | Ok(RowExpr::Union(..)) => Ok(false),
            Err(error) => Err(self.graph_failure(error, span)),
        }
    }

    fn alloc_temp(&mut self, kind: ValueKind) -> Result<TempId> {
        let id = TempId(self.temps.len() as u32);
        self.budget.push(&mut self.temps, kind)?;
        Ok(id)
    }

    fn push_pattern(&mut self, plan: PatternPlan) -> Result<PatternId> {
        let id = PatternId(self.patterns.len() as u32);
        self.budget.push(&mut self.patterns, plan)?;
        Ok(id)
    }

    fn push_action(&mut self, draft: &mut Draft<'p>, action: Action<'p>) -> Result<()> {
        if self.action_count >= self.budget.limits.operations {
            return Err(Failure::OperationLimit);
        }
        self.action_count += 1;
        self.budget.push(&mut draft.actions, action)
    }

    fn push_task(tasks: &mut Vec<Task<'p>>, task: Task<'p>) -> Result<()> {
        if tasks.len() == tasks.capacity() {
            let count = tasks
                .len()
                .checked_mul(2)
                .ok_or(Failure::Allocation)?
                .max(8);
            tasks
                .try_reserve_exact(count - tasks.len())
                .map_err(|_| Failure::Allocation)?;
        }
        tasks.push(task);
        Ok(())
    }

    fn own_binding(&self, context: u32, binding: BindingId) -> Option<ValueKind> {
        self.contexts[context as usize]
            .bindings
            .iter()
            .find_map(|&(id, kind)| (id == binding).then_some(kind))
    }

    fn lookup_binding(&self, mut context: u32, binding: BindingId) -> Option<ValueKind> {
        loop {
            let ctx = &self.contexts[context as usize];
            if let Some(kind) = ctx
                .bindings
                .iter()
                .find_map(|&(id, kind)| (id == binding).then_some(kind))
            {
                return Some(kind);
            }
            context = ctx.parent?;
        }
    }

    fn bind_context(&mut self, context: u32, binding: BindingId, kind: ValueKind) -> Result<()> {
        if self.own_binding(context, binding).is_some() {
            return Ok(());
        }
        self.storage(size_of::<(BindingId, ValueKind)>() + 16)?;
        self.budget
            .push(&mut self.contexts[context as usize].bindings, (binding, kind))
    }

    fn add_capture(
        &mut self,
        draft: &mut Draft<'p>,
        binding: BindingId,
        kind: ValueKind,
        span: &Span,
    ) -> Result<()> {
        if self.own_binding(draft.context, binding).is_some() {
            return Ok(());
        }
        if self.contexts[draft.context as usize].wrapper {
            return Err(self.unsupported(span));
        }
        self.bind_context(draft.context, binding, kind)?;
        self.storage(size_of::<Capture>() + 16)?;
        self.budget
            .push(&mut draft.captures, Capture { binding, kind })
    }

    fn ensure_target_captures(
        &mut self,
        draft: &mut Draft<'p>,
        target: usize,
        span: &Span,
    ) -> Result<()> {
        let available = if draft.body.is_none() {
            self.contexts[draft.context as usize].bindings.len()
        } else {
            0
        };
        let edge = Edge {
            caller: draft.body,
            target,
            span: span.clone(),
            available,
        };
        self.storage(size_of::<Edge>() + 16)?;
        self.budget.push(&mut self.edges, edge)
    }

    fn resolve_captures(&mut self, wrapper_ctx: u32) -> Result<()> {
        loop {
            let mut changed = false;
            let edge_count = self.edges.len();
            for index in 0..edge_count {
                let caller = self.edges[index].caller;
                let target = self.edges[index].target;
                let available = self.edges[index].available;
                let span = self.edges[index].span.clone();
                let capture_count = self.bodies[target].captures.len();
                for capture_index in 0..capture_count {
                    let capture = self.bodies[target].captures[capture_index];
                    match caller {
                        Some(body) => {
                            let context = self.bodies[body].context;
                            if let Some(existing) = self.own_binding(context, capture.binding) {
                                if existing != capture.kind {
                                    return Err(self.unsupported(&span));
                                }
                            } else {
                                self.bind_context(context, capture.binding, capture.kind)?;
                                self.storage(size_of::<Capture>() + 16)?;
                                self.budget.push(
                                    &mut self.bodies[body].captures,
                                    Capture {
                                        binding: capture.binding,
                                        kind: capture.kind,
                                    },
                                )?;
                                changed = true;
                            }
                        }
                        None => {
                            let position = self.contexts[wrapper_ctx as usize]
                                .bindings
                                .iter()
                                .position(|&(binding, _)| binding == capture.binding);
                            let Some(position) = position else {
                                return Err(self.unsupported(&span));
                            };
                            if position >= available
                                || self.contexts[wrapper_ctx as usize].bindings[position].1
                                    != capture.kind
                            {
                                return Err(self.unsupported(&span));
                            }
                        }
                    }
                }
            }
            if !changed {
                return Ok(());
            }
        }
    }

    fn lookup_poly(&self, mut context: u32, binding: BindingId) -> Option<PolyDef> {
        loop {
            let ctx = &self.contexts[context as usize];
            if let Some(poly) = ctx
                .polies
                .iter()
                .find(|poly| poly.binding == binding)
                .cloned()
            {
                return Some(poly);
            }
            context = match ctx.parent {
                Some(parent) => parent,
                None => break,
            };
        }
        self.root_polies
            .iter()
            .find(|poly| poly.binding == binding)
            .cloned()
    }

    fn canonical_binding(&mut self, mut binding: BindingId) -> Result<BindingId> {
        for _ in 0..64 {
            let kind = self.definition(binding).map(|definition| definition.kind);
            if let Some(DefinitionKind::Alias(target)) = kind {
                self.charge(1)?;
                binding = target;
                continue;
            }
            return Ok(binding);
        }
        Err(Failure::InconsistentAnalysis)
    }

    fn lookup_function_parent(
        &self,
        binding: BindingId,
        context: u32,
    ) -> Option<Option<u32>> {
        let mut current = Some(context);
        while let Some(ctx_id) = current {
            let ctx = &self.contexts[ctx_id as usize];
            if ctx.functions.contains(&binding) {
                return Some(Some(ctx_id));
            }
            current = ctx.parent;
        }
        if let Some(index) = self.definition_map.get(&binding).copied() {
            if index < self.program.roots().len()
                && matches!(self.program.definitions[index].kind, DefinitionKind::Function(_))
            {
                return Some(None);
            }
        }
        None
    }

    fn build(mut self) -> Result<Plan<'p>> {
        self.index_definitions()?;
        let program = self.program;
        let wrapper_ctx = self.contexts.len() as u32;
        self.storage(size_of::<Context>() + 128)?;
        self.contexts
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        self.contexts.push(Context {
            parent: None,
            bindings: Vec::new(),
            polies: Vec::new(),
            functions: Vec::new(),
            subst: Vec::new(),
            wrapper: true,
        });
        let mut wrapper = Draft {
            context: wrapper_ctx,
            body: None,
            subst: Vec::new(),
            actions: Vec::new(),
            captures: Vec::new(),
        };
        let root_count = program.roots().len();
        for index in 0..root_count {
            let def = program.local(Local(index));
            match def.kind {
                DefinitionKind::Function(_) | DefinitionKind::Alias(_) => continue,
                DefinitionKind::Value => {
                    let body = program.node(def.body);
                    if self.type_has_variable(body.judgment.ty, &wrapper.subst, &def.span)? {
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
                            self.budget.push(&mut self.root_polies, poly)?;
                        }
                        continue;
                    }
                    let kind = self.kind_of_ty(body.judgment.ty, &wrapper.subst, &def.span)?;
                    let mut tasks = Vec::new();
                    Planner::push_task(&mut tasks, Task::BindDef(def, kind))?;
                    Planner::push_task(&mut tasks, Task::Eval(def.body))?;
                    self.drain(&mut wrapper, &mut tasks)?;
                }
            }
        }
        let empty_span = program.source.len()..program.source.len();
        let entry_def = program
            .definition(program.entry)
            .ok_or_else(|| self.unsupported(&empty_span))?;
        let DefinitionKind::Function(range) = entry_def.kind else {
            return Err(self.unsupported(&empty_span));
        };
        let entry_params = program.params(range);
        if entry_params.len() != 1 {
            return Err(self.unsupported(&empty_span));
        }
        let entry = self.intern_named_body_in(
            program.entry,
            &[ValueKind::UNIT],
            ValueKind::UNIT,
            wrapper_ctx,
            &empty_span,
        )?;
        let mut cursor = 0;
        while cursor < self.jobs.len() {
            let job = self.jobs[cursor]
                .take()
                .ok_or(Failure::InconsistentAnalysis)?;
            self.next_job = cursor + 1;
            self.plan_body_job(job)?;
            cursor += 1;
        }
        self.resolve_captures(wrapper_ctx)?;
        let closed_count = self.closed_checks.len();
        for index in 0..closed_count {
            let check = &self.closed_checks[index];
            if !self.bodies[check.target].captures.is_empty() {
                return Err(self.unsupported(&check.span));
            }
        }
        let entry_capture_count = self.bodies[entry].captures.len();
        for index in 0..entry_capture_count {
            let capture = self.bodies[entry].captures[index];
            if self.own_binding(wrapper_ctx, capture.binding) != Some(capture.kind) {
                return Err(self.unsupported(&empty_span));
            }
        }
        let mut flags: Vec<bool> = Vec::new();
        flags
            .try_reserve_exact(self.bodies.len())
            .map_err(|_| Failure::Allocation)?;
        flags.resize(self.bodies.len(), false);
        loop {
            let mut next: Vec<bool> = Vec::new();
            next.try_reserve_exact(flags.len())
                .map_err(|_| Failure::Allocation)?;
            for (index, body) in self.bodies.iter().enumerate() {
                let mut fallible = flags[index];
                for action in &body.actions {
                    let action_fallible = match action {
                        Action::Byte(
                            ByteAction::ReadOrFail(_)
                            | ByteAction::WriteOrFail(_)
                            | ByteAction::WriteStringOrFail(_),
                        ) => true,
                        Action::Call { target, .. }
                        | Action::PipeCall { target, .. }
                        | Action::OptionFold { target, .. }
                        | Action::ListMap { target, .. }
                        | Action::ListFold { target, .. } => {
                            flags.get(*target).copied().unwrap_or(false)
                        }
                        _ => false,
                    };
                    fallible |= action_fallible;
                }
                next.push(fallible);
            }
            if next == flags {
                break;
            }
            flags = next;
        }
        for (body, fallible) in self.bodies.iter_mut().zip(flags.iter().copied()) {
            body.fallible = fallible;
        }
        let action_fallible = |action: &Action<'p>, flags: &[bool]| match action {
            Action::Byte(
                ByteAction::ReadOrFail(_)
                | ByteAction::WriteOrFail(_)
                | ByteAction::WriteStringOrFail(_),
            ) => true,
            Action::Call { target, .. }
            | Action::PipeCall { target, .. }
            | Action::OptionFold { target, .. }
            | Action::ListMap { target, .. }
            | Action::ListFold { target, .. } => flags.get(*target).copied().unwrap_or(false),
            _ => false,
        };
        let entry_fallible = flags.get(entry).copied().unwrap_or(false);
        let init_fallible = wrapper
            .actions
            .iter()
            .any(|action| action_fallible(action, &flags));
        let wrapper_fallible = init_fallible || entry_fallible;
        let needs_failure = flags.iter().any(|flag| *flag) || wrapper_fallible;
        let usage = std::mem::take(&mut self.budget.usage);
        Ok(Plan {
            types: self.types,
            patterns: self.patterns,
            temps: self.temps,
            call_args: self.call_args,
            init: wrapper.actions,
            entry,
            bodies: self.bodies,
            usage,
            needs_failure,
        })
    }

    fn intern_named_body_in(
        &mut self,
        binding: BindingId,
        actual_params: &[ValueKind],
        actual_result: ValueKind,
        context: u32,
        span: &Span,
    ) -> Result<usize> {
        let program = self.program;
        let def = self
            .definition(binding)
            .ok_or_else(|| self.unsupported(span))?;
        let DefinitionKind::Function(range) = def.kind else {
            return Err(self.unsupported(span));
        };
        let facts = program.params(range);
        if facts.len() != actual_params.len() {
            return Err(self.unsupported(span));
        }
        let parent = self
            .lookup_function_parent(binding, context)
            .ok_or_else(|| self.unsupported(span))?;
        let declared_result = program.node(def.body).judgment.ty;
        let mut params: Vec<ParamSpec> = Vec::new();
        params
            .try_reserve_exact(facts.len())
            .map_err(|_| Failure::Allocation)?;
        for (fact, actual) in facts.iter().zip(actual_params.iter().copied()) {
            params.push(ParamSpec {
                binding: fact.binding,
                declared: fact.ty,
                actual,
            });
        }
        self.intern_body(
            BodyOrigin::Declaration(binding),
            params,
            declared_result,
            actual_result,
            def.body,
            parent,
            span,
        )
    }

    fn intern_literal_body(
        &mut self,
        origin_node: Id,
        callback_index: u32,
        actual_params: &[ValueKind],
        actual_result: ValueKind,
        context: u32,
        span: &Span,
    ) -> Result<usize> {
        let program = self.program;
        let callback = program.callback(callback_index);
        let facts = program.params(callback.params);
        if facts.len() != actual_params.len() {
            return Err(self.unsupported(span));
        }
        let declared_result = program.node(callback.body).judgment.ty;
        let mut params: Vec<ParamSpec> = Vec::new();
        params
            .try_reserve_exact(facts.len())
            .map_err(|_| Failure::Allocation)?;
        for (fact, actual) in facts.iter().zip(actual_params.iter().copied()) {
            params.push(ParamSpec {
                binding: fact.binding,
                declared: fact.ty,
                actual,
            });
        }
        let body = callback.body;
        let origin = BodyOrigin::Literal(origin_node.0 as u32);
        self.intern_body(
            origin,
            params,
            declared_result,
            actual_result,
            body,
            Some(context),
            span,
        )
    }

    fn intern_poly_body(
        &mut self,
        poly: PolyDef,
        actual_result: ValueKind,
        defining_context: Option<u32>,
        span: &Span,
    ) -> Result<usize> {
        self.intern_body(
            BodyOrigin::Value(poly.binding),
            Vec::new(),
            poly.declared_ty,
            actual_result,
            poly.body,
            defining_context,
            span,
        )
    }

    fn intern_body(
        &mut self,
        origin: BodyOrigin,
        params: Vec<ParamSpec>,
        declared_result: Ty,
        actual_result: ValueKind,
        body: Id,
        lexical_parent: Option<u32>,
        span: &Span,
    ) -> Result<usize> {
        let mut actual_params: Vec<ValueKind> = Vec::new();
        actual_params
            .try_reserve_exact(params.len())
            .map_err(|_| Failure::Allocation)?;
        for param in &params {
            actual_params.push(param.actual);
        }
        let key = Key {
            origin,
            params: actual_params,
            result: actual_result,
            lexical_parent,
        };
        if let Some(index) = self.body_cache.get(&key).copied() {
            return Ok(index);
        }
        if self.bodies.len() >= self.budget.limits.bodies {
            return Err(Failure::BodyLimit);
        }
        let queued = self.jobs.len() - self.next_job;
        self.budget.pending(queued, 0)?;
        let index = self.bodies.len();
        let mut param_plan: Vec<Param> = Vec::new();
        param_plan
            .try_reserve_exact(params.len())
            .map_err(|_| Failure::Allocation)?;
        for param in &params {
            param_plan.push(Param {
                binding: param.binding,
                kind: param.actual,
            });
        }
        self.storage(size_of::<Body<'p>>() + 64)?;
        self.budget.push(
            &mut self.bodies,
            Body {
                params: param_plan,
                captures: Vec::new(),
                result: actual_result,
                actions: Vec::new(),
                fallible: false,
                context: 0,
            },
        )?;
        self.budget.charge(1)?;
        self.storage(size_of::<(Key, usize)>() + 32)?;
        self.body_cache
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        self.body_cache.insert(key, index);
        self.storage(
            size_of::<Job>()
                .saturating_add(params.len().saturating_mul(size_of::<ParamSpec>()))
                .saturating_add(32),
        )?;
        self.budget.push(
            &mut self.jobs,
            Some(Job {
                index,
                params,
                declared_result,
                actual_result,
                body,
                lexical_parent,
                span: span.clone(),
            }),
        )?;
        Ok(index)
    }

    fn plan_body_job(&mut self, job: Job) -> Result<()> {
        let index = job.index;
        let mut subst: Vec<(Ty, ValueKind)> = Vec::new();
        if let Some(parent) = job.lexical_parent {
            let len = self.contexts[parent as usize].subst.len();
            self.storage(len.saturating_mul(size_of::<(Ty, ValueKind)>() + 16))?;
            let inherited = &self.contexts[parent as usize].subst;
            subst
                .try_reserve_exact(len)
                .map_err(|_| Failure::Allocation)?;
            subst.extend_from_slice(inherited);
        }
        for param in &job.params {
            self.unify(param.declared, param.actual, &mut subst, &job.span)?;
        }
        self.unify(job.declared_result, job.actual_result, &mut subst, &job.span)?;
        let context = self.contexts.len() as u32;
        self.storage(
            size_of::<Context>()
                + subst
                    .len()
                    .saturating_mul(size_of::<(Ty, ValueKind)>() + 16)
                + 64,
        )?;
        self.contexts
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        let mut context_subst: Vec<(Ty, ValueKind)> = Vec::new();
        context_subst
            .try_reserve_exact(subst.len())
            .map_err(|_| Failure::Allocation)?;
        context_subst.extend_from_slice(&subst);
        self.contexts.push(Context {
            parent: job.lexical_parent,
            bindings: Vec::new(),
            polies: Vec::new(),
            functions: Vec::new(),
            subst: context_subst,
            wrapper: false,
        });
        self.bodies[index].context = context;
        for param in &job.params {
            if let Some(binding) = param.binding {
                self.bind_context(context, binding, param.actual)?;
            }
        }
        let mut draft = Draft {
            context,
            body: Some(index),
            subst,
            actions: Vec::new(),
            captures: Vec::new(),
        };
        let mut tasks = Vec::new();
        Planner::push_task(&mut tasks, Task::Eval(job.body))?;
        self.drain(&mut draft, &mut tasks)?;
        let body_node = self.program.node(job.body);
        let body_span = body_node.span.clone();
        let body_ty = body_node.judgment.ty;
        let result_kind = self.kind_of_ty(body_ty, &draft.subst, &body_span)?;
        if result_kind != job.actual_result {
            return Err(self.unsupported(&body_span));
        }
        let body = &mut self.bodies[index];
        body.captures = draft.captures;
        body.actions = draft.actions;
        Ok(())
    }

    fn drain(&mut self, draft: &mut Draft<'p>, tasks: &mut Vec<Task<'p>>) -> Result<()> {
        while let Some(task) = tasks.pop() {
            self.charge(1)?;
            match task {
                Task::Eval(id) => self.plan_eval(draft, tasks, id)?,
                Task::Emit(action) => self.push_action(draft, action)?,
                Task::Apply(node, callable, args) => {
                    self.finish_apply(draft, node, callable, args)?
                }
                Task::BindDef(def, kind) => {
                    self.push_action(draft, Action::Bind(def, kind))?;
                    if !def.discard {
                        self.bind_context(draft.context, def.binding, kind)?;
                    }
                }
                Task::Step(steps) => self.plan_step(draft, tasks, steps)?,
                Task::Combine(step) => self.push_action(draft, Action::Arithmetic(step))?,
                Task::PipeStage(node, index) => self.plan_pipe_stage(draft, tasks, node, index)?,
                Task::PipeConstruct(id) => self.plan_pipe_construct(draft, tasks, id)?,
                Task::PipeInvoke(node, index) => {
                    self.plan_pipe_invoke(draft, tasks, node, index)?
                }
            }
        }
        Ok(())
    }
}
