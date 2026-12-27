//! Bounded admission diagnostics for withheld compiler grants.
//!
//! The issuer alone determines an authoritative admission cause. The client
//! never infers a cause and never inspects installation state outside the
//! session. The closed cause set and the bounded tool roles are fixed here.
//!
//! The selected carrier is the broken-capability convention: unauthorized or
//! absent grants omit the capability; an authorized but unavailable grant is
//! a permanently broken `executor::Client` carrying the bounded diagnostic;
//! an available grant is a working capability. No schema, status capability
//! or additional RPC is added.

use crate::installation::startup::selection::MissingImage;
use anyhow::anyhow;
use ww::system_capnp::executor;

/// Installed compilation grants. Development policy issues these separately;
/// stock owner policy exports neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grant {
    Source,
    Wat,
}

impl Grant {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Source => "glia.source",
            Self::Wat => "glia.wat",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Wat => "WAT",
        }
    }
}

/// Fixed compiler roles selected by the development source policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolRole {
    Driver,
    Frontend,
    Assembler,
}

impl ToolRole {
    pub(crate) const ALL: [Self; 3] = [Self::Driver, Self::Frontend, Self::Assembler];

    /// The signed FHS path for this role. Only these paths may be disclosed.
    pub(crate) const fn path(self) -> &'static str {
        match self {
            Self::Driver => "bin/glia/driver.wasm",
            Self::Frontend => "bin/glia/frontend.wasm",
            Self::Assembler => "bin/glia/assembler.wasm",
        }
    }

    /// Bounded inverse: a path outside the fixed set is not a tool role.
    pub(crate) fn from_path(path: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.path() == path)
    }
}

/// The closed set of admission outcomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdmissionCause {
    /// The installed generation lacks a required compiler tool.
    ToolAbsent(ToolRole),
    /// The authorized policy does not export or configure source compilation.
    /// Reserved by the joint contract; no current issuer produces it yet.
    #[allow(dead_code)]
    PolicyNotConfigured,
    /// No authoritative issuer cause is available (absent or failed status).
    /// This is never evidence of a missing tool.
    Unavailable,
}

impl AdmissionCause {
    /// Stable bounded identifier from the joint contract. This is a label, not
    /// a wire encoding.
    pub(crate) const fn identifier(self) -> &'static str {
        match self {
            Self::ToolAbsent(_) => "tool_absent",
            Self::PolicyNotConfigured => "policy_not_configured",
            Self::Unavailable => "cause_unavailable",
        }
    }

    /// Resolve the client outcome from optional issuer evidence. Missing
    /// evidence, or an unrecognized status, is `Unavailable` and never implies
    /// a missing tool.
    pub(crate) fn resolve(evidence: Option<Self>) -> Self {
        evidence.unwrap_or(Self::Unavailable)
    }
}

/// Classify a failed source binding into the issuer's bounded cause.
///
/// Only a compiler tool missing from the signed selection yields an
/// authoritative cause. Any other failure returns `None`: it is not evidence
/// of a missing tool and the client keeps the generic denial.
pub(crate) fn issuer_cause(error: &anyhow::Error) -> Option<AdmissionCause> {
    let missing = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<MissingImage>())?;
    ToolRole::from_path(missing.path()).map(AdmissionCause::ToolAbsent)
}

/// Bounded, disclosure-safe client-visible text for `cause`.
///
/// The same wording is used when a grant entry is absent and when an
/// authorized but unavailable grant is a broken capability. `Unavailable`
/// keeps the existing generic denial text unchanged. A bounded issuer cause
/// is reported without exposing installation inventory.
pub(crate) fn message_for(grant: Grant, cause: AdmissionCause) -> String {
    match cause {
        AdmissionCause::Unavailable => format!("session lacks installed {} grant", grant.label()),
        AdmissionCause::ToolAbsent(role) => format!(
            "session lacks installed {} grant: the installed generation lacks {}",
            grant.label(),
            role.path()
        ),
        AdmissionCause::PolicyNotConfigured => format!(
            "session lacks installed {} grant: the active policy does not configure {} compilation",
            grant.label(),
            grant.label()
        ),
    }
}

/// Source-grant compatibility wrapper for existing diagnostics and tests.
#[cfg(test)]
pub(crate) fn message(cause: AdmissionCause) -> String {
    message_for(Grant::Source, cause)
}

/// The client-visible denial for a session without a usable grant
/// (absent capability).
pub(crate) fn denial_for(grant: Grant, cause: AdmissionCause) -> anyhow::Error {
    anyhow!(message_for(grant, cause))
}

/// Source-grant compatibility wrapper for existing diagnostics and tests.
#[cfg(test)]
pub(crate) fn denial(cause: AdmissionCause) -> anyhow::Error {
    denial_for(Grant::Source, cause)
}

/// A permanently broken `executor::Client` carrying `cause`. The fork's public
/// future-client constructor resolves the error to its own broken client, so
/// no low-level Cap'n Proto RPC machinery is duplicated.
pub(crate) fn broken(grant: Grant, cause: AdmissionCause) -> executor::Client {
    capnp_rpc::new_future_client::<executor::Client>(std::future::ready(Err(capnp::Error::failed(
        message_for(grant, cause),
    ))))
}

