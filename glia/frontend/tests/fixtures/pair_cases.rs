//! Identical inputs for the native and ordinary P3 source checks.
pub const PRELUDE: &str = "operation IO::read_digit : unit -> i32 !{input}
operation IO::write_i32 : i32 -> unit !{output}
operation Test::risky : unit -> i32 !{fail(WriteError)}
operation Test::pause : unit -> i32 !{suspend}";

pub fn matrix() -> Vec<(&'static str, String, &'static str)> {
    let mut cases = Vec::new();
    for line in include_str!("pairs.tsv").lines().skip(1) {
        let (name, rest) = line.split_once('\t').unwrap();
        let (expected, source) = rest.split_once('\t').unwrap();
        cases.push((name, source.to_string(), expected));
    }
    assert_eq!(cases.len(), 64);
    cases
}

pub fn cases() -> Vec<(&'static str, String, &'static str)> {
    let mut cases = matrix();
    for (name, depth) in [("deep64", 64), ("deep512", 512), ("deep4096", 4096)] {
        cases.push((
            name,
            format!(
                "let main () = let _ = {}(){} in ()",
                "(1, ".repeat(depth),
                ")".repeat(depth)
            ),
            "checked",
        ));
    }
    let mut balanced = "1".to_owned();
    for _ in 0..10 {
        balanced = format!("({balanced}, {balanced})");
    }
    cases.push((
        "balanced",
        format!("let main () = let _ = {balanced} in ()"),
        "checked",
    ));
    cases
}
