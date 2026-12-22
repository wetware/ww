//! Test-only execution grants. The compiler never receives an Executor
//! for its own output. Compare the command bytes before any trace replay.
use super::{check, compile, Inject, Outcome, Pipeline};
mod oracle;
use oracle::{run, trace, writes, Event::*};
use std::fs;

const GREETING: &str = fixture!("emission/greeting");
const IMPORTS: &[&str] = &["wasi:cli/types@0.3.0", "wasi:cli/stdout@0.3.0"];

pub(super) async fn test(p: &Pipeline<'_>) {
    semantics(&p.engine);
    let edited = GREETING.replace("72)", "66)").replace("105)", "121)");
    for (case, src, expected) in [
        ("greeting", GREETING, b"Hi\n"),
        ("edited", edited.as_str(), b"By\n"),
    ] {
        let sample = p.frontend.run(src.as_bytes()).await;
        let text = sample.output.unwrap();
        assert_eq!(text, compile(src));
        let component = p.production.build("source", src.as_bytes()).await;
        let (core, wrapped) = p.verify_imports(&text, &component, IMPORTS).await;
        assert_eq!(p.production.build("core", text.as_bytes()).await, component);
        assert_eq!(p.production.build("component", &wrapped).await, component);
        writes(&p.engine, &core, expected);
        for run in 1..=2 {
            let (load, execute, out) = p.capture_command(&component, Some(case)).await;
            assert_eq!(out, expected);
            eprintln!("write {case} {run} source={} wat={} core={} component={} frontend_fuel={} exact={} load_us={load} execute_us={execute} stdout={out:02x?} stderr=[] exit=0",src.len(),text.len(),core.len(),component.len(),sample.fuel,sample.exact);
            for (ext, data) in [
                ("glia", src.as_bytes()),
                ("core.wat", text.as_bytes()),
                ("core.wasm", &core),
                ("wat", &wrapped),
                ("wasm", &component),
                ("stdout", &out),
            ] {
                fs::write(format!("target/glia/{case}.{ext}"), data).unwrap();
            }
        }
        if case == "greeting" {
            mutants(&p.engine, &text);
            transfers(p, &component, &text).await;
            failures(p, &component).await;
            progress(p, std::str::from_utf8(&wrapped).unwrap()).await;
            p.production
                .measure(
                    p.pool,
                    &p.driver_meter,
                    case,
                    [src.as_bytes(), text.as_bytes(), &wrapped, &component],
                )
                .await;
        }
    }
    stress(p).await;
}

// Same output and status, different operation count. A combined write would
// eliminate two distinct completion boundaries from the source program.
async fn transfers(p: &Pipeline<'_>, original: &[u8], text: &str) {
    let combined = text.replacen(
        "call 1\n",
        "i32.const 16 i32.const 0x0a6948 i32.store
        i32.const 16 i32.const 3 call 0\n",
        1,
    );
    let mutant = p.production.build("core", combined.as_bytes()).await;
    for (bytes, calls) in [(original, 3), (mutant.as_slice(), 1)] {
        let obs = check(
            p.pool.runtime_engine(),
            bytes,
            Outcome::Unit,
            Inject::Accept,
        )
        .await;
        assert_eq!(obs.bytes, b"Hi\n");
        assert_eq!((obs.attempts, obs.flushes), (calls, calls));
        eprintln!(
            "write status=0 transfers={calls} completions={calls} bytes={:02x?}",
            obs.bytes
        );
    }
}

async fn stress(p: &Pipeline<'_>) {
    const N: usize = 128;
    let wide = format!(
        "let main () = {}()",
        format!("let _ = {} in ", put("72")).repeat(N)
    );
    let deep = format!(
        "let main () = {}perform IO::write_byte b{}",
        "Option::fold () (func b -> ".repeat(N),
        ") (Byte::of_i32 (69 + (2 + 1)))".repeat(N)
    );
    for (case, src, n) in [("wide", wide, N), ("deep", deep, 1)] {
        let sample = p.frontend.run(src.as_bytes()).await;
        let text = sample.output.unwrap();
        assert_eq!(text, compile(&src));
        let component = p.production.build("source", src.as_bytes()).await;
        p.verify_imports(&text, &component, IMPORTS).await;
        let (_, _, out) = p.capture_command(&component, None).await;
        assert_eq!(out, vec![72; n]);
        eprintln!("write {case} {N} source={} wat={} component={} frontend_fuel={} exact={} stdout_len={n}",src.len(),text.len(),component.len(),sample.fuel,sample.exact);
    }
}

