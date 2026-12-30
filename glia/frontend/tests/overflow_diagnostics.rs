use glia_frontend::{
    analysis::analyze_with_planning,
    numeric::{ArithmeticOp::*, Integer::*},
    types::{Error, Planning},
};

#[test]
fn report_wrapping_operations_without_changing_results() {
    let source = "type b { B u8 } type w { W u64 } let high = 2147483647 let alias = high let inc = alias + 1 let n = -inc let x = B (255 + 1 - 1) let y = W (18446744073709551615 * 2) let main () = let high = 1 in let _ = high + 1 in let cap = 2147483647 in let _ = cap + 1 in ()";
    for planner in [Planning::Full, Planning::Guarded] {
        let a = analyze_with_planning(source, 19, &mut 1_000_000, planner).unwrap();
        let mut work = 1_000_000;
        let warnings = a.integer_overflows(&mut work).unwrap();
        let expected = vec![
            (Add, I32(i32::MIN), "+"),
            (Neg, I32(i32::MIN), "-"),
            (Add, U8(0), "+"),
            (Sub, U8(255), "-"),
            (Mul, U64(u64::MAX - 1), "*"),
            (Add, I32(i32::MIN), "+"),
        ];
        let got: Vec<_> = warnings
            .iter()
            .map(|w| {
                assert_eq!(w.operator.source, 19);
                (w.operation, w.wrapped, &source[w.operator.span.clone()])
            })
            .collect();
        assert_eq!(got, expected);
        let cost = 1_000_000 - work;
        assert_eq!(a.integer_overflows(&mut (cost - 1)), Err(Error::WorkLimit));
        assert_eq!(a.integer_overflows(&mut { cost }).unwrap(), warnings);
    }
}

#[test]
fn unknowns_and_shadowing_do_not_produce_spurious_wraps() {
    let source="let x = 2147483647 let f x = x + 1 let a = 1 + f 0 + 2147483647 let y = let x = 0 in x + 1 let main () = ()";
    let a = analyze_with_planning(source, 1, &mut 1_000_000, Planning::Guarded).unwrap();
    assert!(a.integer_overflows(&mut 10000).unwrap().is_empty());
}

#[test]
fn nullary_constructor_patterns_have_no_initializer_binding() {
    for planner in [Planning::Full, Planning::Guarded] {
        for (tail, expected) in [("()", 0), ("let _ = 2147483647 + 1 in ()", 1)] {
            let source = format!("type one {{ Only }} let main () = let Only = Only in {tail}");
            let analysis = analyze_with_planning(&source, 7, &mut 1_000_000, planner).unwrap();
            let warnings = analysis.integer_overflows(&mut 10000).unwrap();
            assert_eq!(warnings.len(), expected);
            if let Some(warning) = warnings.first() {
                assert_eq!(&source[warning.operator.span.clone()], "+");
                assert_eq!(warning.wrapped, I32(i32::MIN));
            }
        }
    }
}
