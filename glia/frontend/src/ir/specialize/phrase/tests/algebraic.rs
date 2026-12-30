use super::*;

fn types(s: &mut Session<()>) {
    let source = parse_phrase("type tree { Empty Leaf i32 Branch (tree, tree) }").unwrap();
    let mut allowance = 1000000;
    let prepared = s
        .prepare(&source, 1, &mut allowance, |_, _| Ok::<_, ()>(()))
        .unwrap();
    assert!(prepared.begin_evaluation().1.publish_types());
}

fn admit(s: &mut Session<()>, revision: u32, text: &str) -> Plan {
    let parsed = parse_phrase(text).unwrap();
    let mut allowance = 1000000;
    let prepared = s
        .prepare(&parsed, revision, &mut allowance, |checked, work| {
            let limits = Limits::default();
            let initial = *work;
            let result = plan_algebraic(checked, work, limits)?;
            let cost = initial - *work;
            let bytes = result.requested_bytes();
            assert!(bytes >= result.retained_bytes());
            let attempt = |allowance, bytes| {
                plan_algebraic(checked, &mut { allowance }, Limits { bytes, ..limits })
            };
            assert_eq!(
                attempt(cost - 1, bytes).unwrap_err(),
                Rejection::Submission(Failure::WorkLimit)
            );
            assert_eq!(
                attempt(cost, bytes - 1).unwrap_err(),
                Rejection::Submission(Failure::StorageLimit)
            );
            let retry = attempt(cost, bytes)?;
            assert_eq!(retry.operations(), result.operations());
            assert_eq!(retry.patterns(), result.patterns());
            eprintln!(
                "work={cost} requested={bytes} retained={}",
                result.retained_bytes()
            );
            Ok::<_, Rejection>(result)
        })
        .unwrap();
    let (plan, eval) = prepared.begin_evaluation();
    if eval.target().is_some() {
        eval.publish(()).unwrap();
    }
    plan
}

#[test]
fn active_payload_and_first_match_after_publication() {
    let mut s = Session::default();
    types(&mut s);
    let sample = admit(&mut s, 2, "let t = Branch (Leaf 42, Empty)");
    let kinds: Vec<_> = sample.operations().iter().map(|op| op.kind).collect();
    let [Kind::I32(42), Kind::Construct {
        id: leaf,
        payload: true,
    }, Kind::Construct {
        id: empty,
        payload: false,
    }, Kind::Tuple(2), Kind::Construct {
        id: branch,
        payload: true,
    }] = kinds[..]
    else {
        panic!("{kinds:?}")
    };
    assert_eq!(
        (empty.ordinal(), leaf.ordinal(), branch.ordinal()),
        (0, 1, 2)
    );
    let p = admit(
        &mut s,
        3,
        "match t { case Branch (Leaf x, _) -> x case _ -> 0 }",
    );
    let ops = p.operations();
    assert_eq!(p.dependencies().len(), 1);
    assert_eq!(
        p.dependencies()[0].binding,
        sample.definition().unwrap().binding
    );
    assert_eq!(
        ops[1].kind,
        Kind::Try {
            start: 0,
            end: 5,
            otherwise: Some(4)
        }
    );
    assert_eq!(ops[3].kind, Kind::Jump(ops.len()));
    assert_eq!(
        ops[4].kind,
        Kind::Try {
            start: 5,
            end: 6,
            otherwise: None
        }
    );
    let tests = p.patterns();
    assert_eq!(tests[0].test, Test::Constructor(branch));
    assert_eq!(tests[1].projection, Some((0, 0)));
    assert_eq!(tests[2].test, Test::Constructor(leaf));
    assert_eq!(tests[3].projection, Some((2, 0)));
    assert_eq!(tests[4].projection, Some((1, 1)));
    let Kind::Local(x) = ops[2].kind else {
        panic!()
    };
    assert_eq!(tests[3].test, Test::Bind(Some(x.binding)));
    let equal = admit(&mut s, 4, "t == Branch (Leaf 42, Empty)");
    assert!(matches!(
        equal.operations().last().unwrap().kind,
        Kind::Equal {
            comparison: Comparison::Equal,
            ..
        }
    ));
}

#[test]
fn tuples_preserve_logical_positions_and_nested_destinations() {
    let mut s = Session::default();
    let p = admit(
        &mut s,
        1,
        "let (a,_,b,c) = (1,(),2,3) in match (a,b,c) { case (x,y,z) -> x+y+z }",
    );
    assert_eq!(p.patterns()[4].projection, Some((0, 3)));
    assert_eq!(p.patterns()[8].projection, Some((5, 2)));
    let fields = (0..1024)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let wide = admit(&mut s, 2, &format!("({fields})"));
    assert_eq!(wide.operations()[1024].kind, Kind::Tuple(1024));
    for (i, op) in wide.operations()[..1024].iter().enumerate() {
        assert_eq!(op.kind, Kind::I32(i as i32));
    }
}

