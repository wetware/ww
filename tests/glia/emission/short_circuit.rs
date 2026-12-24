//! Executable Boolean short-circuit probes: exact operator identity, once-only
//! left evaluation, selected right execution, static effects and failure.
use super::branching::{case, pure};
use super::string_calls::{execute, instrument, writes_match, Event, Point, Value};
use super::{check, Inject, Outcome, Pipeline};

async fn omitted_right(p: &Pipeline<'_>, source: &str, expected: &[&[u8]], artifact: &str) {
    let (component, _, _) = case(p, source, expected, Some(artifact)).await;
    let success = check(
        p.pool.runtime_engine(),
        &component,
        Outcome::Unit,
        Inject::Accept,
    )
    .await;
    assert_eq!(success.bytes, expected.concat());
    assert_eq!((success.attempts, success.flushes), (1, 1));
    let transfer = check(
        p.pool.runtime_engine(),
        &component,
        Outcome::Failure,
        Inject::FailTransfer(1),
    )
    .await;
    assert!(transfer.bytes.is_empty());
    assert_eq!((transfer.attempts, transfer.flushes), (1, 0));
    let completion = check(
        p.pool.runtime_engine(),
        &component,
        Outcome::Failure,
        Inject::FailCompletion(1),
    )
    .await;
    assert_eq!(completion.bytes, expected.concat());
    assert_eq!((completion.attempts, completion.flushes), (1, 1));
}

pub(super) async fn test(p: &Pipeline<'_>) {
    let skip_and = r#"let main () =
  let _ = false && (let _ = perform IO::write_string "R" in true) in
  perform IO::write_string "F"
"#;
    omitted_right(p, skip_and, &[b"F"], "short-circuit-skip-and").await;

    let skip_or = r#"let main () =
  let _ = true || (let _ = perform IO::write_string "R" in true) in
  perform IO::write_string "T"
"#;
    omitted_right(p, skip_or, &[b"T"], "short-circuit-skip-or").await;

    let selected = r#"let main () =
  let _ = (let _ = perform IO::write_string "L" in true)
      && (let _ = perform IO::write_string "R" in true) in
  perform IO::write_string "T"
"#;
    case(
        p,
        selected,
        &[b"L", b"R", b"T"],
        Some("short-circuit-selected"),
    )
    .await;

    let nested = r#"let main () =
  let first =
    (let _ = perform IO::write_string "A" in false)
      && (let _ = perform IO::write_string "B" in true)
      || (let _ = perform IO::write_string "C" in true)
  in
  if first then perform IO::write_string "T" else perform IO::write_string "F"
"#;
    case(p, nested, &[b"A", b"C", b"T"], Some("short-circuit-nested")).await;

    let pipe = r#"let choose b = if b then "/yes" else "/no"
let main () =
  let path = false || true | choose in
  perform IO::write_string path
"#;
    case(p, pipe, &[b"/yes"], Some("short-circuit-pipe")).await;

    let invoke = r#"let right x = x
let main () =
  let _ = true && right false in
  let _ = false && right true in
  let _ = false || right true in
  let _ = true || right false in
  perform IO::write_string "done"
"#;
    let (_, text, _) = case(p, invoke, &[b"done"], Some("short-circuit-invoke")).await;
    let events = vec![
        Event {
            body: 0,
            point: Point::Entry,
            value: Value::Unit,
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(0),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(0),
        },
        Event {
            body: 1,
            point: Point::Entry,
            value: Value::I32(1),
        },
        Event {
            body: 1,
            point: Point::Return,
            value: Value::I32(1),
        },
        Event {
            body: 0,
            point: Point::Return,
            value: Value::Unit,
        },
    ];
    let observed = instrument(&text, &events);
    let (writes, count) = execute(&p.engine, &observed, true).unwrap();
    assert_eq!(count, Some(events.len() as i32));
    assert!(writes_match(&writes, &[b"done"]));

    pure(
        p,
        "let main () = let _ = (true || false) && (false || true) in ()",
        false,
    )
    .await;

    p.production
        .reject(
            "source",
            br#"let main () !pure = let _ = true || (let _ = perform IO::write_string "R" in true) in ()"#,
            "check Conflict",
        )
        .await;

    eprintln!("short-circuit probes passed");
}
