//! Handwritten plan traces. These tests do not emit or execute Wasm.
use super::*;
use Observation::{Call, Result as R};

fn call(body: usize, n: i32) -> Observation {
    Call(body, Some(n))
}

const MAIN: Observation = Call(0, None);

#[test]
fn signed_literals_wrapping_and_grouping() {
    // A01–A07 and A10. Only unabsorbed signs produce actions.
    for (expr, results, answer) in [
        ("-2147483648", &[][..], i32::MIN),
        ("--2147483648", &[i32::MIN], i32::MIN),
        ("-(-2147483648)", &[i32::MIN], i32::MIN),
        ("2147483647 + 1", &[i32::MIN], i32::MIN),
        ("-2147483648 - 1", &[i32::MAX], i32::MAX),
        ("2147483647 * 2", &[-2], -2),
        ("65536 * 65536", &[0], 0),
        ("(-7) * 3", &[-21], -21),
        ("9 - 3 * 2 - 1", &[6, 3, 2], 2),
        ("(9 - 3) * 2 - 1", &[6, 12, 11], 11),
        ("10 - 4 - 2", &[6, 4], 4),
        ("10 - (4 - 2)", &[2, 8], 8),
        ("1 + 2 + 3", &[3, 6], 6),
    ] {
        let source = format!("let observe x = x let main () = let _ = observe ({expr}) in ()");
        let mut expected = vec![MAIN];
        expected.extend(results.iter().copied().map(R));
        expected.push(call(1, answer));
        assert_eq!(
            observe(&source, &[(1, U, U), (0, I, I)]),
            expected,
            "{expr}"
        );
    }
}

#[test]
fn operand_order_and_intermediate_values() {
    let check = |expr, events: &[Observation]| {
        let source = format!(
            "let mark x = x let observe x = x let main () = let _ = observe ({expr}) in ()"
        );
        assert_eq!(
            observe(&source, &[(2, U, U), (0, I, I), (1, I, I)]),
            events,
            "{expr}"
        );
    };
    let m = |n| call(1, n);
    let out = |n| call(2, n);
    // A03, A09–A11 and A13.
    check("- -mark 7", &[MAIN, m(7), R(-7), R(7), out(7)]);
    check("- - -mark 7", &[MAIN, m(7), R(-7), R(7), R(-7), out(-7)]);
    check(
        "mark 1 - mark 2 * mark 3 - mark 4",
        &[MAIN, m(1), m(2), m(3), R(6), R(-5), m(4), R(-9), out(-9)],
    );
    check("mark 5 + mark 5", &[MAIN, m(5), m(5), R(10), out(10)]);
    check(
        "mark 9 - (let _ = mark 4 in let x = mark 2 in x * x)",
        &[MAIN, m(9), m(4), m(2), R(4), R(5), out(5)],
    );
    check(
        "let n = 20 in let n = mark 4 in n + n",
        &[MAIN, m(4), R(8), out(8)],
    );
    // A18–A20. A final result alone cannot distinguish these evaluations.
    check("mark 0 * mark 9", &[MAIN, m(0), m(9), R(0), out(0)]);
    check(
        "(mark 7 - mark 3) * 0",
        &[MAIN, m(7), m(3), R(4), R(0), out(0)],
    );
    check("(mark 7 * 3) * 0", &[MAIN, m(7), R(21), R(0), out(0)]);
    check("mark 2 + mark 3", &[MAIN, m(2), m(3), R(5), out(5)]);
}

#[test]
fn specialized_bodies_keep_invocations_and_unit_distinct() {
    // A08, A14. The alias and its target discover one body.
    for (expr, events) in [
        ("-inc 3", vec![MAIN, call(1, 3), R(4), R(-4), call(2, -4)]),
        ("inc (-3)", vec![MAIN, call(1, -3), R(-2), call(2, -2)]),
        (
            "f 2 * inc 3",
            vec![MAIN, call(1, 2), R(3), call(1, 3), R(4), R(12), call(2, 12)],
        ),
    ] {
        let src = format!("let inc x = x + 1 let f = inc let observe x = x let main () = let _ = observe ({expr}) in ()");
        assert_eq!(observe(&src, &[(3, U, U), (0, I, I), (2, I, I)]), events);
    }
    // A12. A unit call runs while the outer i32 is suspended.
    assert_eq!(
        observe(
            "let mark x = x let tick () = () let observe x = x
        let main () = let _ = observe (mark 8 - (let _ = tick () in mark 3)) in ()",
            &[(3, U, U), (0, I, I), (1, U, U), (2, I, I)]
        ),
        [
            MAIN,
            call(1, 8),
            Call(2, None),
            call(1, 3),
            R(5),
            call(3, 5)
        ]
    );
    // A15. Two concrete instantiations of id.
    assert_eq!(
        observe(
            "let id x = x let observe x = x
        let main () = let _ = observe (id 3 + id 4) in id ()",
            &[(2, U, U), (0, I, I), (1, I, I), (0, U, U)]
        ),
        [
            MAIN,
            call(1, 3),
            call(1, 4),
            R(7),
            call(2, 7),
            Call(3, None)
        ]
    );
}

#[test]
fn delayed_bodies_and_ordered_initializers() {
    // A16 and A17. A root after main still runs before entry.
    assert_eq!(
        observe("let unused x = x + 1 let main () = ()", &[(1, U, U)]),
        [MAIN]
    );
    assert_eq!(
        observe(
            "let mark x = x let observe x = x
        let unused = observe (mark 10 + 1)
        let _ = observe (mark 20 - 2)
        let main () = let _ = observe (mark 40 * 2) in ()
        let _ = observe (-mark 30)",
            &[(0, I, I), (1, I, I), (4, U, U)]
        ),
        [
            call(0, 10),
            R(11),
            call(1, 11),
            call(0, 20),
            R(18),
            call(1, 18),
            call(0, 30),
            R(-30),
            call(1, -30),
            Call(2, None),
            call(0, 40),
            R(80),
            call(1, 80)
        ]
    );
}
