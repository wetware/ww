//! Owned compiler plan plus shell-resolved binding handles. The frontend
//! planner decides operations, order, destinations and call metadata; this
//! module only retains identity evidence for persistent storage.

use super::{charge, modules, types, Failure, Handle, Store, MAX_RECORDS};
use glia_frontend::analysis::session::Checked;
use glia_frontend::phrase::descriptors::{self, Translation};
use glia_frontend::phrase::{self, Call, Declaration, Kind, Limits, Member, Plan, Reference};
use glia_frontend::types::{BindingId, Error, Origin};
use glia_frontend::Comparison;
use std::ops::Range;

// Keep the existing shell record limit in force across every retained plan
// vector. The planner also rejects an already oversized single request.
const LIMITS: Limits = Limits {
    bodies: MAX_RECORDS,
    pending: MAX_RECORDS * 2,
    operations: MAX_RECORDS,
    calls: MAX_RECORDS,
    bytes: 8 << 20,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Resolved {
    None,
    /// The current function frame's formal parameter.
    Formal,
    /// A member of this plan's recursive group; no external owner edge.
    Current(usize),
    /// A previously published revision, including an alias handle.
    Prior(Handle),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BodyRange {
    pub operations: Range<usize>,
    pub calls: Range<usize>,
    pub parameter: BindingId,
}

pub(super) struct Signatures {
    single: Option<String>,
    members: Vec<Option<String>>,
}

impl Signatures {
    pub(super) fn retained_bytes(&self) -> usize {
        self.single
            .as_ref()
            .map_or(0, |display| display.capacity())
            .saturating_add(
                self.members
                    .capacity()
                    .saturating_mul(size_of::<Option<String>>()),
            )
            .saturating_add(
                self.members
                    .iter()
                    .flatten()
                    .map(|display| display.capacity())
                    .sum::<usize>(),
            )
    }

    pub(super) fn get(&self, member: usize) -> Option<&str> {
        if self.members.is_empty() {
            (member == 0).then_some(self.single.as_deref()).flatten()
        } else {
            self.members.get(member).and_then(Option::as_deref)
        }
    }
}

pub(super) struct Admitted {
    pub plan: Plan,
    pub descriptors: Translation,
    pub signatures: Signatures,
    pub refs: Vec<Resolved>,
    pub records: usize,
    pub retained: usize,
}

pub(super) struct PlanAdmission {
    pub admitted: Admitted,
    pub modules: modules::ModuleAdmission,
    pub next_descriptors: descriptors::Registry,
    pub next_types: types::TypeRegistry,
}

fn map_rejection<V>(view: &Checked<'_, V>, error: phrase::Rejection) -> Failure {
    match error {
        phrase::Rejection::Submission(error) => map_failure(error),
        phrase::Rejection::UnsupportedProducer { .. } => {
            let span = match view.parsed.root() {
                glia_frontend::Phrase::Expression(expression) => expression.span(),
                glia_frontend::Phrase::Definition(definition) => definition.span,
                glia_frontend::Phrase::Group(group) => group.span(),
                glia_frontend::Phrase::Types(types) => types[0].span.clone(),
            };
            Failure::Unsupported(Origin {
                source: view.revision,
                span,
            })
        }
    }
}

fn map_failure(error: phrase::Failure) -> Failure {
    match error {
        phrase::Failure::Unsupported(origin) => Failure::Unsupported(origin),
        phrase::Failure::WorkLimit => Error::WorkLimit.into(),
        phrase::Failure::Allocation => Error::Allocation.into(),
        phrase::Failure::InconsistentAnalysis => Error::InvalidHandle.into(),
        phrase::Failure::StorageLimit
        | phrase::Failure::BodyLimit
        | phrase::Failure::PendingLimit
        | phrase::Failure::OperationLimit
        | phrase::Failure::CallLimit => Failure::Limit,
    }
}

fn prior<V>(
    view: &Checked<'_, Handle>,
    store: &Store<V>,
    reference: &Reference,
    work: &mut u32,
) -> Result<Handle, Failure> {
    let published = view
        .published(reference.binding, work)?
        .ok_or(Error::InvalidHandle)?;
    let handle = *published.value;
    let Handle::User { id, .. } = handle else {
        return Err(Error::InvalidHandle.into());
    };
    if id != reference.binding || store.lookup(handle).is_none() {
        return Err(Error::InvalidHandle.into());
    }
    Ok(handle)
}

pub(super) fn admit<V>(
    view: &Checked<'_, Handle>,
    store: &mut Store<V>,
    work: &mut u32,
) -> Result<PlanAdmission, Failure> {
    let catalog = types::Catalog::new(view, work)?;
    let plan =
        phrase::plan_algebraic(view, work, LIMITS).map_err(|error| map_rejection(view, error))?;
    let operation_count = plan.operations().len();
    let mut next_types = store.types.begin(work)?;
    next_types.remember(&catalog, work)?;
    let signatures = if plan.members().is_empty() {
        Signatures {
            single: types::describe_function(
                view.graph,
                view.judgment.ty,
                &next_types,
                &catalog,
                work,
            )?,
            members: Vec::new(),
        }
    } else {
        let members = plan.members();
        charge(work, members.len())?;
        let mut displays = Vec::new();
        displays
            .try_reserve_exact(members.len())
            .map_err(|_| Error::Allocation)?;
        for member in members {
            let (judgment, _, _) = view.graph.initializer(member.declaration.binding)?;
            displays.push(types::describe_function(
                view.graph,
                judgment.ty,
                &next_types,
                &catalog,
                work,
            )?);
        }
        Signatures {
            single: None,
            members: displays,
        }
    };
    let function_bytes = signatures.retained_bytes();
    let existing = store
        .retained
        .saturating_add(store.descriptors.retained_bytes())
        .saturating_add(store.types.retained_bytes());
    let plan_base = plan
        .retained_bytes()
        .saturating_add(function_bytes)
        .saturating_add(operation_count.saturating_mul(size_of::<Resolved>()));
    let required = existing.saturating_add(plan_base);
    if required > super::MAX_RETAINED_BYTES {
        return Err(Failure::Limit);
    }
    let descriptor_limits = Limits {
        bytes: super::MAX_RETAINED_BYTES - required,
        ..LIMITS
    };
    let prepared = store
        .descriptors
        .prepare(&plan, work, descriptor_limits)
        .map_err(map_failure)?;
    let descriptors::Prepared {
        next,
        submission,
        producers,
        ..
    } = prepared;
    let (producer_handles, module_admission) = modules::admit(
        view,
        &mut store.modules,
        &mut next_types,
        &catalog,
        producers,
        &plan,
        work,
    )?;
    next_types.register_block(
        plan.types(),
        &submission,
        plan.results(),
        plan.patterns(),
        plan.operations(),
        &catalog,
        work,
    )?;
    let peak = existing
        .saturating_add(plan.retained_bytes())
        .saturating_add(function_bytes)
        .saturating_add(operation_count.saturating_mul(size_of::<Resolved>()))
        .saturating_add(submission.retained_bytes())
        .saturating_add(module_admission.retained)
        .saturating_add(next.retained_bytes())
        .saturating_add(next_types.retained_bytes());
    if peak > super::MAX_RETAINED_BYTES {
        return Err(Failure::Limit);
    }
    charge(work, operation_count)?;
    let mut refs = Vec::new();
    refs.try_reserve_exact(operation_count)
        .map_err(|_| Error::Allocation)?;
    let members = plan.members();
    let nonrecursive_parameter = plan.definition().and_then(|d| d.parameter);
    let result_descriptor = |pc: usize| {
        plan.results()
            .get(pc)
            .copied()
            .flatten()
            .and_then(|id| submission.descriptor(id))
    };
    let mut member_index = 0usize;
    for (pc, operation) in plan.operations().iter().enumerate() {
        let parameter = if members.is_empty() {
            nonrecursive_parameter
        } else {
            while member_index < members.len() && pc >= members[member_index].operations.end {
                member_index += 1;
            }
            members
                .get(member_index)
                .filter(|member| member.operations.contains(&pc))
                .and_then(|member| member.declaration.parameter)
        };
        let resolved = match &operation.kind {
            Kind::Load(reference) => {
                if Some(reference.binding) == parameter {
                    Resolved::Formal
                } else if !members.is_empty() && view.target_position(reference.binding).is_some() {
                    let member = view
                        .target_position(reference.binding)
                        .ok_or(Error::InvalidHandle)?;
                    let target = members.get(member).ok_or(Error::InvalidHandle)?;
                    if target.declaration.binding != reference.binding {
                        return Err(Error::InvalidHandle.into());
                    }
                    Resolved::Current(member)
                } else {
                    Resolved::Prior(prior(view, store, reference, work)?)
                }
            }
            Kind::Call(reference) => {
                if Some(reference.binding) == parameter
                    || view.target_position(reference.binding).is_some()
                {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::Prior(prior(view, store, reference, work)?)
            }
            Kind::PeerCall { reference, member } => {
                let target = members.get(*member).ok_or(Error::InvalidHandle)?;
                if target.declaration.binding != reference.binding
                    || view.target_position(reference.binding) != Some(*member)
                {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::Current(*member)
            }
            Kind::ImportLoad { producer, .. } | Kind::ImportCall { producer, .. } => {
                let handle = *producer_handles
                    .get(*producer)
                    .ok_or(Error::InvalidHandle)?;
                if !matches!(handle, Handle::Module { .. }) {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::Prior(handle)
            }
            Kind::Local(_) => Resolved::None,
            Kind::Try {
                start,
                end,
                otherwise,
            } => {
                if *start > *end || *end > plan.patterns().len() {
                    return Err(Error::InvalidHandle.into());
                }
                if otherwise.is_some_and(|target| target > operation_count) {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::None
            }
            Kind::Tuple(_) | Kind::Construct { .. } => {
                if result_descriptor(pc).is_none() {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::None
            }
            Kind::Equal {
                operand,
                comparison,
            } => {
                if !matches!(*comparison, Comparison::Equal | Comparison::NotEqual) {
                    return Err(Failure::Unsupported(operation.origin.clone()));
                }
                if submission.descriptor(*operand).is_none() {
                    return Err(Error::InvalidHandle.into());
                }
                Resolved::None
            }
            Kind::Unit
            | Kind::I32(_)
            | Kind::Bool(_)
            | Kind::Apply
            | Kind::Arithmetic(_)
            | Kind::Compare(_)
            | Kind::BranchFalse(_)
            | Kind::Jump(_) => Resolved::None,
            _ => return Err(Error::InvalidHandle.into()),
        };
        refs.push(resolved);
    }
    let records = plan.operations().len();
    let retained = plan
        .retained_bytes()
        .saturating_add(function_bytes)
        .saturating_add(refs.capacity().saturating_mul(size_of::<Resolved>()))
        .saturating_add(submission.retained_bytes());
    Ok(PlanAdmission {
        admitted: Admitted {
            plan,
            descriptors: submission,
            signatures,
            refs,
            records,
            retained,
        },
        modules: module_admission,
        next_descriptors: next,
        next_types,
    })
}
impl Admitted {
    pub(super) fn members(&self) -> &[Member] {
        self.plan.members()
    }

    pub(super) fn calls(&self) -> &[Call] {
        self.plan.calls()
    }

    pub(super) fn definition(&self) -> Option<&Declaration> {
        self.plan.definition()
    }

    pub(super) fn target_count(&self) -> usize {
        let members = self.members().len();
        if members == 0 {
            1
        } else {
            members
        }
    }

    pub(super) fn first_target(&self) -> Option<BindingId> {
        self.members()
            .first()
            .map(|member| member.declaration.binding)
            .or_else(|| self.definition().map(|declaration| declaration.binding))
    }

    pub(super) fn expected_id(&self, member: usize) -> Option<BindingId> {
        if self.members().is_empty() {
            (member == 0)
                .then(|| self.definition().map(|declaration| declaration.binding))
                .flatten()
        } else {
            self.members()
                .get(member)
                .map(|member| member.declaration.binding)
        }
    }

    pub(super) fn delayed(&self) -> bool {
        !self.members().is_empty()
            || self
                .definition()
                .is_some_and(|declaration| declaration.parameter.is_some())
    }

    pub(super) fn body(&self, member: usize) -> Option<BodyRange> {
        if self.members().is_empty() {
            if member != 0 {
                return None;
            }
            let declaration = self.definition()?;
            let parameter = declaration.parameter?;
            return Some(BodyRange {
                operations: 0..self.plan.operations().len(),
                calls: 0..self.plan.calls().len(),
                parameter,
            });
        }
        let member = self.members().get(member)?;
        Some(BodyRange {
            operations: member.operations.clone(),
            calls: member.calls.clone(),
            parameter: member.declaration.parameter?,
        })
    }
}

pub(super) fn call_at(calls: &[Call], pc: usize) -> Option<&Call> {
    calls
        .binary_search_by_key(&pc, |call| call.operation)
        .ok()
        .map(|index| &calls[index])
}
