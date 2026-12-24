use super::*;
use crate::{ir::sites, types::Planning};

const ECHO: &str = include_str!("../../../../../../tests/glia/conformance/m1/echo-byte.glia");
const HI: &str = include_str!("../../../../tests/fixtures/emission/greeting.glia");
fn check<'a>(src: &'a str, planner: Planning, work: &mut u32) -> Analysis<'a> {
    analyze_with_ordinary(
        src,
        1,
        Some(sites::OPERATIONS),
        &sites::declarations(),
        work,
        planner,
        Retention::Conservative,
    )
    .unwrap()
}

fn nested(n: usize) -> String {
    format!(
        "let main () = {}perform IO::write_byte b{}",
        "Option::fold () (func b -> ".repeat(n),
        ") (Byte::of_i32 (69 + (2 + 1)))".repeat(n)
    )
}

#[test]
fn conditional_emission_is_atomic_and_retryable() {
    let mixed = format!(r#"let _ = perform IO::write_string "λ" {HI}"#);
    for src in [HI, ECHO, &nested(4), &mixed] {
        for planner in [Full, Guarded] {
            let mut work = u32::MAX;
            let a = check(src, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let need = requirements(&p, &mut 65536).unwrap();
            assert!(need.write && need.entry_io);
            assert_eq!(need.read, src == ECHO);
            assert_eq!(need.literal_bytes, if src == mixed { 2 } else { 0 });
            assert_eq!(need.machine, if need.read { 3 } else { 4 });
            let before = work;
            let text = emit(&p, &mut work, LIMITS).unwrap();
            assert_eq!(
                need.instructions,
                text.lines().filter(|l| l.starts_with("    ")).count()
            );
            let cost = before - work;
            let baseline = trial(&p, &text, cost, 0);
            let count = baseline.2;
            assert_eq!(baseline, (Ok(()), cost, count));
            for n in 0..cost {
                let (result, charged, _) = trial(&p, &text, n, 0);
                assert_eq!((result, charged), (Err(WorkLimit), n));
                assert_eq!(trial(&p, &text, cost, 0), baseline);
            }
            for n in 1..=count {
                let (result, _, calls) = trial(&p, &text, cost, n);
                assert_eq!((result, calls), (Err(Allocation), n));
                assert_eq!(trial(&p, &text, cost, 0), baseline);
            }
            let exact = Limits {
                functions: if need.read { 5 } else { 3 },
                locals: ir.folds.len() + 1,
                operations: p.ops.len(),
                scratch_bytes: scratch_bytes(a.bindings())
                    + need.folds * size_of::<Fold>()
                    + need.suspended * size_of::<&Step>(),
                output_bytes: text.len(),
            };
            for (limits, failure) in [
                (
                    Limits {
                        functions: exact.functions - 1,
                        ..exact
                    },
                    FunctionLimit,
                ),
                (
                    Limits {
                        locals: exact.locals - 1,
                        ..exact
                    },
                    LocalLimit,
                ),
                (
                    Limits {
                        operations: exact.operations - 1,
                        ..exact
                    },
                    OperationLimit,
                ),
                (
                    Limits {
                        scratch_bytes: exact.scratch_bytes - 1,
                        ..exact
                    },
                    ScratchLimit,
                ),
                (
                    Limits {
                        output_bytes: exact.output_bytes - 1,
                        ..exact
                    },
                    OutputLimit,
                ),
            ] {
                assert_eq!(emit(&p, &mut { cost }, limits), Err(failure));
                assert_eq!(emit(&p, &mut { cost }, exact).unwrap(), text);
            }
            // An exact output cap can change the final reserved capacity.
            let mut total = u32::MAX - work;
            let again = check(src, planner, &mut total);
            assert_eq!(
                core_wat(&again, &mut total, SpecializationLimits::default(), LIMITS).unwrap(),
                text
            );
            assert_eq!(total, 0);
            eprintln!(
                "byte emit {planner:?} total={} emit={cost} requests={count} {need:?} {exact:?}",
                u32::MAX - work
            );
        }
    }
}

#[test]
fn conditional_markers_require_their_original_fold_and_callback() {
    use ByteAction::*;
    let a = check(HI, Guarded, &mut 10000);
    let ir = Program::build(&a, &mut 10000).unwrap();
    let mut p = Plan::build(&ir, &mut 10000, SpecializationLimits::default()).unwrap();
    let mut sites = Vec::new();
    for &op in &p.ops {
        if let Action::Byte(IfSome { fold, callback }) = op {
            sites.push((fold, callback));
        }
    }
    let (other, wrong) = sites[1];
    let mut checked = 0;
    for i in 0..p.ops.len() {
        let original = p.ops[i];
        let Action::Byte(op) = original else { continue };
        let corrupt = match op {
            Fallback(_) => Callback(other),
            Callback(_) => Callback(other),
            IfSome { fold, .. } => IfSome {
                fold,
                callback: wrong,
            },
            ReadOrFail(_) | WriteStringOrFail(_) => unreachable!(),
            WriteOrFail(_) => WriteOrFail(other),
            End(_) => End(other),
            OfI32 { declaration, .. } => OfI32 {
                site: other,
                declaration,
            },
        };
        p.ops[i] = Action::Byte(corrupt);
        assert!(matches!(
            emit(&p, &mut 10000, LIMITS),
            Err(InvalidPlan { .. })
        ));
        p.ops[i] = original;
        checked += 1;
        if checked == 6 {
            break;
        }
    }
    assert_eq!(checked, 6);
    emit(&p, &mut 10000, LIMITS).unwrap();
}

#[test]
fn deep_and_wide_writes_use_bounded_explicit_scratch() {
    std::thread::Builder::new().stack_size(256*1024).spawn(||{
        for n in [1,32,128,512]{
            let wide=format!("let main () = {}()", "let _ = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 72) in ".repeat(n));
            for (name,src,depth) in [("wide",wide,1),("deep",nested(n),n)]{
                let mut expected=None;
                for planner in [Full,Guarded]{
                    let mut work=10_000_000;
                    let a=check(&src,planner,&mut work);
                    let ir=Program::build(&a,&mut work).unwrap();
                    let p=Plan::build(&ir,&mut work,SpecializationLimits::default()).unwrap();
                    let need=requirements(&p,&mut 100000).unwrap();
                    assert_eq!(need.folds,depth);
                    let before=work;
                    DELTA.set(0);
                    PEAK.set(0);
                    TRIAL.set(Some((0,0)));
                    let text=emit(&p,&mut work,LIMITS).unwrap();
                    TRIAL.set(None);
                    let peak=PEAK.get();
                    assert_eq!(DELTA.get() as usize,text.capacity());
                    assert_eq!(text.lines().filter(|l|l.starts_with("    ")).count(),need.instructions);
                    assert_eq!(expected.get_or_insert_with(||text.clone()),&text);
                    eprintln!("byte scale {name} {n} {planner:?} total={} emit={} peak={peak} wat={} {need:?}",10_000_000-work,before-work,text.len());
                }
            }
        }
    }).unwrap().join().unwrap();
}

#[test]
fn literal_sites_cannot_exchange_equal_length_ranges() {
    let source =
        r#"let _ = perform IO::write_string ("a") let main () = perform IO::write_string "b""#;
    let a = check(source, Guarded, &mut 4096);
    let ir = Program::build(&a, &mut 4096).unwrap();
    let mut p = Plan::build(&ir, &mut 4096, SpecializationLimits::default()).unwrap();
    let sites: Vec<_> = p
        .ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| {
            matches!(op, Action::Byte(ByteAction::WriteStringOrFail(_))).then_some(i)
        })
        .collect();
    let [first, second] = sites[..] else { panic!() };
    let original = p.ops[first - 1];
    let expected = emit(&p, &mut 4096, LIMITS).unwrap();
    p.ops[first - 1] = p.ops[second - 1];
    assert_eq!(
        emit(&p, &mut 4096, LIMITS),
        Err(InvalidPlan { action: first })
    );
    p.ops[first - 1] = original;
    assert_eq!(emit(&p, &mut 4096, LIMITS).unwrap(), expected);
}

#[test]
fn literal_data_charges_bytes_and_page_boundaries() {
    for size in [0, 1, 65536 - strings::START, 65537 - strings::START, 65537] {
        let src = format!(
            r#"let main () = perform IO::write_string "{}""#,
            "x".repeat(size)
        );
        for planner in [Full, Guarded] {
            let mut work = 10_000_000;
            let a = check(&src, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let need = requirements(&p, &mut 4096).unwrap();
            assert_eq!(need.literal_bytes, size);
            assert_eq!(need.machine, 2);
            let before = work;
            let text = emit(&p, &mut work, LIMITS).unwrap();
            let pages = (strings::START + size).div_ceil(65536);
            assert!(text.contains(&format!("(memory {pages})")));
            assert_eq!(text.matches("    call 0\n").count(), 1);
            let cost = before - work;
            let baseline = trial(&p, &text, cost, 0);
            assert_eq!(trial(&p, &text, cost - 1, 0).0, Err(WorkLimit));
            for fail in 1..=baseline.2 {
                assert_eq!(trial(&p, &text, cost, fail).0, Err(Allocation));
                assert_eq!(trial(&p, &text, cost, 0), baseline);
            }
            eprintln!("string {planner:?} length={size} total={} emit={cost} wat={} pages={pages} allocations={}",10_000_000-work,text.len(),baseline.2);
        }
    }
}

#[test]
fn bindings_reuse_one_range_without_machine_locals() {
    let source = include_str!("../../../../tests/fixtures/emission/string-bindings.glia");
    let mut baseline = None;
    for planner in [Full, Guarded] {
        let mut work = u32::MAX;
        let a = check(source, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
        let need = requirements(&p, &mut 4096).unwrap();
        assert_eq!((need.literal_bytes, need.machine, need.logical), (13, 2, 1));
        let before = work;
        let text = emit(&p, &mut work, LIMITS).unwrap();
        let cost = before - work;
        assert_eq!(baseline.get_or_insert_with(|| text.clone()), &text);
        assert!(text.contains(r#""path: /about\0a""#));
        assert_eq!(
            text.matches("    i32.const 4134\n    i32.const 7\n    call 0\n")
                .count(),
            2
        );
        assert_eq!(
            text.lines().filter(|l| l.starts_with("    ")).count(),
            need.instructions
        );
        let exact = Limits {
            locals: 0,
            operations: p.ops.len(),
            scratch_bytes: scratch_bytes(a.bindings()),
            output_bytes: text.len(),
            ..LIMITS
        };
        for (limit, error) in [
            (
                Limits {
                    operations: exact.operations - 1,
                    ..exact
                },
                OperationLimit,
            ),
            (
                Limits {
                    scratch_bytes: exact.scratch_bytes - 1,
                    ..exact
                },
                ScratchLimit,
            ),
            (
                Limits {
                    output_bytes: exact.output_bytes - 1,
                    ..exact
                },
                OutputLimit,
            ),
        ] {
            assert_eq!(emit(&p, &mut { cost }, limit), Err(error));
            assert_eq!(emit(&p, &mut { cost }, exact), Ok(text.clone()));
        }
        let ok = trial(&p, &text, cost, 0);
        assert_eq!(trial(&p, &text, cost - 1, 0).0, Err(WorkLimit));
        for fail in 1..=ok.2 {
            assert_eq!(trial(&p, &text, cost, fail).0, Err(Allocation));
            assert_eq!(trial(&p, &text, cost, 0), ok);
        }
        eprintln!(
            "reuse {planner:?} total={} emit={cost} wat={} scratch={} {need:?}",
            u32::MAX - work,
            text.len(),
            exact.scratch_bytes
        );
    }
}

#[test]
fn string_references_cannot_exchange_equal_values() {
    let source = r#"let main () =
        let a = "same" in let b = "same" in
        let _ = perform IO::write_string a in perform IO::write_string b"#;
    let a = check(source, Guarded, &mut 4096);
    let ir = Program::build(&a, &mut 4096).unwrap();
    let mut p = Plan::build(&ir, &mut 4096, SpecializationLimits::default()).unwrap();
    let first = p
        .ops
        .iter()
        .position(|op| matches!(op, Action::Byte(ByteAction::WriteStringOrFail(_))))
        .unwrap();
    let last = p.ops.len() - 1;
    let expected = emit(&p, &mut 4096, LIMITS).unwrap();
    p.ops.swap(first - 1, last - 1);
    assert_eq!(
        emit(&p, &mut 4096, LIMITS),
        Err(InvalidPlan { action: first })
    );
    p.ops.swap(first - 1, last - 1);
    assert_eq!(emit(&p, &mut 4096, LIMITS), Ok(expected));
}

#[test]
fn long_string_alias_chains_do_not_copy_the_payload() {
    for n in [1, 64, 512] {
        let mut source = format!(r#"let main () = let name = "{}" in "#, "x".repeat(4096));
        source.push_str(&"let name = name in ".repeat(n));
        source.push_str("perform IO::write_string name");
        let mut baseline = None;
        for planner in [Full, Guarded] {
            let mut work = u32::MAX;
            let a = check(&source, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let start = work;
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let before = work;
            let need = requirements(&p, &mut 65536).unwrap();
            let text = emit(&p, &mut work, LIMITS).unwrap();
            assert_eq!(need.literal_bytes, 4096);
            assert_eq!(text.matches(&"x".repeat(4096)).count(), 1);
            assert_eq!(baseline.get_or_insert_with(|| text.clone()), &text);
            eprintln!(
                "aliases {planner:?} n={n} total={} plan={} emit={} ops={} scratch={} wat={}",
                u32::MAX - work,
                start - before,
                before - work,
                p.ops.len(),
                scratch_bytes(a.bindings()),
                text.len()
            );
        }
    }
}

#[test]
fn unused_strings_require_no_output_or_memory_import() {
    let a = check(
        r#"let main () = let unused = "silent" in ()"#,
        Guarded,
        &mut 4096,
    );
    let ir = Program::build(&a, &mut 4096).unwrap();
    let p = Plan::build(&ir, &mut 4096, SpecializationLimits::default()).unwrap();
    let text = emit(&p, &mut 4096, LIMITS).unwrap();
    assert!(!text.contains("import") && !text.contains("silent"));
}

const STRING_CALLS: &str = r#"
let id x = x
let via x = let saved = id x in saved
let route () = "/docs"
let main () =
  let a = via (let _ = perform IO::write_string "prefix" in "/about") in
  let b = via (route ()) in
  let _ = perform IO::write_string a in
  perform IO::write_string b
"#;

#[test]
fn string_calls_share_code_and_emit_ordered_ranges_and_results() {
    let mut baseline = None;
    for planner in [Full, Guarded] {
        let mut work = u32::MAX;
        let a = check(STRING_CALLS, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
        assert!(p.text_calls);
        assert_eq!(p.bodies.len(), 4);
        let need = requirements(&p, &mut 65536).unwrap();
        assert!(need.write && need.entry_io && !need.read);
        assert_eq!(need.literal_bytes, 17);
        let before = work;
        let text = emit(&p, &mut work, LIMITS).unwrap();
        let cost = before - work;
        assert_eq!(baseline.get_or_insert_with(|| text.clone()), &text);
        assert_eq!(
            text.lines().filter(|l| l.starts_with("    ")).count(),
            need.instructions
        );
        assert!(text.contains("(param i32 i32)"));
        assert!(text.contains("(result i32 i32)"));
        assert_eq!(text.lines().filter(|l| l.starts_with("  (func")).count(), 5);
        assert_eq!(text.matches("    call 0\n").count(), 3);
        let data = text.split("(data (i32.const 4128) \"").nth(1).unwrap();
        assert!(data.contains("prefix") && data.contains("/about") && data.contains("/docs"));
        let exact = Limits {
            functions: p.bodies.len() + 1 + need.first_body(),
            locals: 4,
            operations: p.ops.len(),
            scratch_bytes: scratch_bytes(a.bindings())
                + need.folds * size_of::<Fold>()
                + need.suspended * size_of::<&Step>(),
            output_bytes: text.len(),
        };
        assert_eq!(emit(&p, &mut { cost }, exact).unwrap(), text);
        for (limits, failure) in [
            (
                Limits {
                    functions: exact.functions - 1,
                    ..exact
                },
                FunctionLimit,
            ),
            (
                Limits {
                    locals: exact.locals - 1,
                    ..exact
                },
                LocalLimit,
            ),
            (
                Limits {
                    operations: exact.operations - 1,
                    ..exact
                },
                OperationLimit,
            ),
            (
                Limits {
                    scratch_bytes: exact.scratch_bytes - 1,
                    ..exact
                },
                ScratchLimit,
            ),
            (
                Limits {
                    output_bytes: exact.output_bytes - 1,
                    ..exact
                },
                OutputLimit,
            ),
        ] {
            assert_eq!(emit(&p, &mut { cost }, limits), Err(failure));
        }
        let baseline = trial(&p, &text, cost, 0);
        assert_eq!(baseline.0, Ok(()));
        assert_eq!(trial(&p, &text, cost - 1, 0).0, Err(WorkLimit));
        for fail in 1..=baseline.2 {
            assert_eq!(trial(&p, &text, cost, fail).0, Err(Allocation));
            assert_eq!(trial(&p, &text, cost, 0), baseline);
        }
        eprintln!(
            "string-calls {planner:?} bodies={} ops={} emit={cost} wat={} {need:?}",
            p.bodies.len(),
            p.ops.len(),
            text.len()
        );
    }
}

#[test]
fn pure_string_calls_need_no_io_import_and_handle_empty_values() {
    for (source, bytes) in [
        (r#"let id x = x let main () = let _ = id "silent" in ()"#, 6),
        (
            r#"let route () = "" let main () = let _ = route () in ()"#,
            0,
        ),
        (
            r#"let id x = x let main () = let _ = id "λé" in ()"#,
            "λe\u{301}".len(),
        ),
    ] {
        for planner in [Full, Guarded] {
            let mut work = 4096;
            let a = check(source, planner, &mut work);
            let ir = Program::build(&a, &mut work).unwrap();
            let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
            let need = requirements(&p, &mut 4096).unwrap();
            assert_eq!(need.literal_bytes, bytes);
            assert!(!need.write && !need.read);
            let text = emit(&p, &mut work, LIMITS).unwrap();
            assert!(!text.contains("import"));
            assert!(!text.contains("(memory "));
            assert_eq!(
                text.lines().filter(|l| l.starts_with("    ")).count(),
                need.instructions
            );
        }
    }
}

#[test]
fn string_calls_keep_shadowed_bindings_and_distinct_instances() {
    let source = r#"let id x = x
        let main () =
          let name = id "outer" in
          let first = id name in
          let name = id "inner" in
          let _ = perform IO::write_string first in
          perform IO::write_string name"#;
    let mut baseline = None;
    for planner in [Full, Guarded] {
        let mut work = 64_000;
        let a = check(source, planner, &mut work);
        let ir = Program::build(&a, &mut work).unwrap();
        let p = Plan::build(&ir, &mut work, SpecializationLimits::default()).unwrap();
        let text = emit(&p, &mut work, LIMITS).unwrap();
        assert_eq!(baseline.get_or_insert_with(|| text.clone()), &text);
        assert_eq!(p.bodies.len(), 2);
        assert_eq!(p.bodies[0].key.argument, Scalar::Unit);
        assert_eq!(p.bodies[1].key.argument, Scalar::Text);
        assert_eq!(p.bodies[1].key.result, Scalar::Text);
        assert_eq!(
            text.matches("(func (param i32 i32) (result i32 i32)")
                .count(),
            1
        );
    }
}
