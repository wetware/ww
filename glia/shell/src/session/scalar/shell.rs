//! One typed report per ticket. Send a bounded display with its disposition.
use super::evaluate::{Stack, Stored};
use super::{Failure, Scalars};
use crate::transport::{Endpoint, Fault, FinishError};
use crate::{Outcome, State, Submission, Ticket};
use glia_frontend::analysis::{self, session::Rejected};
use glia_frontend::source::ModuleIdentity;
use glia_frontend::types::Origin;
use glia_frontend::Span;
use std::num::NonZeroU64;

/// Scalar result for display. A function's executable identity remains private
/// to the session. This profile admits only i32 -> i32 functions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scalar {
    Unit,
    I32(i32),
    Bool(bool),
    Function,
    FunctionWithType { ty: String },
    Composite { ty: String, text: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleErrorKind {
    Fuel,
    CallLimit,
    OperandLimit,
    Storage,
    Equality,
}

#[derive(Debug, PartialEq, Eq)]
pub enum EvalError {
    Check(analysis::Failure),
    Admission(Failure),
    Cancelled,
    Fuel(Origin),
    CallLimit(Origin),
    OperandLimit(Origin),
    Storage(Origin),
    Equality(Origin),
    Module {
        kind: ModuleErrorKind,
        module: ModuleIdentity,
        span: Span,
    },
    InvalidBody,
}

/// A consumed phrase can fail after start. Inspect the result separately.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub ticket: Ticket,
    pub outcome: Outcome,
    pub result: Result<Scalar, EvalError>,
}

/// One shell Cell session. Owns both the editor and its persistent checker.
/// Use a new owner after transport loss. Never retry an uncertain submission.
pub struct Shell {
    endpoint: Endpoint,
    state: Option<Scalars<Stored>>,
    pending: Option<Submission>,
}

impl Shell {
    pub fn new(connection: NonZeroU64) -> Self {
        Self::with_endpoint(Endpoint::new(connection))
    }

    /// A new Process receives its launch ID in the first Hello frame.
    pub fn accepting() -> Self {
        Self::with_endpoint(Endpoint::accepting())
    }

    fn with_endpoint(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            state: None,
            pending: None,
        }
    }

    /// Exact bytes accepted by the guest bootstrap for the pending action.
    pub fn interrupt_key(&self) -> Option<[u8; 16]> {
        self.endpoint.interrupt_key()
    }

    /// Consume one frame. A ticket authorizes evaluation only in this owner.
    pub fn receive(&mut self, input: &mut &[u8]) -> Result<Option<Ticket>, Fault> {
        let submission = self.endpoint.receive(input);
        if self.endpoint.is_closed() {
            self.release();
        }
        let Some(input) = submission? else {
            if let Some((at, query)) = self.endpoint.take_completion() {
                let editor = self.endpoint.editor().ok_or(Fault::Disconnected)?;
                let state = self.state.get_or_insert_with(|| Scalars::new(editor));
                let reply = state.completion(editor, at);
                self.endpoint.respond_completion(query, reply)?;
            }
            return Ok(None);
        };
        let ticket = input.ticket();
        self.pending = Some(input);
        Ok(Some(ticket))
    }

    pub fn next_write(&mut self) -> Result<Option<Vec<u8>>, Fault> {
        let frame = self.endpoint.next_write();
        if frame.is_err() {
            self.release();
        }
        frame
    }

    pub fn is_closed(&self) -> bool {
        self.endpoint.is_closed()
    }

    pub fn eof(&mut self) -> Result<(), Fault> {
        self.release();
        self.endpoint.eof()
    }

    pub fn disconnect(&mut self) {
        self.endpoint.disconnect();
        self.release();
    }

    fn release(&mut self) {
        self.pending = None;
        self.state = None;
    }

    /// Source for a live published revision.
    pub fn source(&self, revision: u32) -> Option<&str> {
        self.state.as_ref()?.source(revision)
    }

    /// Current editor text, including a rejected phrase until the next edit.
    pub fn draft(&self) -> Option<&str> {
        Some(self.endpoint.editor()?.draft())
    }

    /// Run the exact pending submission. Preparation and execution have
    /// separate budgets. Service pending control input and yield to the
    /// Process driver at each checkpoint. Do not wait for a new key there.
    ///
    /// Dropping an in-flight future closes the session. To interrupt and
    /// continue, deliver the interrupt and poll through the final report.
    pub async fn evaluate(
        &mut self,
        ticket: Ticket,
        mut work: u32,
        fuel: u32,
        mut service: impl AsyncFnMut(&mut Endpoint),
    ) -> Result<Report, Fault> {
        if self.pending.as_ref().map(Submission::ticket) != Some(ticket) {
            return Err(Fault::Protocol);
        }
        let mut active = Active {
            shell: self,
            settled: false,
        };
        let shell = &mut *active.shell;
        let input = shell.pending.take().expect("verified pending ticket");
        let editor = shell.endpoint.editor().ok_or(Fault::Disconnected)?;
        let state = shell.state.get_or_insert_with(|| Scalars::new(editor));
        let result = state
            .run(&mut shell.endpoint, &input, &mut work, fuel, &mut service)
            .await?;
        let display = {
            let state = shell.state.as_ref().ok_or(Fault::Protocol)?;
            super::display::render(
                &result,
                input.ticket().revision(),
                input.source(),
                |revision| state.diagnostic_source(revision),
            )?
        };
        shell
            .endpoint
            .complete(input, result.outcome, Some(display))
            .map_err(|error| match error {
                FinishError::Disconnected(fault) => fault,
                FinishError::Refused(_) => Fault::Protocol,
            })?;
        active.settled = true;
        Ok(result)
    }
}

