//! Deterministic bounded human and JSON rendering.
use crate::prepare::{EffectPrepared, PinPrepared, Prepared, ReplayPrepared, StepPrepared};
use crate::source::{SourceStatus, SpanPrepared};
use crate::{HumanDetail, LimitError, Limits, Rendered, SCHEMA};
use std::fmt::{self, Write};

struct Buffer {
    bytes: Vec<u8>,
    limit: usize,
    overflow: bool,
}

impl Buffer {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            overflow: false,
        }
    }

    fn write(&mut self, text: &str) {
        if self.overflow {
            return;
        }
        if text.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.overflow = true;
            return;
        }
        self.bytes.extend_from_slice(text.as_bytes());
    }
}

impl fmt::Write for Buffer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write(s);
        if self.overflow {
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

pub(crate) fn human(
    prepared: &Prepared,
    limits: Limits,
    detail: HumanDetail,
) -> Result<Rendered, LimitError> {
    let mut out = Buffer::new(limits.max_output_bytes);
    write_human(&mut out, prepared, detail);
    if !out.overflow {
        return Ok(Rendered {
            bytes: out.bytes,
            truncated: false,
        });
    }
    let marker = ["\n[diagnostic output truncated]\n", "\n[truncated]\n"]
        .into_iter()
        .find(|marker| marker.len() <= limits.max_output_bytes)
        .ok_or(LimitError)?;
    let room = limits.max_output_bytes - marker.len();
    let mut cut = out.bytes.len().min(room);
    while !is_char_boundary_bytes(&out.bytes, cut) {
        cut -= 1;
    }
    out.bytes.truncate(cut);
    out.bytes.extend_from_slice(marker.as_bytes());
    Ok(Rendered {
        bytes: out.bytes,
        truncated: true,
    })
}

fn is_char_boundary_bytes(bytes: &[u8], index: usize) -> bool {
    index == bytes.len() || (bytes[index] & 0xC0) != 0x80
}

type SeenSpans = Vec<(u32, usize, usize)>;

fn first_excerpt(seen: &mut SeenSpans, span: &SpanPrepared) -> bool {
    if span.source != SourceStatus::Available {
        return true;
    }
    let key = (span.revision, span.start, span.end);
    if seen.contains(&key) {
        return false;
    }
    seen.push(key);
    true
}

fn write_human(out: &mut Buffer, prepared: &Prepared, detail: HumanDetail) {
    let mut seen = SeenSpans::new();
    let mut selected = SeenSpans::new();
    let stage = prepared.stage.unwrap_or("unavailable");
    let _ = write!(
        out,
        "error[{}] ({}; stage {stage}): ",
        prepared.code, prepared.class
    );
    write_safe(out, &prepared.message);
    out.write("\n");
    match &prepared.primary {
        Some(span) => {
            write_span_block(out, &mut seen, "primary", span, None);
            selected.push(span_key(span));
        }
        None => out.write("primary: unavailable\n"),
    }
    if let Some(effect) = &prepared.effect {
        match detail {
            HumanDetail::Brief => {
                write_effect_brief(out, &mut seen, &mut selected, effect);
            }
            HumanDetail::Detailed => write_effect(out, &mut seen, effect),
        }
    }
    if let Some(explanation) = &prepared.explanation {
        out.write("explanation: ");
        write_safe(out, explanation);
        out.write("\n");
    }
    if let Some(action) = &prepared.action {
        out.write("action: ");
        write_safe(out, action);
        out.write("\n");
    }
    if detail == HumanDetail::Brief {
        if let Some(effect) = &prepared.effect {
            write_brief_summary(out, effect);
        }
    }
    for missing in &prepared.unavailable {
        out.write("note: ");
        out.write(missing.message());
        out.write("\n");
    }
}

fn span_key(span: &SpanPrepared) -> (u32, usize, usize) {
    (span.revision, span.start, span.end)
}

fn select_brief(selected: &mut SeenSpans, span: &SpanPrepared) -> bool {
    let key = span_key(span);
    if selected.contains(&key) {
        return false;
    }
    selected.push(key);
    true
}

fn write_effect_brief(
    out: &mut Buffer,
    seen: &mut SeenSpans,
    selected: &mut SeenSpans,
    effect: &EffectPrepared,
) {
    if select_brief(selected, &effect.required_operation) {
        write_span_block(
            out,
            seen,
            "related[required_operation]",
            &effect.required_operation,
            None,
        );
    }
    if let Some(pin) = &effect.pin {
        if select_brief(selected, &pin.span) {
            let extra = format!(" [multiple: {}]", pin.multiple);
            write_span_block(out, seen, "related[selected_pin]", &pin.span, Some(&extra));
        }
    }
    if effect.pin.is_none() {
        for step in &effect.steps {
            if select_brief(selected, &step.span) {
                let role = format!("related[proof_step[{}]]", step.index);
                let extra = format!(" [reason: {}, derived: {}]", step.reason, step.derived);
                write_span_block(out, seen, &role, &step.span, Some(&extra));
                break;
            }
        }
    }
}

fn replay_count(effect: &EffectPrepared) -> usize {
    let mut count = 0;
    if effect.pin.as_ref().is_some_and(|pin| pin.replay.is_some()) {
        count += 1;
    }
    for step in &effect.steps {
        if step.pin.as_ref().is_some_and(|pin| pin.replay.is_some()) {
            count += 1;
        }
        if step.replay.is_some() {
            count += 1;
        }
    }
    count
}

fn write_count(out: &mut Buffer, count: usize, singular: &str, plural: &str) {
    let _ = write!(
        out,
        "{count} {}",
        if count == 1 { singular } else { plural }
    );
}

fn write_brief_summary(out: &mut Buffer, effect: &EffectPrepared) {
    let steps = effect.steps.len();
    let replays = replay_count(effect);
    if steps == 0 && replays == 0 {
        return;
    }
    out.write("note: brief view; detailed rendering and structured output retain ");
    let mut wrote = false;
    if steps > 0 {
        write_count(out, steps, "proof step", "proof steps");
        wrote = true;
    }
    if replays > 0 {
        if wrote {
            out.write(" and ");
        }
        write_count(out, replays, "replay link", "replay links");
    }
    out.write(".\n");
}

fn write_span_block(
    out: &mut Buffer,
    seen: &mut SeenSpans,
    role: &str,
    span: &SpanPrepared,
    extra: Option<&str>,
) {
    let _ = write!(
        out,
        "{role}: revision {}, bytes {}..{}",
        span.revision, span.start, span.end
    );
    if let (Some(line), Some(column)) = (span.line, span.column) {
        let _ = write!(out, ", line {line}, column {column}");
    }
    if let Some(extra) = extra {
        out.write(extra);
    }
    if let Some(suffix) = span.human_suffix() {
        let _ = write!(out, " ({suffix})");
    }
    out.write("\n");
    let fresh = first_excerpt(seen, span);
    if fresh && !span.excerpt.is_empty() {
        let width = span
            .excerpt
            .iter()
            .map(|line| digits(line.line))
            .max()
            .unwrap_or(1);
        for line in &span.excerpt {
            let _ = writeln!(out, "  {:>width$} | {}", line.line, line.text);
            let marker_len = line
                .highlight_end
                .saturating_sub(line.highlight_start)
                .max(1);
            let marker = "^".repeat(marker_len);
            let spaces = " ".repeat(line.highlight_start);
            let _ = writeln!(out, "  {:>width$} | {spaces}{marker}", "");
        }
        if span.excerpt_truncated {
            out.write("  = note: source excerpt continues beyond line limit\n");
        }
    }
}

fn write_effect(out: &mut Buffer, seen: &mut SeenSpans, effect: &EffectPrepared) {
    write_span_block(
        out,
        seen,
        "related[required_operation]",
        &effect.required_operation,
        None,
    );
    if let Some(pin) = &effect.pin {
        write_pin(out, seen, "related[selected_pin]", pin);
    }
    for step in &effect.steps {
        write_step(out, seen, step);
    }
}

fn write_pin(out: &mut Buffer, seen: &mut SeenSpans, role: &str, pin: &PinPrepared) {
    let extra = format!(" [multiple: {}]", pin.multiple);
    write_span_block(out, seen, role, &pin.span, Some(&extra));
    if let Some(replay) = &pin.replay {
        write_replay(out, seen, &format!("{role}.replay"), replay);
    }
}

fn write_step(out: &mut Buffer, seen: &mut SeenSpans, step: &StepPrepared) {
    let role = format!("related[proof_step[{}]]", step.index);
    let extra = format!(" [reason: {}, derived: {}]", step.reason, step.derived);
    write_span_block(out, seen, &role, &step.span, Some(&extra));
    if let Some(pin) = &step.pin {
        write_pin(out, seen, &format!("{role}.pin"), pin);
    }
    if let Some(replay) = &step.replay {
        write_replay(out, seen, &format!("{role}.replay"), replay);
    }
}

fn write_replay(out: &mut Buffer, seen: &mut SeenSpans, role: &str, replay: &ReplayPrepared) {
    let _ = writeln!(out, "{role}.instance: {}", replay.instance);
    write_span_block(
        out,
        seen,
        &format!("{role}.original"),
        &replay.original,
        None,
    );
    write_span_block(out, seen, &format!("{role}.usage"), &replay.usage, None);
    write_span_block(
        out,
        seen,
        &format!("{role}.binding_origin"),
        &replay.binding_origin,
        None,
    );
    write_span_block(
        out,
        seen,
        &format!("{role}.declaration_origin"),
        &replay.declaration_origin,
        None,
    );
    if let Some(derivation) = &replay.derivation {
        let _ = writeln!(
            out,
            "{role}.derivation: instance {}, inclusion {}, premises {}",
            derivation.instance, derivation.inclusion, derivation.premises
        );
    }
}

fn digits(mut value: usize) -> usize {
    let mut count = 1;
    while value >= 10 {
        value /= 10;
        count += 1;
    }
    count
}

fn write_safe(out: &mut Buffer, text: &str) {
    let mut buffer = [0u8; 4];
    for ch in text.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            let escaped = match ch {
                '\n' => "\\n".to_owned(),
                '\r' => "\\r".to_owned(),
                '\t' => "\\t".to_owned(),
                '\0' => "\\0".to_owned(),
                other => format!("\\u{{{:x}}}", other as u32),
            };
            out.write(&escaped);
        } else {
            out.write(ch.encode_utf8(&mut buffer));
        }
    }
}

