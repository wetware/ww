//! Run the actual returned component before probing the core and adapter.
use super::{check, compile, Inject, Outcome, Pipeline};
use std::fs;
use wasmtime::{Caller, Engine, Func, Instance, Memory, Module, Store};

const BINDINGS: &str = fixture!("emission/string-bindings");
const CALLS: &str = fixture!("emission/string-calls");
const HELLO: &str = fixture!("emission/hello-world");
const IMPORTS: &[&str] = &["wasi:cli/types@0.3.0", "wasi:cli/stdout@0.3.0"];

// Observe the exact application ranges, including zero-length calls.
// An error at call N must suppress every subsequent operation.
fn ranges(engine: &Engine, core: &[u8], expected: &[&[u8]], fail: usize) {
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
            let bytes = memory.data(&ctx)[ptr as usize..][..len as usize].to_vec();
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

async fn case(p: &Pipeline<'_>, source: &str, expected: &[&[u8]]) -> Vec<u8> {
    let component = p.production.build("source", source.as_bytes()).await;
    let artifact = match source {
        HELLO => Some("hello-world"),
        BINDINGS => Some("string-bindings"),
        CALLS => Some("string-calls"),
        _ => None,
    };
    let (load, execute, out) = p.capture_command(&component, artifact).await;
    assert!(out == expected.concat());
    let sample = p.frontend.run(source.as_bytes()).await;
    let text = sample.output.unwrap();
    assert_eq!(text, compile(source));
    let (core, wrapped) = p.verify_imports(&text, &component, IMPORTS).await;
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
        eprintln!("{name} stdout={out:02x?} stderr=[] exit=0 load_us={load} execute_us={execute}");
    }
    for fail in 0..=expected.len() {
        ranges(&p.engine, &core, expected, fail);
    }
    let streams = expected.iter().filter(|s| !s.is_empty()).count();
    let transfers: usize = expected.iter().map(|s| s.len().div_ceil(65536)).sum();
    let counted =
        super::super::bulk::counted(std::str::from_utf8(&wrapped).unwrap(), streams, transfers);
    let replay = wat::parse_str(&counted).unwrap();
    let obs = check(
        p.pool.runtime_engine(),
        &replay,
        Outcome::Unit,
        Inject::Accept,
    )
    .await;
    assert!(obs.bytes == out);
    // The pinned Host flushes each successful AsyncWrite. The counters
    // above independently check one completion future per nonempty range.
    assert_eq!((obs.attempts, obs.flushes), (transfers, transfers));
    eprintln!("string source={} wat={} component={} frontend_fuel={} output={} ranges={} streams={streams} transfers={transfers}",source.len(),text.len(),component.len(),sample.fuel,out.len(),expected.len());
    component
}

