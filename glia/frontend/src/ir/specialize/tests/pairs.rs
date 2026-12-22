//! Expected logical values and call order come from the source fixtures.
//! No product is passed to the command emitter here.
use super::*;
use Observation::{Call, Discard, Pair, Read, Result as Arithmetic, Saved, Store};

const MAIN: Observation = Call(0, None);
const P: [Value; 2] = [Some(7), Some(3)];

fn mark(n: i32) -> Observation {
    Call(1, Some(n))
}

fn local(expr: &str, signatures: &[Signature]) -> Vec<Observation> {
    let source = format!("let mark x = x let main () = let _ = {expr} in ()");
    observe(&source, signatures)
}

#[test]
fn independent_fields_including_unit_and_deliberate_sharing() {
    for (expr, fields) in [
        ("((), ())", [None, None]),
        ("((), 7)", [None, Some(7)]),
        ("(7, ())", [Some(7), None]),
        ("(7, 3)", P),
        ("let x = 7 in (x, x)", [Some(7); 2]),
    ] {
        assert_eq!(
            local(expr, &[(1, U, U)]),
            [MAIN, Saved(fields[0]), Pair(fields), Discard(fields)]
        );
    }

    let source = "let keep x = let _ = (x, x) in x
        let main () = let _ = keep 7 in keep ()";
    let n = [Some(7); 2];
    let u = [None; 2];
    assert_eq!(
        observe(source, &[(1, U, U), (0, I, I), (0, U, U)]),
        [
            MAIN,
            mark(7),
            Saved(n[0]),
            Pair(n),
            Discard(n),
            Call(2, None),
            Saved(None),
            Pair(u),
            Discard(u)
        ]
    );
}

#[test]
fn data_aliases_and_shadowing_reuse_values_in_their_own_scope() {
    let src = "let mark x = x let main () =
        let p = (mark 7, mark 3) in let q = p in
        let _ = (let p = ((), ()) in p) in let _ = q in let _ = p in ()";
    let u = [None; 2];
    assert_eq!(
        observe(src, &[(1, U, U), (0, I, I)]),
        [
            MAIN,
            mark(7),
            Saved(P[0]),
            mark(3),
            Pair(P),
            Store(P),
            Read(P),
            Store(P),
            Saved(None),
            Pair(u),
            Store(u),
            Read(u),
            Discard(u),
            Read(P),
            Discard(P),
            Read(P),
            Discard(P)
        ]
    );
}

#[test]
fn ordered_initialization_entry_and_repeated_calls() {
    let src = "let mark x = x let unused = (mark (), mark 3)
        let _ = (mark 4, mark ()) let dormant () = (mark 99, ())
        let main () = let _ = (mark 7, mark 7) in ()";
    let a = [None, Some(3)];
    let b = [Some(4), None];
    let c = [Some(7); 2];
    assert_eq!(
        observe(src, &[(0, U, U), (0, I, I), (4, U, U)]),
        [
            Call(0, None),
            Saved(None),
            mark(3),
            Pair(a),
            Store(a),
            mark(4),
            Saved(Some(4)),
            Call(0, None),
            Pair(b),
            Discard(b),
            Call(2, None),
            mark(7),
            Saved(c[0]),
            mark(7),
            Pair(c),
            Discard(c)
        ]
    );
}

#[test]
fn field_order_controls_discovery_and_top_level_data_aliases() {
    let src = "let f x = x let g x = x let p = (g 7, f 3)
        let q = (p) let _ = q let main () = ()";
    assert_eq!(
        observe(src, &[(1, I, I), (0, I, I), (5, U, U)]),
        [
            Call(0, P[0]),
            Saved(P[0]),
            Call(1, P[1]),
            Pair(P),
            Store(P),
            Read(P),
            Store(P),
            Read(P),
            Discard(P),
            Call(2, None)
        ]
    );
}

