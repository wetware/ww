//! Executable forward-application probes: input-first evaluation, ordered
//! stage construction, callback effects, left associativity and failure
//! short-circuiting through ordinary production Cells.
use super::branching::{case, pure};
use super::string_calls::{
    decode_data, execute, instrument, offset, replace_body, writes_match, Event, Point, Value,
};
use super::{check, Inject, Outcome, Pipeline};
use wasmtime::Trap;

const SCALAR: &str = fixture!("emission/pipe-scalar");
const EFFECTS: &str = fixture!("emission/pipe-effects");
const CALLBACK: &str = fixture!("emission/pipe-callback");
const INITIALIZER: &str = fixture!("emission/pipe-initializer");
const PURE: &str = r#"let inc x = x + 1 let main () = let _ = 2 | inc | inc in ()"#;
const PURE_TEXT: &str = r#"let main () = let _ = "x" | (func s -> s) in ()"#;

fn scalar_events(text: &str) -> Vec<Event> {
    let (base, data) = decode_data(text);
    let slash = offset(base, &data, b"/");
    vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(1),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(2),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(2),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(3),
        },
        Event {
            body: 2,
            point: Point::Entry,
            value: Value::I32(2),
        },
        Event {
            body: 2,
            point: Point::Return,
            value: Value::I32(4),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(4),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(5),
        },
        Event {
            body: 3,
            point: Point::Entry,
            value: Value::Text(slash, 1),
        },
        Event {
            body: 3,
            point: Point::Return,
            value: Value::I32(1),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(10),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(11),
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ]
}

fn effects_events() -> Vec<Event> {
    vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(1),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(2),
        },
        Event {
            body: 2,
            point: Point::Entry,
            value: Value::I32(2),
        },
        Event {
            body: 2,
            point: Point::Return,
            value: Value::I32(3),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(3),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(4),
        },
        Event {
            body: 3,
            point: Point::Entry,
            value: Value::I32(4),
        },
        Event {
            body: 3,
            point: Point::Return,
            value: Value::Unit,
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ]
}

fn initializer_events() -> Vec<Event> {
    vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::I32(1),
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::I32(2),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(2),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(3),
        },
        Event {
            body: 2,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 2,
            point: Point::Return,
            value: Value::Unit,
        },
    ]
}

async fn matrix(p: &Pipeline<'_>, component: &[u8], ranges: &[&[u8]]) {
    let success = check(
        p.pool.runtime_engine(),
        component,
        Outcome::Unit,
        Inject::Accept,
    )
    .await;
    assert_eq!(success.bytes, ranges.concat());
    assert_eq!(
        (success.attempts, success.flushes),
        (ranges.len(), ranges.len())
    );
    for n in 1..=ranges.len() {
        let transfer = check(
            p.pool.runtime_engine(),
            component,
            Outcome::Failure,
            Inject::FailTransfer(n),
        )
        .await;
        assert_eq!(transfer.bytes, ranges[..n - 1].concat());
        assert_eq!((transfer.attempts, transfer.flushes), (n, n - 1));
        let completion = check(
            p.pool.runtime_engine(),
            component,
            Outcome::Failure,
            Inject::FailCompletion(n),
        )
        .await;
        assert_eq!(completion.bytes, ranges[..n].concat());
        assert_eq!((completion.attempts, completion.flushes), (n, n));
    }
}

