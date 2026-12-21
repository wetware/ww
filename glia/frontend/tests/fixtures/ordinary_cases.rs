//! Shared native and ordinary P3 inputs. Use original bytes for M1.
const ECHO: &str = include_str!("../../../../tests/glia/conformance/m1/echo-byte.glia");
const BYTES: &str = "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}";
const DIGITS: &str = "operation IO::read_digit : unit -> i32 !{input}
operation IO::write_i32 : i32 -> unit !{output}";

pub struct Case {
    pub id: &'static str,
    pub profile: &'static str,
    pub prelude: &'static str,
    pub source: &'static str,
    pub expected: &'static str,
}

pub fn matrix() -> impl Iterator<Item = Case> {
    include_str!("ordinary.tsv").lines().skip(1).map(|line| {
        let mut fields = line.split('\t');
        let id = fields.next().unwrap();
        let profile = fields.next().unwrap();
        let expected = fields.next().unwrap();
        let source = fields.next().unwrap();
        Case {
            id,
            profile,
            expected,
            source: if source == "@echo-byte" { ECHO } else { source },
            prelude: match id {
                "R12" => include_str!("ordinary-shadow.prelude"),
                "E13" | "E14" | "E15" => BYTES,
                "R06" | "R13" => "",
                _ => include_str!("ordinary.prelude"),
            },
        }
    })
}

pub fn controls() -> impl Iterator<Item = Case> {
    matrix()
        .filter(|c| matches!(c.id, "R06" | "R13"))
        .flat_map(|c| {
            ["-", "First+Second", "Of+Fold", "To+First"].map(|profile| Case { profile, ..c })
        })
}

pub fn m1() -> impl Iterator<Item = Case> {
    macro_rules! command {
        ($name:literal,$profile:literal,$expected:literal) => {
            Case {
                id: concat!("m1-", $name),
                profile: $profile,
                source: include_str!(concat!(
                    "../../../../tests/glia/conformance/m1/",
                    $name,
                    ".glia"
                )),
                prelude: if $name == "echo-byte" { BYTES } else { DIGITS },
                expected: $expected,
            }
        };
    }
    [
        command!("unit-main", "-", "checked"),
        command!("map", "First+Second", "checked"),
        command!("map-output", "First+Second", "checked"),
        command!("reject-transitive-output", "First+Second", "Conflict"),
        command!("partial", "-", "checked"),
        command!("ignore-callback", "-", "checked"),
        command!("polymorphic-value", "-", "checked"),
        command!("explicit-argument", "-", "checked"),
        command!("reject-pure-partial", "-", "Mismatch"),
        command!("reject-generalization", "-", "Mismatch"),
        command!("wrap", "-", "checked"),
        command!("reject-application", "-", "NotCallable"),
        command!("reject-perform-function", "-", "Unresolved"),
        command!("reject-syntax", "-", "Parse"),
        command!("operand-order", "-", "checked"),
        command!("echo-byte", "Fold", "checked"),
    ]
    .into_iter()
}