pub(super) async fn test(p: &Pipeline<'_>) {
    use Inject::*;
    case(p, fixture!("emission/byte-access"), &[b"ok"]).await;
    case(p, HELLO, &[b"Hello, World!\n"]).await;
    case(p, r#"let main () = perform IO::write_string """#, &[b""]).await;
    case(
        p,
        r#"let main () = perform IO::write_string ("a\"\\\t\r\nλé")"#,
        &["a\"\\\t\r\nλe\u{301}".as_bytes()],
    )
    .await;
    let bound = case(p, BINDINGS, &[b"path: ", b"/about\n", b"/about\n"]).await;
    for (mode, prefix) in [
        (FailTransfer(1), &b""[..]),
        (FailTransfer(2), &b"path: "[..]),
        (FailCompletion(2), &b"path: /about\n"[..]),
        (FailTransfer(3), &b"path: /about\n"[..]),
    ] {
        let obs = check(p.pool.runtime_engine(), &bound, Outcome::Failure, mode).await;
        assert_eq!(obs.bytes, prefix);
    }
    let calls = case(p, CALLS, &[b"prefix", b"/about", b"/docs"]).await;
    for (mode, prefix) in [
        (FailTransfer(1), &b""[..]),
        (FailCompletion(2), &b"prefix/about"[..]),
        (FailTransfer(3), &b"prefix/about"[..]),
        (FailCompletion(3), &b"prefix/about/docs"[..]),
    ] {
        let obs = check(p.pool.runtime_engine(), &calls, Outcome::Failure, mode).await;
        assert_eq!(obs.bytes, prefix);
    }
    case(
        p,
        r#"let id x = x
        let main () =
          let empty = id "" in
          let text = id "λé" in
          let _ = perform IO::write_string empty in
          perform IO::write_string text"#,
        &[b"", "λe\u{301}".as_bytes()],
    )
    .await;
    case(
        p,
        r#"let id x = x
        let main () =
          let name = id "outer" in
          let first = id name in
          let name = id "inner" in
          let _ = perform IO::write_string first in
          perform IO::write_string name"#,
        &[b"outer", b"inner"],
    )
    .await;
    let pure_source = r#"let id x = x let main () = let _ = id "silent" in ()"#;
    let pure = p.production.build("source", pure_source.as_bytes()).await;
    let (_, _, out) = p.capture_command(&pure, None).await;
    assert!(out.is_empty());
    let sample = p.frontend.run(pure_source.as_bytes()).await;
    let pure_text = sample.output.unwrap();
    assert_eq!(pure_text, compile(pure_source));
    let (pure_core, _) = p.verify_imports(&pure_text, &pure, &[]).await;
    let module = Module::from_binary(&p.engine, &pure_core).unwrap();
    assert_eq!(module.imports().count(), 0);
    let mut store = Store::new(&p.engine, ());
    store.set_fuel(10_000_000).unwrap();
    let instance = Instance::new(&mut store, &module, &[]).unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    assert_eq!(main.call(&mut store, ()).unwrap(), 0);
    case(
        p,
        r#"let main () =
        let name = "λé" in
        let saved = name in
        let name = "λé" in
        let _ = perform IO::write_string (saved) in
        let _ = perform IO::write_string name in
        perform IO::write_string saved"#,
        &[
            "λe\u{301}".as_bytes(),
            "λé".as_bytes(),
            "λe\u{301}".as_bytes(),
        ],
    )
    .await;
    case(
        p,
        r#"let main () =
        let unused = let _ = perform IO::write_string "first" in "ignored" in
        let empty = "" in
        let _ = perform IO::write_string empty in
        perform IO::write_string (let _ = perform IO::write_string "second" in "third")"#,
        &[b"first", b"", b"second", b"third"],
    )
    .await;
    case(
        p,
        r#"let main () = let name = "x" in perform IO::write_string name"#,
        &[b"x"],
    )
    .await;
    case(p, r#"let main () = perform IO::write_string (let _ = perform IO::write_string "first" in "second")"#,
        &[b"first", b"second"]).await;
    let mixed = case(
        p,
        r#"
        let _ = perform IO::write_string "first"
        let main () =
          let _ = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 0) in
          perform IO::write_string "last"
    "#,
        &[b"first", b"\0", b"last"],
    )
    .await;
    for (mode, prefix) in [
        (FailTransfer(1), &b""[..]),
        (FailCompletion(1), &b"first"[..]),
        (FailTransfer(2), &b"first"[..]),
        (FailCompletion(2), &b"first\0"[..]),
    ] {
        let obs = check(p.pool.runtime_engine(), &mixed, Outcome::Failure, mode).await;
        assert_eq!(obs.bytes, prefix);
        let (FailTransfer(n) | FailCompletion(n)) = mode else {
            unreachable!()
        };
        assert_eq!(obs.attempts, n);
    }
    let alembic = "⚗️".as_bytes();
    let component = case(
        p,
        r#"let main () = perform IO::write_string "⚗️""#,
        &[alembic],
    )
    .await;
    for (mode, outcome, len, attempts) in [
        (Short, Outcome::Unit, 6, 3),
        (FailSuffix, Outcome::Failure, 2, 2),
        (BlockSuffix, Outcome::Cancelled, 2, 1),
        (ZeroTransfer(1), Outcome::Failure, 0, 1),
        (Flush, Outcome::Failure, 6, 1),
        (BlockFlush, Outcome::Cancelled, 6, 1),
    ] {
        let observed = check(p.pool.runtime_engine(), &component, outcome, mode).await;
        assert_eq!(observed.bytes, alembic[..len]);
        assert_eq!(observed.attempts, attempts);
    }
    // A two-byte scalar straddles the pipe and canonical transfer boundary.
    let payload = format!("{}λ", "x".repeat(65535));
    let source = format!(r#"let main () = perform IO::write_string "{payload}""#);
    let large = case(p, &source, &[payload.as_bytes()]).await;
    for (mode, outcome, len) in [
        (FailTransfer(2), Outcome::Failure, 65536),
        (FailCompletion(2), Outcome::Failure, 65537),
        (BlockTransfer(2), Outcome::Cancelled, 65536),
    ] {
        let obs = check(p.pool.runtime_engine(), &large, outcome, mode).await;
        assert!(obs.bytes == payload.as_bytes()[..len]);
    }
    case(
        p,
        r#"let name = "x" let main () = perform IO::write_string name"#,
        &[b"x"],
    )
    .await;
    // A literal write must leave previously fetched bytes available.
    let mixed = br#"let main () =
        let _ = perform IO::read_byte () in
        let _ = perform IO::write_string "x" in
        Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())"#;
    let component = p.production.build("source", mixed).await;
    let obs = super::super::check_input(
        p.pool.runtime_engine(),
        &component,
        Outcome::Unit,
        Accept,
        &[0u8, 255][..],
    )
    .await;
    assert_eq!(obs.bytes, [b'x', 255]);
    assert_eq!(obs.attempts, 2);
    for (source, reason) in [
        (
            r#"let main () = perform IO::write_string "\q""#,
            "parse Syntax",
        ),
        (
            r#"let main () = perform IO::write_string "open"#,
            "parse Syntax",
        ),
        ("let main () = perform IO::write_string 3", "check Mismatch"),
        (
            r#"let main () = perform IO::write_byte "x""#,
            "check Mismatch",
        ),
        (
            r#"let main () !pure = perform IO::write_string """#,
            "check Conflict",
        ),
    ] {
        p.production
            .reject("source", source.as_bytes(), reason)
            .await;
    }
}
