//! Private command representation. A tuple uses one privately initialized array element
//! per logical field. A variant stores the checked ordinal and active field.
//! No reference or type index crosses the command boundary.
use super::super::specialize::PatternId;
use super::PatternWork;
use super::*;

pub(super) const FIELD: &str = "
    (type $field (struct (field (ref null eq)) (field i32) (field i32) (field i32)))
";

impl Emitter<'_, '_> {
    // Field discriminator -1 denotes a scalar, -2 a byte-exact string.
    // A nonnegative discriminator is the ground managed type index.
    fn pack(&mut self, ctx: &mut FunctionCtx, slot: Storage) -> EmitResult<()> {
        match slot.kind {
            ValueKind::Managed(id) => {
                self.load_storage(ctx, slot)?;
                self.instr(
                    ctx,
                    format_args!("i32.const 0 i32.const 0 i32.const {}", id.0),
                )?;
            }
            kind => {
                self.instr(ctx, format_args!("ref.null eq"))?;
                self.load_storage(ctx, slot)?;
                for _ in self.width(kind)..2 {
                    self.instr(ctx, format_args!("i32.const 0"))?;
                }
                let code = if kind == ValueKind::TEXT { -2 } else { -1 };
                self.instr(ctx, format_args!("i32.const {code}"))?;
            }
        }
        self.instr(ctx, format_args!("struct.new $field"))
    }

    pub(super) fn tuple(&mut self, ctx: &mut FunctionCtx, kind: ValueKind) -> EmitResult<()> {
        let ValueKind::Managed(id) = kind else {
            return Err(self.invalid(ctx));
        };
        let TypeKey::Tuple(seq) = self.plan.types.key(id) else {
            return Err(self.invalid(ctx));
        };
        let fields = self.plan.types.sequence(seq);
        // The array cannot escape during initialization. Avoid the engine's
        // array.new_fixed operand count ceiling for wide products.
        let tuple = self.alloc_storage(ctx, kind)?;
        self.instr(
            ctx,
            format_args!("i32.const {} array.new_default $t{}", fields.len(), id.0),
        )?;
        self.store_storage(ctx, tuple)?;
        for (i, &ty) in fields.iter().enumerate().rev() {
            let field = self.plan.types.kind_of_id(ty);
            self.pop_expect(ctx, field)?;
            let slot = self.alloc_storage(ctx, field)?;
            self.store_storage(ctx, slot)?;
            self.load_storage(ctx, tuple)?;
            self.instr(ctx, format_args!("i32.const {i}"))?;
            self.pack(ctx, slot)?;
            self.instr(ctx, format_args!("array.set $t{}", id.0))?;
        }
        self.load_storage(ctx, tuple)?;
        ctx.push_stack(kind)
    }

    pub(super) fn construct(
        &mut self,
        ctx: &mut FunctionCtx,
        kind: ValueKind,
        constructor: crate::types::ConstructorId,
        payload: Option<ValueKind>,
    ) -> EmitResult<()> {
        let ValueKind::Managed(id) = kind else {
            return Err(self.invalid(ctx));
        };
        if !matches!(self.plan.types.key(id),TypeKey::Nominal(seq) if self.plan.types.declaration(seq)==Some(constructor.declaration()))
        {
            return Err(self.invalid(ctx));
        }
        if let Some(child) = payload {
            self.pop_expect(ctx, child)?;
            let slot = self.alloc_storage(ctx, child)?;
            self.store_storage(ctx, slot)?;
            self.pack(ctx, slot)?;
        } else {
            self.instr(ctx, format_args!("ref.null $field"))?;
        }
        self.instr(
            ctx,
            format_args!("i32.const {} struct.new $t{}", constructor.ordinal(), id.0),
        )?;
        ctx.push_stack(kind)
    }

    pub(super) fn project(
        &mut self,
        ctx: &mut FunctionCtx,
        tasks: &mut Vec<PatternWork>,
        storage: Storage,
        field: Option<usize>,
        child: PatternId,
        fail: Option<usize>,
    ) -> EmitResult<()> {
        let ValueKind::Managed(id) = storage.kind else {
            return Err(self.invalid(ctx));
        };
        let kind = self
            .plan
            .patterns
            .get(child.0 as usize)
            .ok_or_else(|| self.invalid(ctx))?
            .value;
        let destination = self.alloc_storage(ctx, kind)?;
        for index in 0..self.width(kind) {
            self.load_storage(ctx, storage)?;
            if let Some(i) = field {
                self.instr(ctx, format_args!("i32.const {i} array.get $t{}", id.0))?;
            } else {
                self.instr(ctx, format_args!("struct.get $t{} 0", id.0))?;
            }
            if let ValueKind::Managed(inner) = kind {
                self.instr(
                    ctx,
                    format_args!("struct.get $field 0 ref.cast (ref null $t{})", inner.0),
                )?;
            } else {
                self.instr(ctx, format_args!("struct.get $field {}", index + 1))?;
            }
        }
        self.store_storage(ctx, destination)?;
        self.push_pattern_work(
            ctx,
            tasks,
            PatternWork::Match {
                pattern: child,
                storage: destination,
                fail,
            },
        )
    }
}
