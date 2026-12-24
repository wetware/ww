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
    parse_file,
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
    let mut blocked = 0;
    for case in cases::cases() {
        total += 1;
        if case.id == "pipe-short-circuit" {
            // `||` is intentionally unimplemented. Keep the corpus row
            // visible, but do not claim its Bandung `checked` verdict.
            assert!(parse_file(case.source).is_err(), "{}", case.id);
            blocked += 1;
            continue;
        }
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
    assert_eq!((total, blocked, checked, rejected), (33, 1, 17 * 2, 15 * 2));
    println!(
        "collection probes total={total} checked={checked} rejected={rejected} blocked={blocked}"
    );
}
