//! Presentation-independent observations of failed frontend stages.
//!
//! Borrow the failure, never the transaction. Origins identify revisions and
//! half-open byte ranges, not source buffers. Historical IDs in the evidence
//! distinguish occurrences but cannot be used to query a rolled-back graph.
#[cfg(test)]
mod tests;

use crate::{
    analysis, command,
    types::{Conflict, Constructor, Error, Label, Origin, Pin, Step, MAX_EVIDENCE},
    Diagnostic,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Parse,
    Check,
    Ir,
    Specialization,
    Emission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    SourceError,
    Unsupported,
    Resource,
    InvalidHandle,
    InconsistentAnalysis,
    InvalidPlan,
}

/// A location is absent when the stage recorded no source site. In
/// particular, a global budget failure does not point to byte zero.
#[derive(Debug, PartialEq, Eq)]
pub struct Observation<'a> {
    pub stage: Stage,
    pub class: Class,
    pub primary: Option<Origin>,
    pub detail: Detail<'a>,
}

/// Only facts retained by the stage. An unresolved name has no recorded
/// namespace and a mismatch carries no prior-use location.
#[derive(Debug, PartialEq, Eq)]
pub enum Detail<'a> {
    Parse(&'a Diagnostic),
    IntegerRange(crate::numeric::IntegerKind),
    UnsignedNegation(crate::numeric::IntegerKind),
    Entry,
    DuplicateOperation,
    Unresolved,
    NonExhaustive,
    RefutablePattern,
    DuplicateBinder,
    /// The outer constructor alone does not describe component types.
    NotCallable {
        actual: Constructor,
    },
    Unsupported,
    Mismatch {
        expected: Constructor,
        actual: Constructor,
    },
    InfiniteType,
    Conflict(Effect<'a>),
    Resource(&'a Error),
    InvalidHandle,
    InconsistentAnalysis,
    Ir(&'a command::IrFailure),
    Specialization(&'a command::SpecializationFailure),
    Emission(&'a command::EmitFailure),
}

/// The primary constraint, requiring operation and written restriction
/// have independent roles even when their spans coincide.
#[derive(Debug, PartialEq, Eq)]
pub struct Effect<'a> {
    pub label: &'a Label,
    pub required: &'a Origin,
    /// The selected restriction can survive truncation of its proof path.
    /// Its replay can differ from the first step's replay.
    pub pin: Option<&'a Pin>,
    /// Retained preorder prefix. The first step is mandatory for checker
    /// conflicts. Each step retains its own reason, origin and replay links.
    pub steps: &'a [Step],
    pub truncated: bool,
}

impl Conflict {
    /// Constant-time view of the owned proof. No traversal or allocation.
    pub fn evidence(&self) -> Effect<'_> {
        let n = self.absence.len().min(MAX_EVIDENCE);
        Effect {
            label: &self.label,
            required: &self.required,
            pin: self.pin(),
            steps: &self.absence[..n],
            truncated: self.truncated || n < self.absence.len(),
        }
    }
}

impl analysis::Failure {
    /// Observe the original decision without reclassifying a parser limit
    /// as invalid syntax or manufacturing a source site after rollback.
    pub fn observation(&self) -> Observation<'_> {
        use analysis::Failure::*;
        let (primary, detail) = match self {
            Parse {
                revision,
                diagnostic,
            } => (
                Some(Origin {
                    source: *revision,
                    span: diagnostic.span.clone(),
                }),
                Detail::Parse(diagnostic),
            ),
            IntegerRange { site, kind } => (Some(site.clone()), Detail::IntegerRange(*kind)),
            UnsignedNegation { site, kind } => {
                (Some(site.clone()), Detail::UnsignedNegation(*kind))
            }
            Entry(o) => (Some(o.clone()), Detail::Entry),
            DuplicateOperation(o) => (Some(o.clone()), Detail::DuplicateOperation),
            NonExhaustive(o) => (Some(o.clone()), Detail::NonExhaustive),
            RefutablePattern(o) => (Some(o.clone()), Detail::RefutablePattern),
            DuplicateBinder(o) => (Some(o.clone()), Detail::DuplicateBinder),
            Unresolved(o) => (Some(o.clone()), Detail::Unresolved),
            NotCallable { site, actual } => {
                (Some(site.clone()), Detail::NotCallable { actual: *actual })
            }
            Unsupported(o) => (Some(o.clone()), Detail::Unsupported),
            Mismatch {
                site,
                expected,
                actual,
            } => (
                Some(site.clone()),
                Detail::Mismatch {
                    expected: *expected,
                    actual: *actual,
                },
            ),
            InfiniteType(o) => (Some(o.clone()), Detail::InfiniteType),
            Conflict(c) => (Some(c.primary.clone()), Detail::Conflict(c.evidence())),
            Resource(e) => (None, Detail::Resource(e)),
            InvalidHandle => (None, Detail::InvalidHandle),
            InconsistentAnalysis(o) => (Some(o.clone()), Detail::InconsistentAnalysis),
        };
        let class = match self {
            _ if self.is_resource() => Class::Resource,
            Unsupported(_) => Class::Unsupported,
            InvalidHandle => Class::InvalidHandle,
            InconsistentAnalysis(_) => Class::InconsistentAnalysis,
            _ => Class::SourceError,
        };
        Observation {
            stage: if matches!(self, Parse { .. }) {
                Stage::Parse
            } else {
                Stage::Check
            },
            class,
            primary,
            detail,
        }
    }
}

impl command::Failure {
    /// Preserve the failing stage and its exact cause after successful
    /// checking. Unsupported lowering gives no source-language rejection.
    pub fn observation(&self) -> Observation<'_> {
        use command::{
            EmitFailure as Emit, Failure::*, IrFailure as IrError, SpecializationFailure as Plan,
        };
        let (stage, class, primary, detail) = match self {
            Ir(e) => {
                let (class, site) = match e {
                    IrError::Unsupported(o) => (Class::Unsupported, Some(o.clone())),
                    IrError::InconsistentAnalysis(o) => {
                        (Class::InconsistentAnalysis, Some(o.clone()))
                    }
                    IrError::WorkLimit | IrError::Allocation => (Class::Resource, None),
                };
                (Stage::Ir, class, site, Detail::Ir(e))
            }
            Specialization(e) => {
                let (class, site) = match e {
                    Plan::Unsupported(o) => (Class::Unsupported, Some(o.clone())),
                    Plan::InconsistentAnalysis => (Class::InconsistentAnalysis, None),
                    Plan::WorkLimit
                    | Plan::StorageLimit
                    | Plan::BodyLimit
                    | Plan::PendingLimit
                    | Plan::OperationLimit
                    | Plan::CallLimit
                    | Plan::Allocation => (Class::Resource, None),
                };
                (
                    Stage::Specialization,
                    class,
                    site,
                    Detail::Specialization(e),
                )
            }
            Emission(e) => {
                let class = match e {
                    Emit::InvalidPlan { .. } => Class::InvalidPlan,
                    Emit::WorkLimit
                    | Emit::FunctionLimit
                    | Emit::LocalLimit
                    | Emit::OperationLimit
                    | Emit::ScratchLimit
                    | Emit::OutputLimit
                    | Emit::Allocation => Class::Resource,
                };
                (Stage::Emission, class, None, Detail::Emission(e))
            }
        };
        Observation {
            stage,
            class,
            primary,
            detail,
        }
    }
}
