//! Exercise private helpers inside the producer. Only test wrappers expose
//! operations. No I32 module is supplied, so lowering must use the selected
//! numeric declarations.
use super::{compile_with_bits, ranges, Config, Engine};
use glia_frontend::numeric::BitOp::{self, And, Or, Popcount, Shl, Shr, Xor};

const BITS: &[BitOp] = &[And, Or, Xor, Shl, Shr, Popcount];
const PROVIDER: &str = include_str!("../../../../glia/stdlib/Map.glia");

fn exercise(source: &str, module: &str, expected: &[&[u8]]) {
    let wat = compile_with_bits(source, &[("Map", module)], BITS);
    assert!(!wat.contains("call_indirect") && !wat.contains("call_ref"));
    let engine = Engine::new(Config::new().wasm_gc(true).consume_fuel(true)).unwrap();
    let bytes = wat::parse_str(wat).unwrap();
    for fail in 0..=expected.len() {
        ranges(&engine, &bytes, expected, fail);
    }
}

fn check(case: &str, name: &str) {
    let module = format!("{PROVIDER}\n{case}\npub let run () = {name} ()");
    exercise(
        r#"let main () =
             if Map::run () then perform IO::write_string "pass"
             else perform IO::write_string "fail""#,
        &module,
        &[b"pass"],
    );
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
    exercise(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/client.glia"),
        &module,
        &[b"new", b"new", b"old", b"one", b"two"],
    );
}

// The test hash and bytewise comparison are fixture operations. The two
// spellings of é must stay distinct. "costarring" and "liquid" collide
// under the fixture's FNV-1a routing word.
#[test]
fn utf8_bytes_identify_keys_even_when_hashes_collide() {
    check(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/utf8.glia"),
        "utf8",
    );
}

// These closed callbacks digest and compare the logical entries of each
// inner map. The two insertion orders produce different AVL shapes.
#[test]
fn inner_maps_as_keys_ignore_history_but_observe_values() {
    check(
        include_str!("../../../../glia/frontend/tests/fixtures/champ/nested.glia"),
        "nested",
    );
}