async fn failures(p: &Pipeline<'_>, component: &[u8]) {
    use Inject::*;
    for n in 1..=3 {
        for (injection, outcome, len) in [
            (FailTransfer(n), Outcome::Failure, n - 1),
            (ZeroTransfer(n), Outcome::Failure, n - 1),
            (FailCompletion(n), Outcome::Failure, n),
            (BlockTransfer(n), Outcome::Cancelled, n - 1),
            (BlockCompletion(n), Outcome::Cancelled, n),
        ] {
            let obs = check(p.pool.runtime_engine(), component, outcome, injection).await;
            assert_eq!(obs.bytes, &b"Hi\n"[..len]);
            assert_eq!(obs.attempts, n - usize::from(injection == BlockTransfer(n)));
            assert_eq!(
                obs.flushes,
                len - usize::from(injection == BlockCompletion(n))
            );
            eprintln!("write {injection:?} bytes={:02x?}", obs.bytes);
        }
    }
}

// Replace the canonical count only after real transfer. In each replay the
// host receives that byte and completes successfully. The adapter must still
// reject zero or excess progress and never attempt the next operation.
async fn progress(p: &Pipeline<'_>, wrapped: &str) {
    let transfer = "local.get $writer call $complete";
    let header = "(func (export \"write\")";
    assert_eq!(wrapped.matches(transfer).count(), 1);
    assert_eq!(wrapped.matches(header).count(), 1);
    let counted = wrapped.replace(
        header,
        &format!("(global $count (mut i32) (i32.const 0)) {header}"),
    );
    for n in 1..=3 {
        for count in [0, 2] {
            let copy = counted.replace(
                transfer,
                &format!(
                    "{transfer} local.set $status
                global.get $count i32.const 1 i32.add global.set $count
                i32.const {} local.get $status global.get $count i32.const {n} i32.eq select",
                    count << 4
                ),
            );
            let bytes = super::build(p.driver, p.assembler, "assemble", &copy)
                .await
                .unwrap();
            let obs = check(
                p.pool.runtime_engine(),
                &bytes,
                Outcome::Failure,
                Inject::Accept,
            )
            .await;
            assert_eq!(obs.bytes, &b"Hi\n"[..n]);
            assert_eq!((obs.attempts, obs.flushes), (n, n));
            eprintln!(
                "write progress site={n} count={count} bytes={:02x?}",
                obs.bytes
            );
        }
    }
}

fn put(expr: &str) -> String {
    format!("Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 ({expr}))")
}

