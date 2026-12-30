#[derive(Clone, Copy)]
enum PatternWork {
    Project {
        storage: Storage,
        field: usize,
        child: super::specialize::PatternId,
        fail: Option<usize>,
    },
    Match {
        pattern: super::specialize::PatternId,
        storage: Storage,
        fail: Option<usize>,
    },
    ExtractThenMatch {
        source: Storage,
        type_id: TypeId,
        offset: usize,
        count: usize,
        destination: Storage,
        pattern: super::specialize::PatternId,
        fail: Option<usize>,
    },
    ConsTail {
        source: Storage,
        type_id: TypeId,
        offset: usize,
        kind: ValueKind,
        pattern: super::specialize::PatternId,
        fail: Option<usize>,
    },
}

impl<'p, 'w> Emitter<'p, 'w> {
    fn push_pattern_work(
        &mut self,
        ctx: &mut FunctionCtx,
        tasks: &mut Vec<PatternWork>,
        work: PatternWork,
    ) -> EmitResult<()> {
        if tasks.len() == tasks.capacity() {
            tasks.try_reserve(1).map_err(|_| Allocation)?;
        }
        ctx.claim(1)?;
        tasks.push(work);
        Ok(())
    }

    fn emit_action(&mut self, ctx: &mut FunctionCtx, action: &Action<'p>) -> EmitResult<()> {
        match action {
            Action::Tuple(_, kind) => self.tuple(ctx, *kind),
            Action::Constructor(_, kind, id, payload) => self.construct(ctx, *kind, **id, *payload),
            Action::I32Bit(op) => self.emit_i32_bit(ctx, *op),
            Action::Session { .. } => Err(self.invalid(ctx)),
            Action::Value(node, kind) => self.emit_value(ctx, node, *kind),
            Action::Reference { binding, kind } => {
                let storage = self.lookup_binding_storage(ctx, *binding)?;
                if storage.kind != *kind {
                    return Err(self.invalid(ctx));
                }
                self.load_storage(ctx, storage)?;
                ctx.push_stack(*kind)?;
                Ok(())
            }
            Action::Bind(binding, kind) => {
                let actual = self.pop_expect(ctx, *kind)?;
                if actual != *kind {
                    return Err(self.invalid(ctx));
                }
                if let Some(binding) = binding {
                    let storage = self.bind_storage(ctx, *binding, *kind)?;
                    self.store_storage(ctx, storage)
                } else {
                    self.drop_kind(ctx, *kind)
                }
            }
            Action::Discard(kind) => {
                let actual = self.pop_expect(ctx, *kind)?;
                self.drop_kind(ctx, actual)
            }
            Action::SaveLeft(node) => {
                if !matches!(node.op, Op::Pair { .. }) || ctx.stack.is_empty() {
                    return Err(self.invalid(ctx));
                }
                Ok(())
            }
            Action::FinishPair(node, pair) => self.emit_finish_pair(ctx, node, *pair),
            Action::OptionSome(result) => self.emit_option_some(ctx, *result),
            Action::OptionNone(result) => self.emit_option_none(ctx, *result),
            Action::TempStore(temp) => {
                let actual = self.pop(ctx)?;
                let storage = self.ensure_temp(ctx, *temp)?;
                if storage.kind != actual {
                    return Err(self.invalid(ctx));
                }
                self.store_storage(ctx, storage)
            }
            Action::ListBuild {
                start,
                len,
                tail,
                acc,
                kind,
            } => self.emit_list_build(ctx, *start, *len, *tail, *acc, *kind),
            Action::PatternBind {
                node: _,
                pattern,
                subject,
                kind,
            } => {
                let storage = self.ensure_temp(ctx, *subject)?;
                if storage.kind != *kind {
                    return Err(self.invalid(ctx));
                }
                self.emit_pattern(ctx, *pattern, storage, None)
            }
            Action::MatchStart {
                node,
                subject,
                result,
            } => {
                if !matches!(node.op, Op::Match { .. }) {
                    return Err(self.invalid(ctx));
                }
                let _ = self.ensure_temp(ctx, *subject)?;
                let base = ctx.stack.len();
                let done = ctx.next_label;
                ctx.next_label += 1;
                self.append_str(&mut ctx.body, "    block")?;
                self.fmt_append(&mut ctx.body, format_args!(" $m{done}"))?;
                self.append_result_header(&mut ctx.body, *result)?;
                self.append_str(&mut ctx.body, "\n")?;
                ctx.push_frame(Frame::Match {
                    node: node_key(node),
                    base,
                    result: *result,
                    done,
                    subject: *subject,
                    next_arm: 0,
                })?;
                Ok(())
            }
            Action::MatchArmStart {
                node,
                arm,
                pattern,
                subject,
            } => {
                let Some(Frame::Match {
                    node: match_node,
                    base,
                    subject: subject_temp,
                    next_arm,
                    ..
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if !matches!(node.op, Op::Match { .. })
                    || node_key(node) != match_node
                    || next_arm != *arm
                {
                    return Err(self.invalid(ctx));
                }
                let storage = self.ensure_temp(ctx, subject_temp)?;
                if storage.kind != *subject {
                    return Err(self.invalid(ctx));
                }
                let Some(next) = next_arm.checked_add(1) else {
                    return Err(self.invalid(ctx));
                };
                if let Some(Frame::Match { next_arm, .. }) = ctx.frames.last_mut() {
                    *next_arm = next;
                } else {
                    return Err(self.invalid(ctx));
                }
                let fail = ctx.next_label;
                ctx.next_label += 1;
                self.instr(ctx, format_args!("block $a{fail}"))?;
                ctx.push_frame(Frame::Arm {
                    node: match_node,
                    arm: *arm,
                    base,
                })?;
                self.emit_pattern(ctx, *pattern, storage, Some(fail))
            }
            Action::MatchArmEnd { node, arm, result } => {
                if ctx.frames.len() < 2 {
                    return Err(self.invalid(ctx));
                }
                let Some(Frame::Arm {
                    node: arm_node,
                    arm: arm_id,
                    base,
                    ..
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                let Some(Frame::Match {
                    node: match_node,
                    done,
                    result: match_result,
                    ..
                }) = ctx.frames.get(ctx.frames.len() - 2).copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if !matches!(node.op, Op::Match { .. })
                    || arm_id != *arm
                    || arm_node != node_key(node)
                    || match_node != node_key(node)
                    || match_result != *result
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != *result
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("br $m{done}"))?;
                self.instr(ctx, format_args!("end"))?;
                ctx.truncate_stack(base);
                ctx.pop_frame();
                Ok(())
            }
            Action::MatchEnd { node, result } => {
                let Some(Frame::Match {
                    node: match_node,
                    base,
                    result: match_result,
                    next_arm,
                    ..
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if !matches!(node.op, Op::Match { .. })
                    || node_key(node) != match_node
                    || match_result != *result
                    || next_arm == 0
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("unreachable"))?;
                self.instr(ctx, format_args!("end"))?;
                ctx.truncate_stack(base);
                ctx.push_stack(*result)?;
                ctx.pop_frame();
                Ok(())
            }
            Action::PairProject {
                field,
                pair,
                result,
            } => self.emit_pair_project(ctx, *field, *pair, *result),
            Action::BeginRhs(step) => {
                if !matches!(step.operator, crate::analysis::ArithmeticOperator::Infix(_))
                    || step.right.is_none()
                    || ctx.stack.last() != Some(&ValueKind::Scalar(crate::ir::Scalar::I32))
                {
                    return Err(self.invalid(ctx));
                }
                Ok(())
            }
            Action::Arithmetic(step) => self.emit_arithmetic(ctx, step),
            Action::CompareLeft(node, kind) => {
                if !matches!(node.op, Op::Compare { .. }) || ctx.stack.last() != Some(kind) {
                    return Err(self.invalid(ctx));
                }
                Ok(())
            }
            Action::Compare(node, kind) => self.emit_compare(ctx, node, *kind),
            Action::If(action) => self.emit_if(ctx, *action),
            Action::ShortCircuit(action) => self.emit_short_circuit(ctx, *action),
            Action::PipeSuspend { input } => {
                if ctx.stack.last() != Some(input) {
                    return Err(self.invalid(ctx));
                }
                Ok(())
            }
            Action::PipeCall {
                target,
                tail,
                input,
                result,
            } => {
                let actual = self.pop_expect(ctx, *input)?;
                if actual != *input {
                    return Err(self.invalid(ctx));
                }
                let body = self
                    .plan
                    .bodies
                    .get(*target)
                    .ok_or_else(|| self.invalid(ctx))?;
                if body.params.len() != 1 || body.params[0].kind != *input || body.result != *result
                {
                    return Err(self.invalid(ctx));
                }
                let produced = self.invoke_target(ctx, *target, *tail)?;
                if produced != *result {
                    return Err(self.invalid(ctx));
                }
                ctx.push_stack(*result)?;
                Ok(())
            }
            Action::Range(op) => self.emit_range(ctx, *op),
            Action::Byte(action) => self.emit_byte_action(ctx, *action),
            Action::OptionFold {
                target,
                result,
                option,
                option_kind,
                result_kind,
            } => self.emit_option_fold(
                ctx,
                *target,
                *result,
                *option,
                *option_kind,
                *result_kind,
            ),
            Action::ListMap {
                target,
                cur,
                rev,
                out,
                call,
                input,
                result,
            } => self.emit_list_map(
                ctx, *target, *cur, *rev, *out, *call, *input, *result,
            ),
            Action::ListFold {
                target,
                acc,
                cur,
                call,
                result,
            } => self.emit_list_fold(ctx, *target, *acc, *cur, *call, *result),
            Action::Call { target, args, tail } => self.emit_call(ctx, *target, *args, *tail),
        }
    }

    fn emit_value(
        &mut self,
        ctx: &mut FunctionCtx,
        node: &'p Node<'p>,
        kind: ValueKind,
    ) -> EmitResult<()> {
        match node.op {
            Op::Unit => {
                if kind != ValueKind::UNIT {
                    return Err(self.invalid(ctx));
                }
                ctx.push_stack(kind)?;
                Ok(())
            }
            Op::Integer(value) => {
                if kind != ValueKind::Scalar(crate::ir::Scalar::I32) {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("i32.const {value}"))?;
                ctx.push_stack(kind)?;
                Ok(())
            }
            Op::Bool(value) => {
                if kind != ValueKind::Scalar(crate::ir::Scalar::Bool) {
                    return Err(self.invalid(ctx));
                }
                self.instr(
                    ctx,
                    format_args!("i32.const {}", if value { 1 } else { 0 }),
                )?;
                ctx.push_stack(kind)?;
                Ok(())
            }
            Op::String(_) | Op::Bytes(_) => {
                let bytes = match node.op {
                    Op::String(text) if kind == ValueKind::TEXT => text.as_bytes(),
                    Op::Bytes(bytes) if kind == ValueKind::Scalar(crate::ir::Scalar::Bytes) => bytes,
                    _ => return Err(self.invalid(ctx)),
                };
                let (offset, len) = self.literal_range(bytes)?;
                self.instr(ctx, format_args!("i32.const {offset}"))?;
                self.instr(ctx, format_args!("i32.const {len}"))?;
                ctx.push_stack(kind)?;
                Ok(())
            }
            _ => Err(self.invalid(ctx)),
        }
    }

    fn emit_finish_pair(
        &mut self,
        ctx: &mut FunctionCtx,
        node: &'p Node<'p>,
        pair: ValueKind,
    ) -> EmitResult<()> {
        if !matches!(node.op, Op::Pair { .. }) {
            return Err(self.invalid(ctx));
        }
        let right = self.pop(ctx)?;
        let left = self.pop(ctx)?;
        let ValueKind::Managed(type_id) = pair else {
            return Err(self.invalid(ctx));
        };
        let key = self.plan.types.key(type_id);
        let TypeKey::Pair(left_key, right_key) = key else {
            return Err(self.invalid(ctx));
        };
        if self.plan.types.kind_of_id(left_key) != left
            || self.plan.types.kind_of_id(right_key) != right
        {
            return Err(self.invalid(ctx));
        }
        self.instr(ctx, format_args!("struct.new $t{}", type_id.0))?;
        ctx.push_stack(pair)?;
        Ok(())
    }

    fn emit_option_some(&mut self, ctx: &mut FunctionCtx, result: ValueKind) -> EmitResult<()> {
        let child = self.pop(ctx)?;
        match result {
            ValueKind::OptionByte => {
                if child != ValueKind::Byte {
                    return Err(self.invalid(ctx));
                }
            }
            ValueKind::Managed(type_id) => {
                let key = self.plan.types.key(type_id);
                let TypeKey::Option(inner) = key else {
                    return Err(self.invalid(ctx));
                };
                if self.plan.types.kind_of_id(inner) != child {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("struct.new $t{}", type_id.0))?;
            }
            _ => return Err(self.invalid(ctx)),
        }
        ctx.push_stack(result)?;
        Ok(())
    }

    fn emit_option_none(&mut self, ctx: &mut FunctionCtx, result: ValueKind) -> EmitResult<()> {
        match result {
            ValueKind::OptionByte => self.instr(ctx, format_args!("i32.const 256"))?,
            ValueKind::Managed(type_id) => {
                if !matches!(self.plan.types.key(type_id), TypeKey::Option(_)) {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("ref.null $t{}", type_id.0))?;
            }
            _ => return Err(self.invalid(ctx)),
        }
        ctx.push_stack(result)?;
        Ok(())
    }

    fn emit_list_build(
        &mut self,
        ctx: &mut FunctionCtx,
        start: u32,
        len: u32,
        tail: Option<TempId>,
        acc: TempId,
        kind: ValueKind,
    ) -> EmitResult<()> {
        let ValueKind::Managed(list_id) = kind else {
            return Err(self.invalid(ctx));
        };
        if !matches!(self.plan.types.key(list_id), TypeKey::List(_)) {
            return Err(self.invalid(ctx));
        }
        let acc_storage = self.ensure_temp(ctx, acc)?;
        if let Some(tail) = tail {
            let tail_storage = self.ensure_temp(ctx, tail)?;
            if tail_storage.kind != kind {
                return Err(self.invalid(ctx));
            }
            self.load_storage(ctx, tail_storage)?;
        } else {
            self.instr(ctx, format_args!("ref.null $t{}", list_id.0))?;
        }
        self.store_storage(ctx, acc_storage)?;
        for offset in (0..len).rev() {
            let temp = TempId(start + offset);
            let item = self.ensure_temp(ctx, temp)?;
            self.load_storage(ctx, item)?;
            self.load_storage(ctx, acc_storage)?;
            self.instr(ctx, format_args!("struct.new $t{}", list_id.0))?;
            self.store_storage(ctx, acc_storage)?;
        }
        self.load_storage(ctx, acc_storage)?;
        ctx.push_stack(kind)?;
        Ok(())
    }

    fn emit_pair_project(
        &mut self,
        ctx: &mut FunctionCtx,
        field: ProjectionField,
        pair: ValueKind,
        result: ValueKind,
    ) -> EmitResult<()> {
        let actual = self.pop_expect(ctx, pair)?;
        if actual != pair {
            return Err(self.invalid(ctx));
        }
        let ValueKind::Managed(type_id) = pair else {
            return Err(self.invalid(ctx));
        };
        let (left_count, right_kind) = {
            let key = self.plan.types.key(type_id);
            let TypeKey::Pair(left, right) = key else {
                return Err(self.invalid(ctx));
            };
            (
                self.plan.types.key_field_count_id(left),
                self.plan.types.kind_of_id(right),
            )
        };
        let selected_kind = match field {
            ProjectionField::First => {
                let key = self.plan.types.key(type_id);
                let TypeKey::Pair(left, _) = key else {
                    return Err(self.invalid(ctx));
                };
                self.plan.types.kind_of_id(left)
            }
            ProjectionField::Second => right_kind,
        };
        if selected_kind != result {
            return Err(self.invalid(ctx));
        }
        let temp = self.alloc_storage(ctx, pair)?;
        self.store_storage(ctx, temp)?;
        let offset = match field {
            ProjectionField::First => 0,
            ProjectionField::Second => left_count,
        };
        let width = self.width(result);
        for slot in 0..width {
            self.load_storage(ctx, temp)?;
            self.instr(ctx, format_args!("ref.as_non_null"))?;
            self.instr(
                ctx,
                format_args!("struct.get $t{} {}", type_id.0, offset + slot),
            )?;
        }
        ctx.push_stack(result)?;
        Ok(())
    }

    fn emit_arithmetic(
        &mut self,
        ctx: &mut FunctionCtx,
        step: &'p super::Step,
    ) -> EmitResult<()> {
        match step.operator {
            crate::analysis::ArithmeticOperator::Negate => {
                if ctx.stack.last() != Some(&ValueKind::Scalar(crate::ir::Scalar::I32)) {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("i32.const -1"))?;
                self.instr(ctx, format_args!("i32.mul"))?;
                Ok(())
            }
            crate::analysis::ArithmeticOperator::Infix(operator) => {
                let right = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::I32))?;
                let left = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::I32))?;
                let _ = (left, right);
                let instruction = match operator {
                    crate::Operator::Add => "i32.add",
                    crate::Operator::Subtract => "i32.sub",
                    crate::Operator::Multiply => "i32.mul",
                };
                self.instr(ctx, format_args!("{instruction}"))?;
                ctx.push_stack(ValueKind::Scalar(crate::ir::Scalar::I32))?;
                Ok(())
            }
        }
    }

