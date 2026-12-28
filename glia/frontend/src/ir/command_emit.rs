impl<'p, 'w> Emitter<'p, 'w> {
    fn emit_action(&mut self, ctx: &mut FunctionCtx, action: &Action<'p>) -> EmitResult<()> {
        match action {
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
            Action::Bind(def, kind) => {
                let actual = self.pop_expect(ctx, *kind)?;
                if actual != *kind {
                    return Err(self.invalid(ctx));
                }
                if def.discard {
                    self.drop_kind(ctx, *kind)
                } else {
                    let storage = self.bind_storage(ctx, def.binding, *kind)?;
                    self.store_storage(ctx, storage)
                }
            }
            Action::Discard(kind) => {
                let actual = self.pop_expect(ctx, *kind)?;
                self.drop_kind(ctx, actual)
            }
            Action::SaveLeft(_) => {
                if ctx.stack.is_empty() {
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
            Action::TempLoad(temp) => {
                let storage = self.ensure_temp(ctx, *temp)?;
                let kind = storage.kind;
                self.load_storage(ctx, storage)?;
                ctx.push_stack(kind)?;
                Ok(())
            }
            Action::ListBuild {
                start,
                len,
                tail,
                acc,
                kind,
            } => self.emit_list_build(ctx, *start, *len, *tail, *acc, *kind),
            Action::PatternBind {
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
                node: _,
                subject,
                result,
            } => {
                let base = ctx.stack.len();
                let done = ctx.next_label;
                ctx.next_label += 1;
                self.append_str(&mut ctx.body, "    block")?;
                self.fmt_append(&mut ctx.body, format_args!(" $m{done}"))?;
                self.append_result_header(&mut ctx.body, *result)?;
                self.append_str(&mut ctx.body, "\n")?;
                ctx.push_frame(Frame::Match {
                    base,
                    result: *result,
                    done,
                    subject: *subject,
                })?;
                Ok(())
            }
            Action::MatchArmStart {
                node: _,
                arm: _,
                pattern,
                subject: _,
            } => {
                let Some(Frame::Match { base, subject, .. }) = ctx.frames.last().copied() else {
                    return Err(self.invalid(ctx));
                };
                let fail = ctx.next_label;
                ctx.next_label += 1;
                self.instr(ctx, format_args!("block $a{fail}"))?;
                ctx.push_frame(Frame::Arm { base, fail })?;
                let storage = self.ensure_temp(ctx, subject)?;
                self.emit_pattern(ctx, *pattern, storage, Some(fail))
            }
            Action::MatchArmEnd {
                node: _,
                arm: _,
                result,
            } => {
                if ctx.frames.len() < 2 {
                    return Err(self.invalid(ctx));
                }
                let Some(Frame::Arm { base, .. }) = ctx.frames.last().copied() else {
                    return Err(self.invalid(ctx));
                };
                let Frame::Match { done, .. } = ctx.frames[ctx.frames.len() - 2] else {
                    return Err(self.invalid(ctx));
                };
                if ctx.stack.len() != base + 1 || ctx.stack[base] != *result {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("br $m{done}"))?;
                self.instr(ctx, format_args!("end"))?;
                ctx.stack.truncate(base);
                ctx.frames.pop();
                Ok(())
            }
            Action::MatchEnd {
                node: _,
                result,
            } => {
                let Some(Frame::Match { base, .. }) = ctx.frames.last().copied() else {
                    return Err(self.invalid(ctx));
                };
                self.instr(ctx, format_args!("unreachable"))?;
                self.instr(ctx, format_args!("end"))?;
                ctx.stack.truncate(base);
                ctx.push_stack(*result)?;
                ctx.frames.pop();
                Ok(())
            }
            Action::PairProject {
                site: _,
                field,
                pair,
                result,
            } => self.emit_pair_project(ctx, *field, *pair, *result),
            Action::BeginRhs(_) => {
                if ctx.stack.last() != Some(&ValueKind::Scalar(crate::ir::Scalar::I32)) {
                    return Err(self.invalid(ctx));
                }
                Ok(())
            }
            Action::Arithmetic(step) => self.emit_arithmetic(ctx, step),
            Action::CompareLeft(_, kind) => {
                if ctx.stack.last() != Some(kind) {
                    return Err(self.invalid(ctx));
                }
                Ok(())
            }
            Action::Compare(node, kind) => self.emit_compare(ctx, node, *kind),
            Action::If(action) => self.emit_if(ctx, *action),
            Action::ShortCircuit(action) => self.emit_short_circuit(ctx, *action),
            Action::PipeSuspend { stage: _, input } => {
                if ctx.stack.last() != Some(input) {
                    return Err(self.invalid(ctx));
                }
                Ok(())
            }
            Action::PipeCall {
                stage: _,
                target,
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
                let produced = self.invoke_target(ctx, *target)?;
                if produced != *result {
                    return Err(self.invalid(ctx));
                }
                ctx.push_stack(*result)?;
                Ok(())
            }
            Action::Byte(action) => self.emit_byte_action(ctx, *action),
            Action::OptionFold {
                node: _,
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
                node: _,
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
                node: _,
                target,
                acc,
                cur,
                call,
                result,
            } => self.emit_list_fold(ctx, *target, *acc, *cur, *call, *result),
            Action::Call {
                node: _,
                target,
                args,
            } => self.emit_call(ctx, *target, *args),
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
            Op::String(text) => {
                if kind != ValueKind::Scalar(crate::ir::Scalar::Text) {
                    return Err(self.invalid(ctx));
                }
                let (offset, len) = self.string_range(text)?;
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
        _node: &'p Node<'p>,
        pair: ValueKind,
    ) -> EmitResult<()> {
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
                let left_kind = {
                    let key = self.plan.types.key(type_id);
                    let TypeKey::Pair(left, _) = key else {
                        return Err(self.invalid(ctx));
                    };
                    self.plan.types.kind_of_id(left)
                };
                left_kind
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
            ValueKind::Byte | ValueKind::Scalar(crate::ir::Scalar::Bool) => {
                let instruction = match comparison {
                    Comparison::Equal => "i32.eq",
                    Comparison::NotEqual => "i32.ne",
                    _ => return Err(self.invalid(ctx)),
                };
                self.instr(ctx, format_args!("{instruction}"))?;
            }
            ValueKind::Scalar(crate::ir::Scalar::Text) => {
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
            IfAction::Begin(_node, kind) => {
                let _ = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::Bool))?;
                let base = ctx.stack.len();
                self.append_str(&mut ctx.body, "    if")?;
                self.append_result_header(&mut ctx.body, kind)?;
                self.append_str(&mut ctx.body, "\n")?;
                ctx.push_frame(Frame::If {
                    base,
                    kind,
                    else_seen: false,
                })?;
                Ok(())
            }
            IfAction::Else(_node, kind) => {
                let Some(Frame::If {
                    base,
                    kind: frame_kind,
                    else_seen,
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if frame_kind != kind
                    || else_seen
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != kind
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("else"))?;
                ctx.stack.truncate(base);
                if let Some(Frame::If { else_seen, .. }) = ctx.frames.last_mut() {
                    *else_seen = true;
                }
                Ok(())
            }
            IfAction::End(_node, kind) => {
                let Some(Frame::If {
                    base,
                    kind: frame_kind,
                    else_seen,
                }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if frame_kind != kind
                    || !else_seen
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != kind
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("end"))?;
                ctx.stack.truncate(base);
                ctx.push_stack(kind)?;
                ctx.frames.pop();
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
            ShortCircuitAction::Begin(_) => {
                let _ = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::Bool))?;
                let base = ctx.stack.len();
                self.instr(ctx, format_args!("if (result i32)"))?;
                ctx.push_frame(Frame::ShortCircuit {
                    base,
                    else_seen: false,
                })?;
                Ok(())
            }
            ShortCircuitAction::Value(_, value) => {
                self.instr(
                    ctx,
                    format_args!("i32.const {}", if value { 1 } else { 0 }),
                )?;
                ctx.push_stack(ValueKind::Scalar(crate::ir::Scalar::Bool))?;
                Ok(())
            }
            ShortCircuitAction::Else(_) => {
                let Some(Frame::ShortCircuit { base, else_seen }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                if else_seen
                    || ctx.stack.len() != base + 1
                    || ctx.stack[base] != ValueKind::Scalar(crate::ir::Scalar::Bool)
                {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("else"))?;
                ctx.stack.truncate(base);
                if let Some(Frame::ShortCircuit { else_seen, .. }) = ctx.frames.last_mut() {
                    *else_seen = true;
                }
                Ok(())
            }
            ShortCircuitAction::End(_) => {
                let Some(Frame::ShortCircuit { base, else_seen }) = ctx.frames.last().copied()
                else {
                    return Err(self.invalid(ctx));
                };
                let boolean = ValueKind::Scalar(crate::ir::Scalar::Bool);
                if !else_seen || ctx.stack.len() != base + 1 || ctx.stack[base] != boolean {
                    return Err(self.invalid(ctx));
                }
                self.instr(ctx, format_args!("end"))?;
                ctx.stack.truncate(base);
                ctx.push_stack(boolean)?;
                ctx.frames.pop();
                Ok(())
            }
        }
    }

    fn emit_byte_action(&mut self, ctx: &mut FunctionCtx, action: ByteAction) -> EmitResult<()> {
        match action {
            ByteAction::OfI32 { .. } => {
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
            ByteAction::ByteToI32 { .. } => {
                let _ = self.pop_expect(ctx, ValueKind::Byte)?;
                ctx.push_stack(ValueKind::Scalar(crate::ir::Scalar::I32))?;
                Ok(())
            }
            ByteAction::ReadOrFail(_) => {
                let _ = self.pop_expect(ctx, ValueKind::UNIT)?;
                self.uses_read = true;
                self.uses_memory = true;
                let temp = self.alloc_storage(ctx, ValueKind::OptionByte)?;
                self.instr(ctx, format_args!("call $byte"))?;
                self.store_storage(ctx, temp)?;
                self.load_storage(ctx, temp)?;
                self.instr(ctx, format_args!("i32.const -1"))?;
                self.instr(ctx, format_args!("i32.eq"))?;
                self.instr(ctx, format_args!("if"))?;
                self.instr(ctx, format_args!("i32.const 1"))?;
                self.instr(ctx, format_args!("global.set $failed"))?;
                self.instr(ctx, format_args!("end"))?;
                self.failure_check(ctx)?;
                self.load_storage(ctx, temp)?;
                ctx.push_stack(ValueKind::OptionByte)?;
                Ok(())
            }
            ByteAction::WriteOrFail(_) => {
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
                self.instr(ctx, format_args!("if"))?;
                self.instr(ctx, format_args!("i32.const 1"))?;
                self.instr(ctx, format_args!("global.set $failed"))?;
                self.instr(ctx, format_args!("end"))?;
                self.failure_check(ctx)?;
                ctx.push_stack(ValueKind::UNIT)?;
                Ok(())
            }
            ByteAction::WriteStringOrFail(_) => {
                let _ = self.pop_expect(ctx, ValueKind::Scalar(crate::ir::Scalar::Text))?;
                self.uses_write = true;
                self.uses_memory = true;
                self.instr(ctx, format_args!("call 0"))?;
                self.instr(ctx, format_args!("if"))?;
                self.instr(ctx, format_args!("i32.const 1"))?;
                self.instr(ctx, format_args!("global.set $failed"))?;
                self.instr(ctx, format_args!("end"))?;
                self.failure_check(ctx)?;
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
        let result = self.invoke_target(ctx, target)?;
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
        let produced = self.invoke_target(ctx, target)?;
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
        let produced = self.invoke_target(ctx, target)?;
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
        let produced = self.invoke_target(ctx, target)?;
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
        let (kind, value, binding) = {
            let plan = self
                .plan
                .patterns
                .get(pattern.0 as usize)
                .ok_or_else(|| self.invalid(ctx))?;
            (plan.kind, plan.value, plan.binding)
        };
        match kind {
            PatternPlanKind::Bind { named } => {
                if named {
                    let Some(binding) = binding else {
                        return Err(self.invalid(ctx));
                    };
                    let destination = self.bind_storage(ctx, binding, value)?;
                    self.load_storage(ctx, storage)?;
                    self.store_storage(ctx, destination)?;
                }
                Ok(())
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
                Ok(())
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
                Ok(())
            }
            PatternPlanKind::Some(child) => {
                let fail = fail.ok_or_else(|| self.invalid(ctx))?;
                match value {
                    ValueKind::OptionByte => {
                        self.load_storage(ctx, storage)?;
                        self.instr(ctx, format_args!("i32.const 256"))?;
                        self.instr(ctx, format_args!("i32.eq"))?;
                        self.instr(ctx, format_args!("br_if $a{fail}"))?;
                        let child_kind = self.plan.patterns[child.0 as usize].value;
                        if child_kind != ValueKind::Byte {
                            return Err(self.invalid(ctx));
                        }
                        let child_storage = Storage {
                            kind: ValueKind::Byte,
                            locals: storage.locals,
                            len: storage.len,
                        };
                        self.emit_pattern(ctx, child, child_storage, Some(fail))
                    }
                    ValueKind::Managed(type_id) => {
                        if !matches!(self.plan.types.key(type_id), TypeKey::Option(_)) {
                            return Err(self.invalid(ctx));
                        }
                        self.load_storage(ctx, storage)?;
                        self.instr(ctx, format_args!("ref.is_null"))?;
                        self.instr(ctx, format_args!("br_if $a{fail}"))?;
                        let child_kind = self.plan.patterns[child.0 as usize].value;
                        let child_storage = self.alloc_storage(ctx, child_kind)?;
                        let fields = self.width(child_kind);
                        for index in 0..fields {
                            self.load_storage(ctx, storage)?;
                            self.instr(ctx, format_args!("ref.as_non_null"))?;
                            self.instr(
                                ctx,
                                format_args!("struct.get $t{} {}", type_id.0, index),
                            )?;
                            self.instr(
                                ctx,
                                format_args!("local.set {}", child_storage.locals[index]),
                            )?;
                        }
                        self.emit_pattern(ctx, child, child_storage, Some(fail))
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
                let left_kind = self.plan.patterns[left.0 as usize].value;
                let right_kind = self.plan.patterns[right.0 as usize].value;
                let left_fields = self.width(left_kind);
                let right_fields = self.width(right_kind);
                let left_storage = self.alloc_storage(ctx, left_kind)?;
                let right_storage = self.alloc_storage(ctx, right_kind)?;
                for index in 0..left_fields {
                    self.load_storage(ctx, storage)?;
                    self.instr(ctx, format_args!("ref.as_non_null"))?;
                    self.instr(
                        ctx,
                        format_args!("struct.get $t{} {}", type_id.0, index),
                    )?;
                    self.instr(
                        ctx,
                        format_args!("local.set {}", left_storage.locals[index]),
                    )?;
                }
                self.emit_pattern(ctx, left, left_storage, fail)?;
                for index in 0..right_fields {
                    self.load_storage(ctx, storage)?;
                    self.instr(ctx, format_args!("ref.as_non_null"))?;
                    self.instr(
                        ctx,
                        format_args!(
                            "struct.get $t{} {}",
                            type_id.0,
                            left_fields + index
                        ),
                    )?;
                    self.instr(
                        ctx,
                        format_args!("local.set {}", right_storage.locals[index]),
                    )?;
                }
                self.emit_pattern(ctx, right, right_storage, fail)
            }
            PatternPlanKind::EmptyList => {
                let fail = fail.ok_or_else(|| self.invalid(ctx))?;
                self.load_storage(ctx, storage)?;
                self.instr(ctx, format_args!("ref.is_null"))?;
                self.instr(ctx, format_args!("i32.eqz"))?;
                self.instr(ctx, format_args!("br_if $a{fail}"))?;
                Ok(())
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
                let head_kind = self.plan.patterns[head.0 as usize].value;
                let head_fields = self.width(head_kind);
                let head_storage = self.alloc_storage(ctx, head_kind)?;
                for index in 0..head_fields {
                    self.load_storage(ctx, storage)?;
                    self.instr(ctx, format_args!("ref.as_non_null"))?;
                    self.instr(
                        ctx,
                        format_args!("struct.get $t{} {}", type_id.0, index),
                    )?;
                    self.instr(
                        ctx,
                        format_args!("local.set {}", head_storage.locals[index]),
                    )?;
                }
                self.emit_pattern(ctx, head, head_storage, Some(fail))?;
                let tail_storage = self.alloc_storage(ctx, value)?;
                self.load_storage(ctx, storage)?;
                self.instr(ctx, format_args!("ref.as_non_null"))?;
                self.instr(
                    ctx,
                    format_args!("struct.get $t{} {}", type_id.0, head_fields),
                )?;
                self.instr(
                    ctx,
                    format_args!("local.set {}", tail_storage.locals[0]),
                )?;
                self.emit_pattern(ctx, tail, tail_storage, Some(fail))
            }
        }
    }
}
