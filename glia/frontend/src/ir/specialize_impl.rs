#[derive(Clone, Copy)]
enum TypeTask {
    Resolve(Ty),
    Option,
    List,
    Pair,
    Application(Ty),
}

impl<'p, 'w> Planner<'p, 'w> {
    fn new(program: &'p Program<'p>, work: &'w mut u32, limits: Limits) -> Self {
        Self {
            program,
            root: program,
            budget: Budget::new(work, limits),
            types: TypeTable::new(),
            patterns: Vec::new(),
            pattern_fields: Vec::new(),
            temps: Vec::new(),
            bodies: Vec::new(),
            body_cache: std::collections::HashMap::new(),
            callbacks: std::collections::HashMap::new(),
            definition_map: std::collections::HashMap::new(),
            contexts: Vec::new(),
            call_args: Vec::new(),
            root_polies: Vec::new(),
            specializations: Vec::new(),
            value_order: 0,
            jobs: Vec::new(),
            next_job: 0,
            edges: Vec::new(),
            closed_checks: Vec::new(),
            tasks: Vec::new(),
            active_tasks: 0,
            unify_pending: Vec::new(),
            type_tasks: Vec::new(),
            type_results: Vec::new(),
            type_vars: Vec::new(),
            action_count: 0,
        }
    }

