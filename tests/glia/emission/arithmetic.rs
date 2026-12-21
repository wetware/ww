//! Expected events come from the source witnesses, independent of the plan.
//! Body numbers follow first discovery. The wrapper follows the last body.
use super::*;

pub(super) const NESTED: &str = fixture!("emission/arithmetic");

const START: Event = Enter(0, None);
const END: Event = Leave(0, None);

#[derive(Clone, Copy, Debug)]
enum Witness {
    Mark(i32),
    Add(i32),
    Sub(i32),
    Mul(i32),
}
use Witness::*;

struct Checked {
    text: String,
    sig: Vec<Signature>,
    events: Vec<Event>,
}

impl Checked {
    // Every mutant must first validate and return success without probes.
    // The failed observation must occur at the specified zero-based position.
    async fn reject(&self, p: &Pipeline<'_>, from: &str, to: &str, at: usize) {
        let mutant = self.text.replacen(from, to, 1);
        assert_ne!(self.text, mutant, "missing {from:?}");
        p.execute(&mutant, Outcome::Unit).await;
        let copy = instrument(&mutant, &self.sig, &self.events);
        p.execute(&copy, Outcome::Fault).await;
        oracle::mismatch(&p.engine, &copy, at);
        eprintln!(
            "arithmetic mutant status=0 mismatch={at} expected={:?} from={from:?} to={to:?}",
            self.events[at]
        );
    }
}

// One call per written mark, one observer and one entry. Unreachable mark
// has no specialized body. Each marker call has a separate entry and return.
async fn expression(p: &Pipeline<'_>, expr: &str, steps: &[Witness], answer: i32) -> Checked {
    let source =
        format!("let mark x = x let observe x = x let main () = let _ = observe ({expr}) in ()");
    let mut sig = vec![UNIT];
    let mut events = vec![START];
    let mut calls = Vec::new();
    let mut operators = Vec::new();
    for &step in steps {
        let (op, value) = match step {
            Mark(n) => {
                identity(&mut events, 1, n);
                calls.push(1);
                continue;
            }
            Add(n) => ("i32.add", n),
            Sub(n) => ("i32.sub", n),
            Mul(n) => ("i32.mul", n),
        };
        operators.push(op);
        events.push(Arithmetic(0, op, value));
    }
    if !calls.is_empty() {
        sig.push(ID);
    }
    identity(&mut events, sig.len(), answer);
    calls.extend([sig.len() as u32, 0]);
    sig.push(ID);
    events.push(END);
    let text = p.case(&source, &sig, &calls, &events).await;
    assert!(text
        .lines()
        .map(str::trim)
        .filter(|l| matches!(*l, "i32.add" | "i32.sub" | "i32.mul"))
        .eq(operators));
    eprintln!("arithmetic {expr} {events:?}");
    Checked { text, sig, events }
}

async fn scalar(p: &Pipeline<'_>) {
    // A01–A07 and A10. Negation multiplies by -1 after evaluating the child.
    for (expr, steps, answer) in [
        ("-2147483648", &[][..], i32::MIN),
        ("--2147483648", &[Mul(i32::MIN)], i32::MIN),
        ("-(-2147483648)", &[Mul(i32::MIN)], i32::MIN),
        ("- - -mark 7", &[Mark(7), Mul(-7), Mul(7), Mul(-7)], -7),
        ("-2147483648 - 1", &[Sub(i32::MAX)], i32::MAX),
        ("2147483647 * 2", &[Mul(-2)], -2),
        ("65536 * 65536", &[Mul(0)], 0),
        ("(-7) * 3", &[Mul(-21)], -21),
        ("9 - 3 * 2 - 1", &[Mul(6), Sub(3), Sub(2)], 2),
        ("(9 - 3) * 2 - 1", &[Sub(6), Mul(12), Sub(11)], 11),
        ("10 - (4 - 2)", &[Sub(2), Sub(8)], 8),
        ("1 + 2 + 3", &[Add(3), Add(6)], 6),
    ] {
        let checked = expression(p, expr, steps, answer).await;
        // MIN * 1 and MIN * -1 have identical bits. The value probe alone
        // cannot distinguish these constants at the signed boundary.
        if matches!(expr, "--2147483648" | "-(-2147483648)") {
            assert!(checked
                .text
                .contains("i32.const -2147483648\n    i32.const -1\n    i32.mul\n"));
        }
    }
    let overflow = expression(p, "2147483647 + 1", &[Add(i32::MIN)], i32::MIN).await;
    overflow
        .reject(p, "i32.const 1\n", "i32.const 0\n", 1)
        .await;
    let neg = expression(p, "- -mark 7", &[Mark(7), Mul(-7), Mul(7)], 7).await;
    neg.reject(p, &"    i32.const -1\n    i32.mul\n".repeat(2), "", 3)
        .await;
    let left = expression(p, "10 - 4 - 2", &[Sub(6), Sub(4)], 4).await;
    left.reject(
        p,
        "i32.const 10\n    i32.const 4",
        "i32.const 4\n    i32.const 10",
        1,
    )
    .await;
    left.reject(p, "i32.sub\n    i32.const 2", "i32.const 2\n    i32.sub", 1)
        .await;
}

