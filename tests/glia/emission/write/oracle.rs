//! Run the exact core with a recording implementation of the ABI. A separate
//! copy can also report operands. No probe runs in the production component.
use wasmtime::{Caller, Engine, Func, Instance, Memory, MemoryType, Module, Store};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Event {
    Input(i32),
    Option(i32),
    Test(i32, i32),
    Argument(i32),
    Result(i32),
    Arithmetic(i32),
    Write(u8, i32),
}
use Event::*;

pub(super) fn run(engine: &Engine, bytes: &[u8], fail: usize) -> (i32, Vec<Event>) {
    let module = Module::from_binary(engine, bytes).unwrap();
    let mut store = Store::new(engine, (0usize, Vec::new()));
    store.set_fuel(10_000_000).unwrap();
    let memory = Memory::new(&mut store, MemoryType::new(1, None)).unwrap();
    let write = Func::wrap(
        &mut store,
        move |mut ctx: Caller<'_, (usize, Vec<Event>)>, ptr: i32, len: i32| {
            assert_eq!((ptr, len), (16, 1));
            let byte = memory.data(&ctx)[ptr as usize];
            let (calls, events) = ctx.data_mut();
            *calls += 1;
            let status = i32::from(*calls == fail);
            events.push(Write(byte, status));
            status
        },
    );
    let mut imports = vec![write.into(), memory.into()];
    let names = module
        .imports()
        .map(|x| (x.module(), x.name()))
        .collect::<Vec<_>>();
    assert_eq!(
        names[..2],
        [("glia.command.v2", "write"), ("glia.data.v2", "memory")]
    );
    if names.len() > 2 {
        assert_eq!(names[2..], [("test", "probe")]);
        let probe = Func::wrap(
            &mut store,
            |mut ctx: Caller<'_, (usize, Vec<Event>)>, x: i32, kind: i32| {
                ctx.data_mut().1.push(match kind {
                    -1 => Input(x),
                    -2 => Option(x),
                    -3 => Argument(x),
                    -4 => Result(x),
                    -5 => Arithmetic(x),
                    slot => Test(slot, x),
                });
                x
            },
        );
        imports.push(probe.into());
    }
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    let status = main.call(&mut store, ()).unwrap();
    (status, std::mem::take(&mut store.data_mut().1))
}

// These replays have one entry and optionally one i32 identity function.
// The extra import shifts internal indices by one. Probe the actual top of
// the Wasm stack, preserving its value. Record the formal slot at each test
// so exchanging two equal-valued callback regions remains observable.
pub(super) fn trace(engine: &Engine, text: &str) -> Vec<Event> {
    let lines: Vec<&str> = text.lines().collect();
    let mut imported_funcs = 0usize;
    let mut headers: Vec<(usize, String)> = Vec::new();
    for line in &lines {
        let op = line.trim();
        if op.starts_with("(import \"glia.command.v2\" \"write\"")
            || op.starts_with("(import \"glia.command.v2\" \"read\"")
        {
            imported_funcs += 1;
        }
    }
    let mut next = imported_funcs;
    for line in &lines {
        if line.starts_with("  (func") {
            headers.push((next, line.to_string()));
            next += 1;
        }
    }
    let probe_index = imported_funcs;
    let mut copy = String::new();
    for (index, line) in lines.iter().enumerate() {
        let op = line.trim();
        if op.starts_with("local.set ") {
            let slot = &op["local.set ".len()..];
            let get = format!("local.get {slot}");
            let test = lines.get(index + 1..index + 4).is_some_and(|rest| {
                rest[0].trim() == get
                    && rest[1].trim() == "i32.const 256"
                    && rest[2].trim() == "i32.ne"
            });
            if test {
                copy.push_str(&format!("i32.const {slot} call {probe_index}\n"));
            }
        }
        if let Some(target) = op
            .strip_prefix("call ")
            .or_else(|| op.strip_prefix("return_call "))
            .and_then(|t| t.parse::<usize>().ok())
        {
            if target < imported_funcs {
                copy.push_str(line);
                copy.push('\n');
            } else {
                let header = headers
                    .iter()
                    .find_map(|(index, header)| (*index == target).then_some(header.as_str()))
                    .unwrap_or("");
                let scalar_result =
                    header.contains("(result i32)") && !header.contains("(result i32 i32)");
                let indent = &line[..line.len() - line.trim_start().len()];
                if scalar_result {
                    copy.push_str(&format!("{indent}i32.const -3 call {probe_index}\n"));
                }
                copy.push_str(&format!("{indent}call {}\n", target + 1));
                if scalar_result {
                    copy.push_str(&format!("{indent}i32.const -4 call {probe_index}\n"));
                }
            }
        } else {
            copy.push_str(line);
            copy.push('\n');
        }
        if op.starts_with("(import \"glia.data.v2\"") {
            copy.push_str(&format!(
                "(import \"test\" \"probe\" (func (param i32 i32) (result i32)))\n"
            ));
        }
        let event = match op {
            "local.tee 0" => -1,
            "select" => -2,
            "i32.add" | "i32.mul" | "i32.sub" => -5,
            _ if op.starts_with("local.tee ") => op[10..].parse().unwrap(),
            _ => continue,
        };
        copy.push_str(&format!("i32.const {event} call {probe_index}\n"));
    }
    let (status, events) = run(engine, &wat::parse_str(copy).unwrap(), 0);
    assert_eq!(status, 0);
    events
}

pub(super) fn writes(engine: &Engine, bytes: &[u8], expected: &[u8]) {
    let mut calls = Vec::new();
    for (i, &byte) in expected.iter().enumerate() {
        calls.push(Write(byte, 1));
        assert_eq!(run(engine, bytes, i + 1), (1, calls.clone()));
        calls[i] = Write(byte, 0);
    }
    assert_eq!(run(engine, bytes, 0), (0, calls));
}
