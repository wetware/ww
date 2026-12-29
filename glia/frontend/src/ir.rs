//! Checked expressions before specialization. Only the builder reads syntax
//! and analysis facts. The committed graph owns all types, rows and uses.
#[allow(unused_imports)]
use crate::analysis::{
    Application, ArithmeticOperator, CollectionCall, OperationDeclaration, OperationKind,
    OperationUse, OrdinaryDeclaration, OrdinaryKind, PinnedKind, Prelude,
};
use crate::types::{BindingId, Graph, Instance, Join, JoinOperand, Judgment, Origin};
use crate::{Comparison, ShortCircuitOperator, Span};

mod build;
pub mod command;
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

pub(crate) fn library_operation_declarations_at(source: u32) -> [OperationDeclaration; 3] {
    sites::operation_declarations_at(source)
}

pub(crate) mod specialize;
#[cfg(test)]
mod tests;
pub(crate) mod value;
pub(crate) use value::{Machine, Scalar, TypeId, TypeKey, ValueKind};

/// Resolve an alias chain to its terminal binding, charging one unit per step.
/// The bound is the program's declaration count, so malformed cycles fail
/// deterministically without imposing an arbitrary language-depth limit.
pub(crate) fn resolve_alias<E, B: Copy>(
    start: B,
    max_steps: usize,
    mut next: impl FnMut(B) -> Result<Option<B>, E>,
    inconsistent: impl FnOnce() -> E,
) -> Result<B, E> {
    let mut current = start;
    for _ in 0..=max_steps {
        match next(current)? {
            Some(target) => current = target,
            None => return Ok(current),
        }
    }
    Err(inconsistent())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Id(pub(crate) usize);

/// One ordinary definition or the functions in one local recursive group.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Local {
    start: usize,
    len: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ParamRange {
    pub start: u32,
    pub len: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct ParamIr {
    pub binding: Option<BindingId>,
    pub ty: crate::types::Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub(crate) struct CallbackIr {
    pub params: ParamRange,
    pub span: Span,
    pub body: Id,
}

/// All indices are local to the defining Program. Type and effect handles
/// borrow its checked graph. A declaration ID carries its source-table identity.
#[derive(Default)]
struct Algebraic<'a> {
    // Keep the command admission boundary until specialization can consume these nodes.
    first_site: Option<Origin>,
    declarations: &'a [crate::types::TypeDeclaration],
    constructors: Vec<ConstructorUse>,
    fields: Vec<TupleField>,
    patterns: Vec<u32>,
}

struct ConstructorUse {
    id: crate::types::ConstructorId,
    arguments: crate::types::ArgumentSetId,
}

struct TupleField {
    expr: Id,
    prefix: JoinOperand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PatternKindIr {
    Constructor { site: u32, payload: Option<u32> },
    Tuple { start: u32, len: u32 },
    Bind { named: bool },
    Bool(bool),
    None,
    Some(u32),
    Pair(u32, u32),
    EmptyList,
    Cons(u32, u32),
}

#[derive(Clone, Debug)]
pub(crate) struct PatternIr {
    pub span: Span,
    pub ty: crate::types::Ty,
    pub binding: Option<BindingId>,
    pub kind: PatternKindIr,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MatchArmIr {
    pub effect: JoinOperand,
    pub pattern: u32,
    pub body: Id,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum DefinitionKind {
    /// Explicit or literal function. `params` indexes Program.parameters.
    Function(ParamRange),
    /// Share the target's scheme/type/value identity.
    Alias(BindingId),
    /// Evaluate once, even for an unused or discarded binding.
    Value,
}

#[derive(Debug)]
pub(crate) struct Definition {
    /// Graph::initializer supplies the binder span and declaration judgment.
    pub binding: BindingId,
    pub span: Span,
    pub discard: bool,
    pub recursive: bool,
    pub kind: DefinitionKind,
    pub body: Id,
}

/// The checker validates full binding IDs before lowering. In an immutable
/// graph each live index denotes exactly one binding. Owner zero is the
/// command. Positive owners address the retained dependency order.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Symbol {
    owner: u32,
    index: u32,
}

struct Import {
    owner: u32,
    binding: BindingId,
}

pub(crate) struct Program<'a> {
    algebraic: Algebraic<'a>,
    owner: u32,
    modules: Vec<Program<'a>>,
    imports: std::collections::HashMap<BindingId, Import>,
    positions: std::collections::HashMap<usize, usize>,
    // Dense producer body slices retain their original arena indices.
    node_base: usize,
    pub source: &'a str,
    pub revision: u32,
    pub graph: &'a Graph,
    pub entry: Option<BindingId>,
    definitions: Vec<Definition>,
    top_level: usize,
    nodes: Vec<Node<'a>>,
    steps: Vec<Step>,
    // A flat call's stages need not be adjacent in the checker. Keep a side
    // table for every ordered application stage.
    stages: Vec<Stage<'a>>,
    pipes: Vec<PipeStage<'a>>,
    parameters: Vec<ParamIr>,
    callbacks: Vec<CallbackIr>,
    patterns: Vec<PatternIr>,
    match_arms: Vec<MatchArmIr>,
    list_items: Vec<Id>,
    collections: Vec<CollectionCall<'a>>,
    ordinary_bindings: Vec<(BindingId, OrdinaryKind)>,
    pinned_bindings: Vec<(BindingId, PinnedKind)>,
}

impl<'a> Program<'a> {
    fn symbol(&self, binding: BindingId) -> Symbol {
        match self.imports.get(&binding) {
            Some(target) => Symbol {
                owner: target.owner,
                index: target.binding.index,
            },
            None => Symbol {
                owner: self.owner,
                index: binding.index,
            },
        }
    }

    fn unit(&self, owner: u32) -> &Self {
        if owner == 0 {
            self
        } else {
            &self.modules[owner as usize - 1]
        }
    }

    /// Initialize these in order, then invoke entry once.
    pub fn roots(&self) -> &[Definition] {
        &self.definitions[..self.top_level]
    }

    pub fn local(&self, id: Local) -> &Definition {
        &self.definitions[id.start]
    }

    pub fn locals(&self, id: Local) -> &[Definition] {
        &self.definitions[id.start..id.start + id.len]
    }

    pub fn definition(&self, binding: BindingId) -> Option<&Definition> {
        self.definitions
            .iter()
            .find(|definition| definition.binding == binding)
    }

    pub fn definition_index(&self, binding: BindingId) -> Option<u32> {
        self.definitions
            .iter()
            .position(|definition| definition.binding == binding)
            .map(|index| index as u32)
    }

    fn position(&self, id: Id) -> usize {
        if self.positions.is_empty() {
            id.0 - self.node_base
        } else {
            self.positions[&id.0]
        }
    }

    pub fn node(&self, id: Id) -> &Node<'a> {
        &self.nodes[self.position(id)]
    }

    pub fn stage(&self, index: u32) -> &Stage<'a> {
        &self.stages[index as usize]
    }

    pub fn stages(&self) -> &[Stage<'a>] {
        &self.stages
    }

    pub fn params(&self, range: ParamRange) -> &[ParamIr] {
        &self.parameters[range.start as usize..(range.start + range.len) as usize]
    }

    pub fn callback(&self, index: u32) -> &CallbackIr {
        &self.callbacks[index as usize]
    }

    pub fn pattern(&self, index: u32) -> &PatternIr {
        &self.patterns[index as usize]
    }

    pub fn match_arms(&self, start: u32, len: u32) -> &[MatchArmIr] {
        &self.match_arms[start as usize..(start + len) as usize]
    }

    pub fn list_items(&self, start: u32, len: u32) -> &[Id] {
        &self.list_items[start as usize..(start + len) as usize]
    }

    pub fn collection(&self, index: u32) -> &CollectionCall<'a> {
        &self.collections[index as usize]
    }

    pub fn collections(&self) -> &[CollectionCall<'a>] {
        &self.collections
    }

    pub fn pipes(&self) -> &[PipeStage<'a>] {
        &self.pipes
    }

    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    pub fn nodes(&self) -> &[Node<'a>] {
        &self.nodes
    }

    pub fn ordinary_kind(&self, binding: Symbol) -> Option<OrdinaryKind> {
        self.ordinary_bindings
            .iter()
            .find_map(|&(id, kind)| (self.symbol(id) == binding).then_some(kind))
    }

    pub fn pinned_kind(&self, binding: Symbol) -> Option<PinnedKind> {
        self.pinned_bindings
            .iter()
            .find_map(|&(id, kind)| (self.symbol(id) == binding).then_some(kind))
    }
}

