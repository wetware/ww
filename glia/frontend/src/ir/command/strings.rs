//! Command-private UTF-8 bytes. No address enters the logical plan.
use super::*;

// Leave the adapter [0,16), byte scratch at 16 and reader [32,4128)
// disjoint even when the same command imports both directions.
pub(super) const START: usize = 32 + 4096;

pub(super) fn literal<'p>(plan: &Plan<'p>, id: Id, action: usize) -> Result<&'p str> {
    match plan.program.nodes.get(id.0).map(|node| node.op) {
        Some(Op::String(text)) => Ok(text),
        _ => Err(InvalidPlan { action }),
    }
}

impl Emitter<'_> {
    pub(super) fn memory(&mut self, plan: &Plan<'_>, bytes: usize) -> Result<()> {
        if bytes == 0 {
            return self.put(write::MEMORY);
        }
        if bytes > self.limits.output_bytes.min(STAGE_LIMIT) {
            return Err(OutputLimit);
        }
        let pages = (START + bytes).div_ceil(65536);
        self.number(
            "  (import \"glia.data.v2\" \"memory\" (memory ",
            pages as i64,
            "))\n",
        )?;
        self.number("  (data (i32.const ", START as i64, ") \"")?;
        // Concatenate in *emission* order: bodies, then the entry wrapper
        // containing initializers. At runtime the wrapper writes first.
        // No offset table or second payload buffer is required.
        charge(self.work, plan.ops.len())?;
        let split = plan.init.end;
        if split > plan.ops.len() {
            return Err(InvalidPlan { action: split });
        }
        for i in (split..plan.ops.len()).chain(0..split) {
            if let Action::Byte(ByteAction::WriteStringOrFail { literal: id, .. }) = plan.ops[i] {
                self.string_bytes(literal(plan, id, i)?)?;
            }
        }
        self.put("\")\n")
    }

    fn string_bytes(&mut self, text: &str) -> Result<()> {
        const HEX: &[u8] = b"0123456789abcdef";
        charge(self.work, text.len())?;
        let mut start = 0;
        for (i, b) in text.bytes().enumerate() {
            if !(32..=126).contains(&b) || matches!(b, b'\\' | b'"') {
                // All unescaped runs are ASCII. Never slice the source
                // through a multibyte scalar, even for an empty run.
                if i != start {
                    self.put(&text[start..i])?;
                }
                let escape = [b'\\', HEX[(b >> 4) as usize], HEX[(b & 15) as usize]];
                self.put(std::str::from_utf8(&escape).unwrap())?;
                start = i + 1;
            }
        }
        self.put(&text[start..])
    }
}
