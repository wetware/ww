//! Independent invocation observations for string-valued command functions.
//! The observer instruments a separate copy of emitted core WAT. It never
//! changes the component built from the original text and expects exact source
//! call, argument, result and ordering events derived from the fixture.
use super::{compile, Pipeline};
use wasmtime::{Caller, Engine, Extern, Func, Instance, Memory, Module, Store, Trap, Val};

const CALLS: &str = fixture!("emission/string-calls");
const SILENT: &str = r#"let id x = x let main () = let _ = id "silent" in ()"#;
const RANGES: &[&[u8]] = &[b"prefix", b"/about", b"/docs"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    Entry,
    Return,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Value {
    Unit,
    I32(i32),
    Text(u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Event {
    pub(super) body: usize,
    pub(super) point: Point,
    pub(super) value: Value,
}

use Point::*;
use Value::*;

fn function_lines(lines: &[&str]) -> Vec<usize> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            (line.starts_with("  (func") && !line.starts_with("  (func $")).then_some(i)
        })
        .collect()
}

fn counts(header: &str) -> (u32, u32, u32) {
    let params = if header.contains("(param i32 i32)") {
        2
    } else if header.contains("(param i32)") {
        1
    } else {
        0
    };
    let results = if header.contains("(result i32 i32)") {
        2
    } else if header.contains("(result i32)") {
        1
    } else {
        0
    };
    (
        params,
        results,
        header.matches("(local i32)").count() as u32,
    )
}

fn push_line(out: &mut String, line: &str) {
    out.push_str("    ");
    out.push_str(line);
    out.push('\n');
}

fn probe(events: &[Event], body: usize, point: Point, capture: (u32, u32)) -> String {
    let (p0, p1) = capture;
    let mut out = String::new();
    let matching: Vec<(usize, &Event)> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.body == body && event.point == point)
        .collect();
    if matching.is_empty() {
        push_line(&mut out, "unreachable");
        return out;
    }
    for (n, &(pos, event)) in matching.iter().enumerate() {
        push_line(&mut out, "global.get $event");
        out.push_str(&format!("    i32.const {pos}\n"));
        push_line(&mut out, "i32.eq");
        match event.value {
            Unit => {}
            I32(value) => {
                let local = if point == Return { p0 } else { 0 };
                out.push_str(&format!("    local.get {local}\n"));
                out.push_str(&format!("    i32.const {value}\n"));
                push_line(&mut out, "i32.eq");
                push_line(&mut out, "i32.and");
            }
            Text(offset, len) => {
                let (a, b) = if point == Return { (p0, p1) } else { (0, 1) };
                for (local, value) in [(a, offset), (b, len)] {
                    out.push_str(&format!("    local.get {local}\n"));
                    out.push_str(&format!("    i32.const {value}\n"));
                    push_line(&mut out, "i32.eq");
                    push_line(&mut out, "i32.and");
                }
            }
        }
        if n != 0 {
            push_line(&mut out, "i32.or");
        }
    }
    push_line(&mut out, "i32.eqz");
    push_line(&mut out, "if");
    push_line(&mut out, "unreachable");
    push_line(&mut out, "end");
    push_line(&mut out, "global.get $event");
    push_line(&mut out, "i32.const 1");
    push_line(&mut out, "i32.add");
    push_line(&mut out, "global.set $event");
    out
}

pub(super) fn instrument(text: &str, events: &[Event]) -> String {
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.first(), Some(&"(module"));
    let funcs = function_lines(&lines);
    let bodies = funcs.len().checked_sub(1).unwrap();
    let first_func = lines
        .iter()
        .position(|line| line.starts_with("  (func"))
        .unwrap();
    let mut out = String::from("(module\n");
    let mut defined = false;
    let mut body = 0usize;
    let mut i = 1usize;
    while i < lines.len() {
        if i == first_func && !defined {
            out.push_str(
                "(global $event (mut i32) (i32.const 0))\n(export \"event\" (global $event))\n",
            );
            defined = true;
        }
        let line = lines[i];
        if body < bodies && i == funcs[body] {
            let header = line;
            let (params, _, locals) = counts(header);
            let p0 = params + locals;
            let p1 = p0 + 1;
            out.push_str(header);
            out.push_str(" (local i32) (local i32)\n");
            let entry = probe(events, body, Entry, (p0, p1));
            out.push_str(&entry);
            let end = if body + 1 < funcs.len() {
                funcs[body + 1]
            } else {
                lines.len()
            };
            let mut j = i + 1;
            while j < end {
                if lines[j] == "  )" {
                    let returned = events
                        .iter()
                        .find(|event| event.body == body && event.point == Return)
                        .map(|event| event.value)
                        .expect("every observed body returns");
                    match returned {
                        Text(_, _) => {
                            out.push_str(&format!("    local.set {p1}\n    local.set {p0}\n"));
                            out.push_str(&probe(events, body, Return, (p0, p1)));
                            out.push_str(&format!("    local.get {p0}\n    local.get {p1}\n"));
                        }
                        I32(_) => {
                            out.push_str(&format!("    local.set {p0}\n"));
                            out.push_str(&probe(events, body, Return, (p0, p1)));
                            out.push_str(&format!("    local.get {p0}\n"));
                        }
                        Unit => out.push_str(&probe(events, body, Return, (p0, p1))),
                    }
                    out.push_str(lines[j]);
                    out.push('\n');
                    j += 1;
                    break;
                }
                // Retain the caller in the trace copy for its return probe.
                out.push_str(&lines[j].replace("return_call ", "call "));
                out.push('\n');
                j += 1;
            }
            i = j;
            body += 1;
            continue;
        }
        out.push_str(line);
        out.push('\n');
        i += 1;
    }
    assert_eq!(body, bodies);
    out
}

