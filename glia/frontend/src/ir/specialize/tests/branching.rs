use super::*;
use crate::analysis::{analyze_with_ordinary, Retention};
use crate::ir::sites;
use Scalar::{Bool as B, Text as T};

pub(in crate::ir::specialize) const BRANCHING: &str = r#"
    let pick x = if x == 0 then 11 else 22
    let is_root p = "/" == p
    let main () =
      let _ = pick 0 in
      let _ = pick 1 in
      let _ = if is_root "/" then true else false in
      ()
"#;

const SELECT: &str = r#"
    let left () = 1
    let right () = 2
    let main () = let _ = if true then left () else right () in ()
"#;

const FLIP: &str = r#"
    let flip b = if b then false else true
    let main () = let _ = flip (1 == 1) in ()
"#;

fn inspect(plan: &Plan<'_>) -> (Vec<(usize, Scalar, Scalar)>, usize) {
    let mut compares = 0;
    let mut branches = 0;
    let mut compared: Vec<(&Node<'_>, Scalar)> = Vec::new();
    let mut nested: Vec<(&Node<'_>, ValueKind, u8)> = Vec::new();
    for &action in &plan.ops {
        match action {
            Action::CompareLeft(node, kind) => {
                assert!(matches!(node.op, Op::Compare { .. }));
                compared.push((node, kind));
            }
            Action::Compare(node, kind) => {
                let (begin, saved) = compared.pop().unwrap();
                assert!(std::ptr::eq(begin, node) && saved == kind);
                compares += 1;
            }
            Action::If(IfAction::Begin(node, kind)) => {
                assert!(matches!(node.op, Op::If { .. }));
                nested.push((node, kind, 0));
            }
            Action::If(IfAction::Else(node, kind)) => {
                let (begin, saved, phase) = nested.last_mut().unwrap();
                assert!(std::ptr::eq(*begin, node) && *saved == kind && *phase == 0);
                *phase = 1;
            }
            Action::If(IfAction::End(node, kind)) => {
                let (begin, saved, phase) = nested.pop().unwrap();
                assert!(std::ptr::eq(begin, node) && saved == kind && phase == 1);
                branches += 1;
            }
            _ => {}
        }
    }
    assert!(compared.is_empty() && nested.is_empty());
    let keys = plan
        .bodies
        .iter()
        .map(|body| {
            check_sites(plan, body.def, &plan.ops[body.ops.clone()]);
            let root = plan
                .program
                .roots()
                .iter()
                .position(|d| d.binding == body.key.declaration)
                .unwrap();
            (root, body.key.argument, body.key.result)
        })
        .collect();
    assert_eq!(
        compares,
        plan.ops
            .iter()
            .filter(|a| matches!(a, Action::Compare(..)))
            .count()
    );
    (keys, branches)
}

#[test]
fn branching_plans_are_deterministic_and_retain_ordered_occurrences() {
    let mut baseline = None;
    for planner in PLANNERS {
        for revision in [1, 1, 7] {
            let mut work = 100_000;
            let a = analyze_with_planning(BRANCHING, revision, &mut work, planner).unwrap();
            let ir = Program::build(&a, &mut work).unwrap();
            let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
            assert!(plan.branching && plan.text_calls);
            let (keys, branches) = inspect(&plan);
            assert_eq!(keys, [(2, U, U), (0, I, I), (1, T, B)]);
            assert_eq!(branches, 2);
            assert_eq!(
                plan.ops
                    .iter()
                    .filter(|a| matches!(a, Action::Compare(..)))
                    .count(),
                2
            );
            assert_eq!(plan.usage.calls, 3);
            let trace = events(&plan);
            if let Some(first) = &baseline {
                assert_eq!(first, &trace);
            } else {
                baseline = Some(trace);
            }
        }
    }
}

#[test]
fn both_arms_are_planned_but_only_selected_calls_are_reachable_runtime() {
    for planner in PLANNERS {
        let mut work = 100_000;
        let a = analyze_with_planning(SELECT, 1, &mut work, planner).unwrap();
        let ir = Program::build(&a, &mut work).unwrap();
        let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
        assert!(plan.branching);
        let (keys, branches) = inspect(&plan);
        assert_eq!(keys, [(2, U, U), (0, U, I), (1, U, I)]);
        assert_eq!(branches, 1);
        let calls: Vec<_> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                Action::Call { target, .. } => Some(*target),
                _ => None,
            })
            .collect();
        assert_eq!(calls, [1, 2]);
        assert_eq!(plan.usage.calls, 2);
    }
}

#[test]
fn boolean_function_keys_share_code_and_keep_original_declarations() {
    for planner in PLANNERS {
        let mut work = 100_000;
        let a = analyze_with_planning(FLIP, 1, &mut work, planner).unwrap();
        let ir = Program::build(&a, &mut work).unwrap();
        let plan = Plan::build(&ir, &mut work, Limits::default()).unwrap();
        let (keys, branches) = inspect(&plan);
        assert_eq!(keys, [(1, U, U), (0, B, B)]);
        assert_eq!(branches, 1);
        assert_eq!(plan.usage.calls, 1);
        let calls: Vec<_> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                Action::Call { target, .. } => Some(*target),
                _ => None,
            })
            .collect();
        assert_eq!(calls, [1]);
    }
}

#[test]
fn effectful_named_helpers_with_branches_remain_unsupported() {
    let source = r#"let helper flag = if flag then perform IO::write_string "x" else ()
        let main () = let _ = helper true in ()"#;
    for planner in PLANNERS {
        let mut work = 100_000;
        let a = analyze_with_ordinary(
            source,
            1,
            Some(sites::OPERATIONS),
            &sites::declarations(),
            &mut work,
            planner,
            Retention::Conservative,
        )
        .unwrap();
        let ir = Program::build(&a, &mut work).unwrap();
        let Err(Failure::Unsupported(site)) = Plan::build(&ir, &mut work, Limits::default()) else {
            panic!()
        };
        assert_eq!(&source[site.span], "helper true");
    }
}
