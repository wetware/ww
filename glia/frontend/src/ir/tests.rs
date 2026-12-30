use super::*;
use crate::analysis::{
    analyze_with_ordinary, analyze_with_pinned, analyze_with_planning, analyze_with_prelude,
    Analysis, Failure as CheckFailure, OperationDeclaration, OperationKind, Prelude, Retention,
};
use crate::faults::TRIAL;
use crate::ir::command::{self, EmitFailure, Failure as LowerFailure, Limits as EmitLimits};
use crate::ir::specialize::{
    self, Action, IfAction, Limits as PlanLimits, Plan, ShortCircuitAction,
};
use crate::types::{Origin, Planning};
use std::sync::OnceLock;
use PlanLimits as SpecializationLimits;

const PLAN: SpecializationLimits = SpecializationLimits {
    bodies: 4096,
    pending: 16384,
    operations: 65536,
    calls: 32768,
    bytes: 8 << 20,
};
const EMIT: EmitLimits = EmitLimits {
    functions: 4097,
    locals: 8192,
    operations: 65536,
    scratch_bytes: 1 << 20,
    output_bytes: command::STAGE_LIMIT,
};

const LIST_PRELUDE: &str = concat!(
    include_str!("../../tests/fixtures/collections/preludes/collections.prelude"),
    "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\n",
    "operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}\n",
    "operation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}\n"
);
const LIST_SCHEMES: &str =
    include_str!("../../tests/fixtures/collections/preludes/collections.schemes.tsv");

#[derive(Clone, Copy)]
enum Profile {
    Plain,
    Byte,
    List,
}

fn list_contracts() -> &'static [OperationDeclaration] {
    static CONTRACTS: OnceLock<Vec<OperationDeclaration>> = OnceLock::new();
    CONTRACTS.get_or_init(|| {
        [
            ("IO::read_byte", OperationKind::ReadByte),
            ("IO::write_byte", OperationKind::WriteByte),
            ("IO::write_string", OperationKind::WriteString),
        ]
        .into_iter()
        .map(|(name, kind)| {
            let start = LIST_PRELUDE.find(name).unwrap();
            OperationDeclaration {
                kind,
                origin: Origin {
                    source: 9,
                    span: start..start + name.len(),
                },
            }
        })
        .collect()
    })
}

fn list_declarations() -> Vec<crate::analysis::PinnedDeclaration> {
    use crate::analysis::{PinnedDeclaration, PinnedKind};
    [
        (PinnedKind::ListMap, "List::map"),
        (PinnedKind::ListFold, "List::fold"),
    ]
    .into_iter()
    .map(|(kind, name)| {
        let start = LIST_SCHEMES.find(name).unwrap();
        PinnedDeclaration {
            kind,
            origin: Origin {
                source: 7,
                span: start..start + name.len(),
            },
        }
    })
    .collect()
}

fn analyze<'s>(source: &'s str, profile: Profile, planner: Planning) -> Analysis<'s> {
    let mut work = 10_000_000;
    match profile {
        Profile::Plain => analyze_with_planning(source, 1, &mut work, planner).unwrap(),
        Profile::Byte => analyze_with_ordinary(
            source,
            1,
            Some(super::sites::OPERATIONS),
            &super::sites::declarations(),
            &mut work,
            planner,
            Retention::Conservative,
        )
        .unwrap(),
        Profile::List => {
            let declarations = list_declarations();
            analyze_with_pinned(
                source,
                1,
                Some(Prelude {
                    source: LIST_PRELUDE,
                    revision: 9,
                    contracts: list_contracts(),
                }),
                &declarations,
                &mut work,
                planner,
                Retention::Conservative,
            )
            .unwrap()
        }
    }
}

fn compile(source: &str, profile: Profile) -> Result<String, LowerFailure> {
    let analysis = analyze(source, profile, Planning::Guarded);
    let mut work = 10_000_000;
    command::core_wat(&analysis, &mut work, PLAN, EMIT)
}

fn emit_unlimited(plan: &Plan<'_>, limits: EmitLimits) -> Result<String, EmitFailure> {
    let mut work = u32::MAX;
    command::emit(plan, &mut work, limits)
}

fn allocation_failure(failure: &LowerFailure) -> bool {
    matches!(
        failure,
        LowerFailure::Ir(crate::ir::Failure::Allocation)
            | LowerFailure::Specialization(specialize::Failure::Allocation)
            | LowerFailure::Emission(EmitFailure::Allocation)
    )
}

fn fault_sweep(source: &str, profile: Profile) {
    let analysis = analyze(source, profile, Planning::Guarded);
    sweep_analysis(&analysis, source);
}

fn sweep_analysis(analysis: &Analysis<'_>, source: &str) {
    let mut work = u32::MAX;
    let expected = command::core_wat(analysis, &mut work, PLAN, EMIT).unwrap();
    let cost = u32::MAX - work;
    assert!(cost > 0);
    TRIAL.set(Some((0, 0)));
    let mut counted = cost;
    let baseline = command::core_wat(analysis, &mut counted, PLAN, EMIT).unwrap();
    let requests = TRIAL.take().unwrap().0;
    assert_eq!(baseline, expected);
    assert_eq!(counted, 0);
    assert!(requests > 0, "{source}");
    for fail in 1..=requests {
        let mut work = cost;
        TRIAL.set(Some((0, fail)));
        let result = command::core_wat(analysis, &mut work, PLAN, EMIT);
        let (attempts, _) = TRIAL.take().unwrap();
        assert_eq!(attempts, fail, "{source}");
        match result {
            Err(failure) if allocation_failure(&failure) => {}
            other => panic!("allocation {fail} did not fail: {other:?}"),
        }
        let mut retry = cost;
        assert_eq!(
            command::core_wat(analysis, &mut retry, PLAN, EMIT).unwrap(),
            expected
        );
        assert_eq!(retry, 0);
    }
}

