//! Convert a borrowed observation into bounded, presentation-owned fields.
use crate::source::{prepare_span, ScanBudget, SpanPrepared};
use crate::{Limits, Report, Source};
use glia_frontend::{
    command::{EmitFailure, IrFailure, SpecializationFailure},
    diagnostic::{Class, Detail, Effect, Observation, Stage},
    types::{Constructor, Derivation, Error, InstanceId, Pin, Reason, ReplayEvidence, Step},
    DiagnosticKind,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Missing {
    SourceSite,
    Stage,
    PriorUse,
    LookupNamespace,
    ConflictingDeclaration,
    ArgumentType,
    ComponentTypes,
    RefinementHistory,
    TokenExcerpt,
    PinReplay,
    StepReplay,
    StepPinReplay,
    ProofSteps,
}

impl Missing {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::SourceSite => "source_site",
            Self::Stage => "stage",
            Self::PriorUse => "prior_use",
            Self::LookupNamespace => "lookup_namespace",
            Self::ConflictingDeclaration => "conflicting_declaration",
            Self::ArgumentType => "argument_type",
            Self::ComponentTypes => "component_types",
            Self::RefinementHistory => "refinement_history",
            Self::TokenExcerpt => "token_excerpt",
            Self::PinReplay => "pin_replay",
            Self::StepReplay => "step_replay",
            Self::StepPinReplay => "step_pin_replay",
            Self::ProofSteps => "proof_steps",
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::SourceSite => "source location unavailable",
            Self::Stage => "failing stage unavailable",
            Self::PriorUse => "prior-use location unavailable",
            Self::LookupNamespace => "lookup namespace unavailable",
            Self::ConflictingDeclaration => "conflicting declaration unavailable",
            Self::ArgumentType => "argument type unavailable",
            Self::ComponentTypes => "component types unavailable",
            Self::RefinementHistory => "prior refinement history unavailable",
            Self::TokenExcerpt => "offending token text unavailable",
            Self::PinReplay => "selected pin replay evidence unavailable",
            Self::StepReplay => "proof step replay evidence unavailable",
            Self::StepPinReplay => "proof step pin replay evidence unavailable",
            Self::ProofSteps => "proof truncated; additional proof steps unavailable",
        }
    }
}

pub(crate) struct Prepared {
    pub(crate) code: &'static str,
    pub(crate) class: &'static str,
    pub(crate) stage: Option<&'static str>,
    pub(crate) message: String,
    pub(crate) explanation: Option<String>,
    pub(crate) action: Option<String>,
    pub(crate) primary: Option<SpanPrepared>,
    pub(crate) expected: Option<&'static str>,
    pub(crate) actual: Option<&'static str>,
    pub(crate) parse: Option<ParsePrepared>,
    pub(crate) effect: Option<EffectPrepared>,
    pub(crate) invalid_plan_action: Option<usize>,
    pub(crate) unavailable: Vec<Missing>,
}

impl Prepared {
    fn missing(&mut self, missing: Missing) {
        if !self.unavailable.contains(&missing) {
            self.unavailable.push(missing);
        }
    }
}

pub(crate) struct ParsePrepared {
    pub(crate) kind: &'static str,
    pub(crate) expected: &'static str,
    pub(crate) found: Option<String>,
}

pub(crate) struct EffectPrepared {
    pub(crate) label_name: String,
    pub(crate) label_argument: Option<String>,
    pub(crate) required_operation: SpanPrepared,
    pub(crate) pin: Option<PinPrepared>,
    pub(crate) steps: Vec<StepPrepared>,
    pub(crate) proof_truncated: bool,
}

pub(crate) struct PinPrepared {
    pub(crate) span: SpanPrepared,
    pub(crate) multiple: bool,
    pub(crate) replay: Option<ReplayPrepared>,
}

pub(crate) struct StepPrepared {
    pub(crate) index: usize,
    pub(crate) reason: &'static str,
    pub(crate) derived: bool,
    pub(crate) span: SpanPrepared,
    pub(crate) pin: Option<PinPrepared>,
    pub(crate) replay: Option<ReplayPrepared>,
}