pub(super) async fn test(p: &Pipeline<'_>) {
    let scalar_ranges: &[&[u8]] = &[b"a", b"b", b"d", b"c\n"];
    let (_, text, _) = case(p, SCALAR, scalar_ranges, Some("pipe-scalar")).await;
    let events = scalar_events(&text);
    let (writes, count) = execute(&p.engine, &instrument(&text, &events), true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, scalar_ranges));
    // Wrong left-to-right results and call values still exit zero.
    let mutated = replace_body(&text, 1, "    i32.const 1\n", "    i32.const 2\n");
    let (writes, _) = execute(&p.engine, &mutated, false).unwrap();
    assert!(!writes_match(&writes, scalar_ranges));
    assert_eq!(
        execute(&p.engine, &instrument(&mutated, &events), true).unwrap_err(),
        Trap::UnreachableCodeReached
    );

    let effects_ranges: &[&[u8]] = &[b"in", b"s1", b"cb", b"s2", b"\x04"];
    let (_, text, _) = case(p, EFFECTS, effects_ranges, Some("pipe-effects")).await;
    let events = effects_events();
    let (writes, count) = execute(&p.engine, &instrument(&text, &events), true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, effects_ranges));
    let mutated = replace_body(&text, 1, "    i32.const 1\n", "    i32.const 2\n");
    let (writes, _) = execute(&p.engine, &mutated, false).unwrap();
    assert!(!writes_match(&writes, effects_ranges));
    assert_eq!(
        execute(&p.engine, &instrument(&mutated, &events), true).unwrap_err(),
        Trap::UnreachableCodeReached
    );

    let callback_ranges: &[&[u8]] = &[b"pre", b":", b"!", b"/about"];
    let (_, text, _) = case(p, CALLBACK, callback_ranges, Some("pipe-callback")).await;
    let events = vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::Text(4131, 6),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::Text(4131, 6),
        },
        Event {
            body: 2,
            point: Point::Entry,
            value: Value::Text(4131, 6),
        },
        Event {
            body: 2,
            point: Point::Return,
            value: Value::Text(4131, 6),
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ];
    let (writes, count) = execute(&p.engine, &instrument(&text, &events), true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, callback_ranges));
    let mutated = text.replacen("/about", "/other", 1);
    assert_ne!(text, mutated);
    let (writes, _) = execute(&p.engine, &mutated, false).unwrap();
    assert!(!writes_match(&writes, callback_ranges));

    let initializer_ranges: &[&[u8]] = &[b"I", b"S", b"C", b"M"];
    let (_, text, _) = case(p, INITIALIZER, initializer_ranges, Some("pipe-initializer")).await;
    let events = initializer_events();
    let (writes, count) = execute(&p.engine, &instrument(&text, &events), true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, initializer_ranges));

    pure(p, PURE, false).await;
    let text = super::compile(PURE);
    let events = vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(2),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(3),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(3),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(4),
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ];
    let (writes, count) = execute(&p.engine, &instrument(&text, &events), true).unwrap();
    assert!(writes.is_empty() && count == Some(events.len() as i32));
    pure(p, PURE_TEXT, false).await;
    let text = super::compile(PURE_TEXT);
    let (writes, _) = execute(&p.engine, &text, false).unwrap();
    assert!(writes.is_empty());
    // Bandung's canonical executable probes. Keep these bytes in parity with
    // doc/glia/library/collections/pipeline/programs/*.glia.
    let bandung_scalar = r#"let inc x = x + 1
let double x = x * 2
let main () =
  let result = 32 | inc | double in
  Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 result)
"#;
    let bandung_scalar_ranges: &[&[u8]] = &[b"\x42"];
    let (component, _, _) = case(
        p,
        bandung_scalar,
        bandung_scalar_ranges,
        Some("pipe-bandung-scalar"),
    )
    .await;
    matrix(p, &component, bandung_scalar_ranges).await;
    let reversed = bandung_scalar.replace("inc | double", "double | inc");
    assert_ne!(bandung_scalar, reversed);
    let reversed_ranges: &[&[u8]] = &[b"\x41"];
    let (component, _, _) = case(p, &reversed, reversed_ranges, None).await;
    matrix(p, &component, reversed_ranges).await;

    let bandung_string = r#"let keep x = x
let route x = if x == "/about" then "/docs" else "/"
let main () =
  let path = "/about" | keep | route in
  perform IO::write_string path
"#;
    let string_ranges: &[&[u8]] = &[b"/docs"];
    let (component, _, _) = case(
        p,
        bandung_string,
        string_ranges,
        Some("pipe-bandung-string"),
    )
    .await;
    matrix(p, &component, string_ranges).await;
    case(
        p,
        r#"let keep x = x let main () = perform IO::write_string ("" | keep)"#,
        &[b""],
        None,
    )
    .await;

    let bandung_effects = r#"let main () =
  let result =
    (let _ = perform IO::write_string "I" in 10)
      | (let _ = perform IO::write_string "A" in
         func x -> let _ = perform IO::write_string "a" in x + 1)
      | (let _ = perform IO::write_string "B" in
         func x -> let _ = perform IO::write_string "b" in x * 2)
  in
  Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 result)
"#;
    let bandung_effects_ranges: &[&[u8]] = &[b"I", b"A", b"a", b"B", b"b", b"\x16"];
    let (component, _, _) = case(
        p,
        bandung_effects,
        bandung_effects_ranges,
        Some("pipe-bandung-effects"),
    )
    .await;
    matrix(p, &component, bandung_effects_ranges).await;

    let bandung_string_effects = r#"let route x = if x == "/about" then "/docs" else "/"
let main () =
  let path =
    (let _ = perform IO::write_string "I" in "/about")
      | route
      | (func x -> let _ = perform IO::write_string "C" in x)
  in
  perform IO::write_string path
"#;
    let string_effects_ranges: &[&[u8]] = &[b"I", b"C", b"/docs"];
    let (component, _, _) = case(
        p,
        bandung_string_effects,
        string_effects_ranges,
        Some("pipe-bandung-string-effects"),
    )
    .await;
    matrix(p, &component, string_effects_ranges).await;

    for (source, reason) in [
        ("let main () = 1 | 2", "check NotCallable"),
        (
            r#"let inc x = x + 1 let same x = x == "a" let main () = 1 | inc | same"#,
            "check Mismatch",
        ),
        (
            "let make x = func y -> x let main () = let f = 1 | make in let _ = f true in f ()",
            "check Mismatch",
        ),
    ] {
        p.production
            .reject("source", source.as_bytes(), reason)
            .await;
    }

    eprintln!("pipe probes passed");
}