fn semantics(engine: &wasmtime::Engine) {
    for n in [i32::MIN, -1, 0, 1, 127, 128, 255, 256, i32::MAX] {
        let text = compile(&format!("let main () = {}", put(&n.to_string())));
        let byte = u8::try_from(n).ok();
        let option = byte.map_or(256, i32::from);
        let mut events = vec![Input(n), Option(option), Test(1, option)];
        if let Some(b) = byte {
            events.push(Write(b, 0));
        }
        writes(engine, &wat::parse_str(&text).unwrap(), byte.as_slice());
        assert_eq!(trace(engine, &text), events);
        eprintln!("write boundary {events:?}");
    }
    let a = put("65");
    let b = put("66");
    let c = put("67");
    for (n, expected) in [(67, b"ABC".as_slice()), (256, b"AB")] {
        let text = compile(&format!(
            "let main () = Option::fold ({a}) (func x -> perform IO::write_byte x)
             (let _ = {b} in Byte::of_i32 {n})"
        ));
        writes(engine, &wat::parse_str(&text).unwrap(), expected);
        let mut events = vec![
            Input(65),
            Option(65),
            Test(1, 65),
            Write(65, 0),
            Input(66),
            Option(66),
            Test(2, 66),
            Write(66, 0),
            Input(n),
            Option(n),
            Test(3, n),
        ];
        if n == 67 {
            events.push(Write(67, 0))
        }
        assert_eq!(trace(engine, &text), events);
        eprintln!("write strict {events:?}");
    }
    let nested = format!(
        "let main () = Option::fold () (func b ->
        let _ = {a} in perform IO::write_byte b) (Byte::of_i32 66)"
    );
    let alias = "let fold = Option::fold let of = Byte::of_i32 let main () =
        fold () (func b -> perform IO::write_byte b) (of 256)";
    // Preserve the left operand across a conversion and a discard.
    let suspended = put("64 + (let _ = Byte::of_i32 255 in 2)");
    for (src, out) in [
        (
            format!("let _ = {a} let main () = {c} let unused = {b}"),
            b"ABC".as_slice(),
        ),
        (nested, b"AB"),
        (format!("let main () = {suspended}"), b"B"),
        (format!("let _ = {c} let main () = ()"), b"C"),
        (alias.into(), b""),
    ] {
        writes(engine, &wat::parse_str(compile(&src)).unwrap(), out);
    }
    let shared = compile(
        "let f = Option::fold let g = f let of = (Byte::of_i32) let make = of
             let main () = let x = make 255 in
             let _ = (g) () ((func b -> let copy = b in perform IO::write_byte copy)) x in
             g () (func b -> perform IO::write_byte b) x",
    );
    writes(engine, &wat::parse_str(&shared).unwrap(), &[255, 255]);
    assert_eq!(
        trace(engine, &shared),
        [
            Input(255),
            Option(255),
            Test(2, 255),
            Write(255, 0),
            Test(4, 255),
            Write(255, 0)
        ]
    );

    let none = compile(&format!(
        "let id x = x let main () = {}",
        put("id (255 + 1)")
    ));
    let expected = [
        Arithmetic(256),
        Argument(256),
        Result(256),
        Input(256),
        Option(256),
        Test(1, 256),
    ];
    writes(engine, &wat::parse_str(&none).unwrap(), &[]);
    assert_eq!(trace(engine, &none), expected);
    let wrong = none.replacen("const 255", "const 256", 1);
    // Both return success with no output. Only the intermediate values differ.
    writes(engine, &wat::parse_str(&wrong).unwrap(), &[]);
    assert_eq!(
        trace(engine, &wrong),
        [
            Arithmetic(257),
            Argument(257),
            Result(257),
            Input(257),
            Option(256),
            Test(1, 256)
        ]
    );
    let invalid = none.replacen("i32.ne", "i32.eq", 1);
    assert_eq!(
        run(engine, &wat::parse_str(invalid).unwrap(), 0),
        (0, vec![Write(0, 0)])
    );
    let pure = compile("let main () = Option::fold () (func x -> ()) (Byte::of_i32 0)");
    assert!(!pure.contains("import"));
    super::oracle::metered(engine, &wat::parse_str(pure).unwrap(), true);
}

fn mutants(engine: &wasmtime::Engine, text: &str) {
    let events = [
        Input(72),
        Option(72),
        Test(1, 72),
        Write(72, 0),
        Input(105),
        Option(105),
        Test(2, 105),
        Write(105, 0),
        Input(10),
        Option(10),
        Test(3, 10),
        Write(10, 0),
    ];
    assert_eq!(trace(engine, text), events);
    eprintln!("write greeting trace {events:?}");
    let first = text.find("    i32.const 72\n").unwrap();
    let second = text.find("    i32.const 105\n").unwrap();
    let last = text.find("    i32.const 10\n").unwrap();
    let swap = format!(
        "{}{}{}{}",
        &text[..first],
        &text[second..last],
        &text[first..second],
        &text[last..]
    );
    for (name, copy) in [
        ("constant", text.replacen("call 1\n", "i32.const 0\n", 1)),
        (
            "omitted",
            text.replacen("call 0", "drop drop i32.const 0", 1),
        ),
        (
            "duplicate",
            text.replacen("call 0", "call 0 drop i32.const 16 i32.const 1 call 0", 1),
        ),
        ("reordered", swap.clone()),
        ("changed", text.replacen("const 72", "const 73", 1)),
    ] {
        let (status, got) = run(engine, &wat::parse_str(copy).unwrap(), 0);
        assert_eq!(status, 0);
        assert_ne!(got, [Write(72, 0), Write(105, 0), Write(10, 0)]);
        eprintln!("write mutant {name} status={status} calls={got:?}");
    }
    let ignored = text.replacen("call 0", "call 0 drop i32.const 0", 1);
    assert_eq!(
        run(engine, &wat::parse_str(ignored).unwrap(), 1),
        (0, vec![Write(72, 1), Write(105, 0), Write(10, 0)])
    );
    let equal = text.replace("const 105", "const 72");
    let swapped = swap.replace("const 105", "const 72");
    for copy in [&equal, &swapped] {
        writes(engine, &wat::parse_str(copy).unwrap(), b"HH\n");
    }
    assert_ne!(trace(engine, &equal), trace(engine, &swapped));
}