async fn order(p: &Pipeline<'_>) {
    // A09–A13. Observe the original steps and a second source that passes
    // each intermediate value to an ordinary identity function.
    let mixed = expression(
        p,
        "mark 1 - mark 2 * mark 3 - mark 4",
        &[Mark(1), Mark(2), Mark(3), Mul(6), Sub(-5), Mark(4), Sub(-9)],
        -9,
    )
    .await;
    mixed
        .reject(
            p,
            "i32.sub\n    i32.const 4\n    call 1",
            "i32.const 4\n    call 1\n    i32.sub",
            8,
        )
        .await;
    let mut events = vec![START];
    for n in 1..=3 {
        identity(&mut events, 1, n);
    }
    events.push(Arithmetic(0, "i32.mul", 6));
    identity(&mut events, 2, 6);
    events.push(Arithmetic(0, "i32.sub", -5));
    identity(&mut events, 2, -5);
    identity(&mut events, 1, 4);
    events.push(Arithmetic(0, "i32.sub", -9));
    identity(&mut events, 2, -9);
    events.push(END);
    p.case(
        "let mark x = x let observe x = x let main () = let _ =
        observe (observe (mark 1 - observe (mark 2 * mark 3)) - mark 4) in ()",
        &[UNIT, ID, ID],
        &[1, 1, 1, 2, 2, 1, 2, 0],
        &events,
    )
    .await;

    let repeated = expression(p, "mark 5 + mark 5", &[Mark(5), Mark(5), Add(10)], 10).await;
    repeated
        .reject(p, "call 1\n    i32.const 5", "call 1\n    i32.const 6", 3)
        .await;
    repeated
        .reject(p, "    call 1\n    i32.add", "    i32.add", 3)
        .await;
    expression(
        p,
        "mark 9 - (let _ = mark 4 in let x = mark 2 in x * x)",
        &[Mark(9), Mark(4), Mark(2), Mul(4), Sub(5)],
        5,
    )
    .await;
    expression(
        p,
        "let n = 20 in let n = mark 4 in n + n",
        &[Mark(4), Add(8)],
        8,
    )
    .await;
    for (src, first, next, answer) in [
        (
            "let mark x = x let tick () = () let observe x = x let main () =
          let _ = observe (mark 8 - (let _ = tick () in mark 3)) in ()",
            8,
            None,
            5,
        ),
        (NESTED, 20, Some(3), 32),
    ] {
        let mut events = vec![START];
        identity(&mut events, 1, first);
        if let Some(n) = next {
            identity(&mut events, 1, n);
        }
        events.extend([Enter(2, None), Leave(2, None)]);
        identity(&mut events, 1, if next.is_some() { 4 } else { 3 });
        if next.is_some() {
            events.extend([Arithmetic(0, "i32.mul", -4), Arithmetic(0, "i32.mul", -12)]);
        }
        events.push(Arithmetic(0, "i32.sub", answer));
        identity(&mut events, 3, answer);
        events.push(END);
        let calls = if next.is_some() {
            &[1, 1, 2, 1, 3, 0][..]
        } else {
            &[1, 2, 1, 3, 0]
        };
        p.case(src, &[UNIT, ID, UNIT, ID], calls, &events).await;
        eprintln!("arithmetic suspended {events:?}");
    }
}

async fn functions(p: &Pipeline<'_>) {
    // A08 and A14. Both aliases reach body 1 and evaluate it separately.
    for (expr, arg, result, answer) in [("-inc 3", 3, 4, -4), ("inc (-3)", -3, -2, -2)] {
        let source = format!(
            "let inc x = x + 1 let observe x = x let main () = let _ = observe ({expr}) in ()"
        );
        let mut events = vec![
            START,
            Enter(1, Some(arg)),
            Arithmetic(1, "i32.add", result),
            Leave(1, Some(result)),
        ];
        if arg == 3 {
            events.push(Arithmetic(0, "i32.mul", -4));
        }
        identity(&mut events, 2, answer);
        events.push(END);
        p.case(&source, &[UNIT, ID, ID], &[1, 2, 0], &events).await;
    }
    let mut events = vec![START];
    for n in [2, 3] {
        events.extend([
            Enter(1, Some(n)),
            Arithmetic(1, "i32.add", n + 1),
            Leave(1, Some(n + 1)),
        ]);
    }
    events.push(Arithmetic(0, "i32.mul", 12));
    identity(&mut events, 2, 12);
    events.push(END);
    let text = p
        .case(
            "let inc x = x + 1 let f = inc let observe x = x
        let main () = let _ = observe (f 2 * inc 3) in ()",
            &[UNIT, ID, ID],
            &[1, 1, 2, 0],
            &events,
        )
        .await;
    assert_eq!(text.matches("i32.add").count(), 1);

    // A15 and A16. Keep distinct unit and i32 signatures. Omit dead code.
    let mut events = vec![START];
    identity(&mut events, 1, 3);
    identity(&mut events, 1, 4);
    events.push(Arithmetic(0, "i32.add", 7));
    identity(&mut events, 2, 7);
    events.extend([Enter(3, None), Leave(3, None), END]);
    p.case(
        "let id x = x let observe x = x let main () = let _ = observe (id 3 + id 4) in id ()",
        &[UNIT, ID, ID, UNIT],
        &[1, 1, 2, 3, 0],
        &events,
    )
    .await;
    let unused = p
        .case(
            "let unused x = x + 1 let main () = ()",
            &[UNIT],
            &[0],
            &[START, END],
        )
        .await;
    assert!(!unused.contains("i32.add"));
}