#[test]
fn mixed_suspensions_and_wrapping_results() {
    let signatures = [(1, U, U), (0, I, I)];
    assert_eq!(
        local("10 - (let _ = (mark 7, mark 3) in mark 2)", &signatures),
        [
            MAIN,
            mark(7),
            Saved(P[0]),
            mark(3),
            Pair(P),
            Discard(P),
            mark(2),
            Arithmetic(8)
        ]
    );
    let inner = [Some(2), Some(3)];
    let outer = [Some(1), Some(5)];
    assert_eq!(
        local(
            "(mark 1, let _ = (mark 2, mark 3) in 9 - mark 4)",
            &signatures
        ),
        [
            MAIN,
            mark(1),
            Saved(outer[0]),
            mark(2),
            Saved(inner[0]),
            mark(3),
            Pair(inner),
            Discard(inner),
            mark(4),
            Arithmetic(5),
            Pair(outer),
            Discard(outer)
        ]
    );
    let limits = [Some(i32::MIN), Some(i32::MAX)];
    assert_eq!(
        local("(2147483647 + 1, --2147483648 - 1)", &[(1, U, U)]),
        [
            MAIN,
            Arithmetic(i32::MIN),
            Saved(limits[0]),
            Arithmetic(i32::MIN),
            Arithmetic(i32::MAX),
            Pair(limits),
            Discard(limits)
        ]
    );
}

#[test]
fn the_plan_borrows_each_exact_parent_and_ordered_effect() {
    let source = "let id x = x let alias = id let main () =
        let p = (alias 7, id 7) in let _ = (alias 7, id 7) in let _ = p in ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(source, 19, &mut 4096, planner).unwrap();
        let ir = Program::build(&a, &mut 4096).unwrap();
        let plan = Plan::build(&ir, &mut 4096, Limits::default()).unwrap();
        let mut sites = ir.nodes.iter().filter(|n| matches!(n.op, Op::Pair { .. }));
        let mut count = 0;
        for window in plan.ops.windows(5) {
            let [Action::Call {
                site: l,
                instance: x,
                target: n,
            }, Action::SaveLeft(start), Action::Value(..), Action::Call {
                site: r,
                instance: y,
                target: m,
            }, Action::FinishPair(end, [I, I])] = window
            else {
                continue;
            };
            let parent = sites.next().unwrap();
            assert!(std::ptr::eq(*start, parent) && std::ptr::eq(*end, parent));
            let Op::Pair { left, right, join } = parent.op else {
                unreachable!()
            };
            assert_eq!(join.left.row(), join.right.row());
            assert_ne!(join.left, join.right);
            for (id, call, operand) in [(left, l, join.left), (right, r, join.right)] {
                assert!(std::ptr::eq(ir.node(id), *call));
                let Op::Apply { effect, .. } = call.op else {
                    unreachable!()
                };
                assert_eq!(*effect, operand);
            }
            assert_eq!(x.binding, ir.roots()[1].binding);
            assert_eq!(y.binding, ir.roots()[0].binding);
            assert_ne!(x.id, y.id);
            assert_eq!(n, m);
            assert_eq!(plan.bodies[*n].key.declaration, y.binding);
            count += 1;
        }
        assert_eq!(count, 2);
        assert!(sites.next().is_none());
    }
}

