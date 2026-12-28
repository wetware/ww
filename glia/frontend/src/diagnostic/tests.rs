use super::*;
use crate::{
    analysis::{analyze, analyze_with_prelude, Failure, Prelude},
    command::{
        EmitFailure as Emit, Failure as Lower, IrFailure as Ir, SpecializationFailure as Plan,
    },
    faults::TRIAL,
    DiagnosticKind,
};

fn site() -> Origin {
    Origin {
        source: 19,
        span: 13..27,
    }
}

#[test]
fn checking_preserves_revision_and_separates_limits_from_source_errors() {
    for (kind, class) in [
        (DiagnosticKind::Syntax, Class::SourceError),
        (DiagnosticKind::LiteralOutOfRange, Class::SourceError),
        (DiagnosticKind::SourceLimit, Class::Resource),
        (DiagnosticKind::TokenLimit, Class::Resource),
        (DiagnosticKind::AllocationFailure, Class::Resource),
    ] {
        let failure = Failure::Parse {
            revision: 19,
            diagnostic: Diagnostic {
                kind,
                span: site().span,
                line: 1,
                column: 14,
                expected: "operand",
                found: None,
            },
        };
        let observed = failure.observation();
        assert_eq!(observed.stage, Stage::Parse);
        assert_eq!(observed.class, class);
        assert_eq!(observed.primary, Some(site()));
        assert!(matches!(observed.detail, Detail::Parse(d) if d.found.is_none()));
    }
    let failure = analyze_with_prelude(
        "let main () = ()",
        1,
        Prelude {
            source: "operation bad :",
            revision: 91,
                    contracts: &[],
        },
        &mut 4096,
    )
    .err()
    .unwrap();
    let observed = failure.observation();
    assert_eq!(observed.stage, Stage::Parse);
    assert_eq!(observed.primary.unwrap().source, 91);

    let failure = analyze("let main () = ()", 1, &mut 0).err().unwrap();
    let observed = failure.observation();
    assert_eq!(observed.class, Class::Resource);
    assert_eq!(observed.stage, Stage::Check);
    assert_eq!(observed.primary, None);
    assert_eq!(observed.detail, Detail::Resource(&Error::WorkLimit));
    assert_eq!(
        Failure::InvalidHandle.observation().class,
        Class::InvalidHandle
    );
    for failure in [
        Failure::Entry(site()),
        Failure::DuplicateOperation(site()),
        Failure::InfiniteType(site()),
    ] {
        let observed = failure.observation();
        assert_eq!(observed.class, Class::SourceError);
        assert_eq!(observed.primary, Some(site()));
    }
}

#[test]
fn same_site_does_not_conflate_unsupported_and_inconsistent_failures() {
    let source = Failure::Unsupported(site());
    let ir = Lower::Ir(Ir::Unsupported(site()));
    let stale = Lower::Ir(Ir::InconsistentAnalysis(site()));
    let special = Lower::Specialization(Plan::Unsupported(site()));
    TRIAL.set(Some((0, 1)));
    let observations = [
        source.observation(),
        ir.observation(),
        stale.observation(),
        special.observation(),
    ];
    assert_eq!(TRIAL.take().unwrap().0, 0);
    for (o, (stage, class)) in observations.into_iter().zip([
        (Stage::Check, Class::Unsupported),
        (Stage::Ir, Class::Unsupported),
        (Stage::Ir, Class::InconsistentAnalysis),
        (Stage::Specialization, Class::Unsupported),
    ]) {
        assert_eq!((o.stage, o.class, o.primary), (stage, class, Some(site())));
    }
    let plan = Lower::Specialization(Plan::InconsistentAnalysis);
    let observed = plan.observation();
    assert_eq!(observed.class, Class::InconsistentAnalysis);
    assert_eq!(observed.primary, None);
    let malformed = Lower::Emission(Emit::InvalidPlan { action: 37 });
    let observed = malformed.observation();
    assert_eq!(observed.class, Class::InvalidPlan);
    assert_eq!(observed.primary, None);
    assert_eq!(
        observed.detail,
        Detail::Emission(&Emit::InvalidPlan { action: 37 })
    );
}

#[test]
fn lowering_limits_keep_their_stage_and_exact_cause() {
    for failure in [
        Lower::Ir(Ir::WorkLimit),
        Lower::Ir(Ir::Allocation),
        Lower::Specialization(Plan::StorageLimit),
        Lower::Specialization(Plan::BodyLimit),
        Lower::Specialization(Plan::PendingLimit),
        Lower::Specialization(Plan::OperationLimit),
        Lower::Specialization(Plan::CallLimit),
        Lower::Specialization(Plan::WorkLimit),
        Lower::Specialization(Plan::Allocation),
        Lower::Emission(Emit::LocalLimit),
        Lower::Emission(Emit::FunctionLimit),
        Lower::Emission(Emit::OperationLimit),
        Lower::Emission(Emit::WorkLimit),
        Lower::Emission(Emit::OutputLimit),
        Lower::Emission(Emit::ScratchLimit),
        Lower::Emission(Emit::Allocation),
    ] {
        let o = failure.observation();
        assert_eq!(o.primary, None);
        assert_eq!(o.class, Class::Resource);
        assert_eq!(
            (o.stage, o.detail),
            match &failure {
                Lower::Ir(e) => (Stage::Ir, Detail::Ir(e)),
                Lower::Specialization(e) => (Stage::Specialization, Detail::Specialization(e)),
                Lower::Emission(e) => (Stage::Emission, Detail::Emission(e)),
            }
        );
    }
}

#[test]
fn even_an_oversized_public_proof_exposes_only_a_borrowed_prefix() {
    let source = "let main () !pure = perform send ()";
    let failure = analyze_with_prelude(
        source,
        1,
        Prelude {
            source: "operation send : unit -> unit !{fail(WriteError)}",
            revision: 9,
                    contracts: &[],
        },
        &mut 4096,
    )
    .err()
    .unwrap();
    let Failure::Conflict(mut proof) = failure else {
        panic!("expected effect conflict")
    };
    assert!(!proof.truncated);
    // The checker already caps its proofs. A consumer can extend the public Vec.
    proof
        .absence
        .resize(MAX_EVIDENCE + 1, proof.absence[0].clone());
    TRIAL.set(Some((0, 1)));
    let view = proof.evidence();
    assert_eq!(TRIAL.take().unwrap().0, 0);
    assert!(view.truncated);
    assert!(std::ptr::eq(view.steps, &proof.absence[..MAX_EVIDENCE]));
    assert!(std::ptr::eq(view.pin.unwrap(), proof.pin().unwrap()));
    assert_eq!(view.label.name(), "fail");
    assert_eq!(view.label.argument(), Some("WriteError"));
    assert_eq!(&source[view.required.span.clone()], "perform send ()");
}
