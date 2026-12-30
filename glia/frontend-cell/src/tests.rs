use super::{compile, faults, profile::*};

const SOURCES: [&[u8]; 4] = [
    include_bytes!("../../frontend/tests/fixtures/emission/hello-world.glia"),
    ECHO.as_bytes(),
    include_bytes!("../../frontend/tests/fixtures/specialize/initialize.glia"),
    include_bytes!("../../frontend/tests/fixtures/emission/arithmetic.glia"),
];

#[test]
fn shared_work_exhausts_each_phase_and_retries_exactly() {
    for source in SOURCES {
        let mut work = WORK;
        let expected = compile(source, &mut work, PLAN, EMIT).unwrap();
        let cost = WORK - work;
        let mut phases = Vec::new();
        for mut allowance in 0..cost {
            let diagnostic = compile(source, &mut allowance, PLAN, EMIT).unwrap_err();
            let message = std::str::from_utf8(&diagnostic).unwrap();
            assert_eq!(allowance, 0);
            let phase = ["check resource", "IR", "specialization", "emission"]
                .into_iter()
                .find(|p| message.contains(&format!("{p} WorkLimit")))
                .unwrap_or_else(|| panic!("{message}"));
            if phases.last() != Some(&phase) {
                phases.push(phase);
            }
        }
        assert_eq!(
            phases,
            ["check resource", "IR", "specialization", "emission"]
        );
        let mut exact = cost;
        assert_eq!(compile(source, &mut exact, PLAN, EMIT).unwrap(), expected);
        assert_eq!(exact, 0);
    }
}

#[test]
fn late_output_failure_never_returns_a_prefix() {
    for source in SOURCES {
        let mut work = WORK;
        faults::TRIAL.set(Some((0, 0)));
        let expected = compile(source, &mut work, PLAN, EMIT).unwrap();
        let last = faults::TRIAL.take().unwrap().0;
        faults::TRIAL.set(Some((0, last)));
        let rejected = compile(source, &mut work, PLAN, EMIT);
        faults::TRIAL.set(None);
        let diagnostic = String::from_utf8(rejected.unwrap_err()).unwrap();
        assert!(diagnostic.contains("emission Allocation"), "{diagnostic}");

        let mut emit = EMIT;
        emit.output_bytes = expected.len() - 1;
        let limit = compile(source, &mut work, PLAN, emit).unwrap_err();
        assert!(std::str::from_utf8(&limit)
            .unwrap()
            .contains("emission OutputLimit"));
        emit.output_bytes += 1;
        assert_eq!(compile(source, &mut work, PLAN, emit).unwrap(), expected);
    }
}

const ECHO: &str = include_str!("../../../tests/glia/conformance/m1/echo-byte.glia");

#[test]
fn command_inventory_has_exact_sites_and_analysis_local_handles() {
    use super::{prelude, REVISION};
    use glia_frontend::{
        analysis::{Failure, OrdinaryKind::*},
        types::Planning::*,
    };
    for revision in [2, 3, 4, 5] {
        assert_eq!(
            prelude::analyze(ECHO, revision, &mut { WORK }, Guarded).err(),
            Some(Failure::InvalidHandle)
        );
    }
    let previous = prelude::analyze(ECHO, REVISION, &mut { WORK }, Full).unwrap();
    let a = prelude::analyze(ECHO, REVISION, &mut { WORK }, Guarded).unwrap();
    assert_eq!(a.projections().len(), 0);
    assert_eq!(a.ordinaries().len(), 10);
    for (d, name) in a.ordinaries().skip(3).zip([
        "String::bytes",
        "String::len",
        "Bytes::len",
        "String::get",
        "Bytes::get",
        "Bytes::is_utf8",
        "String::rune_count",
    ]) {
        assert_eq!(d.origin.source, 5);
        assert_eq!(&prelude::ORDINARY_SOURCE[d.origin.span.clone()], name);
    }
    for (d, (kind, span)) in a.ordinaries().zip([
        (ByteOfI32, 0..12),
        (ByteToI32, 13..25),
        (OptionFold, 26..38),
    ]) {
        assert_eq!(d.kind, kind);
        assert_eq!(d.origin.source, 3);
        assert_eq!(d.origin.span, span);
        assert_eq!(a.graph().initializer(d.id).unwrap().1, d.origin);
        assert_eq!(a.ordinary(d.id), Some(d));
        assert!(a.binding(d.id).is_none());
        assert!(previous.ordinary(d.id).is_none());
    }
    let ops = a.prelude().unwrap();
    assert_eq!(ops.revision, 4);
    assert_eq!(ops.source, "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\noperation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}\noperation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}");
    assert_eq!(a.operations().count(), 3);
    for (id, op) in a.operations() {
        assert!(std::ptr::eq(a.operation(id).unwrap(), op));
        assert!(previous.operation(id).is_none());
    }
    assert_eq!(a.stage_count(), 3);
}