pub(crate) fn json(prepared: &Prepared, limits: Limits) -> Result<Rendered, LimitError> {
    let mut out = Buffer::new(limits.max_output_bytes);
    let mut seen = SeenSpans::new();
    write_json(&mut out, &mut seen, prepared);
    if !out.overflow {
        return Ok(Rendered {
            bytes: out.bytes,
            truncated: false,
        });
    }
    fallback_json(prepared, limits.max_output_bytes).ok_or(LimitError)
}

fn write_json(out: &mut Buffer, seen: &mut SeenSpans, prepared: &Prepared) {
    out.write("{\"schema\":");
    write_json_string(out, SCHEMA);
    out.write(",\"code\":");
    write_json_string(out, prepared.code);
    out.write(",\"severity\":\"error\",\"class\":");
    write_json_string(out, prepared.class);
    out.write(",\"stage\":");
    write_json_opt_string(out, prepared.stage);
    out.write(",\"message\":");
    write_json_string(out, &prepared.message);
    out.write(",\"explanation\":");
    write_json_opt_string(out, prepared.explanation.as_deref());
    out.write(",\"action\":");
    write_json_opt_string(out, prepared.action.as_deref());
    out.write(",\"primary\":");
    match &prepared.primary {
        Some(span) => write_json_span(out, seen, span),
        None => out.write("null"),
    }
    out.write(",\"expected\":");
    write_json_opt_string(out, prepared.expected);
    out.write(",\"actual\":");
    write_json_opt_string(out, prepared.actual);
    out.write(",\"parse\":");
    match &prepared.parse {
        Some(parse) => {
            out.write("{\"kind\":");
            write_json_string(out, parse.kind);
            out.write(",\"expected\":");
            write_json_string(out, parse.expected);
            out.write(",\"found\":");
            match &parse.found {
                Some(found) => write_json_string(out, found),
                None => out.write("null"),
            }
            out.write("}");
        }
        None => out.write("null"),
    }
    out.write(",\"effect\":");
    match &prepared.effect {
        Some(effect) => write_json_effect(out, seen, effect),
        None => out.write("null"),
    }
    out.write(",\"invalid_plan_action\":");
    match prepared.invalid_plan_action {
        Some(action) => {
            let _ = write!(out, "{action}");
        }
        None => out.write("null"),
    }
    out.write(",\"unavailable\":[");
    for (i, missing) in prepared.unavailable.iter().enumerate() {
        if i > 0 {
            out.write(",");
        }
        write_json_string(out, missing.id());
    }
    out.write("],\"truncated\":false}");
}