    fn emit_i32_bit(&mut self, ctx: &mut FunctionCtx, op: crate::numeric::BitOp) -> EmitResult<()> {
        use crate::numeric::BitOp;
        let word = ValueKind::Scalar(crate::ir::Scalar::I32);
        self.pop_expect(ctx, word)?;
        if op != BitOp::Popcount {
            self.pop_expect(ctx, word)?;
        }
        if matches!(op, BitOp::Shl | BitOp::Shr) {
            // The checked call evaluates count then data. Reverse the two
            // values only after both arguments complete. Wasm masks the count.
            let [data, count] = match ctx.shift_temps {
                Some(temps) => temps,
                None => {
                    let temps = [self.alloc_storage(ctx, word)?, self.alloc_storage(ctx, word)?];
                    ctx.shift_temps = Some(temps);
                    temps
                }
            };
            self.store_storage(ctx, data)?;
            self.store_storage(ctx, count)?;
            self.load_storage(ctx, data)?;
            self.load_storage(ctx, count)?;
        }
        let instruction = match op {
            BitOp::And => "i32.and",
            BitOp::Or => "i32.or",
            BitOp::Xor => "i32.xor",
            BitOp::Shl => "i32.shl",
            BitOp::Shr => "i32.shr_u",
            BitOp::Popcount => "i32.popcnt",
        };
        self.instr(ctx, format_args!("{instruction}"))?;
        ctx.push_stack(word)
    }