#[test]
fn exact_allocation_and_pending_cutoffs_allow_retry() {
    use crate::faults::{REQUESTED, TRIAL};
    let mut s = Session::default();
    types(&mut s);
    let source =
        parse_phrase("match Branch (Empty,Leaf 42) { case Branch (_,Leaf n) -> n case _ -> 0 }")
            .unwrap();
    let mut work = 1000000;
    let _cancel = s
        .prepare(&source, 2, &mut work, |checked, work| {
            let attempt = |pending| {
                plan_algebraic(
                    checked,
                    &mut 100000,
                    Limits {
                        pending,
                        ..Limits::default()
                    },
                )
            };
            REQUESTED.set(0);
            TRIAL.set(Some((0, usize::MAX)));
            let good = plan_algebraic(checked, work, Limits::default());
            let count = TRIAL.take().unwrap().0;
            let good = good?;
            assert_eq!(REQUESTED.get(), good.requested_bytes());
            assert_eq!(
                attempt(1).unwrap_err(),
                Rejection::Submission(Failure::PendingLimit)
            );
            for n in 1..=count {
                TRIAL.set(Some((0, n)));
                let failed = attempt(10000);
                TRIAL.set(None);
                assert_eq!(
                    failed.unwrap_err(),
                    Rejection::Submission(Failure::Allocation)
                );
                let retry = attempt(10000)?;
                assert_eq!(retry.patterns(), good.patterns());
                assert_eq!(retry.operations(), good.operations());
            }
            Ok::<_, Rejection>(())
        })
        .unwrap();
}

#[test]
fn nullary_let_uses_the_checked_constructor() {
    let mut s = Session::default();
    let source = parse_phrase("type one { Only }").unwrap();
    let mut work = 100000;
    let prepared = s
        .prepare(&source, 1, &mut work, |_, _| Ok::<_, ()>(()))
        .unwrap();
    assert!(prepared.begin_evaluation().1.publish_types());
    let p = admit(&mut s, 2, "let Only = Only in ()");
    let Kind::Construct { id, payload: false } = p.operations()[0].kind else {
        panic!()
    };
    assert_eq!(p.patterns()[0].test, Test::Constructor(id));
}

#[test]
fn irrefutable_patterns_respect_pending_capacity() {
    let mut s = Session::default();
    admit(&mut s, 1, "let t = (1,2,(3,4,(5,6,7)))");
    let parsed = parse_phrase("let (_,_,(_,_,(_,_,_))) = t in ()").unwrap();
    let mut work = 100000;
    let _cancel = s
        .prepare(&parsed, 2, &mut work, |checked, work| {
            let small = Limits {
                pending: 6,
                ..Limits::default()
            };
            assert_eq!(
                plan_algebraic(checked, work, small).unwrap_err(),
                Rejection::Submission(Failure::PendingLimit)
            );
            plan_algebraic(checked, work, Limits::default())
        })
        .unwrap();
}

#[test]
fn descriptors_survive_new_local_indices_and_exact_retries() {
    let mut session = Session::default();
    types(&mut session);
    let sample = admit(&mut session, 2, "let t = Branch (Leaf 2, Empty)");
    let registry = descriptors::Registry::default();
    let first = registry
        .prepare(&sample, &mut 100000, Limits::default())
        .unwrap();
    let old_ty = sample.results().last().unwrap().unwrap();
    let old = first.submission.descriptor(old_ty).unwrap();
    assert_eq!(registry.retained_bytes(), 0);
    let registry = first.next;
    let retained = registry.retained_bytes();
    let next = admit(&mut session, 3, "(true, (), 1, (true, false), t)");
    let mut work = 100000;
    let prepared = registry
        .prepare(&next, &mut work, Limits::default())
        .unwrap();
    let cost = 100000 - work;
    let bytes = prepared.requested_bytes;
    assert!(bytes >= prepared.retained_bytes());
    let index = next
        .operations()
        .iter()
        .position(|op| matches!(op.kind, Kind::Load(_)))
        .unwrap();
    let local = next.results()[index].unwrap();
    assert_ne!(local, old_ty);
    assert_eq!(prepared.submission.descriptor(local), Some(old));
    drop(prepared);
    let retry = |mut work, bytes| {
        registry.prepare(
            &next,
            &mut work,
            Limits {
                bytes,
                ..Limits::default()
            },
        )
    };
    assert_eq!(retry(cost - 1, bytes).unwrap_err(), Failure::WorkLimit);
    assert_eq!(retry(cost, bytes - 1).unwrap_err(), Failure::StorageLimit);
    assert_eq!(registry.retained_bytes(), retained);
    let prepared = retry(cost, bytes).unwrap();
    assert_eq!(prepared.submission.descriptor(local), Some(old));
    eprintln!(
        "translation work={cost} requested={bytes} retained={}",
        prepared.retained_bytes()
    );
}

