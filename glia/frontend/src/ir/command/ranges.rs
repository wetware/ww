//! Helpers operate only on immutable, compiler-owned ranges. Include each
//! helper once, before generated functions, so numeric call indices stay valid.
use super::*;
use crate::analysis::RangeOp::{self, *};
use crate::ir::Scalar;

#[derive(Default)]
pub(super) struct Helpers {
    get: bool,
    runes: bool,
    utf8: bool,
}

impl Helpers {
    pub(super) fn require(&mut self, op: RangeOp) {
        match op {
            StringGet | BytesGet => self.get = true,
            RuneCount => self.runes = true,
            IsUtf8 => self.utf8 = true,
            StringLen | BytesLen | StringBytes => {}
        }
    }

    pub(super) fn count(&self) -> usize {
        usize::from(self.get) + usize::from(self.runes) + usize::from(self.utf8)
    }
}

impl Emitter<'_, '_> {
    pub(super) fn emit_range(&mut self, ctx: &mut FunctionCtx, op: RangeOp) -> EmitResult<()> {
        let (input, indexed, output) = op.layout();
        if indexed {
            self.pop_expect(ctx, ValueKind::Scalar(Scalar::I32))?;
        }
        self.pop_expect(ctx, input)?;
        match op {
            StringBytes => {} // Same two slots, no validation or payload copy.
            StringLen | BytesLen => {
                let tmp = self.alloc_storage(ctx, output)?;
                self.store_storage(ctx, tmp)?;
                self.instr(ctx, format_args!("drop"))?;
                self.load_storage(ctx, tmp)?;
            }
            StringGet | BytesGet => self.instr(ctx, format_args!("call $range_get"))?,
            RuneCount => self.instr(ctx, format_args!("call $rune_count"))?,
            IsUtf8 => self.instr(ctx, format_args!("call $is_utf8"))?,
        }
        ctx.push_stack(output)
    }

    pub(super) fn range_helpers(&mut self, out: &mut String) -> EmitResult<()> {
        for (used, slots, code) in [
            (self.ranges.get, 3, GET),
            (self.ranges.runes, 3, RUNES),
            (self.ranges.utf8, 6, UTF8),
        ] {
            if used {
                if slots > self.limits.locals {
                    return Err(LocalLimit);
                }
                self.append_str(out, code)?;
            }
        }
        Ok(())
    }
}

// Unsigned bounds reject negative indices. 256 encodes None.
const GET: &str = r#"  (func $range_get (param i32 i32 i32) (result i32)
    (if (result i32) (i32.lt_u (local.get 2) (local.get 1))
      (then (i32.load8_u (i32.add (local.get 0) (local.get 2))))
      (else (i32.const 256))))
"#;

// A validated string has one non-continuation byte per scalar.
const RUNES: &str = r#"  (func $rune_count (param $p i32) (param $n i32) (result i32)
    (local $count i32)
    (loop $next
      (if (local.get $n) (then
        (local.set $count (i32.add (local.get $count)
          (i32.ne (i32.and (i32.load8_u (local.get $p)) (i32.const 192)) (i32.const 128))))
        (local.set $p (i32.add (local.get $p) (i32.const 1)))
        (local.set $n (i32.sub (local.get $n) (i32.const 1)))
        (br $next))))
    local.get $count)
"#;

// Decode one scalar at a time. Restrict the first continuation to exclude
// overlong sequences, surrogates and code points above U+10FFFF.
const UTF8: &str = r#"  (func $is_utf8 (param $p i32) (param $n i32) (result i32)
    (local $b i32) (local $left i32) (local $lo i32) (local $hi i32)
    (block $bad
      (loop $next
        (if (i32.eqz (local.get $n)) (then (return (i32.const 1))))
        (local.set $b (i32.load8_u (local.get $p)))
        (local.set $p (i32.add (local.get $p) (i32.const 1)))
        (local.set $n (i32.sub (local.get $n) (i32.const 1)))
        (br_if $next (i32.lt_u (local.get $b) (i32.const 128)))
        (br_if $bad (i32.lt_u (local.get $b) (i32.const 194)))
        (br_if $bad (i32.gt_u (local.get $b) (i32.const 244)))
        (local.set $left (i32.add (i32.const 1) (i32.add
          (i32.ge_u (local.get $b) (i32.const 224))
          (i32.ge_u (local.get $b) (i32.const 240)))))
        (br_if $bad (i32.gt_u (local.get $left) (local.get $n)))
        (local.set $lo (i32.const 128))
        (local.set $hi (i32.const 191))
        (if (i32.eq (local.get $b) (i32.const 224)) (then (local.set $lo (i32.const 160))))
        (if (i32.eq (local.get $b) (i32.const 237)) (then (local.set $hi (i32.const 159))))
        (if (i32.eq (local.get $b) (i32.const 240)) (then (local.set $lo (i32.const 144))))
        (if (i32.eq (local.get $b) (i32.const 244)) (then (local.set $hi (i32.const 143))))
        (loop $more
          (local.set $b (i32.load8_u (local.get $p)))
          (br_if $bad (i32.lt_u (local.get $b) (local.get $lo)))
          (br_if $bad (i32.gt_u (local.get $b) (local.get $hi)))
          (local.set $p (i32.add (local.get $p) (i32.const 1)))
          (local.set $n (i32.sub (local.get $n) (i32.const 1)))
          (local.set $lo (i32.const 128))
          (local.set $hi (i32.const 191))
          (br_if $more (local.tee $left (i32.sub (local.get $left) (i32.const 1)))))
        (br $next)))
    i32.const 0)
"#;
