//! Parser acceptance only. The command and checking oracles remain in cases.json.
use glia_frontend::parse_file;

macro_rules! accepts {
    ($test:ident, $file:literal) => {
        #[test]
        fn $test() {
            let source = include_str!(concat!(
                "../../../tests/glia/conformance/m1/",
                $file,
                ".glia"
            ));
            let file = parse_file(source).unwrap();
            assert_eq!(
                file.definitions().next_back().unwrap().span.end,
                source.trim_end().len()
            );
        }
    };
}

accepts!(unit_main, "unit-main");
accepts!(map, "map");
accepts!(map_output, "map-output");
accepts!(partial, "partial");
accepts!(ignore_callback, "ignore-callback");
accepts!(polymorphic_value, "polymorphic-value");
accepts!(explicit_argument, "explicit-argument");
accepts!(wrap, "wrap");
accepts!(operand_order, "operand-order");
accepts!(echo_byte, "echo-byte");

// These rejections belong to the checker.
accepts!(reject_application, "reject-application");
accepts!(reject_generalization, "reject-generalization");
accepts!(reject_perform_function, "reject-perform-function");
accepts!(reject_pure_partial, "reject-pure-partial");
accepts!(reject_transitive_output, "reject-transitive-output");

#[test]
fn reject_syntax() {
    let source = include_str!("../../../tests/glia/conformance/m1/reject-syntax.glia");
    let error = parse_file(source).unwrap_err();
    assert!(error.expected.contains("operand"));
    let close = source.find("1 + )").unwrap() + 4;
    assert_eq!(error.span, close..close + 1);
}