#[derive(Clone, Debug)]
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
    pub(crate) owner: Id,
    pub(crate) operator: ArithmeticOperator,
    pub(crate) operator_span: Span,
    pub(crate) span: Span,
    pub(crate) right: Option<Id>,
    pub(crate) result: Judgment,
    pub(crate) effect: JoinOperand,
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

#[derive(Debug)]
pub(crate) struct PipeStage<'a> {
    pub owner: Id,
    pub pipe: Span,
    pub span: Span,
    pub stage: Id,
    pub input: PipeInput,
    pub application: &'a Application,
    pub inner: &'a Join,
    pub outer: &'a Join,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Op<'a> {
    // Constructor heads retain their ordinary Apply stages. Direct Some
    // syntax carries its payload child here instead.
    Constructor {
        site: u32,
        payload: Option<Id>,
    },
    Tuple {
        start: u32,
        len: u32,
    },
    Unit,
    Integer(i32),
    Bool(bool),
    String(&'a str),
    Reference(&'a Instance),
    /// A formal or a previously published session binding. The session owns
    /// its value and any retained body, never the current syntax arena.
    Session(&'a Instance, Option<usize>),
    /// A published handle whose callable target was chosen by evaluation.
    /// Its original binder identifies the stored value, not a function body.
    StoredFunction(&'a Instance),
    Pinned(&'a Instance),
    Ordinary {
        instance: &'a Instance,
        declaration: BindingId,
        kind: OrdinaryKind,
    },
    Perform {
        argument: Id,
        occurrence: &'a OperationUse,
        signature: &'a crate::Operation,
        operation: OperationKind,
    },
    Callback(u32),
    Group(Id),
    Pair {
        left: Id,
        right: Id,
        join: &'a Join,
    },
    OptionSome(Id),
    OptionNone,
    List {
        start: u32,
        len: u32,
        tail: Option<Id>,
    },
    Match {
        subject: Id,
        arms_start: u32,
        arms_len: u32,
    },
    Destructure {
        pattern: u32,
        value: Id,
        body: Id,
    },
    Collection {
        index: u32,
    },
    Compare {
        left: Id,
        right: Id,
        comparison: Comparison,
        operator_start: usize,
        operator_end: usize,
        join: &'a Join,
    },
    ShortCircuit {
        left: Id,
        right: Id,
        operator: ShortCircuitOperator,
        operator_start: usize,
        operator_end: usize,
        join: &'a Join,
    },
    If {
        condition: Id,
        yes: Id,
        no: Id,
        prefix: &'a Join,
        join: &'a Join,
    },
    Arithmetic {
        first: Id,
        start: u32,
        end: u32,
    },
    Pipe {
        first: Id,
        start: u32,
        end: u32,
    },
    Let(Local, Id),
    Apply {
        callee: Id,
        start: u32,
        len: u32,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Unsupported(Origin),
    InconsistentAnalysis(Origin),
    WorkLimit,
    Allocation,
}
