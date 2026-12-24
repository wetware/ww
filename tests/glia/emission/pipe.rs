//! Executable forward-application probes: input-first evaluation, ordered
//! stage construction, callback effects, left associativity and failure
//! short-circuiting through ordinary production Cells.
use super::branching::{case, pure, ranges};
use super::string_calls::{
    decode_data, execute, instrument, offset, replace_body, writes_match, Event, Point, Value,
};
use super::Pipeline;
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
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::Unit,
        },
    ]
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
    let (_, text, core) = case(p, EFFECTS, effects_ranges, Some("pipe-effects")).await;
    let events = effects_events();
    let (writes, count) = execute(&p.engine, &instrument(&text, &events), true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, effects_ranges));
    for fail in 0..=effects_ranges.len() {
        ranges(&p.engine, &core, effects_ranges, fail);
    }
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
    let (writes, count) = execute(&p.engine, &text, false).unwrap();
    assert!(writes.is_empty());
    let _ = count;
    eprintln!("pipe probes passed");
}
