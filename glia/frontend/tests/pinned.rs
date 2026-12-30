#![allow(
    clippy::result_large_err,
    reason = "test helpers return the existing analysis failure directly"
)]

#[path = "fixtures/collections_cases.rs"]
mod cases;
#[path = "fixtures/collections_checks.rs"]
mod checks;

use glia_frontend::{
    analysis::{analyze_with_pinned, Analysis, Failure, Prelude, Retention},
    types::Planning,
};

const PLANNERS: [Planning; 2] = [Planning::Full, Planning::Guarded];

fn run<'a>(
    case: &'a cases::Case,
    declarations: &'a [glia_frontend::analysis::PinnedDeclaration],
    planner: Planning,
) -> Result<Analysis<'a>, Failure> {
    analyze_with_pinned(
        case.source,
        1,
        case.prelude.then_some(Prelude {
            source: cases::PRELUDE,
            revision: 9,
            contracts: &[],
        }),
        declarations,
        &mut (1 << 21),
        planner,
        Retention::Conservative,
    )
}

#[test]
fn bandung_collection_probes_match_checker_verdicts() {
    let declarations = checks::declarations();
    let selected = &declarations[..];
    let mut checked = 0;
    let mut rejected = 0;
    let mut total = 0;
    for case in cases::cases() {
        total += 1;
        let pinned = if case.schemes {
            assert_eq!(selected.len(), 4);
            selected
        } else {
            &[]
        };
        for planner in PLANNERS {
            let result = run(&case, pinned, planner);
            match (case.expected, result) {
                ("checked", Ok(a)) => {
                    checks::success(&a, case.schemes);
                    checked += 1;
                }
                ("checked", Err(failure)) => {
                    panic!(
                        "{} ({planner:?}): expected checked, got {failure:?}",
                        case.id
                    )
                }
                (expected, Err(failure)) => {
                    assert_eq!(
                        checks::rejection(&failure),
                        expected,
                        "{} ({planner:?})",
                        case.id
                    );
                    if expected == "Conflict" {
                        let Failure::Conflict(conflict) = &failure else {
                            unreachable!()
                        };
                        assert_eq!(conflict.label.name(), "call", "{}", case.id);
                        assert!(conflict.pin().is_some(), "{}", case.id);
                        assert!(
                            case.source[conflict.required.span.clone()].contains("Fixture::call"),
                            "{}: {}",
                            case.id,
                            &case.source[conflict.required.span.clone()]
                        );
                    }
                    rejected += 1;
                }
                (expected, Ok(_)) => {
                    panic!(
                        "{} ({planner:?}): expected {expected}, got checked",
                        case.id
                    )
                }
            }
        }
    }
    assert_eq!((total, checked, rejected), (33, 18 * 2, 15 * 2));
    println!("collection probes total={total} checked={checked} rejected={rejected}");
}

fn check_map(source: &str, planner: Planning) -> Result<Analysis<'_>, Failure> {
    analyze_with_pinned(
        source,
        1,
        Some(Prelude {
            source: cases::PRELUDE,
            revision: 9,
            contracts: &[],
        }),
        &checks::declarations(),
        &mut (1 << 21),
        planner,
        Retention::Conservative,
    )
}

#[test]
fn generic_map_keys_and_values_instantiate_independently() {
    for planner in PLANNERS {
        for program in [
            "let main () = let _ = Map::get 1 {} in ()",
            "let m = {} let n = m let get = Map::get
             let main () = let _ = (get 1 m, get true n, get \"a\" n) in ()",
            "let id x = x let m = {} let put = Map::update
             let main () = let _ = put 1 (func _ -> Some id) m in
                           let _ = put \"x\" (func _ -> Some true) m in
                           let _ = Map::get 1 {1: id} in ()",
            "let main () = let _ = {} == {} in ()",
            "let main () = let _ = Map::get (1, [true], \"a\") {} in ()",
            "let main () = let _ = Map::get {1: true} {} in ()",
            "type chain<'a> { End More ('a, chain<'a>) }
             let main () = let _ = Map::get (More (1, End)) {} in ()",
            "type marker<'a> { Mark }
             type box<'a> { Box (marker<'a>, 'a) }
             let key b = match b { case Box (m, _) -> {m: 1} }
             let id x = x let main () = let _ = key (Box (Mark, id)) in ()",
            "let main () !pure = let _ = Map::update 1
                 (func old -> let _ = perform Fixture::call 1 in old) in ()",
        ] {
            check_map(program, planner).unwrap_or_else(|e| panic!("{program} ({planner:?}) {e:?}"));
        }
    }
}

#[test]
fn ineligible_keys_are_rejected_after_instantiation_and_partial_application() {
    for planner in PLANNERS {
        for expr in [
            "Map::get id {}",
            "Map::get (add 1) {}",
            "Map::get (1, id) {}",
            "Map::get [id] {}",
            "Map::get {1: id} {}",
            "{{1: id}: true}",
            "{{}: 1, {1: id}: 2}",
            "Map::update id",
            "Map::get (More (id, End)) {}",
            "store id",
            "get id {}",
            "{1: id} == {1: id}",
            "let m = {None: 1} in Map::get (Some id) m",
        ] {
            let program = format!(
                "type chain<'a> {{ End More ('a, chain<'a>) }}
                let id x = x let add x y = x + y let store k = {{k: true}}
                let get = Map::get let main () = let _ = {expr} in ()"
            );
            let failure = check_map(&program, planner).err();
            assert!(
                matches!(failure, Some(Failure::Unsupported(_))),
                "{expr} {failure:?}"
            );
        }
        let source = "let id x = x let main () = let _ = {id: missing, id: 2} in ()";
        let Some(Failure::Unsupported(site)) = check_map(source, planner).err() else {
            panic!("the checker must reject the first key before visiting its value")
        };
        assert_eq!(site.span.start, source.find("{id").unwrap() + 1);
        assert_eq!(&source[site.span], "id");
    }
}

#[test]
fn expansive_keys_restrict_generalization_and_callback_effects_stay_latent() {
    for planner in PLANNERS {
        let source = "let id x = x let m = {id None: 1}
            let main () = let _ = Map::get (Some 1) m in
                          let _ = Map::get (Some true) m in ()";
        assert!(matches!(
            check_map(source, planner),
            Err(Failure::Mismatch { .. })
        ));
        let source = "let main () !pure = let _ = Map::update 1
            (func old -> let _ = perform Fixture::call 1 in old) {} in ()";
        let Some(Failure::Conflict(conflict)) = check_map(source, planner).err() else {
            panic!("the final application must expose the callback effect")
        };
        assert_eq!(conflict.label.name(), "call");
        assert!(source[conflict.required.span.clone()].contains("Fixture::call"));
    }
}

#[test]
fn invalid_lookup_points_to_the_argument_or_pipeline_stage() {
    for planner in PLANNERS {
        for (expr, expected) in [("Map::get id {}", "id"), ("id | Map::get", "Map::get")] {
            let source = format!("let id x = x let main () = let _ = {expr} in ()");
            let Some(Failure::Unsupported(site)) = check_map(&source, planner).err() else {
                panic!("{source}")
            };
            assert_eq!(&source[site.span], expected);
        }
    }
}
