//! Native command analysis to executable core Wasm. The source table, module
//! graph, checker and compiler plan are gone before the first instantiation.
use super::{branching::ranges, core_wat, prelude, profile, Full, Guarded};
use glia_frontend::{
    analysis::{
        analyze_sources_with_graph_with_contracts, Retention, SourceAnalysis, SourceSelection,
    },
    lookup::MODULE_LIMITS,
    source::{resolve_modules, Module, SourceTable},
};
use wasmtime::{Config, Engine, Instance, Store};

mod champ;

fn compile(source: &str, modules: &[(&str, &str)]) -> String {
    let mut baseline = None;
    for planning in [Full, Guarded] {
        let mut sources = SourceTable::new(MODULE_LIMITS);
        let command = sources.push_command(source).unwrap();
        let prelude = sources.push_auxiliary(prelude::OPERATIONS.source).unwrap();
        let sites = sources.push_auxiliary(prelude::ORDINARY_SOURCE).unwrap();
        let graph = resolve_modules(&mut sources, &[command], |name, _| {
            modules
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, text)| Module::new(name, format!("{name}.glia"), *text))
                .transpose()
        })
        .unwrap();
        let mut work = profile::WORK;
        let contracts = prelude::operation_declarations(prelude);
        let analysis = analyze_sources_with_graph_with_contracts(
            &sources,
            &graph,
            SourceAnalysis {
                command,
                prelude: Some(prelude),
                revision: 1,
                planning,
                retention: Retention::Conservative,
                selection: SourceSelection::Ordinary(&prelude::ordinary_declarations(sites)),
            },
            &contracts,
            &mut work,
        )
        .unwrap();
        let wat = core_wat(&analysis, &mut work, profile::PLAN, profile::EMIT).unwrap();
        assert_eq!(baseline.get_or_insert_with(|| wat.clone()), &wat);
    }
    baseline.unwrap()
}

fn run(text: &str) -> i32 {
    let engine = Engine::new(Config::new().consume_fuel(true)).unwrap();
    let module = wasmtime::Module::from_binary(&engine, &wat::parse_str(text).unwrap()).unwrap();
    let mut store = Store::new(&engine, ());
    store.set_fuel(1_000_000).unwrap();
    Instance::new(&mut store, &module, &[])
        .unwrap()
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap()
        .call(&mut store, ())
        .unwrap()
}

#[test]
fn checked_diamond_reuses_base_but_evaluates_both_calls() {
    let modules = [
        ("Base", fixture!("imports/Base")),
        ("Left", fixture!("imports/Left")),
        ("Right", fixture!("imports/Right")),
    ];
    let actual = compile(fixture!("imports/main"), &modules);
    assert_eq!(run(&actual), 0);
    // Observe the initialized answer instead of the status in a separate
    // test copy. The sole Base offset precedes answer in the wrapper.
    let probe = actual.replace("    i32.const 0\n  )\n)", "    local.get 1\n  )\n)");
    assert_ne!(probe, actual);
    assert_eq!(run(&probe), 42);
    assert_eq!(run(&probe.replace("i32.const 1\n", "i32.const 2\n")), 44);
}

fn writes(source: &str, modules: &[(&str, &str)], expected: &[&[u8]]) {
    let text = compile(source, modules);
    let engine = Engine::new(Config::new().consume_fuel(true)).unwrap();
    let bytes = wat::parse_str(&text).unwrap();
    for fail in 0..=expected.len() {
        ranges(&engine, &bytes, expected, fail);
    }
}

#[test]
fn different_producers_overlap_local_slots_and_preserve_order_and_failure() {
    let source = r#"
        let _ = Left::emit "a"
        let _ = Right::emit "b"
        let main () = Left::emit "c"
    "#;
    let left = r#"let prefix = "L" pub let emit text = let _ = perform IO::write_string prefix in perform IO::write_string text"#;
    let right = r#"let prefix = "R" pub let emit text = let _ = perform IO::write_string prefix in perform IO::write_string text"#;
    writes(
        source,
        &[("Left", left), ("Right", right)],
        &[b"L", b"a", b"R", b"b", b"L", b"c"],
    );
}

#[test]
fn replacement_module_and_primitive_aliases_are_decided_by_identity() {
    let source = r#"let main () = if Option::fold 40 == 42 then perform IO::write_string "yes" else perform IO::write_string "no""#;
    for (module, expected) in [
        ("pub let fold x = x + 2", "yes"),
        ("pub let fold x = x - 2", "no"),
    ] {
        writes(source, &[("Option", module)], &[expected.as_bytes()]);
    }
    let source = r#"let main () = Option::fold () (func b -> perform IO::write_string "some") (Bridge::make 42)"#;
    writes(
        source,
        &[
            ("Base", "pub let convert = Byte::of_i32"),
            ("Bridge", "pub let make = Base::convert"),
        ],
        &[b"some"],
    );
}

#[test]
fn factory_uses_private_helper_and_captured_value_across_instantiations() {
    let source = r#"
        let report x = perform IO::write_string x
        let _ = match Factory::make 41 {
            case Some n -> if n == 42 then report "answer" else report "wrong"
            case None -> report "missing"
        }
        let main () = match Factory::wrap "text" {
            case Some s -> report s
            case None -> report "missing"
        }
    "#;
    let factory = r#"
        let offset = 1
        let helper n = n + offset
        pub let wrap x = Some x
        pub let make n = wrap (helper n)
    "#;
    writes(source, &[("Factory", factory)], &[b"answer", b"text"]);
}

#[test]
fn discarded_and_unused_producer_initializers_precede_the_command_once() {
    let base = "let seed x = x + 1 let _ = seed 10 let unused = seed 20 pub let offset = seed 0";
    let left = "pub let left = Base::offset + 2";
    let right = "pub let right = Base::offset + 3";
    let source = "let answer = Left::left + Right::right let main () = ()";
    let text = compile(source, &[("Base", base), ("Left", left), ("Right", right)]);
    assert_eq!(run(&text), 0);
    let wrapper = text.split_once("(export \"glia_main_v2\")").unwrap().1;
    let constants: Vec<_> = wrapper
        .lines()
        .filter_map(|s| s.trim().strip_prefix("i32.const "))
        .collect();
    assert_eq!(constants, ["10", "20", "0", "2", "3", "0"]);
    assert_eq!(wrapper.matches("call 0\n").count(), 3);
}

#[test]
fn imported_wrapper_preserves_callback_identity_operand_order_and_failure() {
    let source = r#"
        let mark text = let _ = perform IO::write_string text in 3
        let visit n = perform IO::write_string "local"
        let main () =
          let _ = Walk::run (mark "a") visit (mark "b") in
          Walk::run 3 Other::visit 3
    "#;
    let walk = r#"
        let rec loop f n = if n == 0 then f n else loop f (n - 1)
        pub let run x f y = loop f (x + y)
    "#;
    let other = r#"pub let visit n = perform IO::write_string "other""#;
    writes(
        source,
        &[("Walk", walk), ("Other", other)],
        &[b"a", b"b", b"local", b"other"],
    );
}