/// Source-grant compatibility wrapper for existing tests.
#[cfg(test)]
pub(crate) fn broken_source(cause: AdmissionCause) -> executor::Client {
    broken(Grant::Source, cause)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_roles_are_exactly_the_three_signed_paths() {
        for role in ToolRole::ALL {
            assert_eq!(ToolRole::from_path(role.path()), Some(role));
        }
        for path in [
            "",
            "bin/status.wasm",
            "bin/glia/other.wasm",
            "bin/glia/driver.wasm.bak",
            "../bin/glia/driver.wasm",
            "/bin/glia/driver.wasm",
        ] {
            assert_eq!(ToolRole::from_path(path), None, "{path}");
        }
    }

    #[test]
    fn only_a_missing_compiler_tool_is_an_issuer_cause() {
        for role in ToolRole::ALL {
            let error =
                anyhow::Error::new(MissingImage::new(role.path())).context("source binding");
            assert_eq!(
                issuer_cause(&error),
                Some(AdmissionCause::ToolAbsent(role)),
                "{role:?}"
            );
        }
        // A missing image outside the bounded compiler roles is not a cause.
        let other =
            anyhow::Error::new(MissingImage::new("bin/status.wasm")).context("source binding");
        assert_eq!(issuer_cause(&other), None);
        // Non-selection failures never imply a missing tool.
        for message in [
            "image selection busy",
            "installed image generation retired",
            "source grant denied",
            "execution withheld",
            "installed image grant denied",
        ] {
            assert_eq!(
                issuer_cause(&anyhow::anyhow!("{message}")),
                None,
                "{message}"
            );
        }
    }

    #[test]
    fn unavailable_status_never_implies_a_missing_tool() {
        assert_eq!(AdmissionCause::resolve(None), AdmissionCause::Unavailable);
        assert_eq!(
            AdmissionCause::resolve(Some(AdmissionCause::Unavailable)),
            AdmissionCause::Unavailable
        );
        // The generic diagnostic is preserved exactly when evidence is unavailable.
        assert_eq!(
            message(AdmissionCause::resolve(None)),
            "session lacks installed source grant"
        );
        assert_eq!(
            denial(AdmissionCause::resolve(None)).to_string(),
            message(AdmissionCause::Unavailable)
        );
    }

    #[test]
    fn diagnostic_reports_a_bounded_cause_without_inventory() {
        for role in ToolRole::ALL {
            let cause = AdmissionCause::ToolAbsent(role);
            assert_eq!(denial(cause).to_string(), message(cause));
            let diagnostic = message(cause);
            assert!(diagnostic.contains("session lacks installed source grant"));
            assert!(diagnostic.contains(role.path()), "{diagnostic}");
            for other in ToolRole::ALL.into_iter().filter(|other| *other != role) {
                assert!(!diagnostic.contains(other.path()), "{diagnostic}");
            }
        }
        let cause = AdmissionCause::PolicyNotConfigured;
        assert_eq!(denial(cause).to_string(), message(cause));
        let policy = message(cause);
        assert!(policy.contains("session lacks installed source grant"));
        for role in ToolRole::ALL {
            assert!(!policy.contains(role.path()), "{policy}");
        }
    }

    #[test]
    fn cause_identifiers_are_the_bounded_contract_tokens() {
        assert_eq!(
            AdmissionCause::ToolAbsent(ToolRole::Assembler).identifier(),
            "tool_absent"
        );
        assert_eq!(
            AdmissionCause::PolicyNotConfigured.identifier(),
            "policy_not_configured"
        );
        assert_eq!(
            AdmissionCause::Unavailable.identifier(),
            "cause_unavailable"
        );
    }

    #[test]
    fn wat_grant_diagnostics_are_distinct_and_bounded() {
        assert_eq!(Grant::Source.name(), "glia.source");
        assert_eq!(Grant::Wat.name(), "glia.wat");
        assert_ne!(Grant::Source.name(), Grant::Wat.name());
        assert_eq!(
            message_for(Grant::Wat, AdmissionCause::Unavailable),
            "session lacks installed WAT grant"
        );
        assert_eq!(
            message_for(Grant::Wat, AdmissionCause::PolicyNotConfigured),
            "session lacks installed WAT grant: the active policy does not configure WAT compilation"
        );
        for role in ToolRole::ALL {
            let text = message_for(Grant::Wat, AdmissionCause::ToolAbsent(role));
            assert_eq!(
                text,
                format!(
                    "session lacks installed WAT grant: the installed generation lacks {}",
                    role.path()
                )
            );
            for other in ToolRole::ALL.into_iter().filter(|other| *other != role) {
                assert!(!text.contains(other.path()), "{text}");
            }
        }
        assert_eq!(
            denial_for(Grant::Wat, AdmissionCause::Unavailable).to_string(),
            "session lacks installed WAT grant"
        );
    }
}
