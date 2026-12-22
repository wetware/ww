//! Test-only coordinator. Feed only successfully completed frontend output
//! to the real backend. Do not include native comparisons or probes in timing.
use super::{build, cell::Frontend, compile, family, profile, Pipeline};
use glia_frontend::{
    analysis::{analyze_with_planning, Failure},
    command::core_wat,
    types::{Error, Planning},
    SOURCE_BYTES, TOKEN_BUDGET,
};
use std::time::Instant;

const UNIT: &str = include_str!("../conformance/m1/unit-main.glia");

async fn reject(front: &Frontend, source: &[u8], expected: &str) {
    let sample = front.run(source).await;
    let message = sample.output.unwrap_err();
    assert!(message.starts_with("frontend revision 1 "));
    assert!(message.contains(expected), "{expected}: {message}");
    assert!(message.len() <= 1024);
    eprintln!(
        "rejection bytes={} fuel={} {}",
        source.len(),
        sample.fuel,
        message.trim_end()
    );
}

async fn boundaries(front: &Frontend) {
    for (source, reason) in [
        ("let main () =", "parse Syntax"),
        ("let x = 1", "check Entry"),
        (
            "let main () = let _ = 2147483648 in ()",
            "parse LiteralOutOfRange",
        ),
        (
            "let main () = let _ = -2147483649 in ()",
            "parse LiteralOutOfRange",
        ),
        ("let unused x = x + () let main () = ()", "check Mismatch"),
        ("let main () = let _ = (1 + 2, ()) in ()", "IR Unsupported"),
        (
            "let inc x = x + 1 let p = (inc, ()) let main () = ()",
            "IR Unsupported",
        ),
        ("let main () = missing", "check Unresolved"),
        ("let main () = perform IO::write_i32 7", "check Unsupported"),
        (fixture!("specialize/bad-source"), "check NotCallable"),
        (fixture!("specialize/weak-error"), "check Mismatch"),
        (fixture!("specialize/staged"), "IR Unsupported"),
        ("let f x !pure = x let main () = f ()", "IR Unsupported"),
        ("let main () = let f x !pure = x in f ()", "IR Unsupported"),
        (
            fixture!("specialize/callback"),
            "specialization Unsupported",
        ),
        (
            fixture!("specialize/computed"),
            "specialization Unsupported",
        ),
        (fixture!("specialize/capture"), "specialization Unsupported"),
    ] {
        // Verify the exact span against the native checker or lowering stage.
        let mut work = profile::WORK;
        let span = match glia_frontend::analysis::analyze(source, 1, &mut work) {
            Err(Failure::Parse { diagnostic, .. }) => diagnostic.span,
            Err(
                Failure::Entry(o)
                | Failure::Unsupported(o)
                | Failure::Unresolved(o)
                | Failure::NotCallable { site: o, .. }
                | Failure::Mismatch { site: o, .. },
            ) => o.span,
            Err(e) => panic!("unexpected native failure {e:?}"),
            Ok(a) => {
                use glia_frontend::command::{Failure as Lower, IrFailure, SpecializationFailure};
                match core_wat(&a, &mut work, profile::PLAN, profile::EMIT).unwrap_err() {
                    Lower::Ir(IrFailure::Unsupported(o))
                    | Lower::Specialization(SpecializationFailure::Unsupported(o)) => o.span,
                    e => panic!("unexpected lowering failure {e:?}"),
                }
            }
        };
        reject(front, source.as_bytes(), &format!("{reason} {span:?}")).await;
    }
    reject(front, b"let \xff", "InvalidUtf8 4..5").await;
    reject(front, b"let \xe2\x80", "InvalidUtf8 4..6").await;

    // Split a multibyte whitespace scalar across the 16 KiB read boundary.
    let mut padded = format!("{}\u{2003}{UNIT}", " ".repeat(16383));
    padded.push_str(&" ".repeat(SOURCE_BYTES + 1 - padded.len()));
    let reference = compile(UNIT);
    for n in [SOURCE_BYTES - 1, SOURCE_BYTES] {
        assert_eq!(
            front.run(&padded.as_bytes()[..n]).await.output.unwrap(),
            reference
        );
    }
    reject(front, padded.as_bytes(), "input SourceLimit").await;
    for n in [TOKEN_BUDGET - 1, TOKEN_BUDGET, TOKEN_BUDGET + 1] {
        let prefix = if n % 2 == 0 { "let _ = () " } else { "" };
        let depth = (n - 7 - if prefix.is_empty() { 0 } else { 5 }) / 2;
        let src = format!(
            "{prefix}let main () = {}(){}",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        // This generator uses only names, '=', and parentheses.
        let tokens = src.replace('(', " ( ").replace(')', " ) ");
        assert_eq!(tokens.split_whitespace().count(), n);
        if n > TOKEN_BUDGET {
            reject(front, src.as_bytes(), "parse TokenLimit").await;
        } else {
            assert_eq!(
                front.run(src.as_bytes()).await.output.unwrap(),
                compile(&src)
            );
        }
    }
}

fn independent(n: usize) -> String {
    use std::fmt::Write;
    let mut src = String::new();
    for i in 0..n {
        writeln!(src, "let f{i} x = x let _ = f{i} 7").unwrap();
    }
    src.push_str("let main () = ()");
    src
}

// The production planner is Guarded. Full scans every older type and
// exhausts the same work allowance on sufficiently wide declaration sets.
fn reference(source: &str, case: &str) -> String {
    let mut work = profile::WORK;
    let a = analyze_with_planning(source, 1, &mut work, Planning::Guarded).unwrap();
    let expected = core_wat(&a, &mut work, profile::PLAN, profile::EMIT).unwrap();
    let mut work = profile::WORK;
    match analyze_with_planning(source, 1, &mut work, Planning::Full) {
        Ok(full) => assert_eq!(
            expected,
            core_wat(&full, &mut work, profile::PLAN, profile::EMIT).unwrap()
        ),
        Err(Failure::Resource(Error::WorkLimit))
            if matches!(case, "independent1024" | "independent4095") =>
        {
            eprintln!("native Full {case} check WorkLimit");
        }
        Err(e) => panic!("{case} Full: {e:?}"),
    }
    expected
}

// One allocation-meter replay per source. Only time the production image.
// Samples after the first use fresh processes with the same compiled image.
async fn measure(p: &Pipeline<'_>, meter: &Frontend, case: &str, src: &str, repeat: bool) {
    let mut native = None;
    for iteration in 0..=if repeat { 10 } else { 0 } {
        let start = Instant::now();
        let sample = p.frontend.run(src.as_bytes()).await;
        let text = sample.output.unwrap_or_else(|e| panic!("{case}: {e}"));
        let handoff = Instant::now();
        let component = build(p.driver, p.assembler, "core", &text).await.unwrap();
        let end = Instant::now();
        assert_eq!(native.get_or_insert_with(|| reference(src, case)), &text);
        let (core, wrapped) = p.verify(&text, &component).await;
        if iteration == 0 && matches!(case, "initialize" | "roots6000" | "arithmetic") {
            p.production
                .measure(
                    p.pool,
                    &p.driver_meter,
                    case,
                    [src.as_bytes(), text.as_bytes(), &wrapped, &component],
                )
                .await;
        }
        let large_arithmetic = matches!(case, "sum4096" | "neg4096" | "rhs2048");
        if large_arithmetic {
            assert_eq!(
                p.production.build("source", src.as_bytes()).await,
                component
            );
            assert_eq!(p.production.build("core", text.as_bytes()).await, component);
            assert_eq!(p.production.build("component", &wrapped).await, component);
            let fuel = super::oracle::metered(&p.engine, &core, true);
            eprintln!("arithmetic stress {case} core_fuel={fuel}");
        }
        let (load, execute) = if repeat || large_arithmetic {
            p.run_command(&component).await
        } else {
            // In particular, never run the deep doubling family.
            (0, 0)
        };
        eprintln!(
            "timing,{case},{iteration},{},{},{},{},{},{},{},{},{},{},{load},{execute}",
            src.len(),
            text.len(),
            core.len(),
            wrapped.len(),
            component.len(),
            sample.fuel,
            sample.exact,
            (handoff - start).as_micros(),
            (end - handoff).as_micros(),
            (end - start).as_micros()
        );
    }
    let measured = meter.run(src.as_bytes()).await;
    assert_eq!(native.unwrap(), measured.output.unwrap());
    let fields = measured.metrics.trim_end().strip_prefix("meter,").unwrap();
    let counters: Vec<usize> = fields.split(',').map(|s| s.parse().unwrap()).collect();
    let [start, end, _, input, checked, output, peak, final_live, checking, lowering, total, allocated, _, _] =
        counters[..]
    else {
        panic!("malformed frontend counters {fields}");
    };
    assert!(start <= end && end <= 2048);
    assert!(input >= src.len() && checked >= input);
    assert!([input, checked, output, final_live]
        .into_iter()
        .all(|n| n <= peak));
    assert!(allocated >= peak);
    assert_eq!(checking + lowering, total);
    assert!(total <= profile::WORK as usize);
    eprintln!("memory,{case},{fields}");
}

pub(super) async fn test(p: &Pipeline<'_>) {
    let meter = Frontend::new(p.pool, "frontend-meter");
    eprintln!("timing,case,iteration,source,wat,wasm,wrapped,component,fuel,exact,frontend_us,backend_us,total_us,load_us,execute_us");
    eprintln!("memory,case,pages_start,pages_end,live_start,live_input,live_checked,live_output,peak,live_end,check_work,lower_work,total_work,allocated,read_us,write_us");
    let roots = format!("{}let main () = ()", "let _ = 42 ".repeat(6000));
    for (case, src) in [
        ("unit", UNIT),
        ("identity", fixture!("identity")),
        ("initialize", fixture!("specialize/initialize")),
        ("arithmetic", super::arithmetic::NESTED),
        ("roots6000", &roots),
        ("double8", &family::doubling(8)),
    ] {
        measure(p, &meter, case, src, true).await;
    }
    boundaries(&p.frontend).await;
    for (name, expr) in [
        ("sum4096", "0".to_owned() + &" + 1".repeat(4096)),
        ("neg4096", "-".repeat(4096) + "(1)"),
        ("rhs2048", "1 + (".repeat(2048) + "1" + &")".repeat(2048)),
    ] {
        let src = format!("let main () = let _ = {expr} in ()");
        measure(p, &meter, name, &src, false).await;
    }
    let excess = format!("let main () = let _ = 1{} in ()", " + 1".repeat(21845));
    p.production
        .reject("source", excess.as_bytes(), "specialization OperationLimit")
        .await;
    p.production
        .reject(
            "source",
            b"let main () = let _ = (1 + 2, ()) in ()",
            "IR Unsupported",
        )
        .await;
    let nested = format!("let main () = {}()", "let _ = () in ".repeat(6000));
    measure(p, &meter, "lets6000", &nested, false).await;
    let calls = format!(
        "let id x = x let main () = {}(){}",
        "id (".repeat(1024),
        ")".repeat(1024)
    );
    measure(p, &meter, "calls1024", &calls, false).await;
    for d in [12, 128, 512] {
        measure(
            p,
            &meter,
            &format!("double{d}"),
            &family::doubling(d),
            false,
        )
        .await;
    }
    for n in [16, 64, 128] {
        let src = format!(
            "let apply f = f () let done () = () let id x = {}x {}let main () = ()",
            "let dormant () = apply done in ".repeat(n),
            "let _ = id 7 ".repeat(n)
        );
        measure(p, &meter, &format!("scan{n}"), &src, false).await;
    }
    for n in [64, 256, 1024, 4095] {
        measure(
            p,
            &meter,
            &format!("independent{n}"),
            &independent(n),
            false,
        )
        .await;
    }
    // Main needs one additional body. Retry the last success in a fresh Cell.
    let excess = independent(4096);
    {
        use glia_frontend::command::{Failure as Lower, SpecializationFailure};
        let mut work = profile::WORK;
        let a = analyze_with_planning(&excess, 1, &mut work, Planning::Guarded).unwrap();
        assert!(matches!(
            core_wat(&a, &mut work, profile::PLAN, profile::EMIT),
            Err(Lower::Specialization(SpecializationFailure::BodyLimit))
        ));
    }
    p.production
        .reject("source", excess.as_bytes(), "specialization BodyLimit")
        .await;
    reject(&p.frontend, excess.as_bytes(), "specialization BodyLimit").await;
    let retry = independent(4095);
    assert_eq!(
        p.frontend.run(retry.as_bytes()).await.output.unwrap(),
        reference(&retry, "independent4095")
    );
}
