//! Bounded admission diagnostics for a withheld `glia.source` grant.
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
pub(crate) fn message(cause: AdmissionCause) -> String {
    match cause {
        AdmissionCause::Unavailable => "session lacks installed source grant".into(),
        AdmissionCause::ToolAbsent(role) => format!(
            "session lacks installed source grant: the installed generation lacks {}",
            role.path()
        ),
        AdmissionCause::PolicyNotConfigured => {
            "session lacks installed source grant: the active policy does not configure source compilation".into()
        }
    }
}

/// The client-visible denial for a session without a usable `glia.source`
/// grant (absent capability).
pub(crate) fn denial(cause: AdmissionCause) -> anyhow::Error {
    anyhow!(message(cause))
}

/// Validate bounded issuer diagnostic text against the fixed forms.
///
/// Only the canonical generic, policy and allowlisted role forms are
/// recognized. Any other text (including an arbitrary path, extra suffix,
/// malformed cause or unrelated server failure) returns `None` so callers can
/// fall back without displaying it.
///
/// This is presentation filtering only. Recognized text must never be treated
/// as authoritative admission, dispatch or lifecycle evidence.
pub(crate) fn recognize(text: &str) -> Option<AdmissionCause> {
    if text == message(AdmissionCause::Unavailable) {
        return Some(AdmissionCause::Unavailable);
    }
    if text == message(AdmissionCause::PolicyNotConfigured) {
        return Some(AdmissionCause::PolicyNotConfigured);
    }
    ToolRole::ALL
        .into_iter()
        .find(|role| text == message(AdmissionCause::ToolAbsent(*role)))
        .map(AdmissionCause::ToolAbsent)
}

/// A permanently broken `executor::Client` carrying `cause`. The fork's public
/// future-client constructor resolves the error to its own broken client, so
/// no low-level Cap'n Proto RPC machinery is duplicated.
pub(crate) fn broken_source(cause: AdmissionCause) -> executor::Client {
    capnp_rpc::new_future_client::<executor::Client>(std::future::ready(Err(capnp::Error::failed(
        message(cause),
    ))))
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
    fn recognize_accepts_only_canonical_bounded_forms() {
        for cause in [
            AdmissionCause::Unavailable,
            AdmissionCause::PolicyNotConfigured,
            AdmissionCause::ToolAbsent(ToolRole::Driver),
            AdmissionCause::ToolAbsent(ToolRole::Frontend),
            AdmissionCause::ToolAbsent(ToolRole::Assembler),
        ] {
            assert_eq!(recognize(&message(cause)), Some(cause));
        }
        for text in [
            "",
            "glia.source unavailable",
            "session lacks installed source grant:",
            "session lacks installed source grant: the installed generation lacks bin/status.wasm",
            "session lacks installed source grant: the installed generation lacks ../../bin/glia/driver.wasm",
            "session lacks installed source grant: the installed generation lacks bin/glia/driver.wasm extra",
            "session lacks installed source grant: the installed generation lacks",
            "remote exception: session lacks installed source grant",
            "scoped launch refused",
        ] {
            assert_eq!(recognize(text), None, "{text}");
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
}