async fn roots(p: &Pipeline<'_>) {
    // A17. Wrapper 3 evaluates all three roots before entering main (2).
    let source = "let mark x = x let observe x = x
        let unused = observe (mark 10 + 1)
        let _ = observe (mark 20 - 2)
        let main () = let _ = observe (mark 40 * 2) in ()
        let _ = observe (-mark 30)";
    let sig = vec![ID, ID, UNIT];
    let mut events = Vec::new();
    for (arg, op, result) in [
        (10, "i32.add", 11),
        (20, "i32.sub", 18),
        (30, "i32.mul", -30),
    ] {
        identity(&mut events, 0, arg);
        events.push(Arithmetic(3, op, result));
        identity(&mut events, 1, result);
    }
    events.push(Enter(2, None));
    identity(&mut events, 0, 40);
    events.push(Arithmetic(2, "i32.mul", 80));
    identity(&mut events, 1, 80);
    events.push(Leave(2, None));
    let text = p
        .case(source, &sig, &[0, 1, 0, 1, 0, 1, 0, 1, 2], &events)
        .await;
    eprintln!("arithmetic roots {events:?}");
    let roots = Checked { text, sig, events };
    let a =
        "    i32.const 10\n    call 0\n    i32.const 1\n    i32.add\n    call 1\n    local.set 0\n";
    let b = "    i32.const 20\n    call 0\n    i32.const 2\n    i32.sub\n    call 1\n    drop\n";
    roots.reject(p, a, "", 0).await;
    roots
        .reject(p, &format!("{a}{b}"), &format!("{b}{a}"), 0)
        .await;
    // Omit the final call. Only the terminal event counter can reject this prefix.
    roots.reject(p, "    call 2\n", "", 15).await;
}

async fn masked(p: &Pipeline<'_>) {
    // A18–A20. Preserve zero status and the final number while changing
    // individual calls, operand order, intermediate opcodes or values.
    let zero = expression(p, "mark 0 * mark 9", &[Mark(0), Mark(9), Mul(0)], 0).await;
    zero.reject(p, "i32.const 9", "i32.const 8", 3).await;
    let erased = expression(
        p,
        "mark 0 * (mark 7 - mark 3)",
        &[Mark(0), Mark(7), Mark(3), Sub(4), Mul(0)],
        0,
    )
    .await;
    let pair = "i32.const 7\n    call 1\n    i32.const 3\n    call 1\n    i32.sub";
    erased.reject(p, pair, "i32.const 4", 3).await;
    erased
        .reject(
            p,
            pair,
            "i32.const 3\n    call 1\n    i32.const 7\n    call 1\n    i32.sub",
            3,
        )
        .await;
    expression(
        p,
        "(mark 7 - mark 3) * mark 0",
        &[Mark(7), Mark(3), Sub(4), Mark(0), Mul(0)],
        0,
    )
    .await;
    let sub = expression(
        p,
        "(mark 7 - mark 3) * 0",
        &[Mark(7), Mark(3), Sub(4), Mul(0)],
        0,
    )
    .await;
    sub.reject(p, "i32.sub", "i32.add", 5).await;
    let mul = expression(p, "(mark 7 * 3) * 0", &[Mark(7), Mul(21), Mul(0)], 0).await;
    mul.reject(p, "i32.const 3", "i32.const 4", 3).await;
    let add = expression(p, "mark 2 + mark 3", &[Mark(2), Mark(3), Add(5)], 5).await;
    add.reject(
        p,
        "i32.const 2\n    call 1\n    i32.const 3",
        "i32.const 3\n    call 1\n    i32.const 2",
        1,
    )
    .await;
}

pub(super) async fn test(p: &Pipeline<'_>) {
    scalar(p).await;
    order(p).await;
    functions(p).await;
    roots(p).await;
    masked(p).await;
}
