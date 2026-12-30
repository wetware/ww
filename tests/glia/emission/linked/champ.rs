//! Exercise private helpers inside the producer. Only test wrappers expose
//! operations. The arithmetic I32 fixture stands in for command bit lowering.
//! The separate frontend test checks Map.glia against ordinary declarations.
use super::{compile, ranges, Config, Engine};

const PROVIDER: &str = include_str!("../../../../glia/stdlib/Map.glia");
const BITS: &str = include_str!("../../../../glia/frontend/tests/fixtures/champ/I32.glia");

fn check(case: &str, name: &str) {
    let module = format!("{PROVIDER}\n{case}\npub let run () = {name} ()");
    let wat = compile(
        r#"let main () =
             if Map::run () then perform IO::write_string "pass"
             else perform IO::write_string "fail""#,
        &[("Map", &module), ("I32", BITS)],
    );
    assert!(!wat.contains("call_indirect") && !wat.contains("call_ref"));
    let engine = Engine::new(Config::new().wasm_gc(true).consume_fuel(true)).unwrap();
    ranges(&engine, &wat::parse_str(wat).unwrap(), &[b"pass"], 0);
}

#[test]
fn edits_preserve_predecessors_and_aliases() {
    check(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/persistence.glia"),
        "persistence",
    );
}

#[test]
fn full_hash_ties_compare_in_order_across_different_tree_shapes() {
    check(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/collisions.glia"),
        "collisions",
    );
}

#[test]
fn recursive_keys_and_equivalent_replacements_keep_the_latest_representative() {
    check(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/keys.glia"),
        "keys",
    );
}

#[test]
fn all_bitmap_positions_and_partial_final_digit_preserve_order() {
    check(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/routing.glia"),
        "routing",
    );
}

// A test-only opaque wrapper puts the change and visit callbacks in the
// caller. Check each failure prefix as well as the complete sequence.
#[test]
fn caller_callbacks_run_once_and_stop_at_the_first_failed_write() {
    let wrapper = include_str!("../../../../glia/frontend/tests/fixtures/champ/effects.glia");
    let module = format!("{PROVIDER}\n{wrapper}");
    super::writes(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/client.glia"),
        &[("Map", &module), ("I32", BITS)],
        &[b"new", b"new", b"old", b"one", b"two"],
    );
}