    fn emit_compare(
        &mut self,
        ctx: &mut FunctionCtx,
        node: &'p Node<'p>,
        kind: ValueKind,
    ) -> EmitResult<()> {
        let Op::Compare { comparison, .. } = node.op else {
            return Err(self.invalid(ctx));
        };
        let _right = self.pop_expect(ctx, kind)?;
        let _left = self.pop_expect(ctx, kind)?;
        match kind {
            ValueKind::Scalar(crate::ir::Scalar::I32) => {
                let instruction = match comparison {
                    Comparison::Equal => "i32.eq",
                    Comparison::NotEqual => "i32.ne",
                    Comparison::Less => "i32.lt_s",
                    Comparison::LessEqual => "i32.le_s",
                    Comparison::Greater => "i32.gt_s",
                    Comparison::GreaterEqual => "i32.ge_s",
                };
                self.instr(ctx, format_args!("{instruction}"))?;
            }
            ValueKind::Scalar(crate::ir::Scalar::Unit) => {
                // Both operands have run. Unit contributes no Wasm slots.
                let value = match comparison {
                    Comparison::Equal => 1,
                    Comparison::NotEqual => 0,
                    _ => return Err(self.invalid(ctx)),
                };
                self.instr(ctx, format_args!("i32.const {value}"))?;
            }
            ValueKind::Byte | ValueKind::OptionByte | ValueKind::Scalar(crate::ir::Scalar::Bool) => {
                let instruction = match comparison {
                    Comparison::Equal => "i32.eq",
                    Comparison::NotEqual => "i32.ne",
                    _ => return Err(self.invalid(ctx)),
                };
                self.instr(ctx, format_args!("{instruction}"))?;
            }
            ValueKind::Scalar(crate::ir::Scalar::Text | crate::ir::Scalar::Bytes) => {
                if !matches!(comparison, Comparison::Equal | Comparison::NotEqual) {
                    return Err(self.invalid(ctx));
                }
                self.uses_equal = true;
                self.uses_memory = true;
                self.instr(ctx, format_args!("call $bytes_equal"))?;
                if comparison == Comparison::NotEqual {
                    self.instr(ctx, format_args!("i32.eqz"))?;
                }
            }
            _ => return Err(self.invalid(ctx)),
        }
        ctx.push_stack(ValueKind::Scalar(crate::ir::Scalar::Bool))?;
        Ok(())
    }

