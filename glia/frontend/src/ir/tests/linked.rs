use super::*;
use crate::{
    analysis::{analyze_sources_with_graph, SourceAnalysis, SourceSelection},
    lookup::MODULE_LIMITS,
    source::{resolve_modules, FhsLibrary, Module, SourceTable},
};

fn command(command: u32) -> SourceAnalysis<'static> {
    SourceAnalysis {
        command,
        revision: 1,
        planning: Planning::Guarded,
        retention: Retention::Conservative,
        prelude: None,
        selection: SourceSelection::Empty,
    }
}

#[test]
fn diamond_has_one_initializer_and_retries_with_the_original_analysis() {
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let slot = sources
        .push(include_str!("../../../tests/fixtures/imports/main.glia"))
        .unwrap();
    let lib = FhsLibrary::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/imports"
    ))
    .unwrap();
    let graph = resolve_modules(&mut sources, &[slot], |name, limit| {
        lib.load_within(name, limit)
    })
    .unwrap();
    let check =
        || analyze_sources_with_graph(&sources, &graph, command(slot), &mut (1 << 25)).unwrap();
    let a = check();
    let foreign = check();
    let reference = a.imported("Left", "step").unwrap().binding;
    assert!(matches!(
        a.resolve_import(&foreign, reference, &mut 100),
        Err(CheckFailure::InvalidHandle)
    ));
    let mut work = u32::MAX;
    let ir = Program::build(&a, &mut work).unwrap();
    assert_eq!(ir.modules.len(), 3);
    let build_cost = u32::MAX - work;
    assert!(matches!(
        Program::build(&a, &mut (build_cost - 1)),
        Err(Failure::WorkLimit)
    ));
    let plan = Plan::build(&ir, &mut work, PLAN).unwrap();
    assert_eq!(plan.bodies.len(), 5);
    assert_eq!(
        plan.init
            .iter()
            .filter(|a| matches!(a, Action::Bind(..)))
            .count(),
        2
    );
    let wat = command::emit(&plan, &mut work, EMIT).unwrap();
    let mut short = u32::MAX - work - 1;
    assert_eq!(
        command::core_wat(&a, &mut short, PLAN, EMIT),
        Err(LowerFailure::Emission(EmitFailure::WorkLimit))
    );
    assert_eq!(
        command::core_wat(&a, &mut (u32::MAX - work), PLAN, EMIT).unwrap(),
        wat
    );
    sweep_analysis(&a, "checked diamond");
}

#[test]
fn unused_exports_affect_checking_but_do_not_reserve_bodies_or_nodes() {
    let mut baseline = None;
    for n in [0, 64, 512, 1024] {
        let mut text = String::new();
        for index in 0..n {
            text.push_str(&format!("pub let item{index} x = x + 7\n"));
        }
        text.push_str("let inner x = x + 2\npub let run x = inner x\n");
        let mut sources = SourceTable::new(MODULE_LIMITS);
        let slot = sources
            .push("let main () = let _ = Wide::run 40 in ()")
            .unwrap();
        let graph = resolve_modules(&mut sources, &[slot], |name, _| {
            Ok::<_, ()>(Some(Module::new(name, "Wide.glia", text.clone()).unwrap()))
        })
        .unwrap();
        let mut work = u32::MAX;
        let a = analyze_sources_with_graph(&sources, &graph, command(slot), &mut work).unwrap();
        let check = u32::MAX - work;
        if n == 64 {
            sweep_analysis(&a, "sparse producer");
        }
        let start = work;
        let ir = Program::build(&a, &mut work).unwrap();
        let build = start - work;
        let unit = &ir.modules[0];
        assert_eq!(unit.roots().len(), 2);
        let start = work;
        let plan = Plan::build(&ir, &mut work, PLAN).unwrap();
        let planning = start - work;
        let start = work;
        let wat = command::emit(&plan, &mut work, EMIT).unwrap();
        let emit = start - work;
        eprintln!("unused={n} check={check} IR={build} plan={planning} emit={emit} requested={} nodes={} bodies={} wat={}",plan.usage.requested,unit.nodes.len(),plan.bodies.len(),wat.len());
        let fixed = (
            unit.nodes.len(),
            unit.nodes.capacity(),
            unit.definitions.capacity(),
            plan.bodies.len(),
            planning,
            plan.usage.requested,
            emit,
            wat,
        );
        assert_eq!(baseline.get_or_insert_with(|| fixed.clone()), &fixed);
    }
}
