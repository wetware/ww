//! Interactive Glia editing and submission. A native terminal client can
//! use the transport without the parser by disabling default features.
//! No command-entry event reads the evaluated program's input.

mod indent;
pub use indent::newline_with_indent;

pub mod transport;

#[cfg(feature = "session")]
mod session;
#[cfg(feature = "session")]
pub use session::scalar::{
    EvalError, Failure as AdmissionFailure, ModuleErrorKind, Report, Scalar, Shell,
};
#[cfg(feature = "session")]
pub use session::{Error, Session, State, Submission, Ticket};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteFraming {
    Reliable,
    Unreliable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Enter tries the whole draft. Explicit Newline can extend a complete prefix.
    SingleLine,
    /// Enter inserts a newline. Only explicit Submit can dispatch.
    Multiline,
}

/// Only pre-execution rejection restores the draft. Once execution starts,
/// even failure or interruption consumes the submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Preparation or admission failed before any execution.
    Rejected,
    /// The consumer took responsibility for this phrase, including any effects.
    Consumed,
    /// The consumer acknowledged cancellation without starting the phrase.
    CancelledBeforeStart,
}
