//! Executable scalar comparisons, expression-valued conditionals and the
//! crawler's outgoing-link classification. Independent observers inspect a
//! separate copy of generated core WAT and the exact ABI write calls.
use super::string_calls::{
    decode_data, execute, instrument, offset, replace_body, writes_match, Event, Point, Value,
};
use super::{compile, Pipeline};
use std::fs;
use wasmtime::{Caller, Engine, Func, Instance, Memory, Module, Store, Trap};

const OUTGOING: &str = fixture!("emission/outgoing-links");
const EFFECTS: &str = fixture!("emission/branch-effects");
const UNSELECTED: &str = fixture!("emission/unselected-effect");
const COMPARISONS: &str = fixture!("emission/branching-comparisons");
const LOCALS: &str = fixture!("emission/branch-locals");
const INITIALIZERS: &str = fixture!("emission/branch-initializers");
const IMPORTS: &[&str] = &["wasi:cli/types@0.3.0", "wasi:cli/stdout@0.3.0"];
const PURE_BOOL: &str = r#"let is_root p = "/" == p
let main () =
  let _ = if is_root "/" then perform IO::write_string "root" else perform IO::write_string "no" in
  if is_root "/about" then perform IO::write_string "wrong" else perform IO::write_string "other""#;

pub(super) fn ranges(engine: &Engine, core: &[u8], expected: &[&[u8]], fail: usize) {
    let module = Module::from_binary(engine, core).unwrap();
    let mut store = Store::new(engine, Vec::<Vec<u8>>::new());
    store.set_fuel(10_000_000).unwrap();
    let ty = module
        .imports()
        .nth(1)
        .unwrap()
        .ty()
        .unwrap_memory()
        .clone();
    let memory = Memory::new(&mut store, ty).unwrap();
    let write = Func::wrap(
        &mut store,
        move |mut ctx: Caller<'_, Vec<Vec<u8>>>, ptr: i32, len: i32| {
            assert!(ptr >= 16);
            let end = (ptr as usize).checked_add(len as usize).unwrap();
            assert!(end <= memory.data(&ctx).len());
            let bytes = memory.data(&ctx)[ptr as usize..end].to_vec();
            ctx.data_mut().push(bytes);
            i32::from(ctx.data().len() == fail)
        },
    );
    let instance = Instance::new(&mut store, &module, &[write.into(), memory.into()]).unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    assert_eq!(main.call(&mut store, ()).unwrap(), i32::from(fail != 0));
    let end = if fail == 0 { expected.len() } else { fail };
    assert_eq!(store.data(), &expected[..end]);
}

pub(super) async fn case(
    p: &Pipeline<'_>,
    source: &str,
    expected: &[&[u8]],
    artifact: Option<&str>,
) -> (Vec<u8>, String, Vec<u8>) {
    let component = p.production.build("source", source.as_bytes()).await;
    let (_, _, out) = p.capture_command(&component, artifact).await;
    assert!(out == expected.concat());
    let sample = p.frontend.run(source.as_bytes()).await;
    let text = sample.output.unwrap();
    assert_eq!(text, compile(source));
    let (core, wrapped) = p.verify_imports(&text, &component, IMPORTS).await;
    assert_eq!(p.production.build("core", text.as_bytes()).await, component);
    assert_eq!(p.production.build("component", &wrapped).await, component);
    if let Some(name) = artifact {
        for (ext, data) in [
            ("glia", source.as_bytes()),
            ("core.wat", text.as_bytes()),
            ("core.wasm", &core),
            ("wat", &wrapped),
            ("wasm", &component),
            ("stdout", &out),
        ] {
            fs::write(format!("target/glia/{name}.{ext}"), data).unwrap();
        }
        eprintln!(
            "{name} stdout={out:02x?} stderr=[] exit=0 wat={} component={}",
            text.len(),
            component.len()
        );
    }
    for fail in 0..=expected.len() {
        ranges(&p.engine, &core, expected, fail);
    }
    (component, text, core)
}

pub(super) async fn pure(p: &Pipeline<'_>, source: &str, memory: bool) {
    let component = p.production.build("source", source.as_bytes()).await;
    let (_, _, out) = p.capture_command(&component, None).await;
    assert!(out.is_empty());
    let sample = p.frontend.run(source.as_bytes()).await;
    let text = sample.output.unwrap();
    assert_eq!(text, compile(source));
    let (core, _) = p
        .verify_imports_memory(&text, &component, &[], memory)
        .await;
    assert!(!text.contains("import"));
    assert_eq!(text.contains("(memory "), memory);
    let module = Module::from_binary(&p.engine, &core).unwrap();
    assert_eq!(module.imports().count(), 0);
    let mut store = Store::new(&p.engine, ());
    store.set_fuel(10_000_000).unwrap();
    let instance = Instance::new(&mut store, &module, &[]).unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    assert_eq!(main.call(&mut store, ()).unwrap(), 0);
    eprintln!(
        "pure source={} wat={} memory={memory}",
        source.len(),
        text.len()
    );
}

fn outgoing_events(text: &str) -> Vec<Event> {
    let (base, data) = decode_data(text);
    let slash = offset(base, &data, b"/");
    let about = offset(base, &data, b"/about");
    let docs = offset(base, &data, b"/docs");
    let contact = offset(base, &data, b"/contact");
    vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::Text(slash, 1),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(5),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::Text(about, 6),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(2),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::Text(docs, 5),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(1),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::Text(contact, 8),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(0),
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ]
}