pub(crate) struct ReplayPrepared {
    pub(crate) instance: usize,
    pub(crate) original: SpanPrepared,
    pub(crate) usage: SpanPrepared,
    pub(crate) binding_origin: SpanPrepared,
    pub(crate) declaration_origin: SpanPrepared,
    pub(crate) derivation: Option<DerivationPrepared>,
}

pub(crate) struct DerivationPrepared {
    pub(crate) instance: usize,
    pub(crate) inclusion: u8,
    pub(crate) premises: u16,
}

#[derive(Default)]
struct Instances(Vec<InstanceId>);

impl Instances {
    fn ordinal(&mut self, id: InstanceId) -> usize {
        if let Some(index) = self.0.iter().position(|&known| known == id) {
            return index + 1;
        }
        self.0.push(id);
        self.0.len()
    }
}

pub(crate) fn prepare(report: &Report<'_>, sources: &[Source<'_>], limits: &Limits) -> Prepared {
    let mut scan = ScanBudget::new(limits.max_scan_bytes);
    let mut instances = Instances::default();
    match report {
        Report::Interrupted { stage, primary } => {
            let primary = primary
                .clone()
                .map(|origin| prepare_span(origin, None, sources, limits, &mut scan));
            let mut prepared = Prepared {
                code: "interrupted",
                class: "interrupted",
                stage: stage.map(stage_name),
                message: "operation interrupted".into(),
                explanation: Some(
                    "The operation was interrupted before completion; no acceptance or rejection was recorded."
                        .into(),
                ),
                action: Some("Retry the operation when ready.".into()),
                primary,
                expected: None,
                actual: None,
                parse: None,
                effect: None,
                invalid_plan_action: None,
                unavailable: Vec::new(),
            };
            if stage.is_none() {
                prepared.missing(Missing::Stage);
            }
            if prepared.primary.is_none() {
                prepared.missing(Missing::SourceSite);
            }
            prepared
        }
        Report::Compiler(observation) => {
            prepare_observation(observation, sources, limits, &mut scan, &mut instances)
        }
    }
}

