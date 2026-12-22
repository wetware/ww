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