#[test]
fn diagnostics_keep_command_and_prelude_revisions_separate() {
    use super::diagnostic;
    use glia_frontend::analysis::{analyze_with_prelude, Prelude};
    for (src, expected) in [
        (
            "let n = 7 let main () = perform IO::write_byte n",
            "check Mismatch 47..48 expected Byte, found I32",
        ),
        (
            "let main () = perform IO::write_byte 256",
            "check IntegerRange 37..40 for u8",
        ),
        (
            "let main () = perform IO::write_byte 7",
            "specialization Unsupported 37..38",
        ),
        (
            "let main () = perform IO::write_i32 7",
            "check Unresolved 22..35",
        ),
        (
            "let main () = let _ = Pair::first (1, 2) in ()",
            "check Unsupported 22..33",
        ),
    ] {
        let diagnostic = compile(src.as_bytes(), &mut { WORK }, PLAN, EMIT).unwrap_err();
        assert_eq!(
            diagnostic,
            format!("frontend revision 1 {expected}\n").as_bytes()
        );
    }
    for (source, reason) in [
        ("operation Bad::x : unit ->", "parse Syntax"),
        ("operation Bad::x : unit -> Other !{}", "check Unsupported"),
        (
            "operation Bad::x : unit -> unit !{} operation Bad::x : unit -> unit !{}",
            "check DuplicateOperation",
        ),
    ] {
        let err = analyze_with_prelude(
            "let main () = ()",
            1,
            Prelude {
                source,
                revision: 2,
                contracts: &[],
            },
            &mut { WORK },
        )
        .err()
        .unwrap();
        let msg = String::from_utf8(diagnostic::check(err)).unwrap();
        assert!(
            msg.starts_with(&format!("frontend revision 2 {reason} ")),
            "{msg}"
        );
    }
}

#[test]
fn profile_admission_retries_with_the_exact_checking_allowance() {
    use super::{prelude, REVISION};
    use glia_frontend::{
        analysis::Failure,
        types::{Error, Planning::*},
    };
    for src in [
        ECHO,
        include_str!("../../frontend/tests/fixtures/emission/hello-world.glia"),
        include_str!("../../frontend/tests/fixtures/emission/greeting.glia"),
    ] {
        for planner in [Full, Guarded] {
            let mut work = WORK;
            faults::TRIAL.set(Some((0, 0)));
            let ops = prelude::analyze(src, REVISION, &mut work, planner)
                .unwrap()
                .prelude()
                .unwrap();
            let requests = faults::TRIAL.take().unwrap().0;
            let cost = WORK - work;
            // LALRPOP's own stack growth is infallible. Count both parser
            // prefixes separately and inject only into the checker, as in
            // the frontend's post-parse allocation trials.
            faults::TRIAL.set(Some((0, 0)));
            glia_frontend::parse_file(src).unwrap();
            glia_frontend::parse_prelude(ops.source).unwrap();
            let parsed = faults::TRIAL.take().unwrap().0;
            assert!(requests > parsed);
            for fail in parsed + 1..=requests {
                faults::TRIAL.set(Some((0, fail)));
                let rejected = prelude::analyze(src, REVISION, &mut { WORK }, planner);
                faults::TRIAL.set(None);
                assert!(rejected.err().unwrap().is_resource(), "allocation {fail}");
            }
            for mut limit in 0..cost {
                assert_eq!(
                    prelude::analyze(src, REVISION, &mut limit, planner).err(),
                    Some(Failure::Resource(Error::WorkLimit))
                );
                assert_eq!(limit, 0);
            }
            let mut exact = cost;
            prelude::analyze(src, REVISION, &mut exact, planner).unwrap();
            assert_eq!(exact, 0);
            eprintln!(
                "command prelude bytes={} {planner:?} work={cost} requests={requests} parsed={parsed}",
                src.len()
            );
        }
    }
}
