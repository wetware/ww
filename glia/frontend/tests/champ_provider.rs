//! Check the private provider directly, before any language map binding or
//! packaging. The six ordinary declarations come from the caller, not an
//! I32.glia module that could mask a changed compiler contract.
use glia_frontend::{
    analysis::{
        analyze_with_modules, ModuleAnalysisConfig, ModuleSelection, OrdinaryDeclaration,
        OrdinaryKind, Retention, SourceSelection,
    },
    lookup::MODULE_LIMITS,
    numeric::BitOp,
    source::{resolve_module, FhsLibrary, SourceTable},
    types::{Origin, Planning},
};

const SITES: &str = "I32::bit_and\nI32::bit_or\nI32::bit_xor\nI32::shl\nI32::shr\nI32::popcount";

#[test]
fn private_champ_provider_checks_with_the_six_i32_operations() {
    check("");
    check(include_str!("fixtures/champ/persistence.glia"));
    check(include_str!("fixtures/champ/collisions.glia"));
    check(include_str!("fixtures/champ/keys.glia"));
    check(include_str!("fixtures/champ/routing.glia"));
}

fn check(case: &str) {
    let stdlib = tempfile::tempdir().unwrap();
    std::fs::write(
        stdlib.path().join("Map.glia"),
        format!("{}\n{case}", include_str!("../../stdlib/Map.glia")),
    )
    .unwrap();
    let library = FhsLibrary::new(stdlib.path().to_str().unwrap()).unwrap();
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let source = sources.push_auxiliary(SITES).unwrap();
    let declarations = [
        BitOp::And,
        BitOp::Or,
        BitOp::Xor,
        BitOp::Shl,
        BitOp::Shr,
        BitOp::Popcount,
    ]
    .map(|op| {
        let name = format!("I32::{}", op.name());
        let start = SITES.find(&name).unwrap();
        OrdinaryDeclaration {
            kind: OrdinaryKind::I32Bit(op),
            origin: Origin {
                source,
                span: start..start + name.len(),
            },
        }
    });
    let graph = resolve_module(&mut sources, "Map", |name, limit| {
        library.load_within(name, limit)
    })
    .unwrap();
    assert_eq!(graph.modules().count(), 1);
    for planning in [Planning::Full, Planning::Guarded] {
        let config = ModuleAnalysisConfig {
            revision: 1,
            planning,
            retention: Retention::Conservative,
            prelude: None,
            selection: SourceSelection::Ordinary(&declarations),
        };
        let mut work = 10_000_000;
        let set = analyze_with_modules(
            &sources,
            &graph,
            ModuleSelection {
                entry: "Map",
                config,
            },
            &mut work,
        )
        .unwrap();
        let exports = set.entry().module_exports(&mut work).unwrap();
        assert!(exports.exports().is_empty());
        assert!(exports.types().public_types().next().is_none());
        assert!(exports.types().public_constructors().next().is_none());
    }
}
