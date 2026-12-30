//! Test the exact emitted core independently of host pipe read-ahead.
//! An unexpected refill, retry or write is visible in the ABI transcript.
use wasmtime::{Caller, Engine, Func, Instance, Memory, MemoryType, Module, Store};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Read(i32),
    Write(u8),
}
use Event::*;

struct Input {
    chunks: std::collections::VecDeque<Vec<u8>>,
    terminal: i32,
    events: Vec<Event>,
}

fn run(
    engine: &Engine,
    core: &[u8],
    chunks: &[&[u8]],
    terminal: i32,
    fail_write: bool,
) -> (i32, Vec<Event>) {
    let module = Module::from_binary(engine, core).unwrap();
    let (status, events, _) = run_module(&module, chunks, terminal, fail_write);
    (status, events)
}

pub(super) fn run_module(
    module: &Module,
    chunks: &[&[u8]],
    terminal: i32,
    fail_write: bool,
) -> (i32, Vec<Event>, u64) {
    let mut store = Store::new(
        module.engine(),
        Input {
            chunks: chunks.iter().map(|b| b.to_vec()).collect(),
            terminal,
            events: vec![],
        },
    );
    store.set_fuel(10_000_000).unwrap();
    let memory = Memory::new(&mut store, MemoryType::new(1, None)).unwrap();
    let read = Func::wrap(
        &mut store,
        move |mut ctx: Caller<'_, Input>, ptr: i32, len: i32| {
            assert_eq!((ptr, len), (32, 4096));
            let n = if let Some(bytes) = ctx.data_mut().chunks.pop_front() {
                assert!((1..=len as usize).contains(&bytes.len()));
                memory.write(&mut ctx, ptr as usize, &bytes).unwrap();
                bytes.len() as i32
            } else {
                ctx.data().terminal
            };
            ctx.data_mut().events.push(Read(n));
            n
        },
    );
    let write = Func::wrap(
        &mut store,
        move |mut ctx: Caller<'_, Input>, ptr: i32, len: i32| {
            assert_eq!((ptr, len), (16, 1));
            let b = memory.data(&ctx)[ptr as usize];
            ctx.data_mut().events.push(Write(b));
            i32::from(fail_write)
        },
    );
    let instance = Instance::new(
        &mut store,
        module,
        &[write.into(), read.into(), memory.into()],
    )
    .unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    let status = main.call(&mut store, ()).unwrap();
    (
        status,
        std::mem::take(&mut store.data_mut().events),
        10_000_000 - store.get_fuel().unwrap(),
    )
}

pub(super) fn test(engine: &Engine, echo: &[u8], repeated: &[u8], action: &str) {
    assert_eq!(run(engine, echo, &[], 0, false), (0, vec![Read(0)]));
    assert_eq!(run(engine, echo, &[], -1, false), (1, vec![Read(-1)]));
    assert_eq!(
        run(engine, echo, &[&[255, 0]], -1, false),
        (0, vec![Read(2), Write(255)])
    );
    let chunks: &[&[u8]] = &[&[0, 255], &[128]];
    for terminal in [0, -1] {
        let got = run(engine, repeated, chunks, terminal, false);
        assert_eq!(
            got,
            (
                i32::from(terminal == -1),
                vec![
                    Read(2),
                    Write(0),
                    Write(255),
                    Read(1),
                    Write(128),
                    Read(terminal)
                ]
            )
        );
        eprintln!("echo buffered {got:?}");
    }
    assert_eq!(
        run(engine, repeated, chunks, 0, true),
        (1, vec![Read(2), Write(0)])
    );

    // Check an exact full refill, the last buffered octet and the first
    // octet from a new refill. Discards must consume input too.
    let src = format!(
        "let main () = {}let _ = {action} in {action}",
        "let _ = perform IO::read_byte () in ".repeat(4095)
    );
    let full = wat::parse_str(super::compile(&src)).unwrap();
    let mut payload = vec![7; 4096];
    payload[4095] = 42;
    let got = run(engine, &full, &[&payload, &[128]], -1, false);
    assert_eq!(got, (0, vec![Read(4096), Write(42), Read(1), Write(128)]));
    eprintln!("echo full {got:?}");

    // One shared cursor across root initialization, a local binding, a
    // scalar call and entry. No extra refill when reusing an option.
    let src = format!(
        "let _ = {action} let id x = x let main () =
        let byte = perform IO::read_byte () in
        let _ = id 42 in
        let _ = Option::fold () (func b -> perform IO::write_byte b) byte in
        Option::fold () (func b -> perform IO::write_byte b) byte"
    );
    let shared = wat::parse_str(super::compile(&src)).unwrap();
    assert_eq!(
        run(engine, &shared, &[&[65, 66]], -1, false),
        (0, vec![Read(2), Write(65), Write(66), Write(66)])
    );
    assert_eq!(run(engine, &shared, &[], -1, false), (1, vec![Read(-1)]));
}
