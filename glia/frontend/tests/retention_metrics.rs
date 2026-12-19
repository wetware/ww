//! Measure native peak requested bytes for the same commands as the P3 guest.
#[path = "../../../tests/glia/retention_cases.rs"]
mod cases;
#[path = "fixtures/requests.rs"]
mod requests;
#[path = "../../../tests/glia/parser/src/retention.rs"]
mod retention;

#[test]
#[ignore = "run python3 tests/glia/measure_retention.py"]
fn source_retention() {
    for (name, src, modes, expected) in cases::cases() {
        for (mode, outcome) in modes.into_iter().zip(expected) {
            requests::BYTES.set(Some((0, 0)));
            let sample = retention::run(&src, mode);
            let (live, peak) = requests::BYTES.take().unwrap();
            assert_eq!(live, 0);
            assert_eq!(sample.verdict, outcome, "{name}");
            println!(
                "retention {name} {} {} {sample} {peak} {outcome}",
                mode as char,
                src.len()
            );
        }
    }
}