#[test]
fn named_and_callback_bodies_are_shared_by_specialized_key() {
    let source = "let inc x = x + 1 let main () = let _ = inc 1 in let _ = inc 2 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert_eq!(plan.bodies.len(), 2);

    let poly = "let same x = x let main () = let _ = same 1 in let _ = same true in ()";
    let analysis = analyze(poly, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert_eq!(plan.bodies.len(), 3);
    let kinds: Vec<_> = plan.bodies[1..].iter().map(|body| body.result).collect();
    assert!(kinds.contains(&ValueKind::Scalar(Scalar::I32)));
    assert!(kinds.contains(&ValueKind::Scalar(Scalar::Bool)));

    let callback = "let bump x = x + 1 let main () = \
        let xs = List::map bump [1, 2] in let _ = bump 3 in let _ = xs in ()";
    let analysis = analyze(callback, Profile::List, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert_eq!(plan.bodies.len(), 2);
}

#[test]
fn recursive_calls_reuse_checked_declarations_and_reserved_bodies() {
    let source = "let rec sum n = if n == 0 then 0 else n + sum (n - 1) \
        let rec even n = if n == 0 then true else odd (n - 1) \
        and odd n = if n == 0 then false else even (n - 1) \
        let main () = let _ = even (sum 4) in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let [sum, even, odd, main] = program.roots() else {
        panic!("expected four top-level definitions");
    };
    assert!(sum.recursive && even.recursive && odd.recursive && !main.recursive);
    let targets: Vec<_> = program
        .nodes()
        .iter()
        .filter_map(|node| match node.op {
            Op::Reference(instance) if program.definition(instance.binding).is_some() => {
                Some(instance.binding)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        targets,
        [
            sum.binding,
            odd.binding,
            even.binding,
            even.binding,
            sum.binding
        ]
    );

    let exact = PlanLimits {
        bodies: 4,
        calls: 5,
        ..PLAN
    };
    let plan = Plan::build(&program, &mut work, exact).unwrap();
    assert_eq!(plan.bodies.len(), 4);
    let mut recursive_calls = 0;
    for (caller, body) in plan.bodies.iter().enumerate() {
        if caller == plan.entry {
            continue;
        }
        for action in &body.actions {
            if let Action::Call { target, tail, .. } = action {
                assert_eq!(*tail, caller != *target);
                recursive_calls += 1;
            }
        }
    }
    assert_eq!(recursive_calls, 3);
    assert_eq!(
        Plan::build(&program, &mut work, PlanLimits { bodies: 3, ..exact }).err(),
        Some(specialize::Failure::BodyLimit)
    );
    assert_eq!(
        Plan::build(&program, &mut work, PlanLimits { calls: 4, ..exact }).err(),
        Some(specialize::Failure::CallLimit)
    );
}

#[test]
fn recursive_callback_literal_converges_only_when_closed() {
    let source = "let id x = x \
        let rec run f n = if n == 0 then f n else run (func x -> x) (n - 1) \
        let main () = let _ = run id 1 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    // main, id, the literal, and one run body per distinct callback.
    let limits = PlanLimits { bodies: 5, ..PLAN };
    let plan = Plan::build(&program, &mut work, limits).unwrap();
    assert_eq!(plan.bodies.len(), 5);
    assert!(plan.bodies.iter().enumerate().any(|(index, body)| {
        body.actions.iter().any(
            |action| matches!(action, Action::Call { target, tail: true, .. } if *target == index),
        )
    }));
    emit_unlimited(&plan, EMIT).unwrap();

    for global in [
        source.replace("func x -> x", "func x -> id x"),
        source
            .replace("let rec run", "let alias = id let rec run")
            .replace("func x -> x", "func x -> alias x"),
    ] {
        let analysis = analyze(&global, Profile::Plain, Planning::Guarded);
        let program = Program::build(&analysis, &mut work).unwrap();
        let plan = Plan::build(&program, &mut work, limits).unwrap();
        assert_eq!(plan.bodies.len(), 5);
        emit_unlimited(&plan, EMIT).unwrap();
    }

    // The literal needs both the static callback f and the runtime value n.
    let source = "let id x = x \
        let rec run f n = if n == 0 then f n else run f (n - 1) \
        let rec relay f n = run (func x -> f (n + x)) n \
        let main () = let _ = relay id 1 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, limits).unwrap();
    assert_eq!(plan.bodies.len(), 5);
    let captures: Vec<_> = plan.bodies.iter().flat_map(|b| &b.captures).collect();
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[0].binding, captures[1].binding);
    emit_unlimited(&plan, EMIT).unwrap();
}

#[test]
fn local_mutual_group_forwards_a_capture_across_the_cycle() {
    let source = "let main () = let base = 41 in \
        let rec first n = second (n - 1) \
        and second n = if n == 0 then base else first n in \
        let base = false in let _ = first 3 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let Op::Let(outer, tail) = program.node(program.roots()[0].body).op else {
        panic!("expected the outer binding");
    };
    let Op::Let(group, _) = program.node(tail).op else {
        panic!("expected the local group");
    };
    let members = program.locals(group);
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|member| member.recursive));
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert_eq!(plan.bodies.len(), 3);
    for (index, body) in plan.bodies.iter().enumerate() {
        if index != plan.entry {
            assert_eq!(body.captures.len(), 1);
            assert_eq!(
                body.captures[0].binding,
                program.symbol(program.local(outer).binding)
            );
            assert_eq!(body.captures[0].kind, ValueKind::Scalar(Scalar::I32));
        }
    }
    emit_unlimited(&plan, EMIT).unwrap();
}