pub(super) fn replace_body(text: &str, body: usize, from: &str, to: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let funcs = function_lines(&lines);
    let start = funcs[body];
    let end = if body + 1 < funcs.len() {
        funcs[body + 1]
    } else {
        lines.len()
    };
    let prefix = lines[..start].join("\n");
    let mut region = lines[start..end].join("\n");
    assert!(region.contains(from), "{from:?}");
    region = region.replacen(from, to, 1);
    format!("{prefix}\n{region}\n{}\n", lines[end..].join("\n"))
}

pub(super) fn decode_data(text: &str) -> (u32, Vec<u8>) {
    let line = text
        .lines()
        .find(|line| line.starts_with("  (data (i32.const "))
        .expect("data segment");
    let rest = line
        .strip_prefix("  (data (i32.const ")
        .unwrap()
        .split_once(") \"")
        .unwrap()
        .0;
    let start: u32 = rest.parse().unwrap();
    let quoted = line.split_once(") \"").unwrap().1;
    let quoted = quoted.strip_suffix("\")").unwrap();
    let mut bytes = Vec::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let hi = chars.next().unwrap().to_digit(16).unwrap();
            let lo = chars.next().unwrap().to_digit(16).unwrap();
            bytes.push(((hi << 4) | lo) as u8);
        } else {
            let mut buffer = [0u8; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
        }
    }
    (start, bytes)
}

pub(super) fn offset(base: u32, data: &[u8], needle: &[u8]) -> u32 {
    let pos = data
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("literal bytes");
    base + pos as u32
}

fn calls_events(text: &str) -> Vec<Event> {
    let (base, data) = decode_data(text);
    let about = offset(base, &data, b"/about");
    let docs = offset(base, &data, b"/docs");
    vec![
        Event {
            body: 0,
            point: Entry,
            value: Unit,
        },
        Event {
            body: 1,
            point: Entry,
            value: Text(about, 6),
        },
        Event {
            body: 3,
            point: Entry,
            value: Text(about, 6),
        },
        Event {
            body: 3,
            point: Return,
            value: Text(about, 6),
        },
        Event {
            body: 1,
            point: Return,
            value: Text(about, 6),
        },
        Event {
            body: 2,
            point: Entry,
            value: Unit,
        },
        Event {
            body: 2,
            point: Return,
            value: Text(docs, 5),
        },
        Event {
            body: 1,
            point: Entry,
            value: Text(docs, 5),
        },
        Event {
            body: 3,
            point: Entry,
            value: Text(docs, 5),
        },
        Event {
            body: 3,
            point: Return,
            value: Text(docs, 5),
        },
        Event {
            body: 1,
            point: Return,
            value: Text(docs, 5),
        },
        Event {
            body: 0,
            point: Return,
            value: Unit,
        },
    ]
}

fn silent_events() -> Vec<Event> {
    vec![
        Event {
            body: 0,
            point: Entry,
            value: Unit,
        },
        Event {
            body: 1,
            point: Entry,
            value: Text(4128, 6),
        },
        Event {
            body: 1,
            point: Return,
            value: Text(4128, 6),
        },
        Event {
            body: 0,
            point: Return,
            value: Unit,
        },
    ]
}