    fn definition(&self, binding: Symbol) -> Option<&'p Definition> {
        let index = *self.definition_map.get(&binding)?;
        self.root.unit(binding.owner).definitions.get(index)
    }

    fn index_definitions(&mut self) -> Result<()> {
        let count = self.program.definitions.len();
        self.charge(count)?;
        self.budget
            .storage(count.saturating_mul(size_of::<(Symbol, usize)>() + 32))?;
        self.definition_map
            .try_reserve(count)
            .map_err(|_| Failure::Allocation)?;
        for (index, definition) in self.program.definitions.iter().enumerate() {
            self.definition_map
                .insert(self.program.symbol(definition.binding), index);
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
        // A phrase retains the compact keys, never a hash index with
        // allocator-dependent capacity. Charge each lookup and vector growth.
        if self.root.entry.is_none() {
            for (i, &existing) in self.types.keys.iter().enumerate() {
                self.budget.charge(1)?;
                if existing == key { return Ok(TypeId(i as u32)); }
            }
            let id = TypeId(self.types.len() as u32);
            self.budget.push(&mut self.types.keys, key)?;
            return Ok(id);
        }
        if let Some(id) = self.types.get_key(key) { return Ok(id); }
        self.storage(size_of::<TypeKey>() + 32)?;
        self.types.intern_key(key).map_err(|_| Failure::Allocation)
    }

    fn intern_sequence_checked(
        &mut self,
        owner: Option<crate::types::DeclarationId>,
        sequence: &[TypeId],
    ) -> Result<super::value::SequenceId> {
        for (i, (declaration, args)) in self.types.sequences.iter().enumerate() {
            self.budget.charge(1)?;
            if *declaration == owner && args.len() == sequence.len() {
                self.budget.charge(sequence.len())?;
                if args == sequence { return Ok(super::value::SequenceId(i as u32)); }
            }
        }
        let id = super::value::SequenceId(self.types.sequences.len() as u32);
        let mut args = Vec::new();
        for &arg in sequence { self.budget.push(&mut args, arg)?; }
        self.budget.push(&mut self.types.sequences, (owner, args))?;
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
        let mut tasks = std::mem::take(&mut self.type_tasks);
        let mut results = std::mem::take(&mut self.type_results);
        tasks.clear();
        results.clear();
        let result = (|| -> Result<TypeId> {
            self.budget.enqueue(&mut tasks, TypeTask::Resolve(ty))?;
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
                            self.budget.push(&mut results, id)?;
                            continue;
                        }
                        match shape {
                            Shape::Unit => {
                                let id = self.intern_key_checked(TypeKey::Unit)?;
                                self.budget.push(&mut results, id)?;
                            }
                            Shape::I32 => {
                                let id = self.intern_key_checked(TypeKey::I32)?;
                                self.budget.push(&mut results, id)?;
                            }
                            Shape::Bool => {
                                let id = self.intern_key_checked(TypeKey::Bool)?;
                                self.budget.push(&mut results, id)?;
                            }
                            Shape::Byte => {
                                let id = self.intern_key_checked(TypeKey::Byte)?;
                                self.budget.push(&mut results, id)?;
                            }
                            Shape::String => {
                                let id = self.intern_key_checked(TypeKey::String)?;
                                self.budget.push(&mut results, id)?;
                            }
                            Shape::Bytes => {
                                let id = self.intern_key_checked(TypeKey::Bytes)?;
                                self.budget.push(&mut results, id)?;
                            }
                            Shape::Option(inner) => {
                                self.budget.enqueue(&mut tasks, TypeTask::Option)?;
                                self.budget.enqueue(&mut tasks, TypeTask::Resolve(inner))?;
                            }
                            Shape::List(inner) => {
                                self.budget.enqueue(&mut tasks, TypeTask::List)?;
                                self.budget.enqueue(&mut tasks, TypeTask::Resolve(inner))?;
                            }
                            Shape::Pair(left, right) => {
                                self.budget.enqueue(&mut tasks, TypeTask::Pair)?;
                                self.budget.enqueue(&mut tasks, TypeTask::Resolve(right))?;
                                self.budget.enqueue(&mut tasks, TypeTask::Resolve(left))?;
                            }
                            Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
                                let args = self.program.graph.arguments(arguments)
                                    .ok_or(Failure::InconsistentAnalysis)?;
                                self.budget.enqueue(&mut tasks, TypeTask::Application(root))?;
                                for &argument in args.iter().rev() {
                                    self.budget.enqueue(&mut tasks, TypeTask::Resolve(argument))?;
                                }
                            }
                            Shape::Integer(_) | Shape::Variable | Shape::Map(..) | Shape::Arrow { .. } => {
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
                        self.budget.push(&mut results, id)?;
                    }
                    TypeTask::List => {
                        let inner = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                        let id = self.intern_key_checked(TypeKey::List(inner))?;
                        self.budget.push(&mut results, id)?;
                    }
                    TypeTask::Pair => {
                        let right = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                        let left = results.pop().ok_or(Failure::InconsistentAnalysis)?;
                        let id = self.intern_key_checked(TypeKey::Pair(left, right))?;
                        self.budget.push(&mut results, id)?;
                    }
                    TypeTask::Application(root) => {
                        let (owner, args) = match self.program.graph.resolve(root, self.budget.work)?.1 {
                            Shape::Tuple(args) => (None, args),
                            Shape::Nominal { declaration, arguments } => (Some(declaration), arguments),
                            _ => return Err(Failure::InconsistentAnalysis),
                        };
                        let count = self.program.graph.arguments(args).ok_or(Failure::InconsistentAnalysis)?.len();
                        let start = results.len().checked_sub(count).ok_or(Failure::InconsistentAnalysis)?;
                        let sequence = self.intern_sequence_checked(owner, &results[start..])?;
                        results.truncate(start);
                        let key = if owner.is_some() { TypeKey::Nominal(sequence) } else { TypeKey::Tuple(sequence) };
                        let id = self.intern_key_checked(key)?;
                        self.budget.push(&mut results, id)?;
                    }
                }
            }
            let id = results.pop().ok_or(Failure::InconsistentAnalysis)?;
            if !results.is_empty() || !tasks.is_empty() {
                return Err(Failure::InconsistentAnalysis);
            }
            Ok(id)
        })();
        self.type_tasks = tasks;
        self.type_results = results;
        result
    }

    fn kind_of_ty(&mut self, ty: Ty, subst: &[(Ty, ValueKind)], span: &Span) -> Result<ValueKind> {
        // A scalar session plan resolves scalars without a type table.
        if self.root.entry.is_none() && subst.is_empty() {
            match self.program.graph.resolve(ty, self.budget.work)?.1 {
                Shape::I32 => return Ok(ValueKind::Scalar(Scalar::I32)),
                Shape::Bool => return Ok(ValueKind::Scalar(Scalar::Bool)),
                Shape::Unit => return Ok(ValueKind::UNIT),
                Shape::Pair(..) | Shape::Tuple(_) | Shape::Nominal { .. } => {}
                _ => return Err(self.unsupported(span)),
            }
        }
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
        let mut pending = std::mem::take(&mut self.unify_pending);
        pending.clear();
        let result = (|| -> Result<()> {
            self.budget.push(&mut pending, (declared, actual))?;
            while let Some((declared, actual)) = pending.pop() {
                self.charge(1)?;
                let (root, shape) = self
                    .program
                    .graph
                    .resolve(declared, self.budget.work)
                    .map_err(|error| self.graph_failure(error, span))?;
                if let Some((_, kind)) = subst.iter().rev().find(|(entry, _)| *entry == root) {
                    if *kind != actual {
                        return Err(self.unsupported(span));
                    }
                    continue;
                }
                match shape {
                    Shape::Variable => {
                        self.storage(size_of::<(Ty, ValueKind)>() + 16)?;
                        subst.try_reserve(1).map_err(|_| Failure::Allocation)?;
                        subst.push((root, actual));
                    }
                    Shape::Unit if actual == ValueKind::UNIT => {}
                    Shape::I32 if actual == ValueKind::Scalar(Scalar::I32) => {}
                    Shape::Bool if actual == ValueKind::Scalar(Scalar::Bool) => {}
                    Shape::Byte if actual == ValueKind::Byte => {}
                    Shape::String if actual == ValueKind::Scalar(Scalar::Text) => {}
                    Shape::Bytes if actual == ValueKind::Scalar(Scalar::Bytes) => {}
                    Shape::Option(inner) => {
                        let actual_inner = match actual.key(&self.types) {
                            TypeKey::OptionByte => ValueKind::Byte,
                            TypeKey::Option(child) => self.kind_of_id(child),
                            _ => return Err(self.unsupported(span)),
                        };
                        self.budget.push(&mut pending, (inner, actual_inner))?;
                    }
                    Shape::List(inner) => {
                        let TypeKey::List(child) = actual.key(&self.types) else {
                            return Err(self.unsupported(span));
                        };
                        let actual_inner = self.kind_of_id(child);
                        self.budget.push(&mut pending, (inner, actual_inner))?;
                    }
                    Shape::Pair(left, right) => {
                        let TypeKey::Pair(actual_left, actual_right) = actual.key(&self.types) else {
                            return Err(self.unsupported(span));
                        };
                        let left_kind = self.kind_of_id(actual_left);
                        let right_kind = self.kind_of_id(actual_right);
                        self.budget.push(&mut pending, (right, right_kind))?;
                        self.budget.push(&mut pending, (left, left_kind))?;
                    }
                    Shape::Tuple(arguments) => {
                        let TypeKey::Tuple(actual_sequence) = actual.key(&self.types) else {
                            return Err(self.unsupported(span));
                        };
                        let program = self.program;
                        let declared_args = program
                            .graph
                            .arguments(arguments)
                            .ok_or(Failure::InconsistentAnalysis)?;
                        self.unify_arguments(declared_args, actual_sequence, &mut pending, span)?;
                    }
                    Shape::Nominal {
                        declaration,
                        arguments,
                    } => {
                        let TypeKey::Nominal(actual_sequence) =
                            actual.key(&self.types)
                        else {
                            return Err(self.unsupported(span));
                        };
                        if self.types.declaration(actual_sequence) != Some(declaration) {
                            return Err(self.unsupported(span));
                        }
                        let program = self.program;
                        let declared_args = program
                            .graph
                            .arguments(arguments)
                            .ok_or(Failure::InconsistentAnalysis)?;
                        self.unify_arguments(declared_args, actual_sequence, &mut pending, span)?;
                    }
                    _ => return Err(self.unsupported(span)),
                }
            }
            Ok(())
        })();
        self.unify_pending = pending;
        result
    }

    fn unify_arguments(
        &mut self,
        declared: &[Ty],
        actual: super::value::SequenceId,
        pending: &mut Vec<(Ty, ValueKind)>,
        span: &Span,
    ) -> Result<()> {
        if declared.len() != self.types.sequence(actual).len() {
            return Err(self.unsupported(span));
        }
        for index in (0..declared.len()).rev() {
            let actual_id = self.types.sequence(actual)[index];
            let kind = self.kind_of_id(actual_id);
            self.budget.push(pending, (declared[index], kind))?;
        }
        Ok(())
    }

    fn type_has_variable(
        &mut self,
        ty: Ty,
        subst: &[(Ty, ValueKind)],
        span: &Span,
    ) -> Result<bool> {
        let mut stack = std::mem::take(&mut self.type_vars);
        stack.clear();
        let result = (|| -> Result<bool> {
            self.budget.push(&mut stack, ty)?;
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
                    Shape::Option(inner) | Shape::List(inner) => {
                        self.budget.push(&mut stack, inner)?;
                    }
                    Shape::Pair(left, right) => {
                        self.budget.push(&mut stack, left)?;
                        self.budget.push(&mut stack, right)?;
                    }
                    Shape::Tuple(arguments) | Shape::Nominal { arguments, .. } => {
                        let program = self.program;
                        let args = program
                            .graph
                            .arguments(arguments)
                            .ok_or(Failure::InconsistentAnalysis)?;
                        for &argument in args.iter().rev() {
                            self.budget.push(&mut stack, argument)?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(false)
        })();
        self.type_vars = stack;
        result
    }

    fn row_is_empty(&mut self, row: Row, span: &Span) -> Result<bool> {
        match self.program.graph.inspect(row, self.budget.work) {
            Ok(RowExpr::Fixed(mut labels, _)) => Ok(labels.next().is_none()),
            Ok(RowExpr::Unknown | RowExpr::Difference(..) | RowExpr::Union(..)) => Ok(false),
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

    fn schedule(&mut self, tasks: &mut Vec<Task<'p>>, task: Task<'p>) -> Result<()> {
        let queued_bodies = self.jobs.len().saturating_sub(self.next_job);
        self.budget.pending(queued_bodies, tasks.len())?;
        self.budget.push(tasks, task)?;
        self.active_tasks = tasks.len();
        Ok(())
    }

    fn own_binding_position(&self, context: u32, binding: Symbol) -> Option<(usize, ValueKind)> {
        let context = self.contexts.get(context as usize)?;
        if let Some(index) = &context.binding_index {
            let position = *index.get(&binding)?;
            let &(id, kind) = context.bindings.get(position)?;
            debug_assert_eq!(id, binding);
            Some((position, kind))
        } else {
            context
                .bindings
                .iter()
                .enumerate()
                .find_map(|(position, &(id, kind))| (id == binding).then_some((position, kind)))
        }
    }

    fn own_binding(&self, context: u32, binding: Symbol) -> Option<ValueKind> {
        self.own_binding_position(context, binding)
            .map(|(_, kind)| kind)
    }

    fn lookup_binding(&mut self, mut context: u32, binding: Symbol) -> Result<Option<ValueKind>> {
        loop {
            self.charge(1)?;
            let parent = self.contexts[context as usize].parent;
            if let Some(kind) = self.own_binding(context, binding) {
                return Ok(Some(kind));
            }
            let Some(next) = parent else {
                return Ok(None);
            };
            context = next;
        }
    }

    fn bind_context(&mut self, context: u32, binding: Symbol, kind: ValueKind) -> Result<()> {
        if self.own_binding(context, binding).is_some() {
            return Ok(());
        }
        let len = self.contexts[context as usize].bindings.len();
        let entry = size_of::<(Symbol, usize)>() + 16;
        if len == 1 {
            self.storage(entry * 2)?;
        } else if len > 1 {
            self.storage(entry)?;
        }
        self.storage(size_of::<(Symbol, ValueKind)>() + 16)?;
        self.budget
            .push(&mut self.contexts[context as usize].bindings, (binding, kind))?;
        if len == 1 {
            let mut index = std::collections::HashMap::new();
            index.try_reserve(2).map_err(|_| Failure::Allocation)?;
            index.insert(self.contexts[context as usize].bindings[0].0, 0);
            index.insert(binding, 1);
            self.contexts[context as usize].binding_index = Some(index);
        } else if len > 1 {
            let index = self.contexts[context as usize]
                .binding_index
                .as_mut()
                .ok_or(Failure::InconsistentAnalysis)?;
            index.try_reserve(1).map_err(|_| Failure::Allocation)?;
            index.insert(binding, len);
        }
        Ok(())
    }

    fn add_capture(
        &mut self,
        draft: &mut Draft<'p>,
        binding: Symbol,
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
        self.capture_edge(draft.body, available, target, span)
    }

    fn capture_edge(&mut self, caller: Option<usize>, available: usize, target: usize, span: &Span) -> Result<()> {
        let head = self
            .bodies
            .get(target)
            .ok_or(Failure::InconsistentAnalysis)?
            .capture_head;
        let index = self.edges.len();
        let edge = Edge {
            caller,
            target,
            origin: self.origin(span),
            available,
            applied: 0,
            next_same_target: head,
            queued: false,
        };
        self.storage(size_of::<Edge>() + 16)?;
        self.budget.push(&mut self.edges, edge)?;
        self.bodies[target].capture_head = Some(index);
        Ok(())
    }

    fn resolve_captures(&mut self, wrapper_ctx: u32) -> Result<()> {
        let mut queue: Vec<usize> = Vec::new();
        let edge_count = self.edges.len();
        for index in 0..edge_count {
            self.charge(1)?;
            self.edges[index].queued = true;
            self.budget.push(&mut queue, index)?;
        }
        let mut cursor = 0usize;
        while cursor < queue.len() {
            let edge_index = queue[cursor];
            cursor += 1;
            self.charge(1)?;
            self.edges[edge_index].queued = false;
            let caller = self.edges[edge_index].caller;
            let target = self.edges[edge_index].target;
            let available = self.edges[edge_index].available;
            let origin = self.edges[edge_index].origin.clone();
            loop {
                let applied = self.edges[edge_index].applied;
                let Some(&capture) = self.bodies[target].captures.get(applied) else {
                    break;
                };
                self.charge(1)?;
                self.edges[edge_index].applied = applied + 1;
                match caller {
                    Some(body) => {
                        let context = self.bodies[body].context;
                        if let Some(existing) = self.own_binding(context, capture.binding) {
                            if existing != capture.kind {
                                return Err(Failure::Unsupported(origin));
                            }
                        } else {
                            self.bind_context(context, capture.binding, capture.kind)?;
                            self.storage(size_of::<Capture>() + 16)?;
                            self.budget.push(&mut self.bodies[body].captures, capture)?;
                            let mut next_edge = self.bodies[body].capture_head;
                            while let Some(edge) = next_edge {
                                self.charge(1)?;
                                if !self.edges[edge].queued {
                                    self.edges[edge].queued = true;
                                    self.budget.push(&mut queue, edge)?;
                                }
                                next_edge = self.edges[edge].next_same_target;
                            }
                        }
                    }
                    None => {
                        self.charge(1)?;
                        let Some((position, kind)) =
                            self.own_binding_position(wrapper_ctx, capture.binding)
                        else {
                            return Err(Failure::Unsupported(origin));
                        };
                        // Specialization slots follow source order at materialization,
                        // even though their IDs are assigned in discovery order.
                        if (position >= available && capture.binding.owner != u32::MAX) || kind != capture.kind {
                            return Err(Failure::Unsupported(origin));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn compute_failure(&mut self, init: &[Action<'p>]) -> Result<bool> {
        let bodies_len = self.bodies.len();
        let mut any = false;
        for index in 0..bodies_len {
            self.charge(1)?;
            let action_len = self.bodies[index].actions.len();
            let mut direct = false;
            for action_index in 0..action_len {
                self.charge(1)?;
                if matches!(
                    action_cause(&self.bodies[index].actions[action_index]),
                    ActionCause::Direct
                ) {
                    direct = true;
                }
            }
            self.bodies[index].fallible = direct;
            any |= direct;
        }
        let mut queue: Vec<usize> = Vec::new();
        for index in 0..bodies_len {
            self.charge(1)?;
            if self.bodies[index].fallible {
                self.budget.push(&mut queue, index)?;
            }
        }
        let mut cursor = 0usize;
        while cursor < queue.len() {
            let body = queue[cursor];
            cursor += 1;
            self.charge(1)?;
            let mut edge = self.bodies[body].capture_head;
            while let Some(index) = edge {
                self.charge(1)?;
                let edge_data = self.edges.get(index).ok_or(Failure::InconsistentAnalysis)?;
                let caller = edge_data.caller;
                edge = edge_data.next_same_target;
                if let Some(caller) = caller {
                    if caller >= bodies_len {
                        return Err(Failure::InconsistentAnalysis);
                    }
                    if !self.bodies[caller].fallible {
                        self.bodies[caller].fallible = true;
                        any = true;
                        self.budget.push(&mut queue, caller)?;
                    }
                }
            }
        }
        let mut init_fallible = false;
        for action in init {
            self.charge(1)?;
            match action_cause(action) {
                ActionCause::Direct => init_fallible = true,
                ActionCause::Target(target) => {
                    let fallible = self
                        .bodies
                        .get(target)
                        .ok_or(Failure::InconsistentAnalysis)?
                        .fallible;
                    init_fallible |= fallible;
                }
                ActionCause::None => {}
            }
        }
        Ok(any || init_fallible)
    }

    fn lookup_poly(
        &mut self,
        mut context: u32,
        binding: Symbol,
    ) -> Result<Option<(PolyDef, Option<u32>)>> {
        loop {
            let ctx = &self.contexts[context as usize];
            self.budget.charge(ctx.polies.len())?;
            if let Some(poly) = ctx.polies.iter().find(|p| p.binding == binding) {
                return Ok(Some((poly.clone(), Some(context))));
            }
            let Some(parent) = ctx.parent else { break };
            context = parent;
        }
        self.budget.charge(self.root_polies.len())?;
        Ok(self
            .root_polies
            .iter()
            .find(|p| p.binding == binding)
            .map(|p| (p.clone(), None)))
    }

    fn canonical_binding(&mut self, binding: BindingId) -> Result<Symbol> {
        let binding = self.program.symbol(binding);
        let max_steps = self.definition_map.len();
        super::resolve_alias(
            binding,
            max_steps,
            |current| {
                let kind = self.definition(current).map(|definition| definition.kind);
                self.charge(1)?;
                Ok(match kind {
                    Some(DefinitionKind::Alias(target)) => {
                        Some(self.root.unit(current.owner).symbol(target))
                    }
                    _ => None,
                })
            },
            || Failure::InconsistentAnalysis,
        )
    }

    fn lookup_function_parent(
        &mut self,
        binding: Symbol,
        context: u32,
        span: &Span,
    ) -> Result<Option<u32>> {
        let mut current = Some(context);
        while let Some(ctx_id) = current {
            let ctx = &self.contexts[ctx_id as usize];
            // A local mutually recursive group can have many siblings.
            self.budget.charge(ctx.functions.len())?;
            if ctx.functions.contains(&binding) {
                return Ok(Some(ctx_id));
            }
            current = ctx.parent;
        }
        if let Some(index) = self.definition_map.get(&binding).copied() {
            let unit = self.root.unit(binding.owner);
            if index < unit.roots().len()
                && matches!(unit.definitions[index].kind, DefinitionKind::Function(_))
            {
                return Ok(None);
            }
        }
        Err(self.unsupported(span))
    }

    fn root_draft(&mut self) -> Result<Draft<'p>> {
        let wrapper_ctx = self.contexts.len() as u32;
        // Commands reserve room for subsequent body contexts. Standalone
        // admission needs only the root and accounts for its exact capacity.
        if self.program.entry.is_some() {
            self.storage(size_of::<Context>() + 128)?;
            self.contexts.try_reserve(1)
        } else {
            self.storage(size_of::<Context>())?;
            self.contexts.try_reserve_exact(1)
        }
        .map_err(|_| Failure::Allocation)?;
        self.contexts.push(Context {
            parent: None,
            bindings: Vec::new(),
            binding_index: None,
            polies: Vec::new(),
            functions: Vec::new(),
            subst: Vec::new(),
            wrapper: true,
        });
        Ok(Draft {
            context: wrapper_ctx,
            body: None,
            subst: Vec::new(),
            actions: Vec::new(),
            captures: Vec::new(),
        })
    }

    fn build(mut self) -> Result<Plan<'p>> {
        let program = self.root;
        let mut wrapper = self.root_draft()?;
        let wrapper_ctx = wrapper.context;
        let mut wrapper_tasks = std::mem::take(&mut self.tasks);
        self.active_tasks = 0;
        for unit in program.modules.iter().chain(std::iter::once(program)) {
            self.program = unit;
            self.index_definitions()?;
            self.initializers(&mut wrapper, &mut wrapper_tasks)?;
        }
        self.tasks = wrapper_tasks;
        self.finish(wrapper, wrapper_ctx)
    }

    fn initializers(
        &mut self,
        wrapper: &mut Draft<'p>,
        wrapper_tasks: &mut Vec<Task<'p>>,
    ) -> Result<()> {
        let program = self.program;
        let root_count = program.roots().len();
        for index in 0..root_count {
            let def = &program.roots()[index];
            match def.kind {
                DefinitionKind::Function(_) | DefinitionKind::Alias(_) => continue,
                DefinitionKind::Value => {
                    let body = program.node(def.body);
                    if self.type_has_variable(body.judgment.ty, &wrapper.subst, &def.span)? {
                        if !self.row_is_empty(body.judgment.evaluation, &def.span)? {
                            return Err(self.unsupported(&def.span));
                        }
                        if !def.discard {
                            self.value_order += 1;
                            let poly = PolyDef {
                                site: wrapper.value_site(self.value_order),
                                binding: program.symbol(def.binding),
                                body: def.body,
                                declared_ty: body.judgment.ty,
                            };
                            self.storage(size_of::<PolyDef>() + 32)?;
                            self.budget.push(&mut self.root_polies, poly)?;
                        }
                        continue;
                    }
                    let kind = self.kind_of_ty(body.judgment.ty, &wrapper.subst, &def.span)?;
                    self.schedule(wrapper_tasks, Task::BindDef(def, kind))?;
                    self.schedule(wrapper_tasks, Task::Eval(def.body, false))?;
                    self.drain(wrapper, wrapper_tasks)?;
                }
            }
        }
        Ok(())
    }

    fn finish(mut self, mut wrapper: Draft<'p>, wrapper_ctx: u32) -> Result<Plan<'p>> {
        let program = self.root;
        let empty_span = program.source.len()..program.source.len();
        let binding = program.entry.ok_or(Failure::InconsistentAnalysis)?;
        let entry_def = program
            .definition(binding)
            .ok_or_else(|| self.unsupported(&empty_span))?;
        let DefinitionKind::Function(range) = entry_def.kind else {
            return Err(self.unsupported(&empty_span));
        };
        let entry_params = program.params(range);
        if entry_params.len() != 1 {
            return Err(self.unsupported(&empty_span));
        }
        let entry = self.intern_named_body_in(
            program.symbol(binding),
            &[Argument::Value(ValueKind::UNIT)],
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
        self.program = program;
        self.materialize_values(&mut wrapper)?;
        self.resolve_captures(wrapper_ctx)?;
        let closed_count = self.closed_checks.len();
        for index in 0..closed_count {
            self.charge(1)?;
            let check = &self.closed_checks[index];
            if !self.bodies[check.target].captures.is_empty() {
                return Err(Failure::Unsupported(check.origin.clone()));
            }
        }
        let entry_capture_count = self.bodies[entry].captures.len();
        for index in 0..entry_capture_count {
            self.charge(1)?;
            let capture = self.bodies[entry].captures[index];
            if self.own_binding(wrapper_ctx, capture.binding) != Some(capture.kind) {
                return Err(self.unsupported(&empty_span));
            }
        }
        let needs_failure = self.compute_failure(&wrapper.actions)?;
        let usage = std::mem::take(&mut self.budget.usage);
        Ok(Plan {
            types: self.types,
            patterns: self.patterns,
            pattern_fields: self.pattern_fields,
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
        binding: Symbol,
        actual_params: &[Argument],
        actual_result: ValueKind,
        context: u32,
        span: &Span,
    ) -> Result<usize> {
        let program = self.root.unit(binding.owner);
        let Some(def) = self.definition(binding) else {
            let target = self
                .callback_parameter(context, binding)?
                .ok_or_else(|| self.unsupported(span))?;
            let body = &self.bodies[target];
            if body.result != actual_result
                || !actual_params
                    .iter()
                    .copied()
                    .eq(body.params.iter().map(|p| Argument::Value(p.kind)))
            {
                return Err(self.unsupported(span));
            }
            return Ok(target);
        };
        let DefinitionKind::Function(range) = def.kind else {
            return Err(self.unsupported(span));
        };
        let facts = program.params(range);
        if facts.len() != actual_params.len() {
            return Err(self.unsupported(span));
        }
        let parent = self.lookup_function_parent(binding, context, span)?;
        let declared_result = program.node(def.body).judgment.ty;
        let mut params: Vec<ParamSpec> = Vec::new();
        params
            .try_reserve_exact(facts.len())
            .map_err(|_| Failure::Allocation)?;
        for (fact, actual) in facts.iter().zip(actual_params.iter().copied()) {
            params.push(ParamSpec {
                binding: fact.binding.map(|id| program.symbol(id)),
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
        actual_params: &[Argument],
        actual_result: ValueKind,
        lexical_parent: Option<u32>,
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
                binding: fact.binding.map(|id| program.symbol(id)),
                declared: fact.ty,
                actual,
            });
        }
        let body = callback.body;
        let origin = BodyOrigin::Literal(Symbol {
            owner: program.owner,
            index: origin_node.0 as u32,
        });
        self.intern_body(
            origin,
            params,
            declared_result,
            actual_result,
            body,
            lexical_parent,
            span,
        )
    }

    // Module owners are indices in the checked module closure. Reserve
    // the non-module owner for synthetic bindings keyed by specialized body.
    fn specialized_slot(target: usize) -> Result<Symbol> {
        Ok(Symbol { owner: u32::MAX, index: u32::try_from(target).map_err(|_| Failure::BodyLimit)? })
    }

    fn materialize_values(&mut self, wrapper: &mut Draft<'p>) -> Result<()> {
        let mut sites = std::mem::take(&mut self.specializations);
        if sites.is_empty() { return Ok(()); }
        self.charge(sites.len().saturating_mul(usize::BITS as usize - sites.len().leading_zeros() as usize))?;
        sites.sort_unstable();
        for (site, target) in sites.into_iter().rev() {
            let slot = Self::specialized_slot(target)?;
            let kind = self.bodies[target].result;
            let actions = match site.caller {
                Some(index) => &mut self.bodies[index].actions,
                None => &mut wrapper.actions,
            };
            self.budget.charge(actions.len() - site.at)?;
            self.budget.push(actions, Action::Call { target, args: CallArgs::Empty, tail: false })?;
            self.budget.push(actions, Action::Bind(Some(slot), kind))?;
            actions[site.at..].rotate_right(2);
        }
        Ok(())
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

    #[allow(clippy::too_many_arguments)]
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
        let mut actual_params: Vec<Argument> = Vec::new();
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
        let queued_bodies = self.jobs.len().saturating_sub(self.next_job);
        self.budget.pending(queued_bodies, self.active_tasks)?;
        let index = self.bodies.len();
        let mut param_plan: Vec<Param> = Vec::new();
        param_plan
            .try_reserve_exact(params.len())
            .map_err(|_| Failure::Allocation)?;
        for param in &params {
            if let Argument::Value(kind) = param.actual {
                param_plan.push(Param {
                    binding: param.binding,
                    kind,
                });
            }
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
                capture_head: None,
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
        let owner = match origin {
            BodyOrigin::Declaration(s) | BodyOrigin::Literal(s) | BodyOrigin::Value(s) => s.owner,
        };
        // A consumer call span cannot be rendered against the producer source.
        let span = if owner == self.program.owner {
            span.clone()
        } else {
            self.root.unit(owner).node(body).span.clone()
        };
        self.budget.push(
            &mut self.jobs,
            Some(Job {
                index,
                params,
                declared_result,
                actual_result,
                owner,
                body: u32::try_from(body.0).map_err(|_| Failure::StorageLimit)?,
                lexical_parent,
                span,
            }),
        )?;
        Ok(index)
    }

    fn plan_body_job(&mut self, job: Job) -> Result<()> {
        self.program = self.root.unit(job.owner);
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
            match param.actual {
                Argument::UnusedCallback => {}
                Argument::Value(kind) => self.unify(param.declared, kind, &mut subst, &job.span)?,
                Argument::Callback(target) => {
                    self.unify_callback(param.declared, target as usize, &mut subst, &job.span)?;
                }
            }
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
            binding_index: None,
            polies: Vec::new(),
            functions: Vec::new(),
            subst: context_subst,
            wrapper: false,
        });
        self.bodies[index].context = context;
        for param in &job.params {
            if let Some(binding) = param.binding {
                match param.actual {
                    Argument::UnusedCallback => {}
                    Argument::Value(kind) => self.bind_context(context, binding, kind)?,
                    Argument::Callback(target) => {
                        self.storage(size_of::<((u32, Symbol), usize)>() + 32)?;
                        self.callbacks
                            .try_reserve(1)
                            .map_err(|_| Failure::Allocation)?;
                        self.callbacks.insert((context, binding), target as usize);
                    }
                }
            }
        }
        let mut draft = Draft {
            context,
            body: Some(index),
            subst,
            actions: Vec::new(),
            captures: Vec::new(),
        };
        let mut tasks = std::mem::take(&mut self.tasks);
        self.active_tasks = 0;
        self.schedule(&mut tasks, Task::Eval(Id(job.body as usize), true))?;
        self.drain(&mut draft, &mut tasks)?;
        self.tasks = tasks;
        let body_node = self.program.node(Id(job.body as usize));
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
            self.active_tasks = tasks.len();
            self.charge(1)?;
            match task {
                Task::Eval(id, tail) => self.plan_eval(draft, tasks, id, tail)?,
                Task::Emit(action) => self.push_action(draft, action)?,
                Task::Apply(node, callable, args, tail) => {
                    self.finish_apply(draft, node, callable, args, tail)?
                }
                Task::BindDef(def, kind) => {
                    let binding = (!def.discard).then(|| self.program.symbol(def.binding));
                    self.push_action(draft, Action::Bind(binding, kind))?;
                    if let Some(binding) = binding {
                        self.bind_context(draft.context, binding, kind)?;
                    }
                }
                Task::Step(steps) => self.plan_step(draft, tasks, steps)?,
                Task::Combine(step) => self.push_action(draft, Action::Arithmetic(step))?,
                Task::PipeStage(node, index, tail) => {
                    self.plan_pipe_stage(draft, tasks, node, index, tail)?
                }
                Task::PipeConstruct(id) => self.plan_pipe_construct(draft, tasks, id)?,
                Task::PipeInvoke(node, index, tail) => {
                    self.plan_pipe_invoke(draft, tasks, node, index, tail)?
                }
            }
        }
        Ok(())
    }
}