    fn emit_if(&mut self, ctx: &mut FunctionCtx, action: IfAction<'p>) -> EmitResult<()> {
        match action {
            IfAction::Begin(_, BranchResult::Function)
            | IfAction::Else(_, BranchResult::Function)
            | IfAction::End(_, BranchResult::Function) => Err(self.invalid(ctx)),
            IfAction::Begin(node, BranchResult::Value(kind)) => {
                if !matches!(node.op, Op::If { .. }) {
                    return Err(self.invalid(ctx));
                }
                let _ = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::Bool))?;
                let base = ctx.stack.len();
                self.append_str(&mut ctx.body, "    if")?;
                self.append_result_header(&mut ctx.body, kind)?;
                self.append_str(&mut ctx.body, "\n")?;
                ctx.push_frame(Frame::If {
                    node: node_key(node),
                    base,
                    kind,
                    else_seen: false,
                })?;
                Ok(())
            }
            IfAction::Else(node, BranchResult::Value(kind)) => {
                let Some(Frame::If {
                    node: frame_node,
                    base,
                    kind: frame_kind,
                    else_seen,
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if !matches!(node.op, Op::If { .. })
                    || node_key(node) != frame_node
                    || frame_kind != kind
                    || else_seen
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != kind
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("else"))?;
                ctx.truncate_stack(base);
                if let Some(Frame::If { else_seen, .. }) = ctx.frames.last_mut() {
                    *else_seen = true;
                }
                Ok(())
            }
            IfAction::End(node, BranchResult::Value(kind)) => {
                let Some(Frame::If {
                    node: frame_node,
                    base,
                    kind: frame_kind,
                    else_seen,
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if !matches!(node.op, Op::If { .. })
                    || node_key(node) != frame_node
                    || frame_kind != kind
                    || !else_seen
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != kind
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("end"))?;
                ctx.truncate_stack(base);
                ctx.push_stack(kind)?;
                ctx.pop_frame();
                Ok(())
            }
        }
    }