fn prepare_observation(
    observation: &Observation<'_>,
    sources: &[Source<'_>],
    limits: &Limits,
    scan: &mut ScanBudget,
    instances: &mut Instances,
) -> Prepared {
    let stored = match &observation.detail {
        Detail::Parse(diagnostic) => Some((diagnostic.line, diagnostic.column)),
        _ => None,
    };
    let primary = observation
        .primary
        .clone()
        .map(|origin| prepare_span(origin, stored, sources, limits, scan));

    let mut prepared = Prepared {
        code: "internal",
        class: class_name(observation.class),
        stage: Some(stage_name(observation.stage)),
        message: String::new(),
        explanation: None,
        action: None,
        primary,
        expected: None,
        actual: None,
        parse: None,
        effect: None,
        invalid_plan_action: None,
        unavailable: Vec::new(),
    };

    match &observation.detail {
        Detail::Parse(diagnostic) => prepare_parse(&mut prepared, diagnostic),
        Detail::Entry => {
            prepared.code = "check.entry";
            prepared.message = "invalid entry point".into();
        }
        Detail::DuplicateOperation => {
            prepared.code = "check.duplicate_operation";
            prepared.message = "duplicate operation declaration".into();
            prepared.missing(Missing::ConflictingDeclaration);
        }
        Detail::Unresolved => {
            prepared.code = "check.unresolved";
            prepared.message = "unbound name".into();
            prepared.missing(Missing::LookupNamespace);
        }
        Detail::NotCallable { actual } => {
            prepared.code = "check.not_callable";
            prepared.expected = Some("function");
            prepared.actual = Some(constructor(*actual));
            prepared.message = format!("expected function, found {}", constructor(*actual));
            prepared.missing(Missing::ArgumentType);
            prepared.missing(Missing::RefinementHistory);
            if matches!(actual, Constructor::Option | Constructor::Pair) {
                prepared.missing(Missing::ComponentTypes);
            }
        }
        Detail::Unsupported => {
            prepared.code = "check.unsupported";
            prepared.message = "unsupported language construct".into();
        }
        Detail::Mismatch { expected, actual } => {
            prepared.code = "check.mismatch";
            prepared.expected = Some(constructor(*expected));
            prepared.actual = Some(constructor(*actual));
            prepared.message = format!(
                "expected {}, found {}",
                constructor(*expected),
                constructor(*actual)
            );
            prepared.missing(Missing::PriorUse);
        }
        Detail::InfiniteType => {
            prepared.code = "check.infinite_type";
            prepared.message = "infinite type".into();
        }
        Detail::Conflict(effect) => {
            prepared.code = "check.effect_conflict";
            let label = format!(
                "{}{}",
                effect.label.name(),
                effect
                    .label
                    .argument()
                    .map(|argument| format!("({argument})"))
                    .unwrap_or_default()
            );
            prepared.message = format!("effect {label} conflict");
            let (effect, missing) = prepare_effect(effect, sources, limits, scan, instances);
            prepared.effect = Some(effect);
            for item in missing {
                prepared.missing(item);
            }
        }
        Detail::Resource(error) => prepare_resource(&mut prepared, error),
        Detail::InvalidHandle => {
            prepared.code = "check.invalid_handle";
            prepared.message = "invalid checker handle".into();
        }
        Detail::Ir(failure) => prepare_ir(&mut prepared, failure),
        Detail::Specialization(failure) => prepare_specialization(&mut prepared, failure),
        Detail::Emission(failure) => prepare_emission(&mut prepared, failure),
    }
    apply_guidance(&mut prepared, &observation.detail);

    if prepared.primary.is_none() {
        prepared.missing(Missing::SourceSite);
    }
    prepared
}

fn prepare_parse(prepared: &mut Prepared, diagnostic: &glia_frontend::Diagnostic) {
    use DiagnosticKind::*;
    let (code, kind) = match diagnostic.kind {
        Syntax => ("parse.syntax", "syntax"),
        LiteralOutOfRange => ("parse.literal_out_of_range", "literal_out_of_range"),
        SourceLimit => ("parse.source_limit", "source_limit"),
        TokenLimit => ("parse.token_limit", "token_limit"),
        AllocationFailure => ("parse.allocation_failure", "allocation_failure"),
    };
    prepared.code = code;
    prepared.parse = Some(ParsePrepared {
        kind,
        expected: diagnostic.expected,
        found: diagnostic.found.clone(),
    });
    prepared.message = match diagnostic.kind {
        Syntax => match &diagnostic.found {
            Some(found) => format!("expected {}, found {found:?}", diagnostic.expected),
            None => format!(
                "expected {}, found token text unavailable",
                diagnostic.expected
            ),
        },
        LiteralOutOfRange => match &diagnostic.found {
            Some(found) => format!(
                "literal out of range: expected {}, found {found:?}",
                diagnostic.expected
            ),
            None => format!(
                "literal out of range: expected {}, found token text unavailable",
                diagnostic.expected
            ),
        },
        SourceLimit => "source size limit reached".into(),
        TokenLimit => "token limit reached".into(),
        AllocationFailure => "could not reserve memory for syntax storage".into(),
    };
    if matches!(diagnostic.kind, Syntax | LiteralOutOfRange) && diagnostic.found.is_none() {
        prepared.missing(Missing::TokenExcerpt);
    }
}

fn prepare_resource(prepared: &mut Prepared, error: &Error) {
    let (code, message) = match error {
        Error::Conflict(proof) => (
            "check.resource.effect_conflict",
            format!("effect {} conflict", proof.label.name()),
        ),
        Error::RowLimit => (
            "check.resource.row_limit",
            "effect row limit reached".into(),
        ),
        Error::EqualityLimit => (
            "check.resource.equality_limit",
            "effect equality limit reached".into(),
        ),
        Error::LabelLimit => (
            "check.resource.label_limit",
            "effect label limit reached".into(),
        ),
        Error::LabelSizeLimit => (
            "check.resource.label_size_limit",
            "effect label too long".into(),
        ),
        Error::Mismatch { expected, actual } => {
            prepared.expected = Some(constructor(*expected));
            prepared.actual = Some(constructor(*actual));
            (
                "check.resource.mismatch",
                format!(
                    "expected {}, found {}",
                    constructor(*expected),
                    constructor(*actual)
                ),
            )
        }
        Error::InfiniteType => ("check.resource.infinite_type", "infinite type".into()),
        Error::NodeLimit => (
            "check.resource.node_limit",
            "type node limit reached".into(),
        ),
        Error::SchemeLimit => (
            "check.resource.scheme_limit",
            "type scheme limit reached".into(),
        ),
        Error::WorkLimit => (
            "check.resource.work_limit",
            "checking work limit reached".into(),
        ),
        Error::Allocation => (
            "check.resource.allocation",
            "could not reserve memory".into(),
        ),
        Error::IdentityLimit => (
            "check.resource.identity_limit",
            "identity limit reached".into(),
        ),
        Error::InvalidHandle => (
            "check.resource.invalid_handle",
            "invalid checker handle".into(),
        ),
    };
    prepared.code = code;
    prepared.message = message;
}

fn prepare_ir(prepared: &mut Prepared, failure: &IrFailure) {
    let (code, message) = match failure {
        IrFailure::Unsupported(_) => ("ir.unsupported", "unsupported in checked IR"),
        IrFailure::InconsistentAnalysis(_) => {
            ("ir.inconsistent_analysis", "inconsistent checked analysis")
        }
        IrFailure::WorkLimit => ("ir.work_limit", "IR work limit reached"),
        IrFailure::Allocation => (
            "ir.allocation",
            "could not reserve memory during checked IR construction",
        ),
    };
    prepared.code = code;
    prepared.message = message.into();
}

fn prepare_specialization(prepared: &mut Prepared, failure: &SpecializationFailure) {
    let (code, message) = match failure {
        SpecializationFailure::Unsupported(_) => (
            "specialization.unsupported",
            "unsupported in specialization",
        ),
        SpecializationFailure::InconsistentAnalysis => (
            "specialization.inconsistent_analysis",
            "inconsistent specialization analysis",
        ),
        SpecializationFailure::WorkLimit => (
            "specialization.work_limit",
            "specialization work limit reached",
        ),
        SpecializationFailure::StorageLimit => (
            "specialization.storage_limit",
            "specialization storage limit reached",
        ),
        SpecializationFailure::BodyLimit => (
            "specialization.body_limit",
            "specialization body limit reached",
        ),
        SpecializationFailure::PendingLimit => (
            "specialization.pending_limit",
            "specialization pending limit reached",
        ),
        SpecializationFailure::OperationLimit => (
            "specialization.operation_limit",
            "specialization operation limit reached",
        ),
        SpecializationFailure::CallLimit => (
            "specialization.call_limit",
            "specialization call limit reached",
        ),
        SpecializationFailure::Allocation => (
            "specialization.allocation",
            "could not reserve memory during specialization",
        ),
    };
    prepared.code = code;
    prepared.message = message.into();
}

fn prepare_emission(prepared: &mut Prepared, failure: &EmitFailure) {
    let (code, message) = match failure {
        EmitFailure::InvalidPlan { action } => {
            prepared.invalid_plan_action = Some(*action);
            (
                "emission.invalid_plan",
                format!("invalid emission plan at action {action}"),
            )
        }
        EmitFailure::WorkLimit => ("emission.work_limit", "emission work limit reached".into()),
        EmitFailure::FunctionLimit => (
            "emission.function_limit",
            "emission function limit reached".into(),
        ),
        EmitFailure::LocalLimit => (
            "emission.local_limit",
            "emission local limit reached".into(),
        ),
        EmitFailure::OperationLimit => (
            "emission.operation_limit",
            "emission operation limit reached".into(),
        ),
        EmitFailure::ScratchLimit => (
            "emission.scratch_limit",
            "emission scratch limit reached".into(),
        ),
        EmitFailure::OutputLimit => (
            "emission.output_limit",
            "emission output limit reached".into(),
        ),
        EmitFailure::Allocation => (
            "emission.allocation",
            "could not reserve memory during emission".into(),
        ),
    };
    prepared.code = code;
    prepared.message = message;
}

fn prepare_effect(
    effect: &Effect<'_>,
    sources: &[Source<'_>],
    limits: &Limits,
    scan: &mut ScanBudget,
    instances: &mut Instances,
) -> (EffectPrepared, Vec<Missing>) {
    let mut missing = Vec::new();
    let required_operation = prepare_span(effect.required.clone(), None, sources, limits, scan);
    let pin = effect.pin.map(|pin| {
        let (prepared, absent) = prepare_pin(pin, sources, limits, scan, instances);
        if absent {
            missing.push(Missing::PinReplay);
        }
        prepared
    });
    let mut steps = Vec::with_capacity(effect.steps.len());
    for (index, step) in effect.steps.iter().enumerate() {
        let step_prepared =
            prepare_step(index, step, sources, limits, scan, instances, &mut missing);
        steps.push(step_prepared);
    }
    if effect.truncated {
        missing.push(Missing::ProofSteps);
    }
    let prepared = EffectPrepared {
        label_name: effect.label.name().to_owned(),
        label_argument: effect.label.argument().map(str::to_owned),
        required_operation,
        pin,
        steps,
        proof_truncated: effect.truncated,
    };
    (prepared, missing)
}

fn prepare_step(
    index: usize,
    step: &Step,
    sources: &[Source<'_>],
    limits: &Limits,
    scan: &mut ScanBudget,
    instances: &mut Instances,
    missing: &mut Vec<Missing>,
) -> StepPrepared {
    let span = prepare_span(step.origin.clone(), None, sources, limits, scan);
    let pin = step.pin.as_ref().map(|pin| {
        let (prepared, absent) = prepare_pin(pin, sources, limits, scan, instances);
        if absent {
            missing.push(Missing::StepPinReplay);
        }
        prepared
    });
    let replay = step
        .replay
        .as_ref()
        .map(|replay| prepare_replay(replay, sources, limits, scan, instances));
    if replay.is_none() {
        missing.push(Missing::StepReplay);
    }
    StepPrepared {
        index,
        reason: reason_name(step.reason),
        derived: step.derived,
        span,
        pin,
        replay,
    }
}

fn prepare_pin(
    pin: &Pin,
    sources: &[Source<'_>],
    limits: &Limits,
    scan: &mut ScanBudget,
    instances: &mut Instances,
) -> (PinPrepared, bool) {
    let span = prepare_span(pin.origin.clone(), None, sources, limits, scan);
    let replay = pin
        .replay
        .as_ref()
        .map(|replay| prepare_replay(replay, sources, limits, scan, instances));
    let absent = replay.is_none();
    (
        PinPrepared {
            span,
            multiple: pin.multiple,
            replay,
        },
        absent,
    )
}

fn prepare_replay(
    replay: &ReplayEvidence,
    sources: &[Source<'_>],
    limits: &Limits,
    scan: &mut ScanBudget,
    instances: &mut Instances,
) -> ReplayPrepared {
    ReplayPrepared {
        instance: instances.ordinal(replay.instance),
        original: prepare_span(replay.original.clone(), None, sources, limits, scan),
        usage: prepare_span(replay.usage.clone(), None, sources, limits, scan),
        binding_origin: prepare_span(replay.binding_origin.clone(), None, sources, limits, scan),
        declaration_origin: prepare_span(
            replay.declaration_origin.clone(),
            None,
            sources,
            limits,
            scan,
        ),
        derivation: replay
            .derivation
            .map(|derivation| prepare_derivation(derivation, instances)),
    }
}

fn prepare_derivation(derivation: Derivation, instances: &mut Instances) -> DerivationPrepared {
    DerivationPrepared {
        instance: instances.ordinal(derivation.instance),
        inclusion: derivation.inclusion,
        premises: derivation.premises,
    }
}

fn apply_guidance(prepared: &mut Prepared, detail: &Detail<'_>) {
    let (explanation, action) = match detail {
        Detail::Parse(diagnostic) => parse_guidance(diagnostic),
        Detail::Entry => (
            "The command needs a valid entry point.".into(),
            "Define `let main () = ...` with a `unit` result.".into(),
        ),
        Detail::DuplicateOperation => (
            "This operation name is declared more than once.".into(),
            "Keep one declaration for each operation name.".into(),
        ),
        Detail::Unresolved => (
            "The checker found no visible binding for this name.".into(),
            "Define the name before this use or check its spelling.".into(),
        ),
        Detail::NotCallable { actual } => (
            format!(
                "The value at this stage has type `{}`, which is not a function.",
                constructor(*actual)
            ),
            "Check the argument count, or replace the callee with a function.".into(),
        ),
        Detail::Unsupported => (
            "This source form is outside the supported checking profile.".into(),
            "Use a supported language form; no type or effect rejection was recorded.".into(),
        ),
        Detail::Mismatch { expected, actual } => (
            format!(
                "This expression produces `{}`, but its context requires `{}`.",
                constructor(*actual),
                constructor(*expected)
            ),
            expected_action(*expected).into(),
        ),
        Detail::InfiniteType => (
            "This use would make the type refer to itself.".into(),
            "Change how this value is applied or shared so its type stays finite.".into(),
        ),
        Detail::Conflict(_) => {
            let effect = prepared.effect.as_ref().expect("conflict effect prepared");
            let label = match &effect.label_argument {
                Some(argument) => format!("{}({argument})", effect.label_name),
                None => effect.label_name.clone(),
            };
            if effect.pin.is_some() {
                (
                    format!(
                        "The operation produces effect `{label}`, but the selected `!pure` restriction forbids it."
                    ),
                    "Remove the conflicting effectful use, or remove `!pure` if that effect is intended."
                        .into(),
                )
            } else {
                (
                    format!(
                        "The operation produces effect `{label}`, which conflicts with the recorded effect constraints."
                    ),
                    "Check which effectful operation reaches this use, or adjust the effect constraints."
                        .into(),
                )
            }
        }
        Detail::Resource(error) => resource_guidance(error),
        Detail::InvalidHandle => (
            "The checker received an invalid internal handle.".into(),
            "Retry with a fresh analysis session; this is a compiler failure.".into(),
        ),
        Detail::Ir(failure) => ir_guidance(failure),
        Detail::Specialization(failure) => specialization_guidance(failure),
        Detail::Emission(failure) => emission_guidance(failure),
    };
    prepared.explanation = Some(explanation);
    prepared.action = Some(action);
}

fn parse_guidance(diagnostic: &glia_frontend::Diagnostic) -> (String, String) {
    use DiagnosticKind::*;
    match diagnostic.kind {
        Syntax => {
            let explanation = match &diagnostic.found {
                Some(_) => format!(
                    "The source does not match the grammar here; the parser expected {}.",
                    diagnostic.expected
                ),
                None => format!(
                    "The parser expected {} here but retained no token text.",
                    diagnostic.expected
                ),
            };
            let action = match &diagnostic.found {
                Some(_) => format!(
                    "Add or correct the syntax near this location so the parser accepts {}.",
                    diagnostic.expected
                ),
                None => "Check for a missing or incomplete token near this location.".into(),
            };
            (explanation, action)
        }
        LiteralOutOfRange => (
            "The integer literal is outside the accepted `i32` range.".into(),
            "Use a signed 32-bit integer literal within the accepted range.".into(),
        ),
        SourceLimit => (
            "The parser stopped because the source exceeds the configured size limit.".into(),
            "Reduce the input size and retry.".into(),
        ),
        TokenLimit => (
            "The parser stopped because the token count exceeds the configured limit.".into(),
            "Reduce the source complexity and retry.".into(),
        ),
        AllocationFailure => (
            "The parser could not reserve memory for syntax storage.".into(),
            "Retry with more available memory or a smaller input.".into(),
        ),
    }
}

fn expected_action(expected: Constructor) -> &'static str {
    match expected {
        Constructor::Unit => "Use an expression with type `unit`, such as `()`.",
        Constructor::I32 => "Use an expression with type `i32`.",
        Constructor::Bool => "Use an expression with type `bool`, such as `true` or `false`.",
        Constructor::Byte => "Use an expression with type `byte`.",
        Constructor::String => "Use an expression with type `string`.",
        Constructor::Option => "Use an `option` expression.",
        Constructor::Pair => "Use a pair expression `(left, right)`.",
        Constructor::Function => "Use a function, or apply a function to the required arguments.",
    }
}

fn resource_guidance(error: &Error) -> (String, String) {
    match error {
        Error::Mismatch { expected, actual } => (
            format!(
                "This expression produces `{}`, but its context requires `{}`.",
                constructor(*actual),
                constructor(*expected)
            ),
            expected_action(*expected).into(),
        ),
        Error::InfiniteType => (
            "This use would make the type refer to itself.".into(),
            "Change how this value is applied or shared so its type stays finite.".into(),
        ),
        Error::Allocation => (
            "The checker could not reserve memory while checking this program.".into(),
            "Retry with more available memory or a smaller program.".into(),
        ),
        Error::InvalidHandle => (
            "The checker received an invalid internal handle.".into(),
            "Retry with a fresh analysis session; this is a compiler failure.".into(),
        ),
        _ => (
            "The checker stopped at a resource limit, so this run gives no language verdict."
                .into(),
            "Reduce checking demand, then retry.".into(),
        ),
    }
}

fn ir_guidance(failure: &IrFailure) -> (String, String) {
    match failure {
        IrFailure::Unsupported(_) => (
            "The source passed checking, but this checked IR form is not supported.".into(),
            "Use a form supported by command lowering.".into(),
        ),
        IrFailure::InconsistentAnalysis(_) => (
            "The compiler found stale or missing analysis facts during checked IR construction."
                .into(),
            "Retry from fresh source analysis; this is not a language rejection.".into(),
        ),
        IrFailure::WorkLimit | IrFailure::Allocation => (
            "The source passed checking, but checked IR construction stopped at a resource limit."
                .into(),
            "Reduce command demand or retry with more available budget.".into(),
        ),
    }
}

fn specialization_guidance(failure: &SpecializationFailure) -> (String, String) {
    match failure {
        SpecializationFailure::Unsupported(_) => (
            "The source passed checking, but specialization does not support this form.".into(),
            "Use a form supported by command lowering.".into(),
        ),
        SpecializationFailure::InconsistentAnalysis => (
            "The compiler found stale or missing analysis facts during specialization.".into(),
            "Retry from fresh source analysis; this is not a language rejection.".into(),
        ),
        _ => (
            "The source passed checking, but specialization stopped at a resource limit.".into(),
            "Reduce command demand or retry with more available budget.".into(),
        ),
    }
}

fn emission_guidance(failure: &EmitFailure) -> (String, String) {
    match failure {
        EmitFailure::InvalidPlan { action } => (
            "The compiler rejected its own emission plan; this is an internal failure, not a source error."
                .into(),
            format!("Retry from a fresh compilation; if it repeats, report action {action}."),
        ),
        _ => (
            "The source passed checking, but emission stopped at a resource limit.".into(),
            "Reduce command demand or retry with more available budget.".into(),
        ),
    }
}

fn constructor(constructor: Constructor) -> &'static str {
    match constructor {
        Constructor::Unit => "unit",
        Constructor::I32 => "i32",
        Constructor::Bool => "bool",
        Constructor::Byte => "byte",
        Constructor::String => "string",
        Constructor::Option => "option",
        Constructor::Pair => "pair",
        Constructor::Function => "function",
    }
}

fn reason_name(reason: Reason) -> &'static str {
    match reason {
        Reason::Fixed => "fixed",
        Reason::Equality => "equality",
        Reason::AbsentResult => "absent_result",
        Reason::BothAbsent => "both_absent",
    }
}

fn class_name(class: Class) -> &'static str {
    match class {
        Class::SourceError => "source_rejected",
        Class::Unsupported => "unsupported",
        Class::Resource => "resource_limit",
        Class::InvalidHandle => "invalid_handle",
        Class::InconsistentAnalysis => "inconsistent_analysis",
        Class::InvalidPlan => "invalid_plan",
    }
}

fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Parse => "parse",
        Stage::Check => "check",
        Stage::Ir => "ir",
        Stage::Specialization => "specialization",
        Stage::Emission => "emission",
    }
}