fn effects_events(text: &str) -> Vec<Event> {
    let (base, data) = decode_data(text);
    let root = offset(base, &data, b"root");
    let home = offset(base, &data, b"/home");
    vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::Text(root, 4),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::Text(home, 5),
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ]
}

pub(super) async fn test(p: &Pipeline<'_>) {
    let outgoing_ranges: &[&[u8]] = &[b"5", b"2", b"1", b"0\n"];
    let (_, text, _) = case(p, OUTGOING, outgoing_ranges, Some("outgoing-links")).await;
    let events = outgoing_events(&text);
    let observed = instrument(&text, &events);
    let (writes, count) = execute(&p.engine, &observed, true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, outgoing_ranges));
    // Flipping one string comparison changes a classified link without
    // changing status; the independent invocation values reject it.
    let flipped = replace_body(
        &text,
        1,
        "    call $bytes_equal\n",
        "    call $bytes_equal\n    i32.eqz\n",
    );
    let (writes, _) = execute(&p.engine, &flipped, false).unwrap();
    assert!(!writes_match(&writes, outgoing_ranges));
    assert_eq!(
        execute(&p.engine, &instrument(&flipped, &events), true).unwrap_err(),
        Trap::UnreachableCodeReached
    );
    // Reversing an i32 comparison changes a selected write branch while
    // still returning zero. The exact write ranges reject it.
    let reverse = replace_body(&text, 0, "    i32.eq\n", "    i32.ne\n");
    let (writes, _) = execute(&p.engine, &reverse, false).unwrap();
    assert!(!writes_match(&writes, outgoing_ranges));

    let effects_ranges: &[&[u8]] = &[b"check:", b"/home", b"\n"];
    let (_, text, _) = case(p, EFFECTS, effects_ranges, Some("branch-effects")).await;
    assert!(text.contains("unused"));
    assert_eq!(text.matches("    call 3\n").count(), 2);
    let events = effects_events(&text);
    let observed = instrument(&text, &events);
    let (writes, count) = execute(&p.engine, &observed, true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, effects_ranges));
    let flipped = replace_body(
        &text,
        1,
        "    call $bytes_equal\n",
        "    call $bytes_equal\n    i32.eqz\n",
    );
    let (writes, _) = execute(&p.engine, &flipped, false).unwrap();
    assert!(!writes_match(&writes, effects_ranges));
    assert_eq!(
        execute(&p.engine, &instrument(&flipped, &events), true).unwrap_err(),
        Trap::UnreachableCodeReached
    );

    let local_ranges: &[&[u8]] = &[b"inner", b"then", b"outer"];
    case(p, LOCALS, local_ranges, Some("branch-locals")).await;

    let init_ranges: &[&[u8]] = &[b"A", b"B", b"C"];
    case(p, INITIALIZERS, init_ranges, Some("branch-initializers")).await;

    let comparison_ranges: &[&[u8]] =
        &[b"a", b"b", b"c", b"d", b"e", b"f", b"g", b"h", b"i", b"j\n"];
    let (_, text, _) = case(
        p,
        COMPARISONS,
        comparison_ranges,
        Some("branching-comparisons"),
    )
    .await;
    let flipped = replace_body(&text, 0, "    i32.lt_s\n", "    i32.gt_s\n");
    let (writes, _) = execute(&p.engine, &flipped, false).unwrap();
    assert!(!writes_match(&writes, comparison_ranges));

    let unselected_ranges: &[&[u8]] = &[];
    let (_, text, _) = case(p, UNSELECTED, unselected_ranges, Some("unselected-effect")).await;
    assert!(text.contains("glia.command.v2\" \"write\""));
    assert!(text.contains("never"));
    let events = vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ];
    let (writes, count) = execute(&p.engine, &instrument(&text, &events), true).unwrap();
    assert!(writes.is_empty() && count == Some(2));
    let flipped = text.replacen("    i32.const 0\n    if\n", "    i32.const 1\n    if\n", 1);
    assert_ne!(text, flipped);
    let (writes, _) = execute(&p.engine, &flipped, false).unwrap();
    assert_eq!(writes, vec![b"never".to_vec()]);

    let operand_ranges: &[&[u8]] = &[b"L", b"R", b"T"];
    case(
        p,
        r#"let main () =
          if (let _ = perform IO::write_string "L" in "x") == (let _ = perform IO::write_string "R" in "x") then
            perform IO::write_string "T"
          else perform IO::write_string "F""#,
        operand_ranges,
        None,
    )
    .await;
    let false_ranges: &[&[u8]] = &[b"L", b"R", b"F"];
    case(
        p,
        r#"let main () =
          if (let _ = perform IO::write_string "L" in "x") == (let _ = perform IO::write_string "R" in "y") then
            perform IO::write_string "T"
          else perform IO::write_string "F""#,
        false_ranges,
        None,
    )
    .await;

    let bool_ranges: &[&[u8]] = &[b"root", b"other"];
    case(p, PURE_BOOL, bool_ranges, None).await;

    pure(p, "let main () = let _ = 1 < 2 in ()", false).await;
    pure(p, r#"let main () = let _ = "a" == "a" in ()"#, true).await;
    pure(p, r#"let main () = let _ = "" == "" in ()"#, true).await;
    pure(
        p,
        r#"let is_root p = "/" == p let main () = let _ = is_root "/" in ()"#,
        true,
    )
    .await;
}
