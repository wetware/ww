use glia_frontend::{
    analysis::{analyze_with_ordinary, Prelude, Retention},
    types::Planning,
};

#[path = "fixtures/ordinary_cases.rs"]
mod cases;
#[path = "fixtures/ordinary_checks.rs"]
mod checks;

#[test]
fn ordinary_matrix_and_m1() {
    assert_eq!(cases::matrix().count(), 72);
    assert_eq!(cases::m1().count(), 16);
    for c in cases::matrix().chain(cases::controls()).chain(cases::m1()) {
        let (items, n) = checks::inventory(c.profile);
        for (mode, planning, retention) in [
            ('K', Planning::Full, Retention::Conservative),
            ('L', Planning::Guarded, Retention::Conservative),
            ('X', Planning::Full, Retention::ClosedFirstOrder),
            ('Y', Planning::Guarded, Retention::ClosedFirstOrder),
        ] {
            let mut work = 1 << 21;
            let result = analyze_with_ordinary(
                c.source,
                1,
                Some(Prelude {
                    source: c.prelude,
                    revision: 9,
                                    contracts: &[],
                }),
                &items[..n],
                &mut work,
                planning,
                retention,
            );
            let spent = (1 << 21) - work;
            let verdict = match &result {
                Ok(a) => {
                    checks::success(a, c.profile);
                    "checked"
                }
                Err(e) => checks::rejection(e),
            };
            println!(
                "ordinary-{}-{},{},{},{}",
                c.id, c.profile, mode, spent, verdict
            );
            assert_eq!(verdict, c.expected, "{} {:?}", c.id, result.err());
        }
    }
}

#[path = "../../frontend-cell/src/profile.rs"]
mod profile;

#[test]
fn unselected_name_and_checked_external_alias_stop_at_different_stages() {
    use glia_frontend::{
        command::core_wat,
        diagnostic::{Class, Stage},
        types::Origin,
    };

    let src = "let unused = (Byte::of_i32) let main () = ()";
    let (items, n) = checks::inventory("All");
    for planner in [Planning::Full, Planning::Guarded] {
        let mut work = profile::WORK;
        let failure = glia_frontend::analysis::analyze_with_planning(src, 19, &mut work, planner)
            .err()
            .unwrap();
        let check = failure.observation();
        assert_eq!(
            (check.stage, check.class),
            (Stage::Check, Class::Unsupported)
        );
        assert_eq!(
            check.primary,
            Some(Origin {
                source: 19,
                span: 14..26
            })
        );

        let mut work = profile::WORK;
        let analysis = analyze_with_ordinary(
            src,
            19,
            None,
            &items[..n],
            &mut work,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let failure = core_wat(&analysis, &mut work, profile::PLAN, profile::EMIT).unwrap_err();
        drop(analysis);
        let lowering = failure.observation();
        assert_eq!(
            (lowering.stage, lowering.class),
            (Stage::Ir, Class::Unsupported)
        );
        assert_eq!(
            lowering.primary,
            Some(Origin {
                source: 19,
                span: 13..27
            })
        );
    }
}