    fn emit_short_circuit(
        &mut self,
        ctx: &mut FunctionCtx,
        action: ShortCircuitAction<'p>,
    ) -> EmitResult<()> {
        match action {
            ShortCircuitAction::Begin(node) => {
                if !matches!(node.op, Op::ShortCircuit { .. }) {
                    return Err(self.invalid(ctx));
                }
                let _ = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::Bool))?;
                let base = ctx.stack.len();
                self.instr(ctx, format_args!("if (result i32)"))?;
                ctx.push_frame(Frame::ShortCircuit {
                    node: node_key(node),
                    base,
                    else_seen: false,
                })?;
                Ok(())
            }
            ShortCircuitAction::Value(node, value) => {
                let Op::ShortCircuit { operator, .. } = node.op else {
                    return Err(self.invalid(ctx));
                };
                let Some(Frame::ShortCircuit {
                    node: frame_node,
                    base,
                    else_seen,
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                let expected_value = matches!(operator, crate::ShortCircuitOperator::Or);
                let after_else = matches!(operator, crate::ShortCircuitOperator::And);
                if node_key(node) != frame_node
                    || value != expected_value
                    || else_seen != after_else
                    || ctx.stack.len() != base
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(
                    ctx,
                    format_args!("i32.const {}", if value { 1 } else { 0 }),
                )?;
                ctx.push_stack(ValueKind::Scalar(crate::ir::Scalar::Bool))?;
                Ok(())
            }
            ShortCircuitAction::Else(node) => {
                let Op::ShortCircuit { .. } = node.op else {
                    return Err(self.invalid(ctx));
                };
                let Some(Frame::ShortCircuit {
                    node: frame_node,
                    base,
                    else_seen,
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if node_key(node) != frame_node
                    || else_seen
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != ValueKind::Scalar(crate::ir::Scalar::Bool)
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("else"))?;
                ctx.truncate_stack(base);
                if let Some(Frame::ShortCircuit { else_seen, .. }) = ctx.frames.last_mut() {
                    *else_seen = true;
                }
                Ok(())
            }
            ShortCircuitAction::End(node) => {
                let Op::ShortCircuit { .. } = node.op else {
                    return Err(self.invalid(ctx));
                };
                let Some(Frame::ShortCircuit {
                    node: frame_node,
                    base,
                    else_seen,
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                let boolean = ValueKind::Scalar(crate::ir::Scalar::Bool);
                if node_key(node) != frame_node
                    || !else_seen
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != boolean
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("end"))?;
                ctx.truncate_stack(base);
                ctx.push_stack(boolean)?;
                ctx.pop_frame();
                Ok(())
            }
        }
    }

    fn emit_byte_action(&mut self, ctx: &mut FunctionCtx, action: ByteAction) -> EmitResult<()> {
        match action {
            ByteAction::OfI32 => {
                let _ = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::I32))?;
                let temp = match ctx.byte_temp {
                    Some(storage) => storage,
                    None => {
                        let storage =
                            self.alloc_storage(ctx, ValueKind::Scalar(crate::ir::Scalar::I32))?;
                        ctx.byte_temp = Some(storage);
                        storage
                    }
                };
                self.instr(ctx, format_args!("local.tee {}", temp.locals[0]))?;
                self.instr(ctx, format_args!("i32.const 256"))?;
                self.load_storage(ctx, temp)?;
                self.instr(ctx, format_args!("i32.const 256"))?;
                self.instr(ctx, format_args!("i32.lt_u"))?;
                self.instr(ctx, format_args!("select"))?;
                ctx.push_stack(ValueKind::OptionByte)?;
                Ok(())
            }
            ByteAction::ByteToI32 => {
                let _ = self.pop_expect(ctx, ValueKind::Byte)?;
                ctx.push_stack(ValueKind::Scalar(crate::ir::Scalar::I32))?;
                Ok(())
            }
            ByteAction::ReadOrFail => {
                let _ = self.pop_expect(ctx, ValueKind::UNIT)?;
                self.uses_read = true;
                self.uses_memory = true;
                let temp = self.alloc_storage(ctx, ValueKind::OptionByte)?;
                self.instr(ctx, format_args!("call $byte"))?;
                self.store_storage(ctx, temp)?;
                self.load_storage(ctx, temp)?;
                self.instr(ctx, format_args!("i32.const -1"))?;
                self.instr(ctx, format_args!("i32.eq"))?;
                self.fail_if(ctx, action)?;
                self.load_storage(ctx, temp)?;
                ctx.push_stack(ValueKind::OptionByte)?;
                Ok(())
            }
            ByteAction::WriteOrFail => {
                let _ = self.pop_expect(ctx, ValueKind::Byte)?;
                self.uses_write = true;
                self.uses_memory = true;
                let temp = self.alloc_storage(ctx, ValueKind::Byte)?;
                self.store_storage(ctx, temp)?;
                self.instr(ctx, format_args!("i32.const 16"))?;
                self.load_storage(ctx, temp)?;
                self.instr(ctx, format_args!("i32.store8"))?;
                self.instr(ctx, format_args!("i32.const 16"))?;
                self.instr(ctx, format_args!("i32.const 1"))?;
                self.instr(ctx, format_args!("call 0"))?;
                self.fail_if(ctx, action)?;
                ctx.push_stack(ValueKind::UNIT)?;
                Ok(())
            }
            ByteAction::WriteStringOrFail => {
                let _ = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::Text))?;
                self.uses_write = true;
                self.uses_memory = true;
                self.instr(ctx, format_args!("call 0"))?;
                self.fail_if(ctx, action)?;
                ctx.push_stack(ValueKind::UNIT)?;
                Ok(())
            }
        }
    }

    fn emit_call(
        &mut self,
        ctx: &mut FunctionCtx,
        target: usize,
        args: CallArgs,
        tail: bool,
    ) -> EmitResult<()> {
        let params_len = self
            .plan
            .bodies
            .get(target)
            .ok_or_else(|| self.invalid(ctx))?
            .params
            .len();
        match args {
            CallArgs::Stack => {
                if params_len != 1 {
                    return Err(self.invalid(ctx));
                }
                let expected = self.plan.bodies[target].params[0].kind;
                let _ = self.pop_expect(ctx, expected)?;
            }
            CallArgs::Empty => {
                if params_len != 0 {
                    return Err(self.invalid(ctx));
                }
            }
            CallArgs::Temps { start, len } => {
                if params_len != len as usize {
                    return Err(self.invalid(ctx));
                }
                for index in 0..len as usize {
                    let temp = *self
                        .plan
                        .call_args
                        .get(start as usize + index)
                        .ok_or_else(|| self.invalid(ctx))?;
                    let storage = self.ensure_temp(ctx, temp)?;
                    let expected = self.plan.bodies[target].params[index].kind;
                    if storage.kind != expected {
                        return Err(self.invalid(ctx));
                    }
                    self.load_storage(ctx, storage)?;
                }
            }
        }
        let result = self.invoke_target(ctx, target, tail)?;
        ctx.push_stack(result)?;
        Ok(())
    }

    fn emit_option_fold(
        &mut self,
        ctx: &mut FunctionCtx,
        target: usize,
        result: TempId,
        option: TempId,
        option_kind: ValueKind,
        result_kind: ValueKind,
    ) -> EmitResult<()> {
        let result_storage = self.ensure_temp(ctx, result)?;
        let option_storage = self.ensure_temp(ctx, option)?;
        if result_storage.kind != result_kind || option_storage.kind != option_kind {
            return Err(self.invalid(ctx));
        }
        let body = self
            .plan
            .bodies
            .get(target)
            .ok_or_else(|| self.invalid(ctx))?;
        if body.params.len() != 1 || body.result != result_kind {
            return Err(self.invalid(ctx));
        }
        match option_kind {
            ValueKind::OptionByte => {
                self.load_storage(ctx, option_storage)?;
                self.instr(ctx, format_args!("i32.const 256"))?;
                self.instr(ctx, format_args!("i32.ne"))?;
            }
            ValueKind::Managed(type_id) => {
                if !matches!(self.plan.types.key(type_id), TypeKey::Option(_)) {
                    return Err(self.invalid(ctx));
                }
                self.load_storage(ctx, option_storage)?;
                self.instr(ctx, format_args!("ref.is_null"))?;
                self.instr(ctx, format_args!("i32.eqz"))?;
            }
            _ => return Err(self.invalid(ctx)),
        }
        self.instr(ctx, format_args!("if"))?;
        match option_kind {
            ValueKind::OptionByte => self.load_storage(ctx, option_storage)?,
            ValueKind::Managed(type_id) => {
                let width = self.width(body.params[0].kind);
                for index in 0..width {
                    self.load_storage(ctx, option_storage)?;
                    self.instr(ctx, format_args!("ref.as_non_null"))?;
                    self.instr(
                        ctx,
                        format_args!("struct.get $t{} {}", type_id.0, index),
                    )?;
                }
            }
            _ => return Err(self.invalid(ctx)),
        }
        let produced = self.invoke_target(ctx, target, false)?;
        if produced != result_kind {
            return Err(self.invalid(ctx));
        }
        if result_kind != ValueKind::UNIT {
            self.store_storage(ctx, result_storage)?;
        }
        self.instr(ctx, format_args!("end"))?;
        self.load_storage(ctx, result_storage)?;
        ctx.push_stack(result_kind)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_list_map(
        &mut self,
        ctx: &mut FunctionCtx,
        target: usize,
        cur: TempId,
        rev: TempId,
        out: TempId,
        call: TempId,
        input: ValueKind,
        result: ValueKind,
    ) -> EmitResult<()> {
        let (target_params, target_result) = {
            let body = self
                .plan
                .bodies
                .get(target)
                .ok_or_else(|| self.invalid(ctx))?;
            (body.params.len(), body.result)
        };
        if target_params != 1 {
            return Err(self.invalid(ctx));
        }
        let ValueKind::Managed(input_id) = input else {
            return Err(self.invalid(ctx));
        };
        let ValueKind::Managed(result_id) = result else {
            return Err(self.invalid(ctx));
        };
        if !matches!(self.plan.types.key(input_id), TypeKey::List(_))
            || !matches!(self.plan.types.key(result_id), TypeKey::List(_))
        {
            return Err(self.invalid(ctx));
        }
        let elem_kind = self.plan.bodies[target].params[0].kind;
        let call_kind = self
            .plan
            .temps
            .get(call.0 as usize)
            .copied()
            .ok_or_else(|| self.invalid(ctx))?;
        if target_result != call_kind {
            return Err(self.invalid(ctx));
        }
        let cur_storage = self.ensure_temp(ctx, cur)?;
        let rev_storage = self.ensure_temp(ctx, rev)?;
        let out_storage = self.ensure_temp(ctx, out)?;
        let call_storage = self.ensure_temp(ctx, call)?;
        if cur_storage.kind != input
            || rev_storage.kind != result
            || out_storage.kind != result
            || call_storage.kind != target_result
        {
            return Err(self.invalid(ctx));
        }
        let head_fields = self.width(elem_kind);
        let out_head_fields = self.width(target_result);
        self.instr(ctx, format_args!("ref.null $t{}", result_id.0))?;
        self.store_storage(ctx, rev_storage)?;
        self.instr(ctx, format_args!("ref.null $t{}", result_id.0))?;
        self.store_storage(ctx, out_storage)?;
        let done = ctx.next_label;
        ctx.next_label += 1;
        let loop_label = ctx.next_label;
        ctx.next_label += 1;
        self.instr(ctx, format_args!("block $m{done}"))?;
        self.instr(ctx, format_args!("loop $l{loop_label}"))?;
        self.load_storage(ctx, cur_storage)?;
        self.instr(ctx, format_args!("ref.is_null"))?;
        self.instr(ctx, format_args!("br_if $m{done}"))?;
        for index in 0..head_fields {
            self.load_storage(ctx, cur_storage)?;
            self.instr(ctx, format_args!("ref.as_non_null"))?;
            self.instr(
                ctx,
                format_args!("struct.get $t{} {}", input_id.0, index),
            )?;
        }
        let produced = self.invoke_target(ctx, target, false)?;
        if produced != target_result {
            return Err(self.invalid(ctx));
        }
        if target_result != ValueKind::UNIT {
            self.store_storage(ctx, call_storage)?;
            self.load_storage(ctx, call_storage)?;
        }
        self.load_storage(ctx, rev_storage)?;
        self.instr(ctx, format_args!("struct.new $t{}", result_id.0))?;
        self.store_storage(ctx, rev_storage)?;
        self.load_storage(ctx, cur_storage)?;
        self.instr(ctx, format_args!("ref.as_non_null"))?;
        self.instr(
            ctx,
            format_args!("struct.get $t{} {}", input_id.0, head_fields),
        )?;
        self.store_storage(ctx, cur_storage)?;
        self.instr(ctx, format_args!("br $l{loop_label}"))?;
        self.instr(ctx, format_args!("end"))?;
        self.instr(ctx, format_args!("end"))?;
        let reverse_done = ctx.next_label;
        ctx.next_label += 1;
        let reverse_loop = ctx.next_label;
        ctx.next_label += 1;
        self.instr(ctx, format_args!("block $m{reverse_done}"))?;
        self.instr(ctx, format_args!("loop $l{reverse_loop}"))?;
        self.load_storage(ctx, rev_storage)?;
        self.instr(ctx, format_args!("ref.is_null"))?;
        self.instr(ctx, format_args!("br_if $m{reverse_done}"))?;
        for index in 0..out_head_fields {
            self.load_storage(ctx, rev_storage)?;
            self.instr(ctx, format_args!("ref.as_non_null"))?;
            self.instr(
                ctx,
                format_args!("struct.get $t{} {}", result_id.0, index),
            )?;
        }
        self.load_storage(ctx, out_storage)?;
        self.instr(ctx, format_args!("struct.new $t{}", result_id.0))?;
        self.store_storage(ctx, out_storage)?;
        self.load_storage(ctx, rev_storage)?;
        self.instr(ctx, format_args!("ref.as_non_null"))?;
        self.instr(
            ctx,
            format_args!("struct.get $t{} {}", result_id.0, out_head_fields),
        )?;
        self.store_storage(ctx, rev_storage)?;
        self.instr(ctx, format_args!("br $l{reverse_loop}"))?;
        self.instr(ctx, format_args!("end"))?;
        self.instr(ctx, format_args!("end"))?;
        self.load_storage(ctx, out_storage)?;
        ctx.push_stack(result)?;
        Ok(())
    }

    fn emit_list_fold(
        &mut self,
        ctx: &mut FunctionCtx,
        target: usize,
        acc: TempId,
        cur: TempId,
        call: TempId,
        result: ValueKind,
    ) -> EmitResult<()> {
        let target_result = self
            .plan
            .bodies
            .get(target)
            .ok_or_else(|| self.invalid(ctx))?
            .result;
        let target_params = self.plan.bodies[target].params.len();
        if target_params != 2 || target_result != result {
            return Err(self.invalid(ctx));
        }
        let acc_storage = self.ensure_temp(ctx, acc)?;
        let cur_storage = self.ensure_temp(ctx, cur)?;
        let call_storage = self.ensure_temp(ctx, call)?;
        if acc_storage.kind != result
            || call_storage.kind != result
            || call_storage.kind != target_result
        {
            return Err(self.invalid(ctx));
        }
        let ValueKind::Managed(input_id) = cur_storage.kind else {
            return Err(self.invalid(ctx));
        };
        if !matches!(self.plan.types.key(input_id), TypeKey::List(_)) {
            return Err(self.invalid(ctx));
        }
        let elem_kind = self.plan.bodies[target].params[1].kind;
        let head_fields = self.width(elem_kind);
        let done = ctx.next_label;
        ctx.next_label += 1;
        let loop_label = ctx.next_label;
        ctx.next_label += 1;
        self.instr(ctx, format_args!("block $m{done}"))?;
        self.instr(ctx, format_args!("loop $l{loop_label}"))?;
        self.load_storage(ctx, cur_storage)?;
        self.instr(ctx, format_args!("ref.is_null"))?;
        self.instr(ctx, format_args!("br_if $m{done}"))?;
        self.load_storage(ctx, acc_storage)?;
        for index in 0..head_fields {
            self.load_storage(ctx, cur_storage)?;
            self.instr(ctx, format_args!("ref.as_non_null"))?;
            self.instr(
                ctx,
                format_args!("struct.get $t{} {}", input_id.0, index),
            )?;
        }
        let produced = self.invoke_target(ctx, target, false)?;
        if produced != result {
            return Err(self.invalid(ctx));
        }
        if result != ValueKind::UNIT {
            self.store_storage(ctx, call_storage)?;
            self.load_storage(ctx, call_storage)?;
            self.store_storage(ctx, acc_storage)?;
        }
        self.load_storage(ctx, cur_storage)?;
        self.instr(ctx, format_args!("ref.as_non_null"))?;
        self.instr(
            ctx,
            format_args!("struct.get $t{} {}", input_id.0, head_fields),
        )?;
        self.store_storage(ctx, cur_storage)?;
        self.instr(ctx, format_args!("br $l{loop_label}"))?;
        self.instr(ctx, format_args!("end"))?;
        self.instr(ctx, format_args!("end"))?;
        self.load_storage(ctx, acc_storage)?;
        ctx.push_stack(result)?;
        Ok(())
    }

    fn emit_pattern(
        &mut self,
        ctx: &mut FunctionCtx,
        pattern: super::specialize::PatternId,
        storage: Storage,
        fail: Option<usize>,
    ) -> EmitResult<()> {
        let mut tasks: Vec<PatternWork> = Vec::new();
        self.push_pattern_work(
            ctx,
            &mut tasks,
            PatternWork::Match {
                pattern,
                storage,
                fail,
            },
        )?;
        while let Some(work) = tasks.pop() {
            ctx.release(1);
            match work {
                PatternWork::Project { storage, field, child, fail } => {
                    self.project(ctx, &mut tasks, storage, Some(field), child, fail)?;
                }
                PatternWork::Match {
                    pattern,
                    storage,
                    fail,
                } => {
                    let (kind, value, binding) = {
                        let plan = self
                            .plan
                            .patterns
                            .get(pattern.0 as usize)
                            .ok_or_else(|| self.invalid(ctx))?;
                        (plan.kind, plan.value, plan.binding)
                    };
                    if value != storage.kind {
                        return Err(self.invalid(ctx));
                    }
                    match kind {
                        PatternPlanKind::Tuple { start, len } => {
                            let TypeKey::Tuple(seq) = value.key(&self.plan.types) else {
                                return Err(self.invalid(ctx));
                            };
                            let fields = self.plan.types.sequence(seq);
                            if fields.len() != len as usize {
                                return Err(self.invalid(ctx));
                            }
                            for (i, &ty) in fields.iter().enumerate().rev() {
                                let child = *self.plan.pattern_fields.get(start as usize + i)
                                    .ok_or_else(|| self.invalid(ctx))?;
                                if child.0 >= pattern.0 || self.plan.patterns[child.0 as usize].value
                                    != self.plan.types.kind_of_id(ty) {
                                    return Err(self.invalid(ctx));
                                }
                                self.charge(1)?;
                                if !matches!(self.plan.patterns[child.0 as usize].kind,
                                    PatternPlanKind::Bind { named: false }) {
                                    self.push_pattern_work(ctx, &mut tasks, PatternWork::Project {
                                        storage, field: i, child, fail,
                                    })?;
                                }
                            }
                        }
                        PatternPlanKind::Constructor(id, payload) => {
                            let ValueKind::Managed(ty) = value else {
                                return Err(self.invalid(ctx));
                            };
                            let TypeKey::Nominal(seq) = self.plan.types.key(ty) else {
                                return Err(self.invalid(ctx));
                            };
                            if self.plan.types.declaration(seq) != Some(id.declaration()) {
                                return Err(self.invalid(ctx));
                            }
                            if let Some(label) = fail {
                                self.load_storage(ctx, storage)?;
                                self.instr(ctx, format_args!("struct.get $t{} 1", ty.0))?;
                                self.instr(ctx, format_args!("i32.const {}", id.ordinal()))?;
                                self.instr(ctx, format_args!("i32.ne br_if $a{label}"))?;
                            }
                            if let Some(child) = payload {
                                if child.0 >= pattern.0 {
                                    return Err(self.invalid(ctx));
                                }
                                self.project(ctx, &mut tasks, storage, None, child, fail)?;
                            }
                        }
                        PatternPlanKind::Bind { named } => {
                            if named {
                                let Some(binding) = binding else {
                                    return Err(self.invalid(ctx));
                                };
                                let destination = self.bind_storage(ctx, binding, value)?;
                                self.load_storage(ctx, storage)?;
                                self.store_storage(ctx, destination)?;
                            }
                        }
                        PatternPlanKind::Bool(expected) => {
                            let fail = fail.ok_or_else(|| self.invalid(ctx))?;
                            if value != ValueKind::Scalar(crate::ir::Scalar::Bool) {
                                return Err(self.invalid(ctx));
                            }
                            self.load_storage(ctx, storage)?;
                            self.instr(
                                ctx,
                                format_args!("i32.const {}", if expected { 1 } else { 0 }),
                            )?;
                            self.instr(ctx, format_args!("i32.ne"))?;
                            self.instr(ctx, format_args!("br_if $a{fail}"))?;
                        }
                        PatternPlanKind::None => {
                            let fail = fail.ok_or_else(|| self.invalid(ctx))?;
                            match value {
                                ValueKind::OptionByte => {
                                    self.load_storage(ctx, storage)?;
                                    self.instr(ctx, format_args!("i32.const 256"))?;
                                    self.instr(ctx, format_args!("i32.ne"))?;
                                }
                                ValueKind::Managed(type_id)
                                    if matches!(self.plan.types.key(type_id), TypeKey::Option(_)) =>
                                {
                                    self.load_storage(ctx, storage)?;
                                    self.instr(ctx, format_args!("ref.is_null"))?;
                                    self.instr(ctx, format_args!("i32.eqz"))?;
                                }
                                _ => return Err(self.invalid(ctx)),
                            }
                            self.instr(ctx, format_args!("br_if $a{fail}"))?;
                        }
                        PatternPlanKind::Some(child) => {
                            let fail = fail.ok_or_else(|| self.invalid(ctx))?;
                            match value {
                                ValueKind::OptionByte => {
                                    self.load_storage(ctx, storage)?;
                                    self.instr(ctx, format_args!("i32.const 256"))?;
                                    self.instr(ctx, format_args!("i32.eq"))?;
                                    self.instr(ctx, format_args!("br_if $a{fail}"))?;
                                    if child.0 >= pattern.0 {
                                        return Err(self.invalid(ctx));
                                    }
                                    let child_kind = self
                                        .plan
                                        .patterns
                                        .get(child.0 as usize)
                                        .ok_or_else(|| self.invalid(ctx))?
                                        .value;
                                    if child_kind != ValueKind::Byte {
                                        return Err(self.invalid(ctx));
                                    }
                                    let child_storage = Storage {
                                        kind: ValueKind::Byte,
                                        locals: storage.locals,
                                        len: storage.len,
                                    };
                                    self.push_pattern_work(
                                        ctx,
                                        &mut tasks,
                                        PatternWork::Match {
                                            pattern: child,
                                            storage: child_storage,
                                            fail: Some(fail),
                                        },
                                    )?;
                                }
                                ValueKind::Managed(type_id) => {
                                    if !matches!(self.plan.types.key(type_id), TypeKey::Option(_)) {
                                        return Err(self.invalid(ctx));
                                    }
                                    self.load_storage(ctx, storage)?;
                                    self.instr(ctx, format_args!("ref.is_null"))?;
                                    self.instr(ctx, format_args!("br_if $a{fail}"))?;
                                    if child.0 >= pattern.0 {
                                        return Err(self.invalid(ctx));
                                    }
                                    let child_kind = self
                                        .plan
                                        .patterns
                                        .get(child.0 as usize)
                                        .ok_or_else(|| self.invalid(ctx))?
                                        .value;
                                    let child_storage = self.alloc_storage(ctx, child_kind)?;
                                    let fields = self.width(child_kind);
                                    for index in 0..fields {
                                        self.load_storage(ctx, storage)?;
                                        self.instr(ctx, format_args!("ref.as_non_null"))?;
                                        self.instr(
                                            ctx,
                                            format_args!(
                                                "struct.get $t{} {}",
                                                type_id.0, index
                                            ),
                                        )?;
                                        self.instr(
                                            ctx,
                                            format_args!(
                                                "local.set {}",
                                                child_storage.locals[index]
                                            ),
                                        )?;
                                    }
                                    self.push_pattern_work(
                                        ctx,
                                        &mut tasks,
                                        PatternWork::Match {
                                            pattern: child,
                                            storage: child_storage,
                                            fail: Some(fail),
                                        },
                                    )?;
                                }
                                _ => return Err(self.invalid(ctx)),
                            }
                        }
                        PatternPlanKind::Pair(left, right) => {
                            let ValueKind::Managed(type_id) = value else {
                                return Err(self.invalid(ctx));
                            };
                            if !matches!(self.plan.types.key(type_id), TypeKey::Pair(..)) {
                                return Err(self.invalid(ctx));
                            }
                            if left.0 >= pattern.0 || right.0 >= pattern.0 {
                                return Err(self.invalid(ctx));
                            }
                            let left_kind = self
                                .plan
                                .patterns
                                .get(left.0 as usize)
                                .ok_or_else(|| self.invalid(ctx))?
                                .value;
                            let right_kind = self
                                .plan
                                .patterns
                                .get(right.0 as usize)
                                .ok_or_else(|| self.invalid(ctx))?
                                .value;
                            let left_fields = self.width(left_kind);
                            let right_fields = self.width(right_kind);
                            let left_storage = self.alloc_storage(ctx, left_kind)?;
                            let right_storage = self.alloc_storage(ctx, right_kind)?;
                            for index in 0..left_fields {
                                self.load_storage(ctx, storage)?;
                                self.instr(ctx, format_args!("ref.as_non_null"))?;
                                self.instr(
                                    ctx,
                                    format_args!(
                                        "struct.get $t{} {}",
                                        type_id.0, index
                                    ),
                                )?;
                                self.instr(
                                    ctx,
                                    format_args!(
                                        "local.set {}",
                                        left_storage.locals[index]
                                    ),
                                )?;
                            }
                            self.push_pattern_work(
                                ctx,
                                &mut tasks,
                                PatternWork::ExtractThenMatch {
                                    source: storage,
                                    type_id,
                                    offset: left_fields,
                                    count: right_fields,
                                    destination: right_storage,
                                    pattern: right,
                                    fail,
                                },
                            )?;
                            self.push_pattern_work(
                                ctx,
                                &mut tasks,
                                PatternWork::Match {
                                    pattern: left,
                                    storage: left_storage,
                                    fail,
                                },
                            )?;
                        }
                        PatternPlanKind::EmptyList => {
                            let fail = fail.ok_or_else(|| self.invalid(ctx))?;
                            self.load_storage(ctx, storage)?;
                            self.instr(ctx, format_args!("ref.is_null"))?;
                            self.instr(ctx, format_args!("i32.eqz"))?;
                            self.instr(ctx, format_args!("br_if $a{fail}"))?;
                        }
                        PatternPlanKind::Cons(head, tail) => {
                            let fail = fail.ok_or_else(|| self.invalid(ctx))?;
                            let ValueKind::Managed(type_id) = value else {
                                return Err(self.invalid(ctx));
                            };
                            if !matches!(self.plan.types.key(type_id), TypeKey::List(_)) {
                                return Err(self.invalid(ctx));
                            }
                            self.load_storage(ctx, storage)?;
                            self.instr(ctx, format_args!("ref.is_null"))?;
                            self.instr(ctx, format_args!("br_if $a{fail}"))?;
                            if head.0 >= pattern.0 || tail.0 >= pattern.0 {
                                return Err(self.invalid(ctx));
                            }
                            let head_kind = self
                                .plan
                                .patterns
                                .get(head.0 as usize)
                                .ok_or_else(|| self.invalid(ctx))?
                                .value;
                            let head_fields = self.width(head_kind);
                            let head_storage = self.alloc_storage(ctx, head_kind)?;
                            for index in 0..head_fields {
                                self.load_storage(ctx, storage)?;
                                self.instr(ctx, format_args!("ref.as_non_null"))?;
                                self.instr(
                                    ctx,
                                    format_args!(
                                        "struct.get $t{} {}",
                                        type_id.0, index
                                    ),
                                )?;
                                self.instr(
                                    ctx,
                                    format_args!(
                                        "local.set {}",
                                        head_storage.locals[index]
                                    ),
                                )?;
                            }
                            self.push_pattern_work(
                                ctx,
                                &mut tasks,
                                PatternWork::ConsTail {
                                    source: storage,
                                    type_id,
                                    offset: head_fields,
                                    kind: value,
                                    pattern: tail,
                                    fail: Some(fail),
                                },
                            )?;
                            self.push_pattern_work(
                                ctx,
                                &mut tasks,
                                PatternWork::Match {
                                    pattern: head,
                                    storage: head_storage,
                                    fail: Some(fail),
                                },
                            )?;
                        }
                    }
                }
                PatternWork::ExtractThenMatch {
                    source,
                    type_id,
                    offset,
                    count,
                    destination,
                    pattern,
                    fail,
                } => {
                    for index in 0..count {
                        self.load_storage(ctx, source)?;
                        self.instr(ctx, format_args!("ref.as_non_null"))?;
                        self.instr(
                            ctx,
                            format_args!("struct.get $t{} {}", type_id.0, offset + index),
                        )?;
                        self.instr(
                            ctx,
                            format_args!("local.set {}", destination.locals[index]),
                        )?;
                    }
                    self.push_pattern_work(
                        ctx,
                        &mut tasks,
                        PatternWork::Match {
                            pattern,
                            storage: destination,
                            fail,
                        },
                    )?;
                }
                PatternWork::ConsTail {
                    source,
                    type_id,
                    offset,
                    kind,
                    pattern,
                    fail,
                } => {
                    let tail_storage = self.alloc_storage(ctx, kind)?;
                    self.load_storage(ctx, source)?;
                    self.instr(ctx, format_args!("ref.as_non_null"))?;
                    self.instr(
                        ctx,
                        format_args!("struct.get $t{} {}", type_id.0, offset),
                    )?;
                    self.instr(
                        ctx,
                        format_args!("local.set {}", tail_storage.locals[0]),
                    )?;
                    self.push_pattern_work(
                        ctx,
                        &mut tasks,
                        PatternWork::Match {
                            pattern,
                            storage: tail_storage,
                            fail,
                        },
                    )?;
                }
            }
        }
        Ok(())
    }
}