#[test]
fn captures_propagate_and_closed_callback_checks_are_exact() {
    let option_fold = "let main () = let k = 1 in \
        let r = Option::fold 0 (func x -> x + k) (Some 2) in ()";
    let analysis = analyze(option_fold, Profile::Byte, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let target = plan
        .bodies
        .iter()
        .flat_map(|body| body.actions.iter())
        .find_map(|action| match action {
            Action::OptionFold { target, .. } => Some(*target),
            _ => None,
        })
        .unwrap();
    assert_eq!(plan.bodies[target].captures.len(), 1);
    assert_eq!(
        plan.bodies[target].captures[0].kind,
        ValueKind::Scalar(Scalar::I32)
    );

    let closed = "let main () = let k = 1 in \
        let _ = List::map (func x -> x + k) [1] in ()";
    let analysis = analyze(closed, Profile::List, Planning::Guarded);
    let mut work = 1_000_000;
    match Program::build(&analysis, &mut work) {
        Err(Failure::Unsupported(_)) => {}
        Ok(program) => assert!(matches!(
            Plan::build(&program, &mut work, PLAN),
            Err(specialize::Failure::Unsupported(_))
        )),
        Err(other) => panic!("unexpected build failure {other:?}"),
    }

    let pipe_capture = "let main () = let k = 1 in let _ = 1 | (func x -> x + k) in ()";
    let analysis = analyze(pipe_capture, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    assert!(matches!(
        Plan::build(&program, &mut work, PLAN),
        Err(specialize::Failure::Unsupported(_))
    ));

    let lexical = "let mk x = let f y = let _ = x in y in f 1 \
        let main () = let a = mk 1 in let b = mk true in ()";
    let analysis = analyze(lexical, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert_eq!(plan.bodies.len(), 5);
    let captures: Vec<_> = plan
        .bodies
        .iter()
        .filter(|body| body.captures.len() == 1)
        .map(|body| body.captures[0].kind)
        .collect();
    assert_eq!(captures.len(), 2);
    assert!(captures.contains(&ValueKind::Scalar(Scalar::I32)));
    assert!(captures.contains(&ValueKind::Scalar(Scalar::Bool)));

    let top = "let n = 41 let main () = let _ = n in ()";
    let analysis = analyze(top, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert_eq!(plan.bodies[plan.entry].captures.len(), 1);
}

#[test]
fn layouts_keep_scalar_byte_and_managed_values_distinct() {
    let source = r#"let main () =
  let b = Byte::of_i32 65 in
  let _ = Option::fold () (func x -> ()) b in
  let p = (1, (true, "s")) in
  let (a, q) = p in
  let (f, s) = q in
  let o = Some 3 in
  let n = match o { case Some v -> v case None -> 0 } in
  if a == 1 && f && s == "s" && n == 3
  then perform IO::write_string "ok" else ()"#;
    let analysis = analyze(source, Profile::Byte, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert!(plan.temps.contains(&ValueKind::OptionByte));
    let mut managed_option = false;
    for id in plan.types.managed_ids() {
        if let TypeKey::Option(inner) = plan.types.key(id) {
            assert_ne!(plan.types.key(inner), TypeKey::Byte);
            managed_option = true;
        }
    }
    assert!(managed_option);
    assert_eq!(ValueKind::TEXT.width(&plan.types), 2);
    assert_eq!(ValueKind::OptionByte.width(&plan.types), 1);
    drop(plan);
    let wat = command::core_wat(&analysis, &mut work, PLAN, EMIT).unwrap();
    assert!(wat.contains("(rec"));
    assert!(wat.contains("(type $t"));
    assert!(wat.contains("struct.new"));
    assert!(wat.contains("(import \"glia.command.v2\" \"write\""));
}

#[test]
fn operation_contracts_validate_exact_identity_and_signature() {
    let declaration =
        "operation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}";
    let program = "let main () = perform IO::write_string \"ok\"";
    let revision = 5;
    let start = declaration.find("IO::write_string").unwrap();
    let span = start..start + "IO::write_string".len();
    let contracts = [OperationDeclaration {
        kind: OperationKind::WriteString,
        origin: Origin {
            source: revision,
            span: span.clone(),
        },
    }];
    let mut work = 1_000_000;
    let analysis = analyze_with_prelude(
        program,
        1,
        Prelude {
            source: declaration,
            revision,
            contracts: &contracts,
        },
        &mut work,
    )
    .unwrap();
    let (id, _) = analysis.operations().next().unwrap();
    assert_eq!(
        analysis.operation_kind(id),
        Some(OperationKind::WriteString)
    );
    let wat = command::core_wat(&analysis, &mut work, PLAN, EMIT).unwrap();
    assert!(wat.contains("(import \"glia.command.v2\" \"write\""));

    let missing = analyze_with_prelude(
        program,
        1,
        Prelude {
            source: declaration,
            revision,
            contracts: &[],
        },
        &mut work,
    )
    .unwrap();
    assert!(matches!(
        Program::build(&missing, &mut work),
        Err(Failure::Unsupported(_))
    ));

    for kind in [OperationKind::ReadByte, OperationKind::WriteByte] {
        let wrong = [OperationDeclaration {
            kind,
            origin: Origin {
                source: revision,
                span: span.clone(),
            },
        }];
        assert!(matches!(
            analyze_with_prelude(
                program,
                1,
                Prelude {
                    source: declaration,
                    revision,
                    contracts: &wrong,
                },
                &mut work,
            ),
            Err(CheckFailure::Unsupported(_))
        ));
    }
    assert!(analyze_with_prelude(
        program,
        1,
        Prelude {
            source: declaration,
            revision,
            contracts: &[OperationDeclaration {
                kind: OperationKind::WriteString,
                origin: Origin {
                    source: revision + 100,
                    span: span.clone(),
                },
            }],
        },
        &mut work,
    )
    .is_err());

    let alias = "let fold = Option::fold let of = Byte::of_i32 let to = Byte::to_i32 \
        let main () = let n = fold 0 (func b -> to b) (of 65) in ()";
    assert!(compile(alias, Profile::Byte).is_ok());
    let unused = "let unused = Byte::to_i32 let main () = ()";
    let analysis = analyze(unused, Profile::Byte, Planning::Guarded);
    let mut work = 1_000_000;
    assert!(matches!(
        Program::build(&analysis, &mut work),
        Err(Failure::Unsupported(origin))
            if unused.get(origin.span.clone()).is_some_and(|text| text.contains("Byte::to_i32"))
    ));
}

#[test]
fn work_cutoffs_phases_and_allocation_failures_retry_exactly() {
    let source = "let inc x = x + 1 let main () = let v = inc 7 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = u32::MAX;
    let initial = work;
    let program = Program::build(&analysis, &mut work).unwrap();
    let ir_cost = initial - work;
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let plan_total = initial - work;
    let expected = command::emit(&plan, &mut work, EMIT).unwrap();
    let total = initial - work;
    assert!(ir_cost > 0 && plan_total > ir_cost && total > plan_total);
    for (allowance, error) in [
        (ir_cost - 1, LowerFailure::Ir(Failure::WorkLimit)),
        (
            plan_total - 1,
            LowerFailure::Specialization(specialize::Failure::WorkLimit),
        ),
        (total - 1, LowerFailure::Emission(EmitFailure::WorkLimit)),
    ] {
        let mut work = allowance;
        assert_eq!(
            command::core_wat(&analysis, &mut work, PLAN, EMIT),
            Err(error)
        );
        assert_eq!(work, 0);
    }
    let mut exact = total;
    assert_eq!(
        command::core_wat(&analysis, &mut exact, PLAN, EMIT).unwrap(),
        expected
    );
    assert_eq!(exact, 0);

    fault_sweep(source, Profile::Plain);
    let mixed = r#"let base = 1
let main () =
  let k = 1 in
  let bump x = x + k + base in
  let xs = List::map (func x -> x + 1) [1, 2] in
  let s = List::fold (func acc x -> acc + x) 0 xs in
  let p = (1, (true, "s")) in
  let (a, q) = p in
  let (f, t) = q in
  let o = Some 3 in
  let n = match o { case Some v -> v case None -> 0 } in
  if a == 1 && f && t == "s" && s == 5 && bump 0 == 3 && n == 3
  then perform IO::write_string "ok" else ()"#;
    fault_sweep(mixed, Profile::List);
    let alias = "let f = Byte::of_i32 let main () = let _ = f 1 in ()";
    fault_sweep(alias, Profile::Byte);
    let direct = "let main () = let _ = Byte::of_i32 1 in let _ = Byte::of_i32 2 in ()";
    fault_sweep(direct, Profile::Byte);
    let roots = "let a = 1 let b = 2 let c = 3 let main () = let _ = a in let _ = c in ()";
    fault_sweep(roots, Profile::Plain);
}

#[allow(clippy::too_many_arguments)]
fn assert_plan_boundaries(
    name: &str,
    source: &str,
    profile: Profile,
    bodies: usize,
    pending: usize,
    operations: usize,
    calls: usize,
    bytes: usize,
) {
    let analysis = analyze(source, profile, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let mut baseline_work = 1_000_000;
    let plan = Plan::build(&program, &mut baseline_work, PLAN).unwrap();
    let baseline_remaining = baseline_work;
    let exact = SpecializationLimits {
        bodies,
        pending,
        operations,
        calls,
        bytes,
    };
    let mut exact_work = 1_000_000;
    assert!(
        Plan::build(&program, &mut exact_work, exact).is_ok(),
        "{name}"
    );
    assert_eq!(exact_work, baseline_remaining, "{name}");
    let mut boundaries = Vec::new();
    if bodies > 0 {
        boundaries.push((
            SpecializationLimits {
                bodies: bodies - 1,
                ..exact
            },
            specialize::Failure::BodyLimit,
        ));
    }
    if pending > 0 {
        boundaries.push((
            SpecializationLimits {
                pending: pending - 1,
                ..exact
            },
            specialize::Failure::PendingLimit,
        ));
    }
    if operations > 0 {
        boundaries.push((
            SpecializationLimits {
                operations: operations - 1,
                ..exact
            },
            specialize::Failure::OperationLimit,
        ));
    }
    if calls > 0 {
        boundaries.push((
            SpecializationLimits {
                calls: calls - 1,
                ..exact
            },
            specialize::Failure::CallLimit,
        ));
    }
    if bytes > 0 {
        boundaries.push((
            SpecializationLimits {
                bytes: bytes - 1,
                ..exact
            },
            specialize::Failure::StorageLimit,
        ));
    }
    for (limits, expected) in boundaries {
        let mut failing_work = 1_000_000;
        assert_eq!(
            Plan::build(&program, &mut failing_work, limits).err(),
            Some(expected),
            "{name}: {limits:?}"
        );
        let mut retry_work = 1_000_000;
        assert!(
            Plan::build(&program, &mut retry_work, exact).is_ok(),
            "{name}"
        );
        assert_eq!(retry_work, baseline_remaining, "{name}");
    }
    if name == "captures" {
        let counts: Vec<_> = plan.bodies.iter().map(|body| body.captures.len()).collect();
        assert_eq!(counts, [0, 1, 1, 1, 1]);
    }
}

#[test]
fn planner_limits_have_independent_boundaries() {
    let inc = "let inc x = x + 1 let main () = let v = inc 3 in ()";
    assert_plan_boundaries("inc", inc, Profile::Plain, 2, 4, 8, 1, 3864);
    let conditional = "let main () = if true then () else ()";
    assert_plan_boundaries("conditional", conditional, Profile::Plain, 1, 6, 6, 0, 2972);
    let nested = "let main () = if true then (if true then () else ()) else ()";
    assert_plan_boundaries("nested", nested, Profile::Plain, 1, 9, 11, 0, 4380);
    let wide = "let main () = let xs = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] in \
        let s = List::fold (func acc x -> acc + x) 0 xs in if s == 55 then () else ()";
    assert_plan_boundaries("wide_list", wide, Profile::List, 2, 23, 41, 1, 12060);
    let captures = "let main () = let a = 1 in let f1 x = x + a in \
        let f2 x = f1 x in let f3 x = f2 x in let f4 x = f3 x in \
        let _ = f4 0 in ()";
    assert_plan_boundaries("captures", captures, Profile::Plain, 5, 4, 16, 4, 9740);
}

fn assert_emitter_boundaries(
    name: &str,
    source: &str,
    profile: Profile,
    scratch: usize,
    output: usize,
) {
    let analysis = analyze(source, profile, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let text = emit_unlimited(&plan, EMIT).unwrap();
    assert_eq!(text.len(), output, "{name}");
    assert!(
        output > scratch,
        "{name}: output must use its separate limit"
    );
    let exact = EmitLimits {
        scratch_bytes: scratch,
        output_bytes: output,
        ..EMIT
    };
    assert_eq!(emit_unlimited(&plan, exact).unwrap(), text, "{name}");
    assert_eq!(
        emit_unlimited(
            &plan,
            EmitLimits {
                scratch_bytes: scratch - 1,
                ..exact
            }
        ),
        Err(EmitFailure::ScratchLimit),
        "{name}"
    );
    assert_eq!(
        emit_unlimited(
            &plan,
            EmitLimits {
                output_bytes: output - 1,
                ..exact
            }
        ),
        Err(EmitFailure::OutputLimit),
        "{name}"
    );
}

#[test]
fn emitter_scratch_and_output_have_independent_boundaries() {
    let inc = "let inc x = x + 1 let main () = let v = inc 3 in ()";
    assert_emitter_boundaries("inc", inc, Profile::Plain, 64, 234);
    let conditional = "let main () = if true then () else ()";
    assert_emitter_boundaries("conditional", conditional, Profile::Plain, 32, 138);
    let nested = "let main () = if true then (if true then () else ()) else ()";
    assert_emitter_boundaries("nested", nested, Profile::Plain, 48, 178);
    let wide = "let main () = let xs = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] in \
        let s = List::fold (func acc x -> acc + x) 0 xs in if s == 55 then () else ()";
    assert_emitter_boundaries("wide_list", wide, Profile::List, 544, 2040);
    let captures = "let main () = let a = 1 in let f1 x = x + a in \
        let f2 x = f1 x in let f3 x = f2 x in let f4 x = f3 x in \
        let _ = f4 0 in ()";
    assert_emitter_boundaries("captures", captures, Profile::Plain, 96, 552);

    let analysis = analyze(inc, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let exact = EmitLimits {
        functions: 3,
        locals: 1,
        operations: 8,
        scratch_bytes: 64,
        output_bytes: 234,
    };
    assert!(emit_unlimited(&plan, exact).is_ok());
    for (limits, error) in [
        (
            EmitLimits {
                functions: 2,
                ..exact
            },
            EmitFailure::FunctionLimit,
        ),
        (EmitLimits { locals: 0, ..exact }, EmitFailure::LocalLimit),
        (
            EmitLimits {
                operations: 7,
                ..exact
            },
            EmitFailure::OperationLimit,
        ),
    ] {
        assert_eq!(emit_unlimited(&plan, limits), Err(error));
    }
}

#[test]
fn emitter_work_and_allocation_failures_retry_exactly() {
    let source = "let inc x = x + 1 let main () = let v = inc 3 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let mut work = u32::MAX;
    let expected = command::emit(&plan, &mut work, EMIT).unwrap();
    let cost = u32::MAX - work;
    for allowance in 0..cost {
        let mut work = allowance;
        assert_eq!(
            command::emit(&plan, &mut work, EMIT),
            Err(EmitFailure::WorkLimit)
        );
        assert_eq!(work, 0);
    }
    TRIAL.set(Some((0, 0)));
    let mut counted = cost;
    let baseline = command::emit(&plan, &mut counted, EMIT).unwrap();
    let requests = TRIAL.take().unwrap().0;
    assert_eq!(baseline, expected);
    assert_eq!(counted, 0);
    assert!(requests > 0);
    for fail in 1..=requests {
        let mut work = cost;
        TRIAL.set(Some((0, fail)));
        let result = command::emit(&plan, &mut work, EMIT);
        let (attempts, _) = TRIAL.take().unwrap();
        assert_eq!(attempts, fail);
        assert_eq!(result, Err(EmitFailure::Allocation));
        let mut retry = cost;
        assert_eq!(command::emit(&plan, &mut retry, EMIT).unwrap(), expected);
        assert_eq!(retry, 0);
    }
}

#[test]
fn malformed_plans_are_rejected_without_panics() {
    let inc = "let inc x = x + 1 let main () = let v = inc 3 in ()";
    {
        let analysis = analyze(inc, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let body_index = plan
            .bodies
            .iter()
            .position(|body| {
                body.actions
                    .iter()
                    .any(|action| matches!(action, Action::Call { .. }))
            })
            .unwrap();
        let action_index = plan.bodies[body_index]
            .actions
            .iter()
            .position(|action| matches!(action, Action::Call { .. }))
            .unwrap();
        let saved = match &plan.bodies[body_index].actions[action_index] {
            Action::Call { target, .. } => *target,
            _ => unreachable!(),
        };
        match &mut plan.bodies[body_index].actions[action_index] {
            Action::Call { target, .. } => *target = usize::MAX,
            _ => unreachable!(),
        }
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        match &mut plan.bodies[body_index].actions[action_index] {
            Action::Call { target, .. } => *target = saved,
            _ => unreachable!(),
        }
        let saved_result = plan.bodies[0].result;
        plan.bodies[0].result = ValueKind::Scalar(Scalar::I32);
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        plan.bodies[0].result = saved_result;
        plan.entry = usize::MAX;
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
    }

    let wide = "let main () = let xs = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10] in \
        let s = List::fold (func acc x -> acc + x) 0 xs in if s == 55 then () else ()";
    {
        let analysis = analyze(wide, Profile::List, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let (body, action) = plan
            .bodies
            .iter()
            .enumerate()
            .find_map(|(bi, body)| {
                body.actions
                    .iter()
                    .position(|action| matches!(action, Action::TempStore(_)))
                    .map(|ai| (bi, ai))
            })
            .unwrap();
        let saved = match &plan.bodies[body].actions[action] {
            Action::TempStore(temp) => *temp,
            _ => unreachable!(),
        };
        match &mut plan.bodies[body].actions[action] {
            Action::TempStore(temp) => temp.0 = u32::MAX,
            _ => unreachable!(),
        }
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        match &mut plan.bodies[body].actions[action] {
            Action::TempStore(temp) => *temp = saved,
            _ => unreachable!(),
        }
        assert!(emit_unlimited(&plan, EMIT).is_ok());
    }

    let pattern_source = "let main () = match Some 1 { case Some n -> () case None -> () }";
    {
        let analysis = analyze(pattern_source, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let (body, action) = plan
            .bodies
            .iter()
            .enumerate()
            .find_map(|(bi, body)| {
                body.actions
                    .iter()
                    .position(|action| matches!(action, Action::MatchArmStart { .. }))
                    .map(|ai| (bi, ai))
            })
            .unwrap();
        let saved = match &plan.bodies[body].actions[action] {
            Action::MatchArmStart { pattern, .. } => *pattern,
            _ => unreachable!(),
        };
        match &mut plan.bodies[body].actions[action] {
            Action::MatchArmStart { pattern, .. } => *pattern = specialize::PatternId(u32::MAX),
            _ => unreachable!(),
        }
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        match &mut plan.bodies[body].actions[action] {
            Action::MatchArmStart { pattern, .. } => *pattern = saved,
            _ => unreachable!(),
        }
        assert!(emit_unlimited(&plan, EMIT).is_ok());
    }

    let conditional = "let main () = if true then () else ()";
    {
        let analysis = analyze(conditional, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let (body, action) = plan
            .bodies
            .iter()
            .enumerate()
            .find_map(|(bi, body)| {
                body.actions
                    .iter()
                    .position(|action| matches!(action, Action::If(IfAction::Begin(..))))
                    .map(|ai| (bi, ai))
            })
            .unwrap();
        let saved = match &plan.bodies[body].actions[action] {
            Action::If(IfAction::Begin(_, kind)) => *kind,
            _ => unreachable!(),
        };
        for invalid in [
            specialize::BranchResult::Value(ValueKind::Scalar(Scalar::I32)),
            specialize::BranchResult::Function,
        ] {
            match &mut plan.bodies[body].actions[action] {
                Action::If(IfAction::Begin(_, kind)) => *kind = invalid,
                _ => unreachable!(),
            }
            assert!(matches!(
                command::emit(&plan, &mut 1_000_000, EMIT),
                Err(EmitFailure::InvalidPlan { .. })
            ));
        }
        match &mut plan.bodies[body].actions[action] {
            Action::If(IfAction::Begin(_, kind)) => *kind = saved,
            _ => unreachable!(),
        }
        assert!(emit_unlimited(&plan, EMIT).is_ok());
    }
}

#[test]
fn malformed_control_markers_patterns_and_pipes_are_rejected() {
    let nested_if = "let main () = if true then (if true then () else ()) else ()";
    {
        let analysis = analyze(nested_if, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let body = plan
            .bodies
            .iter()
            .position(|body| {
                body.actions
                    .iter()
                    .any(|action| matches!(action, Action::If(IfAction::Begin(..))))
            })
            .unwrap();
        let outer = plan.bodies[body]
            .actions
            .iter()
            .find_map(|action| match action {
                Action::If(IfAction::Begin(node, _)) => Some(*node),
                _ => None,
            })
            .unwrap();
        let else_index = plan.bodies[body]
            .actions
            .iter()
            .position(|action| matches!(action, Action::If(IfAction::Else(..))))
            .unwrap();
        let saved = match plan.bodies[body].actions[else_index] {
            Action::If(IfAction::Else(node, kind)) => (node, kind),
            _ => unreachable!(),
        };
        plan.bodies[body].actions[else_index] = Action::If(IfAction::Else(outer, saved.1));
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        plan.bodies[body].actions[else_index] = Action::If(IfAction::Else(saved.0, saved.1));
        assert!(emit_unlimited(&plan, EMIT).is_ok());
    }

    let short = "let main () = let _ = false || true in ()";
    {
        let analysis = analyze(short, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let (body, action) = plan
            .bodies
            .iter()
            .enumerate()
            .find_map(|(bi, body)| {
                body.actions
                    .iter()
                    .position(|action| {
                        matches!(action, Action::ShortCircuit(ShortCircuitAction::Value(..)))
                    })
                    .map(|ai| (bi, ai))
            })
            .unwrap();
        let saved = plan.bodies[body].actions[action];
        let Action::ShortCircuit(ShortCircuitAction::Value(node, value)) = saved else {
            unreachable!()
        };
        plan.bodies[body].actions[action] =
            Action::ShortCircuit(ShortCircuitAction::Value(node, !value));
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        plan.bodies[body].actions[action] = saved;
        assert!(emit_unlimited(&plan, EMIT).is_ok());
    }

    let matched = "let main () = match Some 1 { case Some n -> () case None -> () }";
    {
        let analysis = analyze(matched, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let (body, action) = plan
            .bodies
            .iter()
            .enumerate()
            .find_map(|(bi, body)| {
                body.actions
                    .iter()
                    .position(|action| matches!(action, Action::MatchArmStart { arm: 0, .. }))
                    .map(|ai| (bi, ai))
            })
            .unwrap();
        let saved = plan.bodies[body].actions[action];
        let Action::MatchArmStart {
            node,
            pattern,
            subject,
            ..
        } = saved
        else {
            unreachable!()
        };
        plan.bodies[body].actions[action] = Action::MatchArmStart {
            node,
            arm: 1,
            pattern,
            subject,
        };
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        plan.bodies[body].actions[action] = saved;
        assert!(emit_unlimited(&plan, EMIT).is_ok());

        let index = plan
            .patterns
            .iter()
            .position(|pattern| matches!(pattern.kind, specialize::PatternPlanKind::Some(_)))
            .unwrap();
        let saved = plan.patterns[index].kind;
        plan.patterns[index].kind =
            specialize::PatternPlanKind::Some(specialize::PatternId(index as u32));
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        plan.patterns[index].kind = saved;
        assert!(emit_unlimited(&plan, EMIT).is_ok());
    }

    let piped = "let inc x = x + 1 let main () = let _ = 1 | inc in ()";
    {
        let analysis = analyze(piped, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let mut plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let (body, action) = plan
            .bodies
            .iter()
            .enumerate()
            .find_map(|(bi, body)| {
                body.actions
                    .iter()
                    .position(|action| matches!(action, Action::PipeSuspend { .. }))
                    .map(|ai| (bi, ai))
            })
            .unwrap();
        let saved = plan.bodies[body].actions[action];
        let Action::PipeSuspend { input } = saved else {
            unreachable!()
        };
        plan.bodies[body].actions[action] = Action::PipeSuspend {
            input: ValueKind::Scalar(Scalar::Bool),
        };
        assert!(matches!(
            command::emit(&plan, &mut 1_000_000, EMIT),
            Err(EmitFailure::InvalidPlan { .. })
        ));
        plan.bodies[body].actions[action] = saved;
        assert_eq!(input, ValueKind::Scalar(Scalar::I32));
        assert!(emit_unlimited(&plan, EMIT).is_ok());
    }
}

#[test]
fn deep_programs_build_and_drop_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let source = format!(
                "let id x = x let main () = {}(){}",
                "id (".repeat(256),
                ")".repeat(256)
            );
            let analysis = analyze(&source, Profile::Plain, Planning::Guarded);
            let mut work = u32::MAX;
            let wat = command::core_wat(&analysis, &mut work, PLAN, EMIT).unwrap();
            assert!(wat.contains("call 1"));
            let depth = 128;
            let mut doubling = String::from("let f0 x = x\n");
            for i in 1..=depth {
                doubling.push_str(&format!("let f{i} x = f{} (f{} x)\n", i - 1, i - 1));
            }
            doubling.push_str(&format!("let main () = let _ = f{depth} 7 in ()"));
            let analysis = analyze(&doubling, Profile::Plain, Planning::Guarded);
            let mut work = u32::MAX;
            let wat = command::core_wat(&analysis, &mut work, PLAN, EMIT).unwrap();
            assert!(wat.contains("(func"));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn used_local_ordinary_aliases_and_long_chains_lower() {
    let local = "let main () = let f = Byte::of_i32 in let _ = f 1 in ()";
    assert!(compile(local, Profile::Byte).is_ok());
    let top = "let f = Byte::of_i32 let main () = let _ = f 1 in ()";
    assert!(compile(top, Profile::Byte).is_ok());
    for depth in [63usize, 64, 100] {
        let mut local = String::from("let main () = let f0 = Byte::of_i32 in ");
        for index in 1..=depth {
            local.push_str(&format!("let f{index} = f{} in ", index - 1));
        }
        local.push_str(&format!("let _ = f{depth} 1 in ()"));
        assert!(
            compile(&local, Profile::Byte).is_ok(),
            "local built-in {depth}"
        );

        let mut top = String::from("let f0 x = x\n");
        for index in 1..=depth {
            top.push_str(&format!("let f{index} = f{}\n", index - 1));
        }
        top.push_str(&format!("let main () = f{depth} ()\n"));
        let analysis = analyze(&top, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let plan = Plan::build(&program, &mut work, PLAN).unwrap();
        assert_eq!(plan.bodies.len(), 2, "top user {depth}");
        assert!(emit_unlimited(&plan, EMIT).unwrap().ends_with(")\n"));

        let mut local = String::from("let main () = let f0 x = x in ");
        for index in 1..=depth {
            local.push_str(&format!("let f{index} = f{} in ", index - 1));
        }
        local.push_str(&format!("let _ = f{depth} () in ()"));
        let analysis = analyze(&local, Profile::Plain, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let plan = Plan::build(&program, &mut work, PLAN).unwrap();
        assert_eq!(plan.bodies.len(), 2, "local user {depth}");
        assert!(emit_unlimited(&plan, EMIT).unwrap().ends_with(")\n"));
    }
}

#[test]
fn alias_cycles_fail_cleanly() {
    let analysis = analyze("let main () = ()", Profile::Plain, Planning::Guarded);
    let id = analysis.entry();
    let mut calls = 0usize;
    let result: Result<BindingId, specialize::Failure> = super::resolve_alias(
        id,
        3,
        |current| {
            calls += 1;
            Ok(Some(current))
        },
        || specialize::Failure::InconsistentAnalysis,
    );
    assert_eq!(result, Err(specialize::Failure::InconsistentAnalysis));
    assert_eq!(calls, 4);

    let source = "let f0 x = x let f1 = f0 let f2 = f1 let main () = f2 ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let mut program = Program::build(&analysis, &mut work).unwrap();
    let aliases: Vec<_> = program
        .definitions
        .iter()
        .enumerate()
        .filter(|(_, definition)| matches!(definition.kind, DefinitionKind::Alias(_)))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(aliases.len(), 2);
    let (first, second) = (aliases[0], aliases[1]);
    let first_binding = program.definitions[first].binding;
    let second_binding = program.definitions[second].binding;
    program.definitions[first].kind = DefinitionKind::Alias(second_binding);
    program.definitions[second].kind = DefinitionKind::Alias(first_binding);
    assert_eq!(
        Plan::build(&program, &mut 1_000_000, PLAN).err(),
        Some(specialize::Failure::InconsistentAnalysis)
    );
}

#[test]
fn deep_lowering_and_emission_fit_small_stacks() {
    let pattern_source = |depth: usize| {
        let repeated = "Some ".repeat(depth);
        format!("let main () = match {repeated}() {{ case {repeated}x -> x case _ -> () }}")
    };
    let compile_in_thread = |stack: usize, source: String| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn(move || {
                let analysis = analyze(&source, Profile::Plain, Planning::Guarded);
                let mut work = u32::MAX;
                command::core_wat(&analysis, &mut work, PLAN, EMIT).unwrap()
            })
            .unwrap()
            .join()
            .unwrap()
    };
    let wat = compile_in_thread(512 * 1024, pattern_source(4096));
    assert!(wat.ends_with(")\n"));
    let wat = compile_in_thread(256 * 1024, pattern_source(64));
    assert!(wat.ends_with(")\n"));
    let nested = format!(
        "let make () = {}1 let main () = let _ = make () in ()",
        "Some ".repeat(256)
    );
    let wat = compile_in_thread(256 * 1024, nested);
    assert!(wat.ends_with(")\n"));
    let inline = format!("let main () = let _ = {}1 in ()", "Some ".repeat(256));
    let wat = compile_in_thread(256 * 1024, inline);
    assert!(wat.ends_with(")\n"));
}

#[test]
fn failure_propagation_reaches_every_transitive_caller() {
    let mut source = String::from("let f0 x = let _ = perform IO::write_string \"x\" in x\n");
    let depth = 64;
    for index in 1..=depth {
        source.push_str(&format!("let f{index} x = f{} x\n", index - 1));
    }
    source.push_str(&format!("let main () = let _ = f{depth} 1 in ()\n"));
    let analysis = analyze(&source, Profile::Byte, Planning::Guarded);
    let mut work = 10_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    assert!(plan.needs_failure);
    assert!(plan.bodies.iter().all(|body| body.fallible));
    assert!(emit_unlimited(&plan, EMIT)
        .unwrap()
        .contains("global.get $failed"));
}

#[test]
fn unused_ordinary_declarations_keep_fixed_costs() {
    use crate::analysis::{OrdinaryDeclaration, OrdinaryKind, ProjectionField};
    let inventory = [
        OrdinaryKind::ByteOfI32,
        OrdinaryKind::ByteToI32,
        OrdinaryKind::OptionFold,
        OrdinaryKind::Projection(ProjectionField::First),
        OrdinaryKind::Projection(ProjectionField::Second),
    ];
    let declarations: Vec<_> = inventory
        .into_iter()
        .enumerate()
        .map(|(index, kind)| OrdinaryDeclaration {
            kind,
            origin: Origin {
                source: 3,
                span: index..index + 1,
            },
        })
        .collect();
    for source in [
        "let main () = ()",
        "let id x = x let alias = id let _ = alias 42 let main () = alias ()",
    ] {
        let mut baseline = None;
        for planner in [Planning::Full, Planning::Guarded] {
            for count in [0usize, 2, 3, 5] {
                let mut work = 10_000_000;
                let analysis = analyze_with_ordinary(
                    source,
                    1,
                    None,
                    &declarations[..count],
                    &mut work,
                    planner,
                    Retention::Conservative,
                )
                .unwrap();
                let mut program_work = 10_000_000;
                let before_ir = program_work;
                let program = Program::build(&analysis, &mut program_work).unwrap();
                let ir_work = before_ir - program_work;
                let before_plan = program_work;
                let plan = Plan::build(&program, &mut program_work, PLAN).unwrap();
                let plan_work = before_plan - program_work;
                let before_emit = program_work;
                let wat = command::emit(&plan, &mut program_work, EMIT).unwrap();
                let emit_work = before_emit - program_work;
                let mut lo = 0usize;
                let mut hi = 1 << 16;
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    match emit_unlimited(
                        &plan,
                        EmitLimits {
                            scratch_bytes: mid,
                            ..EMIT
                        },
                    ) {
                        Ok(_) => hi = mid,
                        Err(EmitFailure::ScratchLimit) => lo = mid + 1,
                        Err(other) => panic!("unexpected probe failure {other:?}"),
                    }
                }
                let cost = (
                    ir_work,
                    plan_work,
                    emit_work,
                    plan.usage.requested,
                    plan.usage.peak_pending,
                    lo,
                    wat.len(),
                );
                let expected = baseline.get_or_insert(cost);
                assert_eq!(cost, *expected, "{planner:?} count={count} {source}");
                let fixed = if source == "let main () = ()" {
                    (7, 25, 215, 2224, 1, 16, 98)
                } else {
                    (47, 136, 535, 5092, 3, 48, 218)
                };
                assert_eq!(cost, fixed, "{planner:?} count={count} {source}");
            }
        }
    }
}

#[test]
fn closed_callback_callers_propagate_failure_and_reject_captures() {
    for source in [
        "let visit n = let _ = perform IO::read_byte () in n\n\
         let helper () = let _ = List::map visit [1] in ()\n\
         let main () = let _ = helper () in perform IO::write_string \"after\"",
        "let helper () = let _ = List::fold (func a n -> let _ = perform IO::read_byte () in a + n) 0 [1] in ()\n\
         let main () = let _ = helper () in perform IO::write_string \"after\"",
    ] {
        let analysis = analyze(source, Profile::List, Planning::Guarded);
        let mut work = 10_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let plan = Plan::build(&program, &mut work, PLAN).unwrap();
        assert!(plan.needs_failure);
        assert!(plan.bodies.iter().all(|body| body.fallible), "{source}");
    }
    let captured = "let main () = let k = 1 in let _ = List::map (func x -> x + k) [1] in ()";
    let analysis = analyze(captured, Profile::List, Planning::Guarded);
    let mut work = 10_000_000;
    match Program::build(&analysis, &mut work) {
        Err(Failure::Unsupported(_)) => {}
        Ok(program) => assert!(matches!(
            Plan::build(&program, &mut work, PLAN),
            Err(specialize::Failure::Unsupported(_))
        )),
        Err(other) => panic!("unexpected build failure {other:?}"),
    }
}

#[test]
fn alias_membership_scales_linearly_with_calls() {
    fn measure(
        n: usize,
        calls: usize,
        sites: &[OrdinaryDeclaration],
    ) -> (u32, u32, u32, u32, usize) {
        let mut source = String::from("let f0 = Byte::of_i32 ");
        for index in 1..n {
            source.push_str(&format!("let f{index} = f{} ", index - 1));
        }
        source.push_str("let main () = ");
        for _ in 0..calls {
            source.push_str(&format!("let _ = f{} 42 in ", n - 1));
        }
        source.push_str("()");
        let mut work = 10_000_000u32;
        let start = work;
        let analysis = analyze_with_ordinary(
            &source,
            1,
            Some(super::sites::OPERATIONS),
            sites,
            &mut work,
            Planning::Guarded,
            Retention::Conservative,
        )
        .unwrap();
        let check = start - work;
        let before = work;
        let program = Program::build(&analysis, &mut work).unwrap();
        let ir = before - work;
        let before = work;
        let plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let plan_work = before - work;
        let before = work;
        let wat = command::emit(&plan, &mut work, EMIT).unwrap();
        let emit_work = before - work;
        let requested = plan.usage.requested;
        let mut exact_work = ir;
        assert!(Program::build(&analysis, &mut exact_work).is_ok());
        assert_eq!(exact_work, 0);
        let mut below_work = ir - 1;
        assert_eq!(
            Program::build(&analysis, &mut below_work).err(),
            Some(Failure::WorkLimit)
        );
        assert_eq!(below_work, 0);
        let mut retry_work = 10_000_000;
        assert!(Plan::build(
            &program,
            &mut retry_work,
            SpecializationLimits {
                bytes: requested,
                ..PLAN
            }
        )
        .is_ok());
        let mut below_storage = 10_000_000;
        assert_eq!(
            Plan::build(
                &program,
                &mut below_storage,
                SpecializationLimits {
                    bytes: requested - 1,
                    ..PLAN
                }
            )
            .err(),
            Some(specialize::Failure::StorageLimit)
        );
        let mut retry_storage = 10_000_000;
        assert!(Plan::build(
            &program,
            &mut retry_storage,
            SpecializationLimits {
                bytes: requested,
                ..PLAN
            }
        )
        .is_ok());
        let _ = wat;
        (check, ir, plan_work, emit_work, requested)
    }
    let sites = super::sites::declarations();
    assert_eq!(
        measure(2048, 1, &sites[..3]),
        (40048, 26124, 4165, 598, 100740)
    );
    assert_eq!(
        measure(2048, 64, &sites[..3]),
        (43072, 285177, 136213, 23089, 123924)
    );
    // The seven range declarations add fixed checker work, independent of calls.
    assert_eq!(measure(2048, 1, &sites), (40260, 26124, 4165, 598, 100740));
    assert_eq!(
        measure(2048, 64, &sites),
        (43284, 285177, 136213, 23089, 123924)
    );
}

#[test]
fn context_bindings_scale_linearly_with_distinct_roots() {
    fn measure(n: usize) -> (u32, u32, u32, u32, usize) {
        let mut source = String::new();
        for index in 0..n {
            source.push_str(&format!("let a{index} = 1 "));
        }
        source.push_str("let main () = ()");
        let mut work = 10_000_000u32;
        let start = work;
        let analysis = analyze_with_planning(&source, 1, &mut work, Planning::Guarded).unwrap();
        let check = start - work;
        let before = work;
        let program = Program::build(&analysis, &mut work).unwrap();
        let ir = before - work;
        let before = work;
        let plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let plan_work = before - work;
        let before = work;
        let _ = command::emit(&plan, &mut work, EMIT).unwrap();
        let emit_work = before - work;
        let requested = plan.usage.requested;
        let mut exact_work = ir;
        assert!(Program::build(&analysis, &mut exact_work).is_ok());
        assert_eq!(exact_work, 0);
        let mut below_work = ir - 1;
        assert_eq!(
            Program::build(&analysis, &mut below_work).err(),
            Some(Failure::WorkLimit)
        );
        let mut exact_storage = 10_000_000;
        assert!(Plan::build(
            &program,
            &mut exact_storage,
            SpecializationLimits {
                bytes: requested,
                ..PLAN
            }
        )
        .is_ok());
        let mut below_storage = 10_000_000;
        assert_eq!(
            Plan::build(
                &program,
                &mut below_storage,
                SpecializationLimits {
                    bytes: requested - 1,
                    ..PLAN
                }
            )
            .err(),
            Some(specialize::Failure::StorageLimit)
        );
        let mut retry_storage = 10_000_000;
        assert!(Plan::build(
            &program,
            &mut retry_storage,
            SpecializationLimits {
                bytes: requested,
                ..PLAN
            }
        )
        .is_ok());
        (check, ir, plan_work, emit_work, requested)
    }
    assert_eq!(measure(3000), (27028, 20191, 66305, 395885, 1124508));
    assert_eq!(measure(6000), (54028, 40383, 132593, 794885, 2246940));
}

#[test]
fn distinct_permitted_callees_scale_with_indexed_membership() {
    let n = 5000usize;
    let source = format!("let main () = {}()", "let _ = Byte::of_i32 1 in ".repeat(n));
    let analysis = analyze(&source, Profile::Byte, Planning::Guarded);
    let mut work = 10_000_000u32;
    let before = work;
    let program = Program::build(&analysis, &mut work).unwrap();
    let ir_work = before - work;
    let mut exact_work = ir_work;
    assert!(Program::build(&analysis, &mut exact_work).is_ok());
    assert_eq!(exact_work, 0);
    let mut below_work = ir_work - 1;
    assert_eq!(
        Program::build(&analysis, &mut below_work).err(),
        Some(Failure::WorkLimit)
    );
    assert_eq!(below_work, 0);
    let mut retry_work = ir_work;
    assert!(Program::build(&analysis, &mut retry_work).is_ok());
    assert_eq!(retry_work, 0);
    let before = work;
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let plan_work = before - work;
    let before = work;
    let wat = command::emit(&plan, &mut work, EMIT).unwrap();
    let emit_work = before - work;
    assert_eq!(wat.len(), 585110);
    assert_eq!(ir_work + plan_work + emit_work, 2132958);
    assert_eq!(wat, command::emit(&plan, &mut 10_000_000, EMIT).unwrap());
}

#[test]
fn command_contracts_retain_the_original_byte_sites() {
    let current = sites::OPERATIONS;
    let legacy = sites::BYTE_OPERATIONS;
    assert!(current.source.starts_with(legacy.source));
    assert_eq!(
        sites::operation_declarations_at(current.revision),
        current.contracts
    );
    assert_eq!(
        &sites::operation_declarations_at(legacy.revision)[..2],
        legacy.contracts
    );
}

#[test]
fn checked_sites_retain_their_owners_and_ordered_effects() {
    let source = r#"let inc x = x + 1
        let main () =
          let _ = (1, true) in
          let n = 1 | inc in
          if n == 2 && true then
            Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 65)
          else ()"#;
    let a = analyze(source, Profile::Byte, Planning::Guarded);
    let ir = Program::build(&a, &mut 100_000).unwrap();
    let main = ir.roots()[1].binding;
    assert_eq!(ir.definition_index(main), Some(1));
    let [pipe] = ir.pipes() else { panic!() };
    assert_eq!(pipe.inner.result, pipe.outer.left);
    assert_eq!(pipe.outer.result, pipe.application.effect);
    assert_eq!(ir.stages().len(), 4);
    for (i, stage) in ir.stages().iter().enumerate() {
        assert_eq!(
            ir.stage(i as u32).call.argument,
            ir.node(stage.argument).judgment
        );
    }
    let mut seen = Vec::new();
    assert_eq!(ir.nodes().len(), a.file().expressions().len());
    for expr in a.file().expressions() {
        let node = ir.node(Id(expr.index()));
        assert_eq!(node.scope, a.fact(expr).unwrap().scope);
        match node.op {
            Op::Ordinary {
                instance,
                declaration,
                ..
            } => {
                assert_eq!(instance.binding, declaration);
                assert!(a.ordinary(declaration).is_some());
                seen.push("ordinary");
            }
            Op::Perform {
                occurrence,
                signature,
                ..
            } => {
                assert!(std::ptr::eq(
                    a.operation(occurrence.declaration).unwrap(),
                    signature
                ));
                assert_eq!(occurrence.result, node.judgment);
                seen.push("perform");
            }
            Op::Pair { join, .. } => {
                assert_eq!(join.origin.span, node.span);
                assert_eq!(Some(join.result), a.effect(expr));
                seen.push("pair");
            }
            Op::Compare {
                operator_start,
                operator_end,
                join,
                ..
            }
            | Op::ShortCircuit {
                operator_start,
                operator_end,
                join,
                ..
            } => {
                assert_eq!(join.origin.span, node.span);
                assert_eq!(Some(join.result), a.effect(expr));
                seen.push(&source[operator_start..operator_end]);
            }
            Op::If { prefix, join, .. } => {
                assert_eq!(prefix.result, join.left);
                assert_eq!(join.origin.span, node.span);
                assert_eq!(Some(join.result), a.effect(expr));
                seen.push("if");
            }
            _ => {}
        }
    }
    assert_eq!(
        seen,
        ["pair", "==", "&&", "ordinary", "perform", "ordinary", "if"]
    );
    let [callback] = ir.callbacks.as_slice() else {
        panic!()
    };
    assert_eq!(
        &source[callback.span.clone()],
        "func b -> perform IO::write_byte b"
    );
    assert_eq!(&source[ir.params(callback.params)[0].span.clone()], "b");

    let a = analyze(
        "let main () = let _ = List::map (func n -> n) [1] in ()",
        Profile::List,
        Planning::Guarded,
    );
    let ir = Program::build(&a, &mut 100_000).unwrap();
    assert_eq!(ir.collections().len(), 1);
    let pinned = ir
        .nodes()
        .iter()
        .find_map(|node| match node.op {
            Op::Pinned(instance) => Some(instance),
            _ => None,
        })
        .unwrap();
    assert_eq!(a.pinned(pinned.binding).unwrap().kind, PinnedKind::ListMap);
}
mod algebraic;
mod linked;

#[test]
fn command_and_phrase_branch_before_the_selected_call() {
    use crate::{analysis::session::Session, parse_phrase};
    use specialize::phrase::{self, Kind};
    let f = "let f x = x + 1";
    let g = "let g x = x - 1";
    let expr = "if 1 == 1 then f 41 else g 43";
    let source = format!("{f} {g} let main () = let _ = {expr} in ()");
    let mut session = Session::<()>::default();
    let mut admit = |revision, text: &str| {
        let parsed = parse_phrase(text).unwrap();
        let mut work = 100000;
        let prepared = session
            .prepare(&parsed, revision, &mut work, |v, w| {
                phrase::plan(v, w, PLAN)
            })
            .unwrap();
        let (p, evaluation) = prepared.begin_evaluation();
        if evaluation.target().is_some() {
            evaluation.publish(()).unwrap();
        }
        p
    };
    let f = admit(1, f);
    let g = admit(2, g);
    let p = admit(3, expr);
    assert_eq!(p.operations()[3].kind, Kind::BranchFalse(7));
    assert_eq!(p.operations()[6].kind, Kind::Jump(9));
    let calls = p
        .calls()
        .iter()
        .map(|call| {
            let Kind::Call(r) = p.operations()[call.operation].kind else {
                panic!()
            };
            (r.original, call.tail)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        [
            (f.definition().unwrap().binding, false),
            (g.definition().unwrap().binding, false)
        ]
    );
    for planning in [Planning::Full, Planning::Guarded] {
        let analysis = analyze(&source, Profile::Plain, planning);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let sequence = plan.bodies[plan.entry]
            .actions
            .iter()
            .filter_map(|a| match a {
                Action::If(IfAction::Begin(..)) => Some("if"),
                Action::If(IfAction::Else(..)) => Some("else"),
                Action::If(IfAction::End(..)) => Some("end"),
                Action::Call { tail: false, .. } => Some("call"),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(sequence, ["if", "call", "else", "call", "end"]);
        emit_unlimited(&plan, EMIT).unwrap();
    }
}

#[test]
fn command_has_no_implicit_layout_for_selected_function_handles() {
    let source =
        "let f n = n + 1 let g n = n - 1 let main () = let _ = (if 1 == 1 then f else g) 41 in ()";
    for planning in [Planning::Full, Planning::Guarded] {
        let analysis = analyze(source, Profile::Plain, planning);
        let mut work = 1_000_000;
        assert!(matches!(
            command::core_wat(&analysis, &mut work, PLAN, EMIT),
            Err(LowerFailure::Specialization(
                specialize::Failure::Unsupported(_)
            ))
        ));
    }
}

#[test]
fn bytes_share_the_literal_pool_but_cannot_flow_to_text() {
    let source = r#"let id x = x
let main () =
    let (a, s) = (id b"\x00\xFF", id "λ") in
    if a == b"\x00\xff" then perform IO::write_string s else ()"#;
    let wat = compile(source, Profile::Byte).unwrap();
    assert!(wat.contains("call $bytes_equal"));
    for source in [
        r#"let main () = perform IO::write_string b"\xFF""#,
        r#"let main () = if b"x" == "x" then () else ()"#,
    ] {
        assert!(analyze_with_ordinary(
            source,
            1,
            Some(super::sites::OPERATIONS),
            &super::sites::declarations(),
            &mut 1_000_000,
            Planning::Guarded,
            Retention::Conservative,
        )
        .is_err());
    }
}

#[test]
fn range_helpers_respect_local_and_function_limits() {
    for (expression, slots) in [
        (r#"Bytes::get b"" 0"#, 3),
        (r#"String::rune_count """#, 3),
        (r#"Bytes::is_utf8 b"""#, 6),
    ] {
        let source = format!("let main () = let _ = {expression} in ()");
        let analysis = analyze(&source, Profile::Byte, Planning::Guarded);
        let mut work = 1_000_000;
        let program = Program::build(&analysis, &mut work).unwrap();
        let plan = Plan::build(&program, &mut work, PLAN).unwrap();
        let limits = EmitLimits {
            locals: slots,
            functions: plan.bodies.len() + 2,
            ..EMIT
        };
        let wat = emit_unlimited(&plan, limits).unwrap();
        assert!(wat.contains("(memory 1)"));
        assert!(!wat.contains("(import"));
        assert_eq!(
            emit_unlimited(
                &plan,
                EmitLimits {
                    locals: slots - 1,
                    ..limits
                }
            ),
            Err(EmitFailure::LocalLimit)
        );
        assert_eq!(
            emit_unlimited(
                &plan,
                EmitLimits {
                    functions: limits.functions - 1,
                    ..limits
                }
            ),
            Err(EmitFailure::FunctionLimit)
        );
    }
    let wat = compile(
        r#"let main () = let _ = Bytes::len (String::bytes "λ") in ()"#,
        Profile::Byte,
    )
    .unwrap();
    assert!(!wat.contains("(memory"));
    assert!(!wat.contains("(data"));
}
