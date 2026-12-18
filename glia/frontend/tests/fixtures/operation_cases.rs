//! Send the same prelude and command bytes to both planners and the Cell.
pub const PRELUDE: &str = "operation IO::read_digit : unit -> i32 !{input}
operation IO::write_i32 : i32 -> unit !{output}
operation Sensor::read : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation Log::read : Option Byte -> unit !{output,fail(WriteError)}";

pub fn cases() -> Vec<(&'static str, String, &'static str)> {
    let writers = "let left () = let k () = perform IO::write_i32 7 in k
let right () = let k () = perform IO::write_i32 8 in k
let defer f = func () -> f ()
let main () =";
    let mut cases = vec![
        (
            "nested",
            "let main () = perform IO::write_i32 (perform IO::read_digit ())".into(),
            "nested_ops",
        ),
        (
            "typed",
            "let main () = perform Log::read (perform Sensor::read ())".into(),
            "typed",
        ),
        (
            "callbacks",
            "let apply f x = f x
let emit () = perform IO::write_i32 5
let ignore f = ()
let main () = let _ = apply (func x -> x) 0 in let _ = ignore emit in apply emit ()"
                .into(),
            "callbacks",
        ),
        (
            "partial",
            "let emit x ignored = perform IO::write_i32 x
let main () = let write = emit (perform IO::read_digit ()) in let _ = write () in write ()"
                .into(),
            "partial",
        ),
        (
            "returned",
            "let make () = func x -> perform IO::write_i32 x
let main () = make () (perform IO::read_digit ())"
                .into(),
            "returned",
        ),
        (
            "order",
            include_str!("../../../../tests/glia/conformance/m1/operand-order.glia").into(),
            "order",
        ),
        (
            "missing",
            "let main () = perform Other::read ()".into(),
            "unresolved",
        ),
        (
            "ordinary",
            "let double x = x let main () = perform double 3".into(),
            "unresolved",
        ),
        (
            "wrong",
            "let main () = perform IO::write_i32 ()".into(),
            "mismatch",
        ),
        (
            "conflict",
            "let both k = let _ = k (func () -> ()) in k (func () -> perform IO::write_i32 9)
             let main () = ()"
                .into(),
            "conflict",
        ),
    ];
    for (name, producer, invocation) in [
        ("direct", "left", "let _ = defer g in g ()"),
        ("computed", "right", "(let _ = defer g in g) ()"),
        (
            "left",
            "left",
            "let ret () = g in ret () (let _ = defer g in ())",
        ),
        (
            "right",
            "right",
            "let ret () = g in ret () (let _ = defer g in ())",
        ),
    ] {
        cases.push((
            name,
            format!("{writers} let g = {producer} () in {invocation}"),
            "writer",
        ));
    }
    cases
}
