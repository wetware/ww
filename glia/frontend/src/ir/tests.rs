use super::*;
use crate::analysis::{
    analyze_with_ordinary, analyze_with_pinned, analyze_with_planning, analyze_with_prelude,
    Analysis, Failure as CheckFailure, OperationDeclaration, OperationKind, Prelude, Retention,
};
use crate::faults::TRIAL;
use crate::ir::command::{self, Limits as EmitLimits, EmitFailure, Failure as LowerFailure};
use crate::ir::specialize::{self, Action, Limits as PlanLimits, Plan};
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
    [(PinnedKind::ListMap, "List::map"), (PinnedKind::ListFold, "List::fold")]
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
    let mut work = u32::MAX;
    let expected = command::core_wat(&analysis, &mut work, PLAN, EMIT).unwrap();
    let cost = u32::MAX - work;
    assert!(cost > 0);
    TRIAL.set(Some((0, 0)));
    let mut counted = cost;
    let baseline = command::core_wat(&analysis, &mut counted, PLAN, EMIT).unwrap();
    let requests = TRIAL.take().unwrap().0;
    assert_eq!(baseline, expected);
    assert_eq!(counted, 0);
    assert!(requests > 0, "{source}");
    for fail in 1..=requests {
        let mut work = cost;
        TRIAL.set(Some((0, fail)));
        let result = command::core_wat(&analysis, &mut work, PLAN, EMIT);
        let (attempts, _) = TRIAL.take().unwrap();
        assert_eq!(attempts, fail, "{source}");
        match result {
            Err(failure) if allocation_failure(&failure) => {}
            other => panic!("allocation {fail} did not fail: {other:?}"),
        }
        let mut retry = cost;
        assert_eq!(
            command::core_wat(&analysis, &mut retry, PLAN, EMIT).unwrap(),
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
    let kinds: Vec<_> = plan.bodies[1..]
        .iter()
        .map(|body| body.result)
        .collect();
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
    assert_eq!(plan.bodies[target].captures[0].kind, ValueKind::Scalar(Scalar::I32));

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

    let pipe_capture =
        "let main () = let k = 1 in let _ = 1 | (func x -> x + k) in ()";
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
    assert!(plan.temps.iter().any(|&kind| kind == ValueKind::OptionByte));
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
        assert_eq!(command::core_wat(&analysis, &mut work, PLAN, EMIT), Err(error));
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
}

#[test]
fn emitter_limits_determinism_and_malformed_plans_are_exact() {
    let source = "let inc x = x + 1 let main () = let v = inc 3 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let text = emit_unlimited(&plan, EMIT).unwrap();
    let actions = plan.init.len()
        + plan
            .bodies
            .iter()
            .map(|body| body.actions.len())
            .sum::<usize>();
    let exact = EmitLimits {
        functions: plan.bodies.len() + 1,
        locals: 1,
        operations: actions,
        scratch_bytes: 16,
        output_bytes: text.len(),
    };
    assert_eq!(emit_unlimited(&plan, exact).unwrap(), text);
    for (limits, error) in [
        (
            EmitLimits {
                functions: exact.functions - 1,
                ..exact
            },
            EmitFailure::FunctionLimit,
        ),
        (EmitLimits { locals: 0, ..exact }, EmitFailure::LocalLimit),
        (
            EmitLimits {
                operations: exact.operations - 1,
                ..exact
            },
            EmitFailure::OperationLimit,
        ),
        (
            EmitLimits {
                scratch_bytes: exact.scratch_bytes - 1,
                ..exact
            },
            EmitFailure::ScratchLimit,
        ),
        (
            EmitLimits {
                output_bytes: exact.output_bytes - 1,
                ..exact
            },
            EmitFailure::OutputLimit,
        ),
    ] {
        assert_eq!(
            emit_unlimited(&plan, limits),
            Err(error)
        );
    }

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

    let mut malformed = Plan::build(&program, &mut 1_000_000, PLAN).unwrap();
    let body_index = malformed
        .bodies
        .iter()
        .position(|body| body.actions.iter().any(|action| matches!(action, Action::Call { .. })))
        .unwrap();
    let action_index = malformed.bodies[body_index]
        .actions
        .iter()
        .position(|action| matches!(action, Action::Call { .. }))
        .unwrap();
    let saved = match &malformed.bodies[body_index].actions[action_index] {
        Action::Call { target, .. } => *target,
        _ => unreachable!(),
    };
    match &mut malformed.bodies[body_index].actions[action_index] {
        Action::Call { target, .. } => *target = usize::MAX,
        _ => unreachable!(),
    }
    assert!(matches!(
        command::emit(&malformed, &mut 1_000_000, EMIT),
        Err(EmitFailure::InvalidPlan { .. })
    ));
    match &mut malformed.bodies[body_index].actions[action_index] {
        Action::Call { target, .. } => *target = saved,
        _ => unreachable!(),
    }
    malformed.entry = usize::MAX;
    assert!(matches!(
        command::emit(&malformed, &mut 1_000_000, EMIT),
        Err(EmitFailure::InvalidPlan { .. })
    ));

    for (source, profile) in [
        (
            "let id x = x let main () = let _ = id 7 in ()",
            Profile::Plain,
        ),
        (
            "let main () = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 65)",
            Profile::Byte,
        ),
        (
            "let main () = let xs = List::map (func x -> x + 1) [1, 2] in \
                let s = List::fold (func acc x -> acc + x) 0 xs in \
                if s == 5 then perform IO::write_string \"ok\" else ()",
            Profile::List,
        ),
    ] {
        let mut first = None;
        for planner in [Planning::Full, Planning::Guarded] {
            for revision in [1, 1, 7] {
                let mut work = 10_000_000;
                let analysis = match profile {
                    Profile::Plain => analyze_with_planning(source, revision, &mut work, planner).unwrap(),
                    Profile::Byte => analyze_with_ordinary(
                        source,
                        revision,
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
                            revision,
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
                };
                let text = command::core_wat(&analysis, &mut work, PLAN, EMIT).unwrap();
                assert_eq!(first.get_or_insert_with(|| text.clone()), &text);
            }
        }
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
fn planner_limits_and_storage_report_exact_boundaries() {
    let source = "let inc x = x + 1 let main () = let v = inc 3 in ()";
    let analysis = analyze(source, Profile::Plain, Planning::Guarded);
    let mut work = 1_000_000;
    let program = Program::build(&analysis, &mut work).unwrap();
    let plan = Plan::build(&program, &mut work, PLAN).unwrap();
    let actions = plan.init.len()
        + plan
            .bodies
            .iter()
            .map(|body| body.actions.len())
            .sum::<usize>();
    let exact = SpecializationLimits {
        bodies: plan.bodies.len(),
        pending: plan.usage.peak_pending,
        operations: actions,
        calls: plan.usage.calls,
        bytes: plan.usage.requested,
    };
    assert!(Plan::build(&program, &mut 1_000_000, exact).is_ok());
    for (limits, expected) in [
        (
            SpecializationLimits {
                bodies: exact.bodies - 1,
                ..exact
            },
            specialize::Failure::BodyLimit,
        ),
        (
            SpecializationLimits {
                pending: exact.pending - 1,
                ..exact
            },
            specialize::Failure::PendingLimit,
        ),
        (
            SpecializationLimits {
                operations: exact.operations - 1,
                ..exact
            },
            specialize::Failure::OperationLimit,
        ),
        (
            SpecializationLimits {
                calls: exact.calls - 1,
                ..exact
            },
            specialize::Failure::CallLimit,
        ),
        (
            SpecializationLimits {
                bytes: exact.bytes - 1,
                ..exact
            },
            specialize::Failure::StorageLimit,
        ),
    ] {
        assert_eq!(Plan::build(&program, &mut 1_000_000, limits).err(), Some(expected));
    }
}
