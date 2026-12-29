//! Checked expressions before specialization. Only the builder reads syntax
//! and analysis facts. The committed graph owns all types, rows and uses.
use crate::analysis::{
    Application, ArithmeticOperator, OperationUse, Ordinary, OrdinaryDeclaration, OrdinaryKind,
    ParameterFact, Prelude,
};
use crate::types::{BindingId, Graph, Instance, Join, JoinOperand, Judgment, Origin, Row};
use crate::{Comparison, ShortCircuitOperator, Span};

#[cfg(test)]
mod arithmetic_tests;
#[cfg(test)]
mod branch_tests;
mod build;
#[cfg(test)]
mod byte_tests;
pub mod command;
#[cfg(test)]
#[path = "../tests/fixtures/doubling.rs"]
mod family;
#[path = "../../byte_prelude.rs"]
mod sites;

pub(crate) fn library_operations_source() -> &'static str {
    sites::OPERATIONS.source
}

pub(crate) fn library_ordinary_source() -> &'static str {
    sites::ORDINARY_SOURCE
}

pub(crate) fn library_declarations_at(source: u32) -> [OrdinaryDeclaration; 3] {
    sites::declarations_at(source)
}
#[cfg(test)]
use crate::faults;
#[cfg(test)]
mod pair_tests;
#[cfg(test)]
mod pipe_tests;
#[cfg(test)]
mod short_circuit_tests;
pub(crate) mod specialize;
#[cfg(test)]
mod tests;

pub(crate) struct Program<'a> {
    pub source: &'a str,
    pub revision: u32,
    pub graph: &'a Graph,
    pub entry: BindingId,
    definitions: Vec<Definition>,
    top_level: usize,
    nodes: Vec<Node<'a>>,
    steps: Vec<Step>,
    // A flat call's stages need not be adjacent in the checker. Keep a
    // side table only for saturated folds, without enlarging scalar calls.
    folds: Vec<[Stage<'a>; 3]>,
    pipes: Vec<PipeStage<'a>>,
    first_byte: Option<Id>,
    // Let scalar commands reject even dormant products without a second scan.
    first_pair: Option<&'a Origin>,
}

impl<'a> Program<'a> {
    /// Initialize these in order, then invoke entry once.
    pub fn roots(&self) -> &[Definition] {
        &self.definitions[..self.top_level]
    }

    pub fn local(&self, id: Local) -> &Definition {
        &self.definitions[id.0]
    }

    pub fn node(&self, id: Id) -> &Node<'a> {
        &self.nodes[id.0]
    }
}

// Indices are local to a program. Storage order has no execution semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Id(usize);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Local(usize);

pub(crate) struct Definition {
    /// Graph::initializer supplies the binder span and declaration judgment.
    pub binding: BindingId,
    pub span: Span,
    pub discard: bool,
    pub kind: Initializer,
    pub body: Id,
}

pub(crate) enum Initializer {
    /// Delay the body. None denotes the unit pattern. A discarded
    /// parameter still has a binding identity.
    Function {
        parameter: Option<BindingId>,
        span: Span,
    },
    /// Share the target's scheme or weak type. Keep the RHS occurrence too.
    Alias(BindingId),
    /// Evaluate once, even for an unused or discarded binding.
    Value,
}

pub(crate) struct Node<'a> {
    pub span: Span,
    pub scope: Option<BindingId>,
    pub judgment: Judgment,
    pub op: Op<'a>,
}

/// One wrapping i32 operation. The first step consumes the original operand.
/// Each later step consumes its immediate predecessor in the owner's range.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Step {
    owner: Id,
    operator: ArithmeticOperator,
    operator_span: Span,
    span: Span,
    right: Option<Id>,
    result: Judgment,
    effect: JoinOperand,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stage<'a> {
    pub argument: Id,
    pub call: &'a Application,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipeInput {
    First(Id),
    Previous(usize),
}

/// One input-first forward stage. `application.argument` is the input value
/// and `application.callee` is the stage transformation. Both joins use the
/// cumulative stage span and retain the input, construction and call order.
#[derive(Debug)]
pub(crate) struct PipeStage<'a> {
    pub owner: Id,
    /// Exact `|` operator span.
    pub pipe: Span,
    /// Cumulative span from the pipeline start through this stage.
    pub span: Span,
    pub stage: Id,
    pub input: PipeInput,
    pub application: &'a Application,
    pub inner: &'a Join,
    pub outer: &'a Join,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ByteOperation {
    Read,
    Write,
    WriteString,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Op<'a> {
    Unit,
    Integer(i32),
    Bool(bool),
    String(&'a str),
    Reference(&'a Instance),
    Ordinary {
        instance: &'a Instance,
        declaration: Ordinary<'a>,
    },
    Perform {
        argument: Id,
        occurrence: &'a OperationUse,
        // OperationId lives on the occurrence. The signature retains the
        // typed failure alternative and spans on the operation revision.
        signature: &'a crate::Operation,
        revision: u32,
        operation: ByteOperation,
    },
    // Evaluating the literal produces a value. Its body judgment carries
    // the latent effect, which does not run when the literal is evaluated.
    Callback {
        formal: &'a ParameterFact,
        span: &'a Span,
        body: Id,
    },
    Fold {
        callee: Id,
        declaration: BindingId,
        stages: usize,
    },
    Group(Id),
    /// Evaluate left, then right, once each. The join records both immediate
    /// effects and the result occurrence. Field types live on the child nodes.
    Pair {
        left: Id,
        right: Id,
        join: &'a Join,
    },
    /// Evaluate left, then right, once each. Keep the checked operator span
    /// and exact ordered join occurrence even when both rows match.
    Compare {
        left: Id,
        right: Id,
        comparison: Comparison,
        operator_start: usize,
        operator_end: usize,
        join: &'a Join,
    },
    /// Evaluate left once and evaluate right only when selected. The join
    /// retains both operands' static effects even when the right is skipped.
    ShortCircuit {
        left: Id,
        right: Id,
        operator: ShortCircuitOperator,
        operator_start: usize,
        operator_end: usize,
        join: &'a Join,
    },
    /// Evaluate the condition once and run only the selected arm. Both
    /// committed joins retain the static effects of both arms.
    If {
        condition: Id,
        yes: Id,
        no: Id,
        prefix: &'a Join,
        join: &'a Join,
    },
    /// One precedence level or inside-out run of prefix signs.
    Arithmetic {
        first: Id,
        start: usize,
        end: usize,
    },
    /// Flat left-associative forward stages. The table retains ordered
    /// input-first applications and exact checked joins.
    Pipe {
        first: Id,
        start: usize,
        end: usize,
    },
    /// Initialize the binding before evaluating the continuation.
    Let(Local, Id),
    /// Evaluate callee, evaluate argument, invoke. Preserve the checker's
    /// latent operand even when a different arrow won a type merge.
    Apply {
        callee: Id,
        argument: Id,
        // Borrow both from the same committed stage. Equal evaluation
        // rows can have distinct JoinSource::Join occurrences.
        latent: &'a Row,
        effect: &'a JoinOperand,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Unsupported(Origin),
    InconsistentAnalysis(Origin),
    WorkLimit,
    Allocation,
}
