//! Deterministic bounded human and JSON rendering.
use crate::prepare::{
    EffectPrepared, Missing, PinPrepared, Prepared, ReplayPrepared, StepPrepared,
};
use crate::source::{SourceStatus, SpanPrepared};
use crate::{HumanDetail, LimitError, Limits, Rendered, SCHEMA};
use glia_geometry::{escape_char, is_escaped};
use std::fmt::{self, Write};
use unicode_segmentation::UnicodeSegmentation;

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
    // A UTF-8 boundary can still fall inside an extended grapheme cluster.
    // Back up to the whole cluster so the fallback never exposes a partial
    // combining, emoji-modifier or ZWJ sequence.
    if let Ok(text) = std::str::from_utf8(&out.bytes) {
        let mut boundary = 0;
        for grapheme in text.graphemes(true) {
            let next = boundary + grapheme.len();
            if next > cut {
                break;
            }
            boundary = next;
        }
        cut = boundary;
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
    match detail {
        HumanDetail::Detailed => write_detailed_human(out, prepared),
        HumanDetail::Brief => write_brief_human(out, prepared),
    }
}

fn write_detailed_human(out: &mut Buffer, prepared: &Prepared) {
    let mut seen = SeenSpans::new();
    let stage = prepared.stage.unwrap_or("unavailable");
    let _ = write!(
        out,
        "error[{}] ({}; stage {stage}): ",
        prepared.code, prepared.class
    );
    write_safe(out, &prepared.message);
    out.write("\n");
    match &prepared.primary {
        Some(span) => write_span_block(out, &mut seen, "primary", span, None),
        None => out.write("primary: unavailable\n"),
    }
    if let Some(effect) = &prepared.effect {
        write_effect(out, &mut seen, effect);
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
    for missing in &prepared.unavailable {
        out.write("note: ");
        out.write(missing.message());
        out.write("\n");
    }
}

struct BriefAnnotation<'a> {
    span: &'a SpanPrepared,
    label: Option<String>,
}

enum BriefBlock<'a> {
    Combined {
        revision: u32,
        line: usize,
        text: &'a str,
        indices: Vec<usize>,
    },
    Separate(usize),
}

fn span_key(span: &SpanPrepared) -> (u32, usize, usize) {
    (span.revision, span.start, span.end)
}

fn push_brief_annotation<'a>(
    annotations: &mut Vec<BriefAnnotation<'a>>,
    seen: &mut Vec<(u32, usize, usize)>,
    span: &'a SpanPrepared,
    label: Option<String>,
    primary: bool,
) {
    let key = span_key(span);
    if !primary && (seen.contains(&key) || span.source != SourceStatus::Available) {
        return;
    }
    annotations.push(BriefAnnotation { span, label });
    if !seen.contains(&key) {
        seen.push(key);
    }
}

fn effect_label(effect: &EffectPrepared) -> String {
    match &effect.label_argument {
        Some(argument) => format!("{}({argument})", effect.label_name),
        None => effect.label_name.clone(),
    }
}

fn brief_annotations<'a>(prepared: &'a Prepared) -> Vec<BriefAnnotation<'a>> {
    let mut annotations = Vec::new();
    let mut seen = Vec::new();
    if let Some(primary) = &prepared.primary {
        let label = prepared.effect.as_ref().map(|effect| {
            let key = span_key(primary);
            if key == span_key(&effect.required_operation) {
                format!("produces `{}`", effect_label(effect))
            } else if effect
                .pin
                .as_ref()
                .is_some_and(|pin| key == span_key(&pin.span))
            {
                "`!pure` restriction".into()
            } else {
                "conflicting use".into()
            }
        });
        push_brief_annotation(&mut annotations, &mut seen, primary, label, true);
    }
    if let Some(effect) = &prepared.effect {
        let label = effect_label(effect);
        push_brief_annotation(
            &mut annotations,
            &mut seen,
            &effect.required_operation,
            Some(format!("produces `{label}`")),
            false,
        );
        if let Some(pin) = &effect.pin {
            push_brief_annotation(
                &mut annotations,
                &mut seen,
                &pin.span,
                Some("`!pure` restriction".into()),
                false,
            );
        }
    }
    annotations
}

fn write_brief_human(out: &mut Buffer, prepared: &Prepared) {
    out.write("error: ");
    write_safe(out, &prepared.brief.title);
    out.write("\n");
    let annotations = brief_annotations(prepared);
    write_brief_blocks(out, &annotations);
    if let Some(primary) = &prepared.primary {
        if primary.source != SourceStatus::Available {
            if let (Some(line), Some(column)) = (primary.line, primary.column) {
                write_brief_location(out, primary.revision, line, Some(column));
            }
            if let Some(warning) = source_warning(primary) {
                write_brief_line(out, "warning", &warning);
            }
        }
    }
    if prepared.unavailable.contains(&Missing::ProofSteps) {
        write_brief_line(
            out,
            "warning",
            "the compiler truncated the supporting proof; some related evidence may be missing.",
        );
    }
    if annotations
        .iter()
        .any(|ann| ann.span.source == SourceStatus::Available && ann.span.excerpt_truncated)
    {
        write_brief_line(
            out,
            "warning",
            "the source excerpt continues beyond line limit.",
        );
    }
    if let Some(help) = &prepared.brief.help {
        if !help.is_empty() {
            write_brief_line(out, "help", help);
        }
    }
}