pub(super) fn execute(
    engine: &Engine,
    source: &str,
    instrumented: bool,
) -> Result<(Vec<Vec<u8>>, Option<i32>), Trap> {
    let binary = wat::parse_str(source).unwrap();
    let module = Module::from_binary(engine, &binary).unwrap();
    let mut store = Store::new(engine, Vec::<Vec<u8>>::new());
    store.set_fuel(10_000_000).unwrap();
    let imports: Vec<_> = module.imports().collect();
    let mut values: Vec<Extern> = Vec::new();
    if imports.len() == 2 {
        assert_eq!(imports[0].name(), "write");
        let ty = imports[1].ty().unwrap_memory().clone();
        let memory = Memory::new(&mut store, ty).unwrap();
        let write = Func::wrap(
            &mut store,
            move |mut ctx: Caller<'_, Vec<Vec<u8>>>, ptr: i32, len: i32| {
                assert!(ptr >= 16);
                let end = (ptr as usize).checked_add(len as usize).unwrap();
                assert!(end <= memory.data(&ctx).len());
                let bytes = memory.data(&ctx)[ptr as usize..end].to_vec();
                ctx.data_mut().push(bytes);
                0i32
            },
        );
        values.push(write.into());
        values.push(memory.into());
    } else {
        assert!(imports.is_empty());
    }
    let instance = Instance::new(&mut store, &module, &values).unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    let status = match main.call(&mut store, ()) {
        Ok(status) => status,
        Err(error) => {
            let trap = error.downcast::<Trap>().expect("unexpected host error");
            return Err(trap);
        }
    };
    assert_eq!(status, 0);
    let event = if instrumented {
        let global = instance.get_global(&mut store, "event").unwrap();
        match global.get(&mut store) {
            Val::I32(value) => Some(value),
            _ => panic!(),
        }
    } else {
        None
    };
    Ok((store.into_data(), event))
}

pub(super) fn writes_match(observed: &[Vec<u8>], expected: &[&[u8]]) -> bool {
    observed.len() == expected.len()
        && observed
            .iter()
            .zip(expected)
            .all(|(got, want)| got.as_slice() == *want)
}

pub(super) async fn test(p: &Pipeline<'_>) {
    let sample = p.frontend.run(CALLS.as_bytes()).await;
    let text = sample.output.unwrap();
    assert_eq!(text, compile(CALLS));
    let events = calls_events(&text);
    let observed = instrument(&text, &events);
    let (writes, count) = execute(&p.engine, &observed, true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, RANGES));

    // Each mutant is a valid command where applicable, but independent
    // invocation or result observation rejects it.
    let missing = replace_body(&text, 1, "    call 4\n", "");
    for mutant in [
        &missing,
        &replace_body(&text, 1, "    call 4\n", "    call 4\n    call 4\n"),
    ] {
        let (plain, _) = execute(&p.engine, mutant, false).unwrap_or_else(|trap| panic!("{trap}"));
        assert!(writes_match(&plain, RANGES));
        assert_eq!(
            execute(&p.engine, &instrument(mutant, &events), true).unwrap_err(),
            Trap::UnreachableCodeReached
        );
    }

    let (base, data) = decode_data(&text);
    let docs = offset(base, &data, b"/docs");
    let about = offset(base, &data, b"/about");
    let truncated = replace_body(&text, 2, "    i32.const 5\n", "    i32.const 4\n");
    let misplaced = replace_body(
        &text,
        2,
        &format!("    i32.const {docs}\n"),
        &format!("    i32.const {about}\n"),
    );
    for mutant in [&truncated, &misplaced] {
        let (plain, _) = execute(&p.engine, mutant, false).unwrap();
        assert!(!writes_match(&plain, RANGES));
        assert_eq!(
            execute(&p.engine, &instrument(mutant, &events), true).unwrap_err(),
            Trap::UnreachableCodeReached
        );
    }

    // A pure string call uses no imports or memory. Swapping its formal
    // operands preserves success while changing the observed returned range.
    let silent = compile(SILENT);
    assert!(!silent.contains("import") && !silent.contains("memory"));
    let expected = silent_events();
    let observed = instrument(&silent, &expected);
    let (writes, count) = execute(&p.engine, &observed, true).unwrap();
    assert!(writes.is_empty() && count == Some(expected.len() as i32));
    let reversed = replace_body(
        &silent,
        1,
        "    local.get 0\n    local.get 1\n",
        "    local.get 1\n    local.get 0\n",
    );
    assert_eq!(execute(&p.engine, &reversed, false).unwrap().0.len(), 0);
    assert_eq!(
        execute(&p.engine, &instrument(&reversed, &expected), true).unwrap_err(),
        Trap::UnreachableCodeReached
    );
    eprintln!(
        "string-call oracle events={} mutants=5 core_calls={}",
        events.len(),
        execute(&p.engine, &text, false).unwrap().0.len()
    );
}
