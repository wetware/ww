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

#[test]
fn imported_wrapper_forwards_exact_callbacks_through_recursion() {
    let provider = "let rec find same change k n =
        if n == 0 then if same k 1 then change k else 0
        else find same change k (n - 1)
        let lookup same change k n = find same change k n
        pub let update_by hash same k change = lookup same change k (hash k)";
    let client = "let hash k = k + 3
        let equal a b = a == b
        let inc k = k + 1
        let alias = inc
        let dec k = k - 1
        let main () =
          let _ = Probe::update_by hash equal 1 inc in
          let _ = Probe::update_by hash equal 1 (alias) in
          let _ = Probe::update_by hash equal 1 dec in ()";
    let mut sources = SourceTable::new(MODULE_LIMITS);
    let slot = sources.push_command(client).unwrap();
    let graph = resolve_modules(&mut sources, &[slot], |name, _| {
        Ok::<_, ()>(Some(
            Module::new(name, "Probe.glia", provider.to_owned()).unwrap(),
        ))
    })
    .unwrap();
    let mut expected = None;
    for planning in [Planning::Guarded, Planning::Full] {
        let mut work = u32::MAX;
        let analysis = analyze_sources_with_graph(
            &sources,
            &graph,
            SourceAnalysis {
                planning,
                ..command(slot)
            },
            &mut work,
        )
        .unwrap();
        let ir = Program::build(&analysis, &mut work).unwrap();
        // main, four callbacks, two instances each of update_by, lookup and find.
        let limits = PlanLimits { bodies: 11, ..PLAN };
        let plan = Plan::build(&ir, &mut work, limits).unwrap();
        assert_eq!(plan.bodies.len(), 11);
        let calls = |index: usize| {
            plan.bodies[index]
                .actions
                .iter()
                .filter_map(|a| match a {
                    Action::Call { target, .. } => Some(*target),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let [first, alias, second] = calls(plan.entry)[..] else {
            panic!()
        };
        assert_eq!(first, alias);
        assert_ne!(first, second);
        for wrapper in [first, second] {
            assert_eq!(plan.bodies[wrapper].params.len(), 1);
            let [_, lookup] = calls(wrapper)[..] else {
                panic!()
            };
            let [find] = calls(lookup)[..] else { panic!() };
            assert_eq!(plan.bodies[find].params.len(), 2);
            assert!(matches!(calls(find).as_slice(), [_, _, target] if *target == find));
        }
        let wat = command::emit(&plan, &mut work, EMIT).unwrap();
        assert_eq!(expected.get_or_insert_with(|| wat.clone()), &wat);
        assert_eq!(
            Plan::build(&ir, &mut work, PlanLimits { bodies: 10, ..PLAN }).err(),
            Some(specialize::Failure::BodyLimit)
        );
    }
}

#[test]
fn ordinary_callbacks_preserve_failures_and_reject_dynamic_or_captured_targets() {
    sweep_analysis(
        &analyze(
            include_str!("../../../tests/fixtures/specialize/callback.glia"),
            Profile::Plain,
            Planning::Guarded,
        ),
        "closed named callback",
    );
    sweep_analysis(
        &analyze(
            "let visit x = x + 1 let run f k = k let main () = let _ = run visit 42 in ()",
            Profile::Plain,
            Planning::Guarded,
        ),
        "unused named callback",
    );
    let source = "let invoke f = f () let visit () = perform IO::write_string \"x\"
        let main () = invoke visit";
    let analysis = analyze(source, Profile::List, Planning::Guarded);
    let mut work = u32::MAX;
    let ir = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&ir, &mut work, PLAN).unwrap();
    assert!(plan.needs_failure && plan.bodies.iter().all(|body| body.fallible));
    command::emit(&plan, &mut work, EMIT).unwrap();

    for source in [
        include_str!("../../../tests/fixtures/specialize/computed-callback.glia"),
        "let invoke f = f () let done () = ()
         let main () = invoke (let _ = perform IO::read_byte () in done)",
        "let invoke f = () let done () = ()
         let main () = invoke (let _ = perform IO::read_byte () in done)",
        "let invoke f = f () let main () =
          let x = 1 in let get () = x in let read () = get () in let _ = invoke read in ()",
    ] {
        let analysis = analyze(source, Profile::List, Planning::Guarded);
        let ir = Program::build(&analysis, &mut work).unwrap();
        let Err(specialize::Failure::Unsupported(site)) = Plan::build(&ir, &mut work, PLAN) else {
            panic!("expected unsupported callback in {source}");
        };
        assert_eq!(site.source, 1);
        assert!(source[site.span].starts_with("invoke "));
    }
}
