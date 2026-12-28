#[path = "fixtures/pair_cases.rs"]
mod cases;
#[path = "fixtures/pair_checks.rs"]
mod checks;
#[path = "fixtures/requests.rs"]
mod requests;
use glia_frontend::{
    analysis::{analyze_with_retention, Prelude, Retention},
    types::Planning,
};

#[test]
fn product_sources_under_both_planners_and_retention_policies() {
    for (name, src, expected) in cases::cases() {
        for planner in [Planning::Full, Planning::Guarded] {
            for policy in [Retention::Conservative, Retention::ClosedFirstOrder] {
                let mut work = 1 << 21;
                requests::BYTES.set(Some((0, 0)));
                let result = analyze_with_retention(
                    &src,
                    1,
                    Some(Prelude {
                        source: cases::PRELUDE,
                        revision: 9,
                                            contracts: &[],
                    }),
                    &mut work,
                    planner,
                    policy,
                );
                let (retained, peak) = requests::BYTES.take().unwrap();
                let spent = (1 << 21) - work;
                let verdict = match result {
                    Ok(a) => {
                        checks::success(name, &a, &mut work);
                        let rows: usize = a.definitions().map(|(_, b)| b.allocation.rows).sum();
                        println!(
                            "pair-graph,{name},{planner:?},{policy:?},{},{},{},{},{}",
                            a.graph().joins().len(),
                            a.graph().constraints().len(),
                            a.stats().planning,
                            a.stats().replay_work,
                            rows
                        );
                        "checked"
                    }
                    Err(e) => checks::rejection(name, &src, e),
                };
                assert_eq!(verdict, expected, "{name}");
                println!("pair,{name},{planner:?},{policy:?},{spent},{peak},{retained},{verdict}");
            }
        }
    }
}