#[test]
fn recursive_tree_argument_and_selected_composite_result() {
    let mut session = Session::default();
    types(&mut session);
    let sum = admit(
        &mut session,
        2,
        "let rec sum t = match t {
            case Empty -> 0 case Leaf n -> n case Branch (a,b) -> sum a + sum b
        }",
    );
    let [member] = sum.members() else { panic!() };
    assert_eq!(sum.calls().len(), 2);
    for call in sum.calls() {
        assert!(!call.tail);
        assert!(matches!(
            sum.operations()[call.operation].kind,
            Kind::PeerCall { member: 0, .. }
        ));
    }
    let Kind::Load(formal) = sum.operations()[0].kind else {
        panic!()
    };
    assert_eq!(Some(formal.binding), member.declaration.parameter);
    let wrap = admit(&mut session, 3, "let wrap t = (sum t, t, true)");
    assert!(wrap.calls().iter().any(|call| !call.tail));
    let selected = admit(&mut session, 4, "let choose = if true then wrap else wrap");
    assert!(selected.calls().is_empty());
    let p = admit(&mut session, 5, "choose (Branch (Leaf 2, Empty))");
    assert_eq!(p.operations().last().unwrap().kind, Kind::Apply);
    assert!(matches!(
        p.types().shape(p.results().last().unwrap().unwrap()),
        Some(TypeKey::Tuple(_))
    ));
}

#[test]
fn ground_boolean_tuple_and_unit_functions_keep_scalar_admission_separate() {
    let mut s = Session::default();
    let text = "let flip b = if b then false else true";
    let p = parse_phrase(text).unwrap();
    assert!(matches!(
        s.prepare(&p, 1, &mut 100000, |v, w| plan(v, w, Limits::default())),
        Err(crate::analysis::session::Rejected::Admission(
            Failure::Unsupported(_)
        ))
    ));
    admit(&mut s, 2, text);
    admit(
        &mut s,
        3,
        "let take pair = let (b,n) = pair in if flip b then n + 1 else n",
    );
    admit(
        &mut s,
        4,
        "let discard pair = if take pair == 1 then () else ()",
    );
    let p = admit(&mut s, 5, "discard (false,0)");
    assert_eq!(
        p.types().shape(p.results().last().unwrap().unwrap()),
        Some(TypeKey::Unit)
    );
}

#[test]
fn algebraic_functions_reject_unresolved_and_higher_order_fields_at_declaration() {
    for source in [
        "let bad x = (1,x)",
        "let bad x = let (a,b) = x in a + 1",
        "let bad f = f 1",
    ] {
        let mut s = Session::<()>::default();
        let p = parse_phrase(source).unwrap();
        assert!(
            matches!(
                s.prepare(&p,1,&mut 100000,|v,w| plan_algebraic(v,w,Limits::default())),
                Err(crate::analysis::session::Rejected::Admission(Rejection::Submission(Failure::Unsupported(site)))) if site.span==(4..7)
            ),
            "{source}"
        );
    }
}

#[test]
fn algebraic_tail_call_keeps_the_ground_result_and_pending_limit() {
    let mut s = Session::default();
    types(&mut s);
    let source = "let rec first t = match t { case Branch (a,_) -> first a case _ -> t }";
    let p = parse_phrase(source).unwrap();
    let mut work = 100000;
    let prepared = s
        .prepare(&p, 2, &mut work, |v, w| {
            let limits = Limits {
                pending: 1,
                ..Limits::default()
            };
            assert_eq!(
                plan_algebraic(v, w, limits).unwrap_err(),
                Rejection::Submission(Failure::PendingLimit)
            );
            plan_algebraic(v, w, Limits::default())
        })
        .unwrap();
    let (plan, eval) = prepared.begin_evaluation();
    eval.publish(()).unwrap();
    let [call] = plan.calls() else { panic!() };
    assert!(call.tail);
    assert!(matches!(
        plan.types().shape(plan.results()[call.operation].unwrap()),
        Some(TypeKey::Nominal(_))
    ));
    let apply = admit(&mut s, 3, "first (Branch (Empty, Leaf 2))");
    assert!(matches!(
        apply.operations().last().unwrap().kind,
        Kind::Call(_)
    ));
}

#[test]
fn signature_pending_includes_suspended_planner_and_dependency_work() {
    let mut s = Session::default();
    admit(&mut s, 1, "let x = (true,true,false,true)");
    admit(
        &mut s,
        2,
        "let f t = let (a,b,c,d) = t in if a then b else if c then d else false",
    );
    // Checking the four fields and result takes five tasks. The dependency
    // queue holds x while checking f. An enclosing if suspends five tasks.
    for (revision, text, limit) in [(3, "f x", 6), (4, "if f x then 1 else 0", 10)] {
        let parsed = parse_phrase(text).unwrap();
        let mut work = 100000;
        let _cancel = s
            .prepare(&parsed, revision, &mut work, |checked, work| {
                let limits = |pending| Limits {
                    pending,
                    ..Limits::default()
                };
                assert_eq!(
                    plan_algebraic(checked, &mut 100000, limits(limit - 1)).unwrap_err(),
                    Rejection::Submission(Failure::PendingLimit)
                );
                plan_algebraic(checked, work, limits(limit))
            })
            .unwrap();
    }
}