// Losing the future also loses its unique Submission. Invalidate the owner
// instead of leaving a reusable directory with an uncertain disposition.
struct Active<'a> {
    shell: &'a mut Shell,
    settled: bool,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.shell.disconnect();
        }
    }
}

impl Scalars<Stored> {
    pub(super) async fn run(
        &mut self,
        endpoint: &mut Endpoint,
        input: &Submission,
        work: &mut u32,
        fuel: u32,
        service: &mut impl AsyncFnMut(&mut Endpoint),
    ) -> Result<Report, Fault> {
        let ticket = input.ticket();
        let cancelled = || Report {
            ticket,
            outcome: Outcome::CancelledBeforeStart,
            result: Err(EvalError::Cancelled),
        };
        let rejected = |error| Report {
            ticket,
            outcome: Outcome::Rejected,
            result: Err(error),
        };
        let editor = endpoint.editor().ok_or(Fault::Disconnected)?;
        if editor.state() == State::Cancelling(ticket) {
            return Ok(cancelled());
        }
        let prepared = match self.prepare(editor, input, work) {
            Ok(ready) => ready,
            Err(Rejected::Check(e)) => return Ok(rejected(EvalError::Check(e))),
            Err(Rejected::Admission(e)) => return Ok(rejected(EvalError::Admission(e))),
        };
        if matches!(input.parsed().root(), glia_frontend::Phrase::Types(_)) {
            service(endpoint).await;
            let editor = endpoint.editor().ok_or(Fault::Disconnected)?;
            let Some(published) = prepared.publish_types(editor) else {
                return Ok(cancelled());
            };
            let result = if published {
                Ok(Scalar::Unit)
            } else {
                Err(EvalError::InvalidBody)
            };
            return Ok(Report {
                ticket,
                outcome: Outcome::Consumed,
                result,
            });
        }
        let mut stack = match Stack::reserve(fuel) {
            Ok(stack) => stack,
            Err(e) => return Ok(rejected(EvalError::Admission(e))),
        };
        service(endpoint).await;
        let editor = endpoint.editor().ok_or(Fault::Disconnected)?;
        let Some(mut running) = prepared.begin_evaluation(editor) else {
            return Ok(cancelled());
        };

        // From here even a failure consumes the phrase. The checker retains
        // shared refinements. Only the successful path can publish a name.
        let mut execution = async {
            for at in 0..running.module_initializer_count() {
                let index = running
                    .module_initializer(at)
                    .ok_or(EvalError::InvalidBody)?;
                if !running.module_pending(index)? {
                    continue;
                }
                let value = stack
                    .execute_module(&running, index, ticket, endpoint, service)
                    .await?;
                let root = running.take_module_root(at)?;
                running.initialize_module(index, value, root)?;
                service(endpoint).await;
                if endpoint.editor().map(|e| e.state()) != Some(State::Pending(ticket)) {
                    return Err(EvalError::Cancelled);
                }
            }
            let value = stack.execute(&running, ticket, endpoint, service).await?;
            let display = running.display_value(&value)?;
            let staged = if running.revision().is_some() {
                Some(running.stage(value)?)
            } else {
                None
            };
            Ok::<_, EvalError>((display, staged))
        }
        .await;
        if execution.is_ok() {
            service(endpoint).await;
        }
        let editor = endpoint.editor().ok_or(Fault::Disconnected)?;
        if editor.state() != State::Pending(ticket) {
            execution = Err(EvalError::Cancelled);
        }
        let result = execution.and_then(|(display, staged)| {
            if let Some(value) = staged {
                running
                    .publish(editor, value)
                    .map_err(|_| EvalError::Cancelled)?;
            }
            Ok(display)
        });
        Ok(Report {
            ticket,
            outcome: Outcome::Consumed,
            result,
        })
    }
}
