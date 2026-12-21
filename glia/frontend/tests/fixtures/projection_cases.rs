//! Shared source inputs. Preserve the original M1 byte offsets.
pub const PRELUDE: &str = "operation IO::read_digit : unit -> i32 !{input}
operation IO::write_i32 : i32 -> unit !{output}
operation Test::risky : unit -> i32 !{fail(WriteError)}
operation Test::pause : unit -> i32 !{suspend}";

pub fn cases() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    include_str!("projections.tsv")
        .lines()
        .skip(1)
        .map(|line| {
            let (name, rest) = line.split_once('\t').unwrap();
            let (expected, source) = rest.split_once('\t').unwrap();
            (name, source, expected)
        })
        .chain([
            (
                "m1-map",
                include_str!("../../../../tests/glia/conformance/m1/map.glia"),
                "checked",
            ),
            (
                "m1-map-output",
                include_str!("../../../../tests/glia/conformance/m1/map-output.glia"),
                "checked",
            ),
            (
                "m1-reject-transitive-output",
                include_str!("../../../../tests/glia/conformance/m1/reject-transitive-output.glia"),
                "Conflict",
            ),
        ])
}

pub fn controls() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    ["empty", "unused-first", "unused-second", "unused-both"]
        .into_iter()
        .map(|name| (name, "let main () = ()", "checked"))
}
