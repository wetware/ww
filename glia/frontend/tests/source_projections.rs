#[path = "fixtures/projection_cases.rs"]
mod cases;
#[path = "fixtures/projection_checks.rs"]
mod checks;
#[path = "../../frontend-cell/src/profile.rs"]
mod profile;
#[path = "fixtures/requests.rs"]
mod requests;
use glia_frontend::{
    analysis::{analyze_with_projections, Prelude, Retention},
    types::Planning,
};

#[test]
fn projection_matrix() {
    let mut count = 0;
    for (name, src, expected) in cases::cases().chain(cases::controls()) {
        count += 1;
        let selected = checks::inventory();
        for planner in [Planning::Full, Planning::Guarded] {
            for retention in [Retention::Conservative, Retention::ClosedFirstOrder] {
                let mut work = 1 << 21;
                requests::BYTES.set(Some((0, 0)));
                let result = analyze_with_projections(
                    src,
                    1,
                    Some(Prelude {
                        source: cases::PRELUDE,
                        revision: 9,
                                            contracts: &[],
                    }),
                    checks::select(name, &selected),
                    &mut work,
                    planner,
                    retention,
                );
                let (live, peak) = requests::BYTES.take().unwrap();
                let used = (1 << 21) - work;
                let verdict = match result {
                    Ok(a) => {
                        checks::success(name, &a, &mut work);
                        "checked"
                    }
                    Err(e) => checks::rejection(name, src, e),
                };
                println!(
                    "projection,{name},{planner:?},{retention:?},{used},{peak},{live},{verdict}"
                );
                assert_eq!(expected, verdict, "{name}");
            }
        }
    }
    assert_eq!(count, 41);
}

#[test]
fn unused_projections_preserve_code_for_supported_source_bindings() {
    for source in [
        "let main () = ()",
        "let id x = x let alias = id let _ = alias 42 let main () = alias ()",
    ] {
        let mut baseline = None;
        for planner in [Planning::Full, Planning::Guarded] {
            for (name, _, _) in cases::controls() {
                let mut work = profile::WORK;
                let analysis = analyze_with_projections(
                    source,
                    1,
                    None,
                    checks::select(name, &checks::inventory()),
                    &mut work,
                    planner,
                    Retention::Conservative,
                )
                .unwrap();
                let before = work;
                let wat = glia_frontend::command::core_wat(
                    &analysis,
                    &mut work,
                    profile::PLAN,
                    profile::EMIT,
                )
                .unwrap();
                assert_eq!(&wat, baseline.get_or_insert_with(|| wat.clone()));
                println!(
                    "unused projection slots {name} {planner:?} core_wat work={}",
                    before - work
                );
            }
        }
    }
}
