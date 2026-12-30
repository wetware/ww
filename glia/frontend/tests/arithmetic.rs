#[path = "fixtures/arithmetic_cases.rs"]
mod cases;
#[path = "fixtures/arithmetic_checks.rs"]
mod checks;
#[path = "fixtures/requests.rs"]
mod requests;
use glia_frontend::{
    analysis::{analyze_with_retention, Prelude, Retention},
    types::Planning,
};

#[test]
fn arithmetic_under_both_planners_and_retention_policies() {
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
                        "checked"
                    }
                    Err(e) => checks::rejection(name, &src, e),
                };
                assert_eq!(verdict, expected, "{name}");
                println!(
                    "arithmetic,{name},{planner:?},{policy:?},{spent},{peak},{retained},{verdict}"
                );
            }
        }
    }
}

#[test]
fn arithmetic_keeps_argument_effects_separate_from_returned_function_effects() {
    use glia_frontend::{analysis::analyze_with_prelude_and_planning, types::RowExpr, Expression};
    for (name, src, _) in cases::cases()
        .into_iter()
        .filter(|(name, ..)| matches!(*name, "caller" | "returned"))
    {
        for planner in [Planning::Full, Planning::Guarded] {
            let mut work = 1 << 21;
            let a = analyze_with_prelude_and_planning(
                &src,
                1,
                Prelude {
                    source: cases::PRELUDE,
                    revision: 9,
                    contracts: &[],
                },
                &mut work,
                planner,
            )
            .unwrap();
            let mut has_input = |row| {
                let mut pending = vec![row];
                let mut input = false;
                while let Some(row) = pending.pop() {
                    match a.graph().inspect(row, &mut work).unwrap() {
                        RowExpr::Fixed(labels, _) => {
                            for label in labels {
                                assert_eq!(label.name(), "input");
                                input = true;
                            }
                        }
                        RowExpr::Union(left, right, _) => pending.extend([left, right]),
                        RowExpr::Unknown | RowExpr::Difference(..) => {
                            panic!("expected closed rows")
                        }
                    }
                }
                input
            };
            let Expression::Let(def, _) = a.file().definitions().next_back().unwrap().body.kind()
            else {
                panic!()
            };
            let call = match def.body.kind() {
                Expression::Infix(first, _) => first,
                Expression::Apply(..) => def.body,
                _ => panic!(),
            };
            let mut stages = a.stages(call).unwrap();
            assert_eq!(stages.len(), 2);
            let (_, first) = stages.next().unwrap();
            let (_, last) = stages.next().unwrap();
            assert!(!has_input(first.latent));
            assert_eq!(has_input(first.argument.evaluation), name == "caller");
            assert_eq!(has_input(first.result.evaluation), name == "caller");
            assert_eq!(has_input(last.latent), name == "returned");
            assert!(has_input(a.fact(def.body).unwrap().judgment.evaluation));
        }
    }
}
