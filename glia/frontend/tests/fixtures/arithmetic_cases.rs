//! Identical command bytes for native checks and the ordinary Cell.
pub const PRELUDE: &str = "operation IO::read_digit : unit -> i32 !{input}
operation IO::write_i32 : i32 -> unit !{output}
operation Test::risky : unit -> i32 !{fail(WriteError)}
operation Test::pause : unit -> i32 !{suspend}";

pub fn cases() -> Vec<(&'static str, String, &'static str)> {
    let mut cases = Vec::new();
    for line in include_str!("arithmetic.tsv").lines().skip(1) {
        let (name, rest) = line.split_once('\t').unwrap();
        let (expected, source) = rest.split_once('\t').unwrap();
        cases.push((name, source.to_string(), expected));
    }
    macro_rules! m1 {
        ($name:literal,$expected:literal) => {
            cases.push((
                $name,
                include_str!(concat!(
                    "../../../../tests/glia/conformance/m1/",
                    $name,
                    ".glia"
                ))
                .into(),
                $expected,
            ));
        };
    }
    m1!("partial", "checked");
    m1!("wrap", "checked");
    m1!("reject-application", "NotCallable");
    m1!("reject-perform-function", "Unresolved");
    m1!("reject-syntax", "Syntax");
    for (name, count) in [("sum64", 64), ("sum512", 512), ("sum4096", 4096)] {
        cases.push((
            name,
            format!("let main () = let _ = 0{} in ()", " + 1".repeat(count)),
            "checked",
        ));
    }
    cases
}