fn write_brief_blocks(out: &mut Buffer, annotations: &[BriefAnnotation<'_>]) {
    let mut blocks: Vec<BriefBlock<'_>> = Vec::new();
    for (index, annotation) in annotations.iter().enumerate() {
        let span = annotation.span;
        if span.source != SourceStatus::Available || span.excerpt.is_empty() {
            continue;
        }
        if span.excerpt.len() == 1 {
            let line = &span.excerpt[0];
            let mut found = false;
            for block in &mut blocks {
                if let BriefBlock::Combined {
                    revision,
                    line: block_line,
                    text,
                    indices,
                } = block
                {
                    if *revision == span.revision
                        && *block_line == line.line
                        && *text == line.text.as_str()
                    {
                        indices.push(index);
                        found = true;
                        break;
                    }
                }
            }
            if !found {
                blocks.push(BriefBlock::Combined {
                    revision: span.revision,
                    line: line.line,
                    text: line.text.as_str(),
                    indices: vec![index],
                });
            }
        } else {
            blocks.push(BriefBlock::Separate(index));
        }
    }
    for block in blocks {
        match block {
            BriefBlock::Combined {
                revision,
                line,
                text,
                indices,
            } => write_brief_combined(out, annotations, revision, line, text, &indices),
            BriefBlock::Separate(index) => write_brief_separate(out, &annotations[index]),
        }
    }
}

fn write_brief_location(out: &mut Buffer, revision: u32, line: usize, column: Option<usize>) {
    let _ = write!(out, "  --> source revision {revision}, line {line}");
    if let Some(column) = column {
        let _ = write!(out, ", column {column}");
    }
    out.write("\n");
}

fn write_brief_combined(
    out: &mut Buffer,
    annotations: &[BriefAnnotation<'_>],
    revision: u32,
    line: usize,
    text: &str,
    indices: &[usize],
) {
    let column = annotations[indices[0]].span.column;
    write_brief_location(out, revision, line, column);
    let width = digits(line);
    let _ = writeln!(out, " {} |", " ".repeat(width));
    let _ = writeln!(out, " {:>width$} | {text}", line);
    let mut order = indices.to_vec();
    order.sort_by_key(|&index| {
        let excerpt = &annotations[index].span.excerpt[0];
        (excerpt.highlight_start, excerpt.highlight_end, index)
    });
    for index in order {
        let annotation = &annotations[index];
        let excerpt = &annotation.span.excerpt[0];
        let start = excerpt.highlight_start;
        let len = excerpt.highlight_end.saturating_sub(start).max(1);
        let _ = write!(
            out,
            " {} | {}{}",
            " ".repeat(width),
            " ".repeat(start),
            "^".repeat(len)
        );
        if let Some(label) = &annotation.label {
            out.write(" ");
            write_safe(out, label);
        }
        out.write("\n");
    }
}

fn write_brief_separate(out: &mut Buffer, annotation: &BriefAnnotation<'_>) {
    let span = annotation.span;
    if span.excerpt.is_empty() {
        return;
    }
    let width = span
        .excerpt
        .iter()
        .map(|line| digits(line.line))
        .max()
        .unwrap_or(1);
    write_brief_location(out, span.revision, span.excerpt[0].line, span.column);
    let _ = writeln!(out, " {} |", " ".repeat(width));
    for (line_index, excerpt) in span.excerpt.iter().enumerate() {
        let _ = writeln!(out, " {:>width$} | {}", excerpt.line, excerpt.text);
        let start = excerpt.highlight_start;
        let len = excerpt.highlight_end.saturating_sub(start).max(1);
        let _ = write!(
            out,
            " {} | {}{}",
            " ".repeat(width),
            " ".repeat(start),
            "^".repeat(len)
        );
        if line_index == 0 {
            if let Some(label) = &annotation.label {
                out.write(" ");
                write_safe(out, label);
            }
        }
        out.write("\n");
    }
}

fn write_brief_line(out: &mut Buffer, kind: &str, text: &str) {
    out.write("  = ");
    out.write(kind);
    out.write(": ");
    write_safe(out, text);
    out.write("\n");
}

fn source_warning(span: &SpanPrepared) -> Option<String> {
    match span.source {
        SourceStatus::Available => None,
        SourceStatus::Unavailable => Some(format!(
            "source code for revision {} is unavailable, so the excerpt cannot be shown.",
            span.revision
        )),
        SourceStatus::RevisionMismatch => Some(format!(
            "source revision mismatch: source code for revision {} is unavailable, so the excerpt cannot be shown.",
            span.revision
        )),
        SourceStatus::InvalidSpan => Some(
            "the recorded source location is invalid, so the excerpt cannot be shown.".into(),
        ),
        SourceStatus::SourceTooLarge => Some("the source is too large to display an excerpt.".into()),
        SourceStatus::ScanLimit => Some(
            "source scanning stopped at the diagnostic limit, so the excerpt cannot be shown."
                .into(),
        ),
    }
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
        if is_escaped(ch) {
            out.write(&escape_char(ch));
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
            // Keep the terminal-safe character set consistent with human
            // output. JSON does not require these escapes, but raw DEL/C1,
            // bidi and BOM scalars must not reach a terminal through JSON.
            ch if is_escaped(ch) => {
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
