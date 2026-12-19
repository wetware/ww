//! Shared command inputs for the native differential check and the P3 probe.
pub const PRELUDE: &str = "operation Trace::emit : i32 -> unit !{output}
operation Trace::read : unit -> i32 !{input}
operation Trace::pause : unit -> unit !{suspend}
operation Trace::fail : unit -> unit !{fail(WriteError)}
operation IO::write_i32 : i32 -> unit !{output}";

pub fn cases() -> Vec<(&'static str, String, &'static str)> {
    let helpers = "let id x = x
let writer () = perform Trace::emit 7
let wrap () = writer ()
let apply f x = f x";
    let p = "let p () f !pure = f () let a = p let q = a () let r = a ()";
    let leaf = "let noop () !pure = (()) let a = noop";
    let mut cases = vec![
        ("plain","let noop () = (()) let main () = ()".into(),"ok"),
        ("leaf","let noop () !pure = (()) let main () = ()".into(),"ok"),
        ("leaf-use",format!("{leaf} let main () = a ()"),"ok"),
        ("leaf-match",format!("{leaf} {helpers} let both k = let _ = k a in k writer let main () = ()"),"output"),
        ("unused","let bad () !pure = perform Trace::emit 7 let main () = ()".into(),"output"),
        ("typed","let main () !pure = perform Trace::fail ()".into(),"fail"),
        ("pause","let main () !pure = perform Trace::pause ()".into(),"suspend"),
        ("nested","let main () !pure = let _ = perform Trace::read () in ()".into(),"input"),
        ("ignore", include_str!("../../../../tests/glia/conformance/m1/ignore-callback.glia").into(),"ok"),
        ("construct",format!("{helpers} let make () !pure = func () -> writer () let main () = make () ()"),"ok"),
        ("invoke",format!("{helpers} let make () !pure = func () -> writer () let main () !pure = make () ()"),"output"),
        ("supply","let use x y !pure = x let part = use (perform Trace::read ()) let main () = let _ = part () in ()".into(),"ok"),
        ("caller","let use x y !pure = x let main () !pure = let _ = use (perform Trace::read ()) in ()".into(),"input"),
        ("delay","let send x y = perform Trace::emit x let delay () !pure = send 7 let main () = delay () ()".into(),"ok"),
        ("force","let send x y = perform Trace::emit x let main () !pure = send 7 ()".into(),"output"),
        ("capture",format!("{helpers} let outer f = let inner () !pure = f () in f () let main () = outer writer"),"output"),
        ("capture-ok",format!("{helpers} let outer f = let inner () !pure = f () in f () let main () = outer id"),"ok"),
        ("rename",format!("{helpers} let route = apply let bad () !pure = route wrap () let main () = ()"),"output"),
        ("poly",format!("{helpers} let checked f x !pure = apply f x let main () = let _ = checked id 0 in checked id ()"),"ok"),
        ("mono",format!("{helpers} {p} let main () = let _ = q id in q wrap"),"output"),
        ("partial","let p () f !pure = f () let a = p let q = a () let main () = ()".into(),"ok"),
        ("no-pin",format!("{helpers} let both k = let _ = k writer in k (func () -> ()) let main () = ()"),"inferred"),
        ("reverse",format!("{helpers} let both k = let _ = k (func () -> ()) in k writer let main () = ()"),"inferred"),
    ];
    for (name, uses) in [
        (
            "prior-empty",
            "let _ = k (func () -> ()) in let _ = k a in k writer",
        ),
        (
            "prior-pin",
            "let _ = k a in let _ = k (func () -> ()) in k writer",
        ),
        ("competing", "let _ = k a in let _ = k other in k writer"),
        ("swapped", "let _ = k other in let _ = k a in k writer"),
    ] {
        cases.push((
            name,
            format!(
                "{leaf} {helpers} let other () !pure = () let both k = {uses} let main () = ()"
            ),
            if name == "prior-empty" {
                "inferred"
            } else {
                "output"
            },
        ));
    }
    for (name, f, verdict) in [
        ("direct", "writer", "output"),
        ("wrapper", "wrap", "output"),
        ("id", "id", "ok"),
    ] {
        cases.push((
            name,
            format!("{helpers} let checked f x !pure = apply f x let main () = checked {f} ()"),
            verdict,
        ));
    }
    for (name, calls, verdict) in [
        ("first", "let _ = q wrap in r id", "output"),
        ("second", "let _ = q id in r writer", "output"),
        ("independent", "let _ = r id in q id", "ok"),
    ] {
        cases.push((
            name,
            format!("{helpers} {p} let main () = {calls}"),
            verdict,
        ));
    }
    for (name, producer) in [("left", "left"), ("right", "right")] {
        cases.push((
            name,
            format!(
                "let left () = let k () = perform Trace::emit 7 in k
let right () = let k () = perform Trace::emit 8 in k
let defer f = func () -> f ()
let main () !pure = let g = {producer} () in let ret () = g in ret () (let _ = defer g in ())"
            ),
            "output",
        ));
    }
    cases
}