fn write_json_opt_string(out: &mut Buffer, value: Option<&str>) {
    match value {
        Some(value) => write_json_string(out, value),
        None => out.write("null"),
    }
}

fn write_json_string(out: &mut Buffer, value: &str) {
    out.write("\"");
    let mut buffer = [0u8; 4];
    for ch in value.chars() {
        match ch {
            '"' => out.write("\\\""),
            '\\' => out.write("\\\\"),
            '\n' => out.write("\\n"),
            '\r' => out.write("\\r"),
            '\t' => out.write("\\t"),
            '\u{08}' => out.write("\\b"),
            '\u{0C}' => out.write("\\f"),
            '\u{2028}' => out.write("\\u2028"),
            '\u{2029}' => out.write("\\u2029"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.write(ch.encode_utf8(&mut buffer)),
        }
    }
    out.write("\"");
}

fn write_json_span(out: &mut Buffer, seen: &mut SeenSpans, span: &SpanPrepared) {
    let fresh = first_excerpt(seen, span);
    let _ = write!(
        out,
        "{{\"revision\":{},\"bytes\":{{\"start\":{},\"end\":{}}},\"source\":",
        span.revision, span.start, span.end
    );
    write_json_string(out, span.source.as_str());
    out.write(",\"line\":");
    match span.line {
        Some(line) => {
            let _ = write!(out, "{line}");
        }
        None => out.write("null"),
    }
    out.write(",\"column\":");
    match span.column {
        Some(column) => {
            let _ = write!(out, "{column}");
        }
        None => out.write("null"),
    }
    out.write(",\"excerpt_truncated\":");
    out.write(if fresh && span.excerpt_truncated {
        "true"
    } else {
        "false"
    });
    out.write(",\"excerpt_omitted\":");
    if fresh {
        out.write("null");
    } else {
        write_json_string(out, "duplicate_span");
    }
    out.write(",\"excerpt\":[");
    let excerpt = if fresh { span.excerpt.as_slice() } else { &[] };
    for (i, line) in excerpt.iter().enumerate() {
        if i > 0 {
            out.write(",");
        }
        let _ = write!(out, "{{\"line\":{},\"text\":", line.line);
        write_json_string(out, &line.text);
        let _ = write!(
            out,
            ",\"clipped\":{},\"highlight\":{{\"start\":{},\"end\":{}}}}}",
            if line.clipped { "true" } else { "false" },
            line.highlight_start,
            line.highlight_end
        );
    }
    out.write("]}");
}

fn write_json_effect(out: &mut Buffer, seen: &mut SeenSpans, effect: &EffectPrepared) {
    out.write("{\"label\":");
    write_json_string(out, &effect.label_name);
    out.write(",\"argument\":");
    write_json_opt_string(out, effect.label_argument.as_deref());
    out.write(",\"required_operation\":");
    write_json_span(out, seen, &effect.required_operation);
    out.write(",\"pin\":");
    match &effect.pin {
        Some(pin) => write_json_pin(out, seen, pin),
        None => out.write("null"),
    }
    out.write(",\"steps\":[");
    for (i, step) in effect.steps.iter().enumerate() {
        if i > 0 {
            out.write(",");
        }
        write_json_step(out, seen, step);
    }
    out.write("],\"proof_truncated\":");
    out.write(if effect.proof_truncated {
        "true"
    } else {
        "false"
    });
    out.write("}");
}

fn write_json_pin(out: &mut Buffer, seen: &mut SeenSpans, pin: &PinPrepared) {
    out.write("{\"span\":");
    write_json_span(out, seen, &pin.span);
    out.write(",\"multiple\":");
    out.write(if pin.multiple { "true" } else { "false" });
    out.write(",\"replay\":");
    match &pin.replay {
        Some(replay) => write_json_replay(out, seen, replay),
        None => out.write("null"),
    }
    out.write("}");
}

fn write_json_step(out: &mut Buffer, seen: &mut SeenSpans, step: &StepPrepared) {
    let _ = write!(out, "{{\"index\":{},\"reason\":", step.index);
    write_json_string(out, step.reason);
    out.write(",\"derived\":");
    out.write(if step.derived { "true" } else { "false" });
    out.write(",\"span\":");
    write_json_span(out, seen, &step.span);
    out.write(",\"pin\":");
    match &step.pin {
        Some(pin) => write_json_pin(out, seen, pin),
        None => out.write("null"),
    }
    out.write(",\"replay\":");
    match &step.replay {
        Some(replay) => write_json_replay(out, seen, replay),
        None => out.write("null"),
    }
    out.write("}");
}

fn write_json_replay(out: &mut Buffer, seen: &mut SeenSpans, replay: &ReplayPrepared) {
    let _ = write!(out, "{{\"instance\":{},\"original\":", replay.instance);
    write_json_span(out, seen, &replay.original);
    out.write(",\"usage\":");
    write_json_span(out, seen, &replay.usage);
    out.write(",\"binding_origin\":");
    write_json_span(out, seen, &replay.binding_origin);
    out.write(",\"declaration_origin\":");
    write_json_span(out, seen, &replay.declaration_origin);
    out.write(",\"derivation\":");
    match &replay.derivation {
        Some(derivation) => {
            let _ = write!(
                out,
                "{{\"instance\":{},\"inclusion\":{},\"premises\":{}}}",
                derivation.instance, derivation.inclusion, derivation.premises
            );
        }
        None => out.write("null"),
    }
    out.write("}");
}

fn fallback_json(prepared: &Prepared, limit: usize) -> Option<Rendered> {
    let mut full = Buffer::new(limit);
    full.write("{\"schema\":");
    write_json_string(&mut full, SCHEMA);
    full.write(",\"code\":");
    write_json_string(&mut full, prepared.code);
    full.write(",\"severity\":\"error\",\"class\":");
    write_json_string(&mut full, prepared.class);
    full.write(",\"stage\":");
    write_json_opt_string(&mut full, prepared.stage);
    full.write(
        ",\"message\":\"diagnostic output truncated; increase output limit\",\"truncated\":true}",
    );
    if !full.overflow {
        return Some(Rendered {
            bytes: full.bytes,
            truncated: true,
        });
    }
    let mut compact = Buffer::new(limit);
    compact.write("{\"schema\":");
    write_json_string(&mut compact, SCHEMA);
    compact.write(",\"code\":");
    write_json_string(&mut compact, prepared.code);
    compact.write(",\"truncated\":true}");
    if !compact.overflow {
        return Some(Rendered {
            bytes: compact.bytes,
            truncated: true,
        });
    }
    let minimal = "{\"truncated\":true}";
    (minimal.len() <= limit).then(|| Rendered {
        bytes: minimal.as_bytes().to_vec(),
        truncated: true,
    })
}
