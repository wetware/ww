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
    let mut copy = String::new();
    for line in text.lines() {
        let op = line.trim();
        if op == "call 2" {
            copy.push_str("i32.const -3 call 1\n");
        }
        match op {
            "call 1" => copy.push_str("call 2\n"),
            "call 2" => copy.push_str("call 3\ni32.const -4 call 1\n"),
            _ => {
                copy.push_str(line);
                copy.push('\n');
            }
        }
        if op.starts_with("(import \"glia.data.v2\"") {
            copy.push_str("(import \"test\" \"probe\" (func (param i32 i32) (result i32)))\n");
        }
        let event = match op {
            "local.tee 0" => -1,
            "select" => -2,
            "i32.add" | "i32.mul" | "i32.sub" => -5,
            _ if op.starts_with("local.tee ") => op[10..].parse().unwrap(),
            _ => continue,
        };
        copy.push_str(&format!("i32.const {event} call 1\n"));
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
