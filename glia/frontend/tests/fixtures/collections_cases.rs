//! Bandung's pinned collection acceptance programs and literal verdict table.
//! These fixtures establish checker verdicts only; no fixture uses duplicate keys.
pub const PRELUDE: &str = include_str!("collections/preludes/collections.prelude");
const CHECKER: &str = include_str!("collections/checker.tsv");

pub struct Case {
    pub id: &'static str,
    pub source: &'static str,
    pub expected: &'static str,
    pub prelude: bool,
    pub schemes: bool,
}

macro_rules! programs {
    ($($id:literal),* $(,)?) => {
        fn source(id: &str) -> &'static str {
            match id {
                $( $id => include_str!(concat!("collections/programs/", $id, ".glia")), )*
                _ => panic!("unknown collection program {id}"),
            }
        }
    };
}

programs! {
        "fold-args",
        "fold-empty",
        "fold-order",
        "fold-partial-weak",
        "fold-reject-pure",
        "fold-reject-seed",
        "fold-reject-step",
        "fold-types",
        "map-empty",
        "map-get-reject-key",
        "map-independent-types",
        "map-literal-get",
        "map-literal-mixed",
        "map-nested-option",
        "map-order-cardinality",
        "map-partial-weak",
        "map-reject-callback",
        "map-reject-element",
        "map-reject-pure",
        "map-rows",
        "map-types",
        "map-update-failure",
        "map-update-once",
        "map-update-persistent",
        "map-update-reject-callback",
        "map-update-reject-pure",
        "map-update-remove",
        "pipe-chain",
        "pipe-not-callable",
        "pipe-order",
        "pipe-partial-weak",
        "pipe-short-circuit",
        "pipe-stage-mismatch"
}

pub fn cases() -> impl Iterator<Item = Case> {
    CHECKER.lines().skip(1).map(|line| {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(fields.len(), 9, "malformed checker row: {line}");
        let (id, program, prelude, schemes, expected) =
            (fields[0], fields[2], fields[3], fields[4], fields[5]);
        assert_eq!(program, format!("programs/{id}.glia"));
        Case {
            id,
            source: source(id),
            expected,
            prelude: prelude != "-",
            schemes: schemes != "-",
        }
    })
}