#[test]
fn field_interruption_stops_the_continuation_and_mutations_change_observations() {
    let src = "let mark x = x let main () =
        let p = (mark 7, mark 3) in let _ = p in let _ = mark 9 in ()";
    for planner in PLANNERS {
        let a = analyze_with_planning(src, 1, &mut 4096, planner).unwrap();
        let ir = Program::build(&a, &mut 4096).unwrap();
        let mut plan = Plan::build(&ir, &mut 4096, Limits::default()).unwrap();
        let first = plan.bodies[plan.entry].ops.start;
        let calls: Vec<_> = plan.bodies[plan.entry]
            .ops
            .clone()
            .filter(|&i| matches!(plan.ops[i], Action::Call { .. }))
            .collect();
        let [left, right, _] = calls[..] else {
            panic!()
        };
        let run = |plan: &Plan<'_>, stop| {
            let mut trace = vec![];
            let status = execute(plan, Some((plan.entry, None)), &mut trace, 1, stop);
            (status, trace)
        };
        assert_eq!(
            run(&plan, Some(left)),
            (Err("interrupted"), vec![MAIN, mark(7)])
        );
        assert_eq!(
            run(&plan, Some(right)),
            (
                Err("interrupted"),
                vec![MAIN, mark(7), Saved(P[0]), mark(3)]
            )
        );
        let expected = vec![
            MAIN,
            mark(7),
            Saved(P[0]),
            mark(3),
            Pair(P),
            Store(P),
            Read(P),
            Discard(P),
            mark(9),
        ];
        let success = Ok(Some(None));
        assert_eq!(run(&plan, None), (success, expected.clone()));
        // Reverse both call sequences. Keep the final unit result.
        let swap_calls = |plan: &mut Plan<'_>| {
            plan.ops.swap(left - 1, right - 1);
            plan.ops.swap(left, right);
        };
        swap_calls(&mut plan);
        let (status, trace) = run(&plan, None);
        assert_eq!(status, success);
        assert_ne!(trace, expected);
        swap_calls(&mut plan);
        // Replace a read by another evaluation of the initializer.
        let bind = plan
            .ops
            .iter()
            .position(|op| matches!(op, Action::Bind(_, ValueKind::Pair(_))))
            .unwrap();
        let init = plan.ops[first..bind].to_vec();
        let extra = init.len() - 1;
        plan.ops.splice(bind + 1..bind + 2, init);
        plan.bodies[plan.entry].ops.end += extra;
        for body in &mut plan.bodies[plan.entry + 1..] {
            body.ops.start += extra;
            body.ops.end += extra;
        }
        let (status, trace) = run(&plan, None);
        assert_eq!(status, success);
        assert_ne!(trace, expected);
    }
}

#[test]
fn even_unit_requires_a_field_and_mixed_suspensions_cannot_cross() {
    let src = "let main () = let _ = ((), let _ = ((), ()) in 3 - 1) in ()";
    let a = analyze_with_planning(src, 1, &mut 4096, PLANNERS[0]).unwrap();
    let ir = Program::build(&a, &mut 4096).unwrap();
    let mut p = Plan::build(&ir, &mut 4096, Limits::default()).unwrap();
    let run = |p: &Plan<'_>| execute(p, Some((p.entry, None)), &mut vec![], 1, None);
    assert_eq!(run(&p), Ok(Some(None)));
    let first = p.bodies[p.entry].ops.start;
    let finishes: Vec<_> = p.bodies[p.entry]
        .ops
        .clone()
        .filter(|&i| matches!(p.ops[i], Action::FinishPair(..)))
        .collect();
    let [inner, last] = finishes[..] else {
        panic!()
    };
    let outer = p.ops[last];
    // Finish the outer construction with the inner unit on top.
    let saved = std::mem::replace(&mut p.ops[inner], outer);
    assert_eq!(run(&p), Err("wrong pair"));
    p.ops[inner] = saved;
    // Attempt pair completion while subtraction owns the top suspension.
    let arithmetic = std::mem::replace(&mut p.ops[last - 1], outer);
    assert_eq!(run(&p), Err("unmatched pair"));
    p.ops[last - 1] = arithmetic;
    p.ops.remove(first);
    p.bodies[p.entry].ops.end -= 1;
    assert_eq!(run(&p), Err("missing left"));
}

#[test]
fn private_planning_does_not_widen_signatures_or_allow_captures() {
    for source in [
        "let main () = let _ = ((1, ()), 2) in ()",
        "let f x = x let main () = let _ = (1, f) in ()",
        "let id x = x let main () = let _ = id (1, ()) in ()",
        "let dup x = (x, x) let main () = let _ = dup 1 in ()",
        "let p = (1, ()) let main () = let _ = p in ()",
        "let main () = let p = (1, ()) in let f () = let _ = p in () in f ()",
    ] {
        for planner in PLANNERS {
            let a = analyze_with_planning(source, 1, &mut 4096, planner).unwrap();
            let ir = Program::build(&a, &mut 4096).unwrap();
            assert!(
                matches!(
                    Plan::build(&ir, &mut 4096, Limits::default()),
                    Err(Failure::Unsupported(_))
                ),
                "{source}"
            );
        }
    }
}
