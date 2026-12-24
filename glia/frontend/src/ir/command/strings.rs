//! Command-private UTF-8 bytes. No address enters the logical plan.
use super::*;

// Leave the adapter [0,16), byte scratch at 16 and reader [32,4128)
// disjoint even when the same command imports both directions.
pub(super) const START: usize = 32 + 4096;

impl Emitter<'_> {
    // Bind and write consume the immediately preceding string value. Let
    // initializers have already run. Follow only the result path to verify
    // provenance, including when two different occurrences have equal bytes.
    pub(super) fn string_value(
        &mut self,
        plan: &Plan<'_>,
        scope: usize,
        mut id: Id,
        action: usize,
    ) -> Result<Storage> {
        let invalid = || InvalidPlan { action };
        let Some(Action::Value(producer, ValueKind::TEXT)) =
            plan.ops.get(action.checked_sub(1).ok_or_else(invalid)?)
        else {
            return Err(invalid());
        };
        loop {
            charge(self.work, 1)?;
            let node = plan.program.nodes.get(id.0).ok_or_else(invalid)?;
            match node.op {
                Op::Group(next) | Op::Let(_, next) if next.0 < id.0 => id = next,
                _ if !std::ptr::eq(node, *producer) => return Err(invalid()),
                Op::String(text) => {
                    let Some(cursor) = &mut self.literal_cursor else {
                        return Ok(Storage::Text {
                            start: START as u32,
                            len: 0,
                        });
                    };
                    let start = *cursor;
                    *cursor = start.checked_add(text.len()).ok_or(OutputLimit)?;
                    return Ok(Storage::Text {
                        start: start.try_into().map_err(|_| OutputLimit)?,
                        len: text.len().try_into().map_err(|_| OutputLimit)?,
                    });
                }
                Op::Reference(r) => {
                    return match self.lookup(scope, r.binding, action)? {
                        value @ Storage::Text { .. } => Ok(value),
                        _ => Err(invalid()),
                    }
                }
                _ => return Err(invalid()),
            }
        }
    }

    pub(super) fn literal_range(&mut self, text: &str, action: usize) -> Result<(u32, u32)> {
        let Some(cursor) = &mut self.literal_cursor else {
            if text.is_empty() {
                return Ok((START as u32, 0));
            }
            return Err(InvalidPlan { action });
        };
        let start = *cursor;
        *cursor = start.checked_add(text.len()).ok_or(OutputLimit)?;
        Ok((
            start.try_into().map_err(|_| OutputLimit)?,
            text.len().try_into().map_err(|_| OutputLimit)?,
        ))
    }

    pub(super) fn memory(&mut self, plan: &Plan<'_>, bytes: usize, import: bool) -> Result<()> {
        if bytes == 0 {
            return self.put(if import {
                write::MEMORY
            } else {
                "  (memory 1)\n"
            });
        }
        if bytes > self.limits.output_bytes.min(STAGE_LIMIT) {
            return Err(OutputLimit);
        }
        let pages = (START + bytes).div_ceil(65536);
        if import {
            self.number(
                "  (import \"glia.data.v2\" \"memory\" (memory ",
                pages as i64,
                "))\n",
            )?;
        } else {
            self.number("  (memory ", pages as i64, ")\n")?;
        }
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
            if let Action::Value(node, ValueKind::TEXT) = plan.ops[i] {
                if let Op::String(text) = node.op {
                    self.string_bytes(text)?;
                }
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
